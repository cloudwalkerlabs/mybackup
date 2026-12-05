//! Low-level repository tools from the M0 spike, kept as the hidden `engine` subcommand for
//! smoke tests, Restic compatibility checks and memory measurement. Not a product interface:
//! the service (`serve`) and its API are.

use std::io::Write;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use backup_manager::engine::{
    self, BackendSpec, BackupRequest, CheckDepth, OpContext, RepoSpec, RestAuth, Secret,
};
use clap::{Args, Subcommand};

#[derive(Args)]
pub struct EngineArgs {
    /// Repository: a local path, or s3://<bucket>/<prefix> (endpoint/keys from BACKUP_S3_*).
    #[arg(long, env = "BACKUP_REPOSITORY", global = true)]
    repo: Option<String>,
    /// File containing the repository password (never pass passwords as arguments).
    #[arg(long, env = "BACKUP_PASSWORD_FILE", global = true)]
    password_file: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

type Cli = EngineArgs;

#[derive(Subcommand)]
enum Cmd {
    /// Create a new repository.
    Init,
    /// Back up paths as a snapshot tagged with a source id.
    Backup {
        #[arg(long)]
        source_id: String,
        #[arg(long = "exclude")]
        excludes: Vec<String>,
        paths: Vec<PathBuf>,
    },
    /// List snapshots.
    Snapshots,
    /// List a directory inside a snapshot.
    Ls { snapshot: String, path: PathBuf },
    /// Stream a file from a snapshot to stdout; reports peak RSS on stderr.
    Cat {
        snapshot: String,
        path: PathBuf,
        #[arg(long, default_value_t = 1 << 20)]
        chunk: usize,
    },
    /// Restore a path from a snapshot into a destination directory.
    Restore {
        snapshot: String,
        path: PathBuf,
        dest: PathBuf,
        #[arg(long)]
        dry_run: bool,
    },
    /// Verify repository integrity.
    Check {
        #[arg(long)]
        read_data: bool,
    },
    /// Self-contained round trip in temp dirs (local repo): used as container/arch smoke test.
    Selftest,
}

fn spec(cli: &Cli) -> Result<RepoSpec> {
    let repo = cli
        .repo
        .as_deref()
        .context("--repo / BACKUP_REPOSITORY is required")?;
    let pw_file = cli
        .password_file
        .as_ref()
        .context("--password-file / BACKUP_PASSWORD_FILE is required")?;
    let password = std::fs::read_to_string(pw_file)
        .with_context(|| format!("reading {}", pw_file.display()))?
        .trim_end_matches(['\n', '\r'])
        .to_string();
    let backend = if let Some(rest) = repo.strip_prefix("s3://") {
        let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        let env = |k: &str| std::env::var(k).with_context(|| format!("{k} is required for s3"));
        let secret_file = env("BACKUP_S3_SECRET_ACCESS_KEY_FILE")?;
        BackendSpec::S3 {
            endpoint: env("BACKUP_S3_ENDPOINT")?,
            bucket: bucket.to_string(),
            root: format!("/{prefix}"),
            region: std::env::var("BACKUP_S3_REGION").unwrap_or_else(|_| "us-east-1".into()),
            access_key_id: env("BACKUP_S3_ACCESS_KEY_ID")?,
            secret_access_key: Secret::new(
                std::fs::read_to_string(secret_file)?.trim().to_string(),
            ),
        }
    } else if let Some(url) = repo.strip_prefix("rest:") {
        let auth = match std::env::var("BACKUP_REST_USERNAME") {
            Ok(username) => {
                let file = std::env::var("BACKUP_REST_PASSWORD_FILE")
                    .context("BACKUP_REST_PASSWORD_FILE is required with BACKUP_REST_USERNAME")?;
                Some(RestAuth {
                    username,
                    password: Secret::new(
                        std::fs::read_to_string(file)?
                            .trim_end_matches(['\n', '\r'])
                            .to_string(),
                    ),
                })
            }
            Err(_) => None,
        };
        BackendSpec::Rest {
            url: url.to_string(),
            auth,
        }
    } else {
        BackendSpec::Local { path: repo.into() }
    };
    Ok(RepoSpec {
        backend,
        password: Secret::new(password),
        cache_dir: None,
    })
}

fn peak_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find(|l| l.starts_with("VmHWM:"))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}

