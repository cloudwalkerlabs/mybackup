//! Engine internals tests: cancellation, panic containment, write faults and the
//! deferred-deletion (keep-delete) hazard between backup and prune. See ADR 0002.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use rustic_core::{LocalSource, ReadSource, ReadSourceEntry, RusticResult};
use tempfile::TempDir;

use super::*;

const PW: &str = "pw";

fn spec(dir: &Path) -> RepoSpec {
    RepoSpec {
        backend: BackendSpec::Local {
            path: dir.to_path_buf(),
        },
        password: Secret::new(PW),
        cache_dir: None,
    }
}

fn req(source: &str, path: &Path) -> BackupRequest {
    BackupRequest {
        source_id: source.into(),
        run_id: None,
        paths: vec![path.to_path_buf()],
        excludes: vec![],
        hostname: Some("h".into()),
    }
}

fn fill(dir: &Path, files: usize, size: usize, seed: u8) {
    std::fs::create_dir_all(dir).unwrap();
    use rand::{Rng, SeedableRng};
    let mut rng = rand::rngs::StdRng::seed_from_u64(u64::from(seed));
    for i in 0..files {
        // Incompressible, so byte limits in tests mean what they say.
        let mut data = vec![0u8; size];
        rng.fill(&mut data[..]);
        std::fs::write(dir.join(format!("f{i:04}")), data).unwrap();
    }
}

type Hook = Arc<dyn Fn(usize) + Send + Sync>;

/// LocalSource whose iterator calls `hook(entry_index)` before yielding each entry.
struct HookSource {
    inner: LocalSource,
    hook: Hook,
}

struct HookIter<I> {
    inner: I,
    hook: Hook,
    n: usize,
}

impl<I: Iterator> Iterator for HookIter<I> {
    type Item = I::Item;
    fn next(&mut self) -> Option<I::Item> {
        (self.hook)(self.n);
        self.n += 1;
        self.inner.next()
    }
}

impl ReadSource for HookSource {
    type Open = <LocalSource as ReadSource>::Open;
    type Iter = HookIter<<LocalSource as ReadSource>::Iter>;
    fn size(&self) -> RusticResult<Option<u64>> {
        self.inner.size()
    }
    fn entries(&self) -> Self::Iter {
        HookIter {
            inner: self.inner.entries(),
            hook: self.hook.clone(),
            n: 0,
        }
    }
}

fn backup_hooked(
    spec: &RepoSpec,
    ctx: &OpContext,
    r: &BackupRequest,
    hook: Hook,
) -> EngineResult<BackupOutcome> {
    open(spec, ctx)?.backup_with(r, move |opts, paths: &[PathBuf]| {
        Ok(HookSource {
            inner: LocalSource::new(
                opts.ignore_save_opts,
                &opts.excludes,
                &opts.ignore_filter_opts,
                paths,
            )?,
            hook,
        })
    })
}

fn snapshot_count(spec: &RepoSpec) -> usize {
    open(spec, &OpContext::default())
        .unwrap()
        .snapshots()
        .unwrap()
        .len()
}

fn check_ok(spec: &RepoSpec, depth: CheckDepth) -> EngineResult<()> {
    open(spec, &OpContext::default())?.check(depth)
}

// Ensure ReadSourceEntry stays the item type we wrap (compile-time guard for upgrades).
#[allow(dead_code)]
fn _item_type(
    i: &mut HookIter<<LocalSource as ReadSource>::Iter>,
) -> Option<RusticResult<ReadSourceEntry<<LocalSource as ReadSource>::Open>>> {
    i.next()
}

#[test]
fn cancel_before_start_does_nothing() {
    let repo = TempDir::new().unwrap();
    let spec = spec(repo.path());
    init(&spec, &OpContext::default()).unwrap();
    let src = TempDir::new().unwrap();
    fill(src.path(), 3, 100, 0);
    let ctx = OpContext::default();
    ctx.cancel.cancel();
    let e = open(&spec, &OpContext::default()).unwrap();
    let e = OpenRepo {
        repo: e.repo,
        ctx,
        cancel_policy: e.cancel_policy,
    }
    .backup(&req("s", src.path()))
    .unwrap_err();
    assert_eq!(e.category, ErrorCategory::Cancelled);
    assert_eq!(snapshot_count(&spec), 0);
}

