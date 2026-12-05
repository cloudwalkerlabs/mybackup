//! M0 engine round-trip tests. Local backend always runs. S3 variants are `#[ignore]` and
//! need `BM_TEST_S3_ENDPOINT` (scripts/s3-test.sh); REST variants likewise need
//! `BM_TEST_REST_URL` (scripts/rest-test.sh).

mod common;

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

use backup_manager::engine::{
    self, BackupRequest, CheckDepth, EntryKind, ErrorCategory, OpContext, RepoSpec, Retention,
};
use common::*;
use tempfile::TempDir;

fn ctx() -> OpContext {
    OpContext::default()
}

fn backup(
    spec: &RepoSpec,
    source_id: &str,
    path: &Path,
    excludes: &[&str],
) -> engine::BackupOutcome {
    engine::open(spec, &ctx())
        .unwrap()
        .backup(&BackupRequest {
            source_id: source_id.into(),
            run_id: Some(format!("run-{}", rand::random::<u32>())),
            paths: vec![path.to_path_buf()],
            excludes: excludes.iter().map(|s| s.to_string()).collect(),
            hostname: Some("test-host".into()),
        })
        .expect("backup")
}

/// Full scenario shared by local, S3 and REST backends.
fn roundtrip(spec: &RepoSpec) {
    let src_dir = TempDir::new().unwrap();
    let src = canonical(src_dir.path());
    make_fixture(&src, 1);

    let info = engine::init(spec, &ctx()).unwrap();
    assert_eq!(info.repository_id.len(), 64);
    assert!(engine::probe(spec, &ctx()).unwrap());

    // Initial backup, with exclude.
    let out = backup(spec, "src-a", &src, &["cache"]);
    assert_eq!(out.snapshot_id.len(), 64, "full snapshot ids");
    assert_eq!(out.item_errors, 0);
    assert!(out.parent_snapshot_id.is_none());
    assert!(out.bytes_processed >= 12 * 1024 * 1024);

    let repo = engine::open(spec, &ctx()).unwrap();
    assert_eq!(repo.info(), info);
    let snaps = repo.snapshots().unwrap();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].source_id.as_deref(), Some("src-a"));
    assert!(snaps[0].run_id.is_some());
    assert_eq!(snaps[0].paths, vec![src.to_string_lossy().to_string()]);

    // Browse.
    let idx = repo.indexed().unwrap();
    let entries = idx.list_dir(&out.snapshot_id, &src).unwrap();
    let names: Vec<&[u8]> = entries.iter().map(|e| e.name.as_bytes()).collect();
    assert_eq!(
        names,
        vec![
            &b"dir"[..],
            b"empty.txt",
            b"hello.txt",
            b"link-to-hello",
            b"non-utf8-\xff\xfe.txt"
        ],
        "sorted, lossless names, excludes applied"
    );
    let link = entries.iter().find(|e| e.name == "link-to-hello").unwrap();
    assert_eq!(link.kind, EntryKind::Symlink);
    assert_eq!(entries[0].kind, EntryKind::Dir);
    assert!(entries[0].has_children);
    let hello = entries.iter().find(|e| e.name == "hello.txt").unwrap();
    assert_eq!(hello.mode.map(|m| m & 0o777), Some(0o640));

    // File reads: byte-exact, chunked, including a multi-blob file and non-UTF-8 name.
    for (rel, chunk) in [
        (&b"dir/sub/big.bin"[..], 64 * 1024),
        (b"dir/small.bin", 4096),
        (b"empty.txt", 4096),
        (b"non-utf8-\xff\xfe.txt", 4096),
    ] {
        let rel = Path::new(OsStr::from_bytes(rel));
        let mut buf = Vec::new();
        let n = idx
            .read_file(&out.snapshot_id, &src.join(rel), &mut buf, chunk)
            .unwrap();
        assert_eq!(n as usize, buf.len());
        assert_eq!(sha256_bytes(&buf), sha256_file(&src.join(rel)), "{rel:?}");
    }

    // Unsafe or unsupported reads.
    let mut sink = Vec::new();
    let e = idx
        .read_file(&out.snapshot_id, &src.join("dir"), &mut sink, 4096)
        .unwrap_err();
    assert_eq!(e.category, ErrorCategory::UnsupportedNode);
    let e = idx
        .read_file(
            &out.snapshot_id,
            &src.join("link-to-hello"),
            &mut sink,
            4096,
        )
        .unwrap_err();
    assert_eq!(
        e.category,
        ErrorCategory::UnsupportedNode,
        "symlinks are not followed"
    );
    let e = idx
        .read_file(
            &out.snapshot_id,
            &src.join("dir/../hello.txt"),
            &mut sink,
            4096,
        )
        .unwrap_err();
    assert_eq!(e.category, ErrorCategory::NotFound, "no traversal");
    let e = idx
        .read_file(
            &out.snapshot_id,
            &src.join("cache/tmp/excluded.bin"),
            &mut sink,
            4096,
        )
        .unwrap_err();
    assert_eq!(e.category, ErrorCategory::NotFound, "excluded");
    let e = idx.list_dir(&out.snapshot_id[..8], &src).unwrap_err();
    assert_eq!(e.category, ErrorCategory::NotFound, "short ids rejected");
    let e = idx.list_dir(&"0".repeat(64), &src).unwrap_err();
    assert_eq!(e.category, ErrorCategory::NotFound);

    // Restore preview, then full restore: byte-exact, modes and symlinks preserved.
    let dest_dir = TempDir::new().unwrap();
    let dest = dest_dir.path().join("restore");
    let preview = idx.restore(&out.snapshot_id, &src, &dest, true).unwrap();
    assert!(preview.dry_run);
    assert!(!dest.exists(), "dry run writes nothing");
    assert_eq!(preview.files_to_restore, 5, "5 regular files; {preview:?}");
    let done = idx.restore(&out.snapshot_id, &src, &dest, false).unwrap();
    assert_eq!(done.bytes_to_restore, preview.bytes_to_restore);
    assert_eq!(
        tree_manifest(&dest),
        without_prefix(&tree_manifest(&src), b"cache"),
        "restored tree matches source minus excludes"
    );

    // Selected-path restore of a single file.
    let one = dest_dir.path().join("one.bin");
    idx.restore(&out.snapshot_id, &src.join("dir/small.bin"), &one, false)
        .unwrap();
    assert_eq!(sha256_file(&one), sha256_file(&src.join("dir/small.bin")));

    // Incremental: parent chosen by source tag; unchanged files not re-read.
    std::fs::write(src.join("hello.txt"), b"changed\n").unwrap();
    let out2 = backup(spec, "src-a", &src, &["cache"]);
    assert_eq!(
        out2.parent_snapshot_id.as_deref(),
        Some(out.snapshot_id.as_str())
    );
    assert_eq!(out2.files_changed, 1);
    assert!(out2.files_unmodified >= 4);
    assert!(
        out2.bytes_added_packed < 1024 * 1024,
        "dedup: {}",
        out2.bytes_added_packed
    );

    // A different source in the same repository does not inherit the parent.
    let out3 = backup(spec, "src-b", &src.join("dir"), &[]);
    assert!(out3.parent_snapshot_id.is_none());

    // Integrity checks.
    let repo = engine::open(spec, &ctx()).unwrap();
    repo.check(CheckDepth::Metadata).unwrap();
    repo.check(CheckDepth::FullData).unwrap();
}

