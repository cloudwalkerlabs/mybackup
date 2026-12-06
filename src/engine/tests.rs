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
        backend: e.backend,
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
    let backup = p.backup.unwrap();
    assert_eq!(backup.bytes_total, Some(1_000_000));
    assert!(backup.current_files.is_empty());
}

#[test]
fn progress_samples_open_files_until_the_readers_are_dropped() {
    use rustic_core::{ProgressBars, ProgressType, ReadSourceOpen};
    use std::io::Read;

    let dir = TempDir::new().unwrap();
    fill(dir.path(), 4, 10, 1);
    let ctx = OpContext::default();
    let opts = BackupOptions::default();
    let src = CancellableSource {
        inner: LocalSource::new(
            opts.ignore_save_opts,
            &opts.excludes,
            &opts.ignore_filter_opts,
            &[dir.path().to_path_buf()],
        )
        .unwrap(),
        cancel: ctx.cancel.clone(),
        progress: ctx.progress.clone(),
    };
    let progress =
        ProgressBridge(ctx.progress.clone()).progress(ProgressType::Bytes, "backing up...");
    let sample = || ctx.progress.snapshot().backup.unwrap();
    assert_eq!(sample().bytes_total, None);

    let mut readers: Vec<_> = src
        .entries()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.node.node_type == NodeType::File)
        .filter_map(|entry| entry.open.map(|open| (entry.path, open)))
        .map(|(path, open)| (path.to_string_lossy().into_owned(), open.open().unwrap()))
        .collect();
    assert_eq!(readers.len(), 4);
    assert_eq!(sample().current_files.len(), 3);
    assert!(
        sample()
            .current_files
            .iter()
            .all(|file| readers.iter().any(|(path, _)| path == file))
    );

    let first = sample().current_files[0].clone();
    let index = readers.iter().position(|(path, _)| *path == first).unwrap();
    let (_, mut reader) = readers.swap_remove(index);
    ctx.cancel.cancel();
    assert!(reader.read(&mut [0; 1]).is_err());
    drop(reader);
    assert_eq!(sample().current_files.len(), 3);
    assert!(!sample().current_files.contains(&first));
    drop(readers);
    assert!(sample().current_files.is_empty());
    progress.set_length(0);
    assert_eq!(sample().bytes_total, Some(0));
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

// ---- Restore safety (M3) ----------------------------------------------------------------

use rustic_core::ReadSourceOpen;
use rustic_core::repofile::Metadata;

struct BytesOpen(Vec<u8>);

impl ReadSourceOpen for BytesOpen {
    type Reader = std::io::Cursor<Vec<u8>>;
    fn open(self) -> RusticResult<Self::Reader> {
        Ok(std::io::Cursor::new(self.0))
    }
}

/// A source yielding fabricated entries, to write snapshots no real filesystem produces.
struct CraftedSource(Vec<(PathBuf, Node, Option<Vec<u8>>)>);