#[test]
fn cancel_mid_backup_commits_no_snapshot_but_keeps_data() {
    let src = TempDir::new().unwrap();
    fill(src.path(), 300, 20_000, 1);

    // Baseline: what an uninterrupted backup of the same data uploads.
    let fresh = TempDir::new().unwrap();
    let fresh = spec(fresh.path());
    init(&fresh, &OpContext::default()).unwrap();
    let full = open(&fresh, &OpContext::default())
        .unwrap()
        .backup(&req("s", src.path()))
        .unwrap();

    let repo = TempDir::new().unwrap();
    let spec = spec(repo.path());
    init(&spec, &OpContext::default()).unwrap();
    let ctx = OpContext::default();
    let c = ctx.cancel.clone();
    let hook: Hook = Arc::new(move |i| {
        if i == 150 {
            c.cancel();
        }
    });
    let e = backup_hooked(&spec, &ctx, &req("s", src.path()), hook).unwrap_err();
    assert_eq!(e.category, ErrorCategory::Cancelled, "{e}");
    assert_eq!(snapshot_count(&spec), 0, "cancelled backup must not commit");
    assert!(ctx.progress.snapshot().uploaded_bytes > 0);
    check_ok(&spec, CheckDepth::FullData).expect("repository consistent after cancel");

    // Resume: data read before the cancel was flushed and indexed, so the next backup
    // uploads only the remainder.
    let resumed = open(&spec, &OpContext::default())
        .unwrap()
        .backup(&req("s", src.path()))
        .unwrap();
    assert_eq!(resumed.item_errors, 0);
    assert!(
        resumed.bytes_added_packed < full.bytes_added_packed * 3 / 4,
        "resumed {} vs full {}",
        resumed.bytes_added_packed,
        full.bytes_added_packed
    );
    open(&spec, &OpContext::default())
        .unwrap()
        .prune(Duration::ZERO)
        .unwrap();
    check_ok(&spec, CheckDepth::FullData).unwrap();
}

#[test]
fn panic_in_source_is_contained() {
    let repo = TempDir::new().unwrap();
    let spec = spec(repo.path());
    init(&spec, &OpContext::default()).unwrap();
    let src = TempDir::new().unwrap();
    fill(src.path(), 50, 1000, 2);
    let hook: Hook = Arc::new(|i| {
        if i == 10 {
            panic!("injected panic");
        }
    });
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let r = backup_hooked(&spec, &OpContext::default(), &req("s", src.path()), hook);
    std::panic::set_hook(prev);
    let e = r.unwrap_err();
    assert_eq!(e.category, ErrorCategory::Panicked, "{e}");
    eprintln!("panic surfaced as: {}", e.message);
    assert_eq!(snapshot_count(&spec), 0);
    check_ok(&spec, CheckDepth::FullData).unwrap();
    open(&spec, &OpContext::default())
        .unwrap()
        .backup(&req("s", src.path()))
        .unwrap();
}

#[test]
fn backend_write_failure_commits_no_snapshot() {
    let repo = TempDir::new().unwrap();
    let spec = spec(repo.path());
    init(&spec, &OpContext::default()).unwrap();
    let src = TempDir::new().unwrap();
    fill(src.path(), 20, 1_000_000, 3);
    let ctx = OpContext {
        fail_writes_after_bytes: Some(2_000_000),
        ..Default::default()
    };
    let e = open(&spec, &ctx)
        .unwrap()
        .backup(&req("s", src.path()))
        .unwrap_err();
    assert_eq!(e.category, ErrorCategory::Backend, "{e}");
    assert_eq!(snapshot_count(&spec), 0);
    check_ok(&spec, CheckDepth::FullData).unwrap();
}

#[test]
fn progress_reports_phase_and_uploaded_bytes() {
    let repo = TempDir::new().unwrap();
    let spec = spec(repo.path());
    init(&spec, &OpContext::default()).unwrap();
    let src = TempDir::new().unwrap();
    fill(src.path(), 10, 100_000, 4);
    let ctx = OpContext::default();
    let out = open(&spec, &ctx)
        .unwrap()
        .backup(&req("s", src.path()))
        .unwrap();
    let p = ctx.progress.snapshot();
    assert!(
        p.uploaded_bytes >= out.bytes_added_packed,
        "{p:?} vs {out:?}"
    );
    assert_eq!(p.done, 1_000_000, "{p:?}");
    assert_eq!(p.total, 1_000_000, "{p:?}");
}

#[test]
fn cancel_during_file_read() {
    let repo = TempDir::new().unwrap();
    let spec = spec(repo.path());
    init(&spec, &OpContext::default()).unwrap();
    let src = TempDir::new().unwrap();
    fill(src.path(), 1, 8_000_000, 5);
    let snap = open(&spec, &OpContext::default())
        .unwrap()
        .backup(&req("s", src.path()))
        .unwrap()
        .snapshot_id;
    let ctx = OpContext::default();
    let idx = open(&spec, &ctx).unwrap().indexed().unwrap();
    struct CancelSink(CancelToken, u64);
    impl Write for CancelSink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.1 += b.len() as u64;
            self.0.cancel();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut sink = CancelSink(ctx.cancel.clone(), 0);
    let path = std::fs::canonicalize(src.path()).unwrap().join("f0000");
    let e = idx.read_file(&snap, &path, &mut sink, 65536).unwrap_err();
    assert_eq!(e.category, ErrorCategory::Cancelled);
    assert_eq!(sink.1, 65536, "stopped after first chunk");
}

#[derive(Debug)]
struct OverlapReport {
    backup: EngineResult<()>,
    /// Restore of B's data right after B committed.
    restore_after_backup: bool,
    /// Full check right after B committed, before any further maintenance.
    check_after_backup: EngineResult<()>,
    /// Maintenance cycles after B, spaced by more than the grace period.
    later_prunes: Vec<EngineResult<()>>,
    /// Full check after further maintenance cycles spaced by more than the grace period.
    check_after_maintenance: EngineResult<()>,
    restore_after_maintenance: bool,
}