#[test]
fn local_roundtrip() {
    let repo = TempDir::new().unwrap();
    roundtrip(&local_spec(repo.path()));
}

#[test]
#[ignore = "needs S3-compatible endpoint (BM_TEST_S3_ENDPOINT)"]
fn s3_roundtrip() {
    let spec = s3_spec("roundtrip").expect("BM_TEST_S3_ENDPOINT not set");
    roundtrip(&spec);
}

#[test]
#[ignore = "needs S3-compatible endpoint (BM_TEST_S3_ENDPOINT)"]
fn s3_bad_credentials_are_reported() {
    let mut spec = s3_spec("badcreds").expect("BM_TEST_S3_ENDPOINT not set");
    if let engine::BackendSpec::S3 {
        secret_access_key, ..
    } = &mut spec.backend
    {
        *secret_access_key = engine::Secret::new("wrong");
    }
    let e = engine::init(&spec, &ctx()).unwrap_err();
    assert_eq!(e.category, ErrorCategory::Backend, "{e}");
    assert!(
        !e.message.contains("wrong"),
        "secret leaked into error: {e}"
    );
}

#[test]
#[ignore = "needs a REST server (BM_TEST_REST_URL, scripts/rest-test.sh)"]
fn rest_roundtrip() {
    let spec = rest_spec("roundtrip").expect("BM_TEST_REST_URL not set");
    roundtrip(&spec);
}

#[test]
#[ignore = "needs a REST server (BM_TEST_REST_URL, scripts/rest-test.sh)"]
fn rest_bad_credentials_are_reported_without_leaking() {
    let mut spec = rest_spec("badcreds").expect("BM_TEST_REST_URL not set");
    let engine::BackendSpec::Rest { auth, .. } = &mut spec.backend else {
        unreachable!()
    };
    *auth = Some(engine::RestAuth {
        username: "bmtest".into(),
        password: engine::Secret::new("wrong-Pa55"),
    });
    let e = engine::init(&spec, &ctx()).unwrap_err();
    assert_eq!(e.category, ErrorCategory::Backend, "{e}");
    assert!(e.message.contains("401"), "{e}");
    assert!(!e.message.contains("wrong-Pa55"), "secret leaked: {e}");
}