pub fn run(cli: &EngineArgs) -> Result<()> {
    let ctx = OpContext::default();
    match &cli.cmd {
        Cmd::Init => {
            let info = engine::init(&spec(cli)?, &ctx)?;
            println!("initialized repository {}", info.repository_id);
        }
        Cmd::Backup {
            source_id,
            excludes,
            paths,
        } => {
            let out = engine::open(&spec(cli)?, &ctx)?.backup(&BackupRequest {
                source_id: source_id.clone(),
                run_id: None,
                paths: paths.clone(),
                excludes: excludes.clone(),
                hostname: None,
            })?;
            println!("{}", out.snapshot_id);
            eprintln!("{out:?}");
            if out.item_errors > 0 {
                bail!(
                    "{} items could not be read; snapshot is incomplete",
                    out.item_errors
                );
            }
        }
        Cmd::Snapshots => {
            for s in engine::open(&spec(cli)?, &ctx)?.snapshots()? {
                println!(
                    "{} {} source={} paths={}",
                    s.id,
                    s.time,
                    s.source_id.as_deref().unwrap_or("-"),
                    s.paths.join(",")
                );
            }
        }
        Cmd::Ls { snapshot, path } => {
            let idx = engine::open(&spec(cli)?, &ctx)?.indexed()?;
            for e in idx.list_dir(snapshot, path)? {
                println!(
                    "{:?}\t{}\t{}",
                    e.kind,
                    e.size,
                    e.name.to_string_lossy().escape_debug()
                );
            }
        }
        Cmd::Cat {
            snapshot,
            path,
            chunk,
        } => {
            let idx = engine::open(&spec(cli)?, &ctx)?.indexed()?;
            let before = peak_rss_kib();
            let stdout = std::io::stdout();
            let mut out = std::io::BufWriter::new(stdout.lock());
            let n = idx.read_file(snapshot, path, &mut out, *chunk)?;
            out.flush()?;
            eprintln!(
                "streamed {n} bytes; peak RSS before stream {:?} KiB, after {:?} KiB",
                before,
                peak_rss_kib()
            );
        }
        Cmd::Restore {
            snapshot,
            path,
            dest,
            dry_run,
        } => {
            let idx = engine::open(&spec(cli)?, &ctx)?.indexed()?;
            let s = idx.restore(snapshot, path, dest, *dry_run)?;
            println!("{s:?}");
        }
        Cmd::Check { read_data } => {
            let depth = if *read_data {
                CheckDepth::FullData
            } else {
                CheckDepth::Metadata
            };
            engine::open(&spec(cli)?, &ctx)?.check(depth)?;
            println!("check ok ({depth:?})");
        }
        Cmd::Selftest => selftest()?,
    }
    if std::env::var_os("BACKUP_SPIKE_REPORT_RSS").is_some() {
        eprintln!("peak RSS: {:?} KiB", peak_rss_kib());
    }
    Ok(())
}

/// Init → backup → list → read → restore → check in a temp dir; compares bytes.
fn selftest() -> Result<()> {
    let base = std::env::temp_dir().join(format!("bm-selftest-{}", std::process::id()));
    let src = base.join("src");
    let repo = base.join("repo");
    std::fs::create_dir_all(src.join("sub"))?;
    let big: Vec<u8> = (0..5_000_000u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    std::fs::write(src.join("sub/big.bin"), &big)?;
    std::fs::write(src.join("small.txt"), b"hello\n")?;
    std::os::unix::fs::symlink("small.txt", src.join("link"))?;

    let spec = RepoSpec {
        backend: BackendSpec::Local { path: repo.clone() },
        password: Secret::new("selftest"),
        cache_dir: None,
    };
    let ctx = OpContext::default();
    let info = engine::init(&spec, &ctx)?;
    let out = engine::open(&spec, &ctx)?.backup(&BackupRequest {
        source_id: "selftest".into(),
        run_id: None,
        paths: vec![src.clone()],
        excludes: vec![],
        hostname: None,
    })?;
    let src = std::fs::canonicalize(&src)?;
    let idx = engine::open(&spec, &ctx)?.indexed()?;
    let names: Vec<_> = idx
        .list_dir(&out.snapshot_id, &src)?
        .into_iter()
        .map(|e| e.name)
        .collect();
    if names != ["link", "small.txt", "sub"] {
        bail!("unexpected listing {names:?}");
    }
    let mut buf = Vec::new();
    idx.read_file(&out.snapshot_id, &src.join("sub/big.bin"), &mut buf, 65536)?;
    if buf != big {
        bail!("file read mismatch");
    }
    let dest = base.join("restore");
    idx.restore(&out.snapshot_id, &src, &dest, false)?;
    if std::fs::read(dest.join("sub/big.bin"))? != big
        || std::fs::read_link(dest.join("link"))? != std::path::Path::new("small.txt")
    {
        bail!("restore mismatch");
    }
    engine::open(&spec, &ctx)?.check(CheckDepth::FullData)?;
    std::fs::remove_dir_all(&base)?;
    println!(
        "selftest ok: repo {} snapshot {} ({} {})",
        &info.repository_id[..8],
        &out.snapshot_id[..8],
        std::env::consts::ARCH,
        if cfg!(target_env = "musl") {
            "musl"
        } else {
            "gnu"
        }
    );
    Ok(())
}