fn restore_ok(spec: &RepoSpec, src: &Path) -> bool {
    let r = || -> EngineResult<bool> {
        let repo = open(spec, &OpContext::default())?;
        let snap = repo
            .snapshots()?
            .into_iter()
            .find(|s| s.source_id.as_deref() == Some("b"))
            .unwrap()
            .id;
        let idx = repo.indexed()?;
        let dst = TempDir::new().unwrap();
        let d = dst.path().join("r");
        idx.restore(&snap, &std::fs::canonicalize(src).unwrap(), &d, false)?;
        let same = std::fs::read_dir(src).unwrap().all(|e| {
            let e = e.unwrap();
            std::fs::read(e.path()).unwrap()
                == std::fs::read(d.join(e.file_name())).unwrap_or_default()
        });
        Ok(same)
    };
    r().unwrap_or(false)
}

/// The deferred-deletion hazard (PLAN.md §5), made deterministic:
/// snapshot A is forgotten; backup B loads the index (which still lists A's blobs) and
/// pauses; two prunes run; B resumes, deduplicates against its stale index and commits.
fn backup_vs_prune(grace: Duration, overlap: bool) -> OverlapReport {
    let _ = env_logger::builder().is_test(true).try_init();
    let repo = TempDir::new().unwrap();
    let spec = spec(repo.path());
    init(&spec, &OpContext::default()).unwrap();
    let src = TempDir::new().unwrap();
    fill(src.path(), 4, 500_000, 6);
    let prune = |spec: &RepoSpec| open(spec, &OpContext::default())?.prune(grace);

    let a = open(&spec, &OpContext::default())
        .unwrap()
        .backup(&req("a", src.path()))
        .unwrap();
    open(&spec, &OpContext::default())
        .unwrap()
        .forget(&[a.snapshot_id])
        .unwrap();

    let backup = if overlap {
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let go_rx = std::sync::Mutex::new(go_rx);
        let hook: Hook = Arc::new(move |i| {
            if i == 0 {
                started_tx.send(()).unwrap();
                go_rx.lock().unwrap().recv().unwrap();
            }
        });
        let spec2 = spec.clone();
        let path = src.path().to_path_buf();
        let b = std::thread::spawn(move || {
            backup_hooked(&spec2, &OpContext::default(), &req("b", &path), hook).map(|_| ())
        });
        started_rx.recv().unwrap();
        prune(&spec).unwrap();
        prune(&spec).unwrap();
        go_tx.send(()).unwrap();
        b.join().unwrap()
    } else {
        // Sequential: prune (marks A's packs) completes before B starts.
        prune(&spec).unwrap();
        open(&spec, &OpContext::default())
            .unwrap()
            .backup(&req("b", src.path()))
            .map(|_| ())
    };

    let restore_after_backup = restore_ok(&spec, src.path());
    let check_after_backup = check_ok(&spec, CheckDepth::FullData);
    let mut later_prunes = Vec::new();
    for _ in 0..2 {
        std::thread::sleep(grace + Duration::from_millis(1100));
        later_prunes.push(prune(&spec).map(|_| ()));
    }
    OverlapReport {
        later_prunes,
        backup,
        restore_after_backup,
        check_after_backup,
        check_after_maintenance: check_ok(&spec, CheckDepth::FullData),
        restore_after_maintenance: restore_ok(&spec, src.path()),
    }
}

#[test]
fn sequential_backup_after_marking_prune_is_consistent() {
    let r = backup_vs_prune(Duration::from_secs(1), false);
    eprintln!("{r:#?}");
    r.backup.as_ref().unwrap();
    assert!(r.check_after_backup.is_ok(), "{r:#?}");
    assert!(r.restore_after_backup && r.restore_after_maintenance);
    assert!(r.check_after_maintenance.is_ok());
}

#[test]
fn overlap_with_zero_grace_loses_data() {
    let r = backup_vs_prune(Duration::ZERO, true);
    eprintln!("{r:#?}");
    r.backup.as_ref().expect("backup itself reports success");
    assert!(!r.restore_after_backup, "data referenced by B was deleted");
    assert!(
        r.later_prunes.iter().all(Result::is_err),
        "maintenance now fails too"
    );
    assert!(r.check_after_maintenance.is_err());
}

#[test]
fn overlap_within_grace_is_recoverable_but_check_fails_until_recovered() {
    // Both overlapping prunes must finish inside the grace period; 1s was too tight on a
    // loaded machine (the second prune then really deleted the marked packs).
    let r = backup_vs_prune(Duration::from_secs(4), true);
    eprintln!("{r:#?}");
    r.backup.as_ref().unwrap();
    assert!(
        !r.restore_after_backup,
        "B is unrestorable until recovery: {r:#?}"
    );
    assert!(
        r.check_after_backup.is_err(),
        "upstream behaviour changed: {r:#?}"
    );
    assert!(r.later_prunes.iter().all(Result::is_ok), "{r:#?}");
    assert!(r.check_after_maintenance.is_ok(), "{r:#?}");
    assert!(r.restore_after_maintenance);
}