impl ReadSource for CraftedSource {
    type Open = BytesOpen;
    type Iter = std::vec::IntoIter<RusticResult<ReadSourceEntry<BytesOpen>>>;
    fn size(&self) -> RusticResult<Option<u64>> {
        Ok(None)
    }
    fn entries(&self) -> Self::Iter {
        self.0
            .iter()
            .map(|(path, node, data)| {
                Ok(ReadSourceEntry {
                    path: path.clone(),
                    node: node.clone(),
                    open: data.clone().map(BytesOpen),
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
    }
}

fn dir(name: &str) -> Node {
    let meta = Metadata {
        mode: Some(0o755),
        ..Default::default()
    };
    Node::new_node(std::ffi::OsStr::new(name), NodeType::Dir, meta)
}

fn file(name: &str, data: &[u8]) -> Node {
    let meta = Metadata {
        mode: Some(0o644),
        size: data.len() as u64,
        ..Default::default()
    };
    Node::new_node(std::ffi::OsStr::new(name), NodeType::File, meta)
}

fn crafted_snapshot(spec: &RepoSpec, entries: Vec<(&str, Node, Option<&[u8]>)>) -> String {
    let anchor = TempDir::new().unwrap();
    let entries: Vec<_> = entries
        .into_iter()
        .map(|(p, n, d)| (PathBuf::from(p), n, d.map(<[u8]>::to_vec)))
        .collect();
    open(spec, &OpContext::default())
        .unwrap()
        .backup_with(&req("crafted", anchor.path()), move |_, _| {
            Ok(CraftedSource(entries))
        })
        .unwrap()
        .snapshot_id
}

fn indexed(spec: &RepoSpec) -> IndexedRepo {
    open(spec, &OpContext::default())
        .unwrap()
        .indexed()
        .unwrap()
}

#[test]
fn restore_refuses_a_symlink_and_directory_with_the_same_name() {
    let repo = TempDir::new().unwrap();
    let spec = spec(repo.path());
    init(&spec, &OpContext::default()).unwrap();
    let outside = TempDir::new().unwrap();
    let link = Node::new_node(
        std::ffi::OsStr::new("x"),
        NodeType::from_link(outside.path()),
        Metadata::default(),
    );
    // `/d/x` is a symlink to `outside`, and the tree also has a directory `/d/x` holding
    // `pwned`: restoring naively would write `outside/pwned`.
    let snap = crafted_snapshot(
        &spec,
        vec![
            ("/d", dir("d"), None),
            ("/d/x", link, None),
            ("/d/x/pwned", file("pwned", b"gotcha"), Some(b"gotcha")),
        ],
    );
    let idx = indexed(&spec);
    let names: Vec<_> = idx
        .list_dir(&snap, Path::new("/d"))
        .unwrap()
        .into_iter()
        .map(|e| (e.name, e.kind))
        .collect();
    assert_eq!(
        names.len(),
        2,
        "the crafted tree has a duplicate: {names:?}"
    );

    let target = TempDir::new().unwrap();
    let t = target.path().join("out");
    let e = idx
        .inspect_restore(&snap, &[PathBuf::from("/")], &t)
        .unwrap_err();
    assert_eq!(e.category, ErrorCategory::UnsafeSnapshot, "{e}");
    let e = idx
        .restore_into(&snap, &[PathBuf::from("/d")], &t, ConflictPolicy::Fail)
        .unwrap_err();
    assert_eq!(e.category, ErrorCategory::UnsafeSnapshot, "{e}");
    assert!(!t.exists(), "nothing written");
    assert!(!outside.path().join("pwned").exists());
}

#[test]
fn restore_refuses_unsafe_names() {
    let repo = TempDir::new().unwrap();
    let spec = spec(repo.path());
    init(&spec, &OpContext::default()).unwrap();
    for name in ["..", "a/b"] {
        let snap = crafted_snapshot(
            &spec,
            vec![
                ("/d", dir("d"), None),
                ("/d/evil", file(name, b"x"), Some(b"x")),
            ],
        );
        let target = TempDir::new().unwrap();
        let t = target.path().join("out");
        let e = indexed(&spec)
            .restore_into(&snap, &[PathBuf::from("/")], &t, ConflictPolicy::Fail)
            .unwrap_err();
        assert_eq!(e.category, ErrorCategory::UnsafeSnapshot, "{name}: {e}");
        assert!(!t.exists());
    }
}

#[test]
fn overwrite_refuses_symlinks_in_the_target_and_keeps_unrelated_files() {
    let repo = TempDir::new().unwrap();
    let spec = spec(repo.path());
    init(&spec, &OpContext::default()).unwrap();
    let src = TempDir::new().unwrap();
    fill(&src.path().join("sub"), 2, 1000, 3);
    std::fs::write(src.path().join("top.txt"), b"v1").unwrap();
    let snap = open(&spec, &OpContext::default())
        .unwrap()
        .backup(&req("s", src.path()))
        .unwrap()
        .snapshot_id;
    let src_c = std::fs::canonicalize(src.path()).unwrap();
    let idx = indexed(&spec);
    let target = TempDir::new().unwrap();
    let t = target.path().join("out");
    let sel = [src_c.clone()];

    let done = idx
        .restore_into(&snap, &sel, &t, ConflictPolicy::Fail)
        .unwrap();
    assert_eq!(done.files_restored, 3);
    let restored = t.join(src_c.strip_prefix("/").unwrap());
    assert_eq!(std::fs::read(restored.join("top.txt")).unwrap(), b"v1");

    // Fail policy: the target is no longer empty.
    let e = idx
        .restore_into(&snap, &sel, &t, ConflictPolicy::Fail)
        .unwrap_err();
    assert_eq!(e.category, ErrorCategory::Conflict);

    // Overwrite: unrelated files stay, changed files are restored.
    std::fs::write(restored.join("top.txt"), b"local change").unwrap();
    std::fs::write(restored.join("unrelated.txt"), b"keep me").unwrap();
    let insp = idx.inspect_restore(&snap, &sel, &t).unwrap();
    assert!(
        insp.existing >= 3 && insp.symlink_conflicts == 0,
        "{insp:?}"
    );
    idx.restore_into(&snap, &sel, &t, ConflictPolicy::Overwrite)
        .unwrap();
    assert_eq!(std::fs::read(restored.join("top.txt")).unwrap(), b"v1");
    assert_eq!(
        std::fs::read(restored.join("unrelated.txt")).unwrap(),
        b"keep me"
    );

    // A symlink where the snapshot has a directory would redirect writes: refused.
    let outside = TempDir::new().unwrap();
    std::fs::remove_dir_all(restored.join("sub")).unwrap();
    std::os::unix::fs::symlink(outside.path(), restored.join("sub")).unwrap();
    let insp = idx.inspect_restore(&snap, &sel, &t).unwrap();
    assert_eq!(insp.symlink_conflicts, 1, "{insp:?}");
    let e = idx
        .restore_into(&snap, &sel, &t, ConflictPolicy::Overwrite)
        .unwrap_err();
    assert_eq!(e.category, ErrorCategory::Conflict, "{e}");
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);

    // Also above the selection: a symlinked parent directory.
    let t2 = target.path().join("out2");
    let first = src_c.components().nth(1).unwrap();
    std::fs::create_dir(&t2).unwrap();
    std::os::unix::fs::symlink(outside.path(), t2.join(first)).unwrap();
    let e = idx
        .restore_into(&snap, &sel, &t2, ConflictPolicy::Overwrite)
        .unwrap_err();
    assert_eq!(e.category, ErrorCategory::Conflict, "{e}");
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn cancelled_restore_reports_cancelled() {
    let repo = TempDir::new().unwrap();
    let spec = spec(repo.path());
    init(&spec, &OpContext::default()).unwrap();
    let src = TempDir::new().unwrap();
    fill(src.path(), 40, 256 * 1024, 4);
    let snap = open(&spec, &OpContext::default())
        .unwrap()
        .backup(&req("s", src.path()))
        .unwrap()
        .snapshot_id;
    // Cancellation arrives while Rustic's restore pool reads pack data: its reader threads
    // unwrap the refused reads (a panic), which must surface as a cancellation.
    let ctx = OpContext {
        cancel_on_data_read: true,
        ..Default::default()
    };
    let idx = open(&spec, &ctx).unwrap().indexed().unwrap();
    let target = TempDir::new().unwrap();
    let out = target.path().join("out");
    let r = idx.restore_into(
        &snap,
        &[std::fs::canonicalize(src.path()).unwrap()],
        &out,
        ConflictPolicy::Fail,
    );
    assert!(out.exists(), "cancelled after writing started");
    let e = r.unwrap_err();
    assert_eq!(e.category, ErrorCategory::Cancelled, "{e}");
}
