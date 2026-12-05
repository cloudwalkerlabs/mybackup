#![allow(dead_code)]

pub mod harness;

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use backup_manager::engine::{self, BackendSpec, OpContext, RepoSpec, Secret};
use rand::{Rng, SeedableRng, rngs::StdRng};
use sha2::{Digest, Sha256};

pub const PASSWORD: &str = "correct horse battery staple";

pub fn local_spec(dir: &Path) -> RepoSpec {
    RepoSpec {
        backend: BackendSpec::Local {
            path: dir.to_path_buf(),
        },
        password: Secret::new(PASSWORD),
        cache_dir: None,
    }
}

/// S3 spec from environment, or `None` when not configured (tests then skip).
/// See docs/development.md and scripts/minio.sh.
pub fn s3_spec(prefix: &str) -> Option<RepoSpec> {
    let endpoint = std::env::var("BM_TEST_S3_ENDPOINT").ok()?;
    Some(RepoSpec {
        backend: BackendSpec::S3 {
            endpoint,
            bucket: std::env::var("BM_TEST_S3_BUCKET").unwrap_or_else(|_| "bm-test".into()),
            root: format!("/{prefix}-{}", rand::random::<u64>()),
            region: std::env::var("BM_TEST_S3_REGION").unwrap_or_else(|_| "us-east-1".into()),
            access_key_id: std::env::var("BM_TEST_S3_ACCESS_KEY")
                .unwrap_or_else(|_| "minioadmin".into()),
            secret_access_key: Secret::new(
                std::env::var("BM_TEST_S3_SECRET_KEY").unwrap_or_else(|_| "minioadmin".into()),
            ),
        },
        password: Secret::new(PASSWORD),
        cache_dir: None,
    })
}

/// REST spec from environment (`scripts/rest-test.sh`), or `None` when not configured.
/// Each call gets a fresh repository path on the server.
pub fn rest_spec(prefix: &str) -> Option<RepoSpec> {
    let base = std::env::var("BM_TEST_REST_URL").ok()?;
    let auth = std::env::var("BM_TEST_REST_USER")
        .ok()
        .map(|username| engine::RestAuth {
            username,
            password: Secret::new(std::env::var("BM_TEST_REST_PASSWORD").unwrap_or_default()),
        });
    Some(RepoSpec {
        backend: BackendSpec::Rest {
            url: format!(
                "{}/{prefix}-{}",
                base.trim_end_matches('/'),
                rand::random::<u64>()
            ),
            auth,
        },
        password: Secret::new(PASSWORD),
        cache_dir: None,
    })
}

pub fn init_repo(spec: &RepoSpec) {
    engine::init(spec, &OpContext::default()).expect("init");
}

fn write_random(path: &Path, len: usize, rng: &mut StdRng) {
    let mut f = fs::File::create(path).unwrap();
    let mut buf = vec![0u8; 64 * 1024];
    let mut left = len;
    while left > 0 {
        let n = left.min(buf.len());
        rng.fill(&mut buf[..n]);
        f.write_all(&buf[..n]).unwrap();
        left -= n;
    }
}

/// Deterministic fixture tree covering the critical test matrix cases we can do in M0:
/// empty file, small files, multi-chunk file, nested dirs, symlink, non-UTF-8 name, modes.
pub fn make_fixture(root: &Path, seed: u64) {
    let mut rng = StdRng::seed_from_u64(seed);
    fs::create_dir_all(root.join("dir/sub")).unwrap();
    fs::create_dir_all(root.join("cache/tmp")).unwrap();
    fs::write(root.join("empty.txt"), b"").unwrap();
    fs::write(root.join("hello.txt"), b"hello world\n").unwrap();
    write_random(&root.join("dir/small.bin"), 10_000, &mut rng);
    write_random(&root.join("dir/sub/big.bin"), 12 * 1024 * 1024, &mut rng);
    write_random(&root.join("cache/tmp/excluded.bin"), 4096, &mut rng);
    fs::write(
        root.join(OsStr::from_bytes(b"non-utf8-\xff\xfe.txt")),
        b"weird name\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("hello.txt", root.join("link-to-hello")).unwrap();
    fs::set_permissions(root.join("hello.txt"), fs::Permissions::from_mode(0o640)).unwrap();
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub enum Entry {
    Dir { mode: u32 },
    File { mode: u32, sha256: String },
    Symlink { target: Vec<u8> },
}

/// Map of relative path (raw bytes) → entry, for byte-exact comparison of trees.
pub fn tree_manifest(root: &Path) -> BTreeMap<Vec<u8>, Entry> {
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<Vec<u8>, Entry>) {
    for e in fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        let rel = p
            .strip_prefix(root)
            .unwrap()
            .as_os_str()
            .as_bytes()
            .to_vec();
        let md = fs::symlink_metadata(&p).unwrap();
        let mode = md.permissions().mode() & 0o7777;
        if md.file_type().is_symlink() {
            let t = fs::read_link(&p).unwrap();
            out.insert(
                rel,
                Entry::Symlink {
                    target: t.as_os_str().as_bytes().to_vec(),
                },
            );
        } else if md.is_dir() {
            out.insert(rel, Entry::Dir { mode });
            walk(root, &p, out);
        } else {
            out.insert(
                rel,
                Entry::File {
                    mode,
                    sha256: sha256_file(&p),
                },
            );
        }
    }
}

pub fn sha256_file(p: &Path) -> String {
    let mut h = Sha256::new();
    let mut f = fs::File::open(p).unwrap();
    std::io::copy(&mut f, &mut h).unwrap();
    hex::encode(h.finalize())
}

pub fn sha256_bytes(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

pub fn without_prefix(m: &BTreeMap<Vec<u8>, Entry>, prefix: &[u8]) -> BTreeMap<Vec<u8>, Entry> {
    m.iter()
        .filter(|(k, _)| !k.starts_with(prefix))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

pub fn canonical(p: &Path) -> PathBuf {
    fs::canonicalize(p).unwrap()
}
