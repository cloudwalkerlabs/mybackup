//! M0 concurrency checks against the pinned Rustic version (PLAN.md §5 table):
//! backup/backup on one repository and backup/read on one repository.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use backup_manager::engine::{self, BackupRequest, CheckDepth, OpContext, RepoSpec};
use common::*;
use tempfile::TempDir;

fn backup(
    spec: &RepoSpec,
    source: &str,
    path: &Path,
) -> engine::EngineResult<engine::BackupOutcome> {
    engine::open(spec, &OpContext::default())?.backup(&BackupRequest {
        source_id: source.into(),
        run_id: None,
        paths: vec![path.to_path_buf()],
        excludes: vec![],
        hostname: None,
    })
}

fn restore_and_compare(spec: &RepoSpec, snap: &str, src: &Path) {
    let idx = engine::open(spec, &OpContext::default())
        .unwrap()
        .indexed()
        .unwrap();
    let dst = TempDir::new().unwrap();
    let d = dst.path().join("r");
    idx.restore(snap, &canonical(src), &d, false).unwrap();
    assert_eq!(tree_manifest(&d), tree_manifest(src), "{snap}");
}

fn concurrent_backups(spec: &RepoSpec) {
    // Overlapping content between sources exercises concurrent dedup of identical blobs.
    let dirs: Vec<TempDir> = (0..4).map(|_| TempDir::new().unwrap()).collect();
    for (i, d) in dirs.iter().enumerate() {
        make_fixture(d.path(), (i % 2) as u64);
    }
    let paths: Vec<PathBuf> = dirs.iter().map(|d| d.path().to_path_buf()).collect();

    for round in 0..3 {
        let handles: Vec<_> = paths
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let spec = spec.clone();
                let p = p.clone();
                thread::spawn(move || {
                    std::fs::write(p.join("hello.txt"), format!("round {round} src {i}")).unwrap();
                    backup(&spec, &format!("src-{i}"), &p).map(|o| (p, o.snapshot_id))
                })
            })
            .collect();
        for h in handles {
            let (p, snap) = h.join().unwrap().expect("concurrent backup");
            restore_and_compare(spec, &snap, &p);
        }
    }
    let repo = engine::open(spec, &OpContext::default()).unwrap();
    assert_eq!(repo.snapshots().unwrap().len(), 12);
    repo.check(CheckDepth::FullData).unwrap();
}

#[test]
fn local_concurrent_backups_same_repository() {
    let repo = TempDir::new().unwrap();
    let spec = local_spec(repo.path());
    init_repo(&spec);
    concurrent_backups(&spec);
}

#[test]
#[ignore = "needs S3-compatible endpoint (BM_TEST_S3_ENDPOINT)"]
fn s3_concurrent_backups_same_repository() {
    let spec = s3_spec("concurrent").expect("BM_TEST_S3_ENDPOINT not set");
    init_repo(&spec);
    concurrent_backups(&spec);
}

/// Readers (browse, file read, restore) of an existing snapshot run while backups write.
#[test]
fn local_reads_during_backups() {
    let repo = TempDir::new().unwrap();
    let spec = local_spec(repo.path());
    init_repo(&spec);
    let src = TempDir::new().unwrap();
    make_fixture(src.path(), 7);
    let first = backup(&spec, "s", src.path()).unwrap().snapshot_id;
    let big = canonical(src.path()).join("dir/sub/big.bin");
    let big_sum = sha256_file(&big);

    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let spec = spec.clone();
        let stop = stop.clone();
        let dir = TempDir::new().unwrap();
        thread::spawn(move || {
            let mut n = 0u32;
            while !stop.load(Ordering::SeqCst) {
                make_fixture_variant(dir.path(), n);
                backup(&spec, "writer", dir.path()).expect("backup during reads");
                n += 1;
            }
            n
        })
    };

    for _ in 0..5 {
        let idx = engine::open(&spec, &OpContext::default())
            .unwrap()
            .indexed()
            .unwrap();
        let mut buf = Vec::new();
        idx.read_file(&first, &big, &mut buf, 1 << 20).unwrap();
        assert_eq!(sha256_bytes(&buf), big_sum);
        assert!(
            !idx.list_dir(&first, &canonical(src.path()))
                .unwrap()
                .is_empty()
        );
        restore_and_compare(&spec, &first, src.path());
    }
    stop.store(true, Ordering::SeqCst);
    let backups = writer.join().unwrap();
    assert!(backups >= 1);
    engine::open(&spec, &OpContext::default())
        .unwrap()
        .check(CheckDepth::FullData)
        .unwrap();
}

fn make_fixture_variant(dir: &Path, n: u32) {
    std::fs::create_dir_all(dir).unwrap();
    let data: Vec<u8> = (0..2_000_000u32)
        .map(|i| (i.wrapping_mul(n + 1) >> 3) as u8)
        .collect();
    std::fs::write(dir.join(format!("v{n}.bin")), data).unwrap();
}