#[test]
fn engine_errors_never_carry_url_credentials() {
    // Rustic attaches the raw (credentialed) REST URL to its URL errors; whatever the
    // source, an engine error message is scrubbed on construction.
    let e = engine::EngineError::new(
        ErrorCategory::Backend,
        "Joining URL `http://bmtest:p%40ss@h:8000/r/` failed",
    );
    assert_eq!(e.message, "Joining URL `http://***@h:8000/r/` failed");
}

#[test]
fn lifecycle_errors_are_typed() {
    let dir = TempDir::new().unwrap();
    let spec = local_spec(dir.path());
    assert!(!engine::probe(&spec, &ctx()).unwrap());
    assert_eq!(
        engine::open(&spec, &ctx()).err().unwrap().category,
        ErrorCategory::NotInitialized
    );
    engine::init(&spec, &ctx()).unwrap();
    assert_eq!(
        engine::init(&spec, &ctx()).unwrap_err().category,
        ErrorCategory::AlreadyInitialized,
        "never re-initialize"
    );
    let mut wrong = spec.clone();
    wrong.password = engine::Secret::new("nope");
    let e = engine::open(&wrong, &ctx()).err().unwrap();
    assert_eq!(e.category, ErrorCategory::Credentials, "{e}");
    assert!(
        !format!("{:?}", wrong).contains("nope"),
        "Secret Debug redacts"
    );
}

#[test]
fn unreadable_file_marks_snapshot_incomplete() {
    if rustix_is_root() {
        eprintln!("skipping: running as root, permissions are not enforced");
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let repo = TempDir::new().unwrap();
    let spec = local_spec(repo.path());
    init_repo(&spec);
    let src = TempDir::new().unwrap();
    std::fs::write(src.path().join("ok.txt"), b"ok").unwrap();
    let secret = src.path().join("secret.txt");
    std::fs::write(&secret, b"no").unwrap();
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).unwrap();
    let out = backup(&spec, "s", src.path(), &[]);
    assert_eq!(
        out.item_errors, 1,
        "partial read is surfaced, snapshot still committed"
    );
    let snaps = engine::open(&spec, &ctx()).unwrap().snapshots().unwrap();
    assert_eq!(snaps[0].item_errors, Some(1));
}

fn rustix_is_root() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))
                .map(|l| l.split_whitespace().nth(1) == Some("0"))
        })
        .unwrap_or(false)
}

#[test]
fn retention_is_scoped_to_source_and_preserves_unmanaged() {
    let repo = TempDir::new().unwrap();
    let spec = local_spec(repo.path());
    init_repo(&spec);
    let src = TempDir::new().unwrap();
    make_fixture(src.path(), 2);
    let mut a = Vec::new();
    for i in 0..3 {
        std::fs::write(src.path().join("hello.txt"), format!("v{i}")).unwrap();
        a.push(backup(&spec, "src-a", src.path(), &[]).snapshot_id);
    }
    let b = backup(&spec, "src-b", src.path(), &[]).snapshot_id;

    let repo = engine::open(&spec, &ctx()).unwrap();
    let now = rustic_now();
    let keep1 = Retention {
        last: Some(1),
        ..Default::default()
    };
    let plan = repo.forget_preview("src-a", &keep1, now).unwrap();
    assert_eq!(plan.len(), 3, "only src-a snapshots considered");
    let remove: Vec<String> = plan
        .iter()
        .filter(|d| !d.keep)
        .map(|d| d.snapshot_id.clone())
        .collect();
    assert_eq!(remove, vec![a[1].clone(), a[0].clone()]);
    assert!(plan.iter().any(|d| d.keep && d.snapshot_id == a[2]));
    assert!(
        repo.forget_preview("unknown", &keep1, now)
            .unwrap()
            .is_empty()
    );

    repo.forget(&remove).unwrap();
    let left: Vec<String> = repo
        .snapshots()
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(left.len(), 2);
    assert!(left.contains(&a[2]) && left.contains(&b));

    // Two prunes with zero grace: first marks, second deletes. Data still restorable.
    let p1 = repo.prune(Duration::ZERO).unwrap();
    let _ = repo.prune(Duration::ZERO).unwrap();
    eprintln!("prune#1 summary: {p1:?}");
    repo.check(CheckDepth::FullData).unwrap();
    let idx = engine::open(&spec, &ctx()).unwrap().indexed().unwrap();
    let dest = TempDir::new().unwrap();
    let d = dest.path().join("r");
    idx.restore(&a[2], &canonical(src.path()), &d, false)
        .unwrap();
    assert_eq!(tree_manifest(&d), tree_manifest(src.path()));
}

fn rustic_now() -> jiff::Timestamp {
    jiff::Timestamp::now()
}
