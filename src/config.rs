//! Configuration: the TOML file (authoritative for sources and repositories), effective
//! service settings (CLI > environment > TOML > defaults) and the configuration service
//! that applies validated, atomic, revision-checked changes (PLAN.md §4).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::net::SocketAddr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

use crate::domain::{self, Issue, Issues, Repository, Source, ValidationContext};

pub const DEFAULT_LISTEN: &str = "127.0.0.1:8080";
pub const DEFAULT_STATE_DIR: &str = "/var/lib/backup-manager";
pub const CONFIG_FILE_NAME: &str = "config.toml";
pub const LAST_GOOD_FILE_NAME: &str = "config.last-good.toml";
/// Largest config file accepted; guards against accidentally pointing at a huge file.
const MAX_CONFIG_BYTES: u64 = 4 << 20;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("cannot write {path}: {source}")]
    Write { path: PathBuf, source: io::Error },
    #[error("{path}: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("invalid configuration ({} problem(s))", .0.len())]
    Invalid(Vec<Issue>),
    #[error("configuration is read-only")]
    ReadOnly,
    #[error("configuration revision {current} does not match the expected revision")]
    RevisionMismatch { current: String },
    #[error("the configuration file changed on disk since it was loaded; reload it before editing")]
    ChangedOnDisk,
    #[error("{0} not found")]
    NotFound(&'static str),
    #[error("{message}")]
    Conflict { code: &'static str, message: String },
}

// ---- File schema ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    #[serde(default, skip_serializing_if = "ServerSection::is_empty")]
    pub server: ServerSection,
    #[serde(default, skip_serializing_if = "AuthSection::is_empty")]
    pub auth: AuthSection,
    #[serde(default, skip_serializing_if = "SchedulerSection::is_empty")]
    pub scheduler: SchedulerSection,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<Repository>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<Source>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<SocketAddr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_level: Option<String>,
    /// Reject configuration changes through the API (Git/Ansible-managed deployments).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_read_only: Option<bool>,
    /// Serve `/health/live` without authentication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_liveness: Option<bool>,
    /// Directory restores are written into; restores are disabled without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_root: Option<PathBuf>,
}

impl ServerSection {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    /// HTTP Basic with the fixed user `admin`.
    Basic,
    /// No authentication. Only for isolated networks or an external auth proxy.
    Insecure,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<AuthMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_file: Option<PathBuf>,
}

impl AuthSection {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulerSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_operations: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_backups_per_source: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_backups_per_repository: Option<u32>,
    /// Attempts per operation including the first; retries only follow retryable
    /// (storage/network) failures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_attempts: Option<u32>,
    /// Delay before the first retry; doubles per attempt (with jitter), capped at 1h.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_delay: Option<String>,
    /// Concurrent restores (each may use over 1 GiB of memory; ADR 0002).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_restores: Option<u32>,
    /// Concurrent file downloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_downloads: Option<u32>,
}

impl SchedulerSection {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

impl ConfigFile {
    pub fn parse(text: &str, path: &Path) -> Result<Self, ConfigError> {
        toml::from_str(text).map_err(|e| ConfigError::Parse {
            path: path.to_owned(),
            message: e.to_string(),
        })
    }

    pub fn to_toml(&self) -> String {
        let body = toml::to_string_pretty(self).expect("config serializes to TOML");
        format!(
            "# Managed by backup-manager: API edits rewrite this file (comments are not kept).\n\n{body}"
        )
    }

    /// Validates sources/repositories and the sections that do not depend on the CLI.
    pub fn validate(&self, state_dir: Option<&Path>) -> Vec<Issue> {
        self.validate_with(state_dir, None)
    }

    /// Like [`validate`](Self::validate), also checking against the effective restore root.
    pub fn validate_with(
        &self,
        state_dir: Option<&Path>,
        restore_root: Option<&Path>,
    ) -> Vec<Issue> {
        let mut issues = Issues::default();
        domain::validate(
            &self.repositories,
            &self.sources,
            &ValidationContext {
                state_dir,
                restore_root,
            },
            &mut issues,
        );
        for (name, v) in [
            ("max_operations", self.scheduler.max_operations),
            (
                "max_backups_per_source",
                self.scheduler.max_backups_per_source,
            ),
            (
                "max_backups_per_repository",
                self.scheduler.max_backups_per_repository,
            ),
            ("max_restores", self.scheduler.max_restores),
            ("max_downloads", self.scheduler.max_downloads),
        ] {
            if v == Some(0) {
                issues.push(
                    format!("scheduler.{name}"),
                    "must be at least 1 (0 is not unlimited)",
                );
            }
        }
        match self.scheduler.retry_attempts {
            Some(0) => issues.push(
                "scheduler.retry_attempts",
                "must be at least 1 (the first attempt counts)",
            ),
            Some(n) if n > MAX_RETRY_ATTEMPTS => issues.push(
                "scheduler.retry_attempts",
                format!("must be at most {MAX_RETRY_ATTEMPTS}"),
            ),
            _ => {}
        }
        if let Some(d) = &self.scheduler.retry_delay {
            match domain::parse_duration(d) {
                Ok(s) if s <= 0 => issues.push("scheduler.retry_delay", "must be positive"),
                Ok(_) => {}
                Err(m) => issues.push("scheduler.retry_delay", m),
            }
        }
        if let Some(f) = &self.auth.password_file
            && let Err(m) = domain::check_abs_path(f)
        {
            issues.push("auth.password_file", m);
        }
        issues.0
    }
}

// ---- Effective settings --------------------------------------------------------------------

/// Values given on the command line or in `BACKUP_*` environment variables (clap merges
/// those two, CLI first). `None`/`false` means "not given".
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub config: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub listen: Option<SocketAddr>,
    pub log_level: Option<String>,
    pub insecure: bool,
    pub admin_password_file: Option<PathBuf>,
    pub config_read_only: bool,
    pub public_liveness: bool,
    pub restore_root: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthSetting {
    Basic { password_file: PathBuf },
    Insecure,
}

impl AuthSetting {
    pub fn mode(&self) -> AuthMode {
        match self {
            Self::Basic { .. } => AuthMode::Basic,
            Self::Insecure => AuthMode::Insecure,
        }
    }
}

/// Effective scheduler settings. Read from the active configuration on every admission
/// pass, so `[scheduler]` changes apply on reload without a restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerLimits {
    pub max_operations: u32,
    pub max_backups_per_source: u32,
    pub max_backups_per_repository: u32,
    pub retry_attempts: u32,
    pub retry_delay_secs: u64,
    pub max_restores: u32,
    pub max_downloads: u32,
}

pub const MAX_RETRY_ATTEMPTS: u32 = 10;

impl SchedulerLimits {
    pub fn from_section(s: &SchedulerSection) -> Self {
        Self {
            max_operations: s.max_operations.unwrap_or(4).max(1),
            max_backups_per_source: s.max_backups_per_source.unwrap_or(2).max(1),
            max_backups_per_repository: s.max_backups_per_repository.unwrap_or(2).max(1),
            retry_attempts: s.retry_attempts.unwrap_or(3).clamp(1, MAX_RETRY_ATTEMPTS),
            retry_delay_secs: s
                .retry_delay
                .as_deref()
                .and_then(|d| domain::parse_duration(d).ok())
                .filter(|s| *s > 0)
                .unwrap_or(60) as u64,
            max_restores: s.max_restores.unwrap_or(1).max(1),
            max_downloads: s.max_downloads.unwrap_or(4).max(1),
        }
    }
}

/// Effective service settings. Contains no secret values.
#[derive(Debug, Clone)]
pub struct Settings {
    pub config_path: PathBuf,
    pub state_dir: PathBuf,
    pub listen: SocketAddr,
    pub log_level: String,
    pub auth: AuthSetting,
    pub config_read_only: bool,
    pub public_liveness: bool,
    /// Restores are written below this directory; none disables restores.
    pub restore_root: Option<PathBuf>,
}

/// Loaded configuration: effective settings plus the validated file and its revision.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub settings: Settings,
    pub file: ConfigFile,
    pub revision: String,
}

/// The config path: `--config`, else `<state dir>/config.toml`.
pub fn config_path(o: &Overrides) -> PathBuf {
    o.config.clone().unwrap_or_else(|| {
        o.state_dir
            .clone()
            .unwrap_or_else(|| DEFAULT_STATE_DIR.into())
            .join(CONFIG_FILE_NAME)
    })
}

/// Reads the config file. A missing file is an empty configuration.
pub fn read_file(path: &Path) -> Result<(ConfigFile, String), ConfigError> {
    let bytes = match read_capped(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(source) => {
            return Err(ConfigError::Read {
                path: path.to_owned(),
                source,
            });
        }
    };
    let text = String::from_utf8(bytes).map_err(|_| ConfigError::Parse {
        path: path.to_owned(),
        message: "not valid UTF-8".into(),
    })?;
    Ok((
        ConfigFile::parse(&text, path)?,
        revision_of(text.as_bytes()),
    ))
}

fn read_capped(path: &Path) -> io::Result<Vec<u8>> {
    let f = File::open(path)?;
    if f.metadata()?.len() > MAX_CONFIG_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large"));
    }
    fs::read(path)
}

/// Content revision used for ETags: a prefix of the SHA-256 of the file bytes.
pub fn revision_of(bytes: &[u8]) -> String {
    hex::encode(&Sha256::digest(bytes)[..10])
}

/// Resolves effective settings and validates everything. Does not touch the filesystem
/// beyond reading the config file.
pub fn load(o: &Overrides) -> Result<Loaded, ConfigError> {
    let config_path = config_path(o);
    let (file, revision) = read_file(&config_path)?;
    let settings = resolve(o, &file, config_path)?;
    let issues = file.validate_with(Some(&settings.state_dir), settings.restore_root.as_deref());
    if !issues.is_empty() {
        return Err(ConfigError::Invalid(issues));
    }
    Ok(Loaded {
        settings,
        file,
        revision,
    })
}

/// Merges CLI/env overrides, the TOML server sections and defaults.
pub fn resolve(
    o: &Overrides,
    file: &ConfigFile,
    config_path: PathBuf,
) -> Result<Settings, ConfigError> {
    let mut issues = Issues::default();
    let state_dir = o
        .state_dir
        .clone()
        .or_else(|| file.server.state_dir.clone())
        .unwrap_or_else(|| DEFAULT_STATE_DIR.into());
    if let Err(m) = domain::check_abs_path(&state_dir) {
        issues.push("server.state_dir", m);
    }
    let restore_root = o
        .restore_root
        .clone()
        .or_else(|| file.server.restore_root.clone());
    if let Some(root) = &restore_root {
        if let Err(m) = domain::check_abs_path(root) {
            issues.push("server.restore_root", m);
        } else if domain::overlaps(root, &state_dir) {
            issues.push("server.restore_root", "overlaps the state directory");
        } else if root.parent().is_none() {
            issues.push("server.restore_root", "must not be the filesystem root");
        }
    }
    let auth = if o.insecure || file.auth.mode == Some(AuthMode::Insecure) {
        AuthSetting::Insecure
    } else {
        match o
            .admin_password_file
            .clone()
            .or_else(|| file.auth.password_file.clone())
        {
            Some(password_file) => AuthSetting::Basic { password_file },
            None => {
                issues.push(
                    "auth.password_file",
                    "an admin password file is required (--admin-password-file, \
                     BACKUP_ADMIN_PASSWORD_FILE or [auth] password_file); \
                     use --insecure only on isolated networks",
                );
                AuthSetting::Insecure
            }
        }
    };
    let settings = Settings {
        config_path,
        state_dir,
        listen: o
            .listen
            .or(file.server.listen)
            .unwrap_or_else(|| DEFAULT_LISTEN.parse().expect("valid default")),
        log_level: o
            .log_level
            .clone()
            .or_else(|| file.server.log_level.clone())
            .unwrap_or_else(|| "info".into()),
        auth,
        config_read_only: o.config_read_only || file.server.config_read_only == Some(true),
        public_liveness: o.public_liveness || file.server.public_liveness == Some(true),
        restore_root,
    };
    if issues.0.is_empty() {
        Ok(settings)
    } else {
        Err(ConfigError::Invalid(issues.0))
    }
}

/// Writes `bytes` to `path` atomically: temp file (0600) in the same directory, fsync,
/// rename, fsync the directory.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    let err = |source| ConfigError::Write {
        path: path.to_owned(),
        source,
    };
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(err)?;
    let name = path
        .file_name()
        .ok_or_else(|| err(io::ErrorKind::InvalidInput.into()))?;
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        name.to_string_lossy(),
        std::process::id()
    ));
    let result = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(err)
}

// ---- Configuration service -----------------------------------------------------------------

/// The active configuration revision. In-flight work keeps the `Arc` it started with.
#[derive(Debug)]
pub struct Active {
    pub file: ConfigFile,
    pub revision: String,
}

/// Outcome of a reload.
#[derive(Debug, Clone)]
pub struct ReloadOutcome {
    pub revision: String,
    pub changed: bool,
    /// Server/auth sections changed; those apply on the next restart only.
    pub restart_required: bool,
}

/// Single writer for the configuration file.
pub struct ConfigService {
    path: PathBuf,
    state_dir: PathBuf,
    restore_root: Option<PathBuf>,
    read_only: bool,
    active: RwLock<Arc<Active>>,
    write_lock: tokio::sync::Mutex<()>,
}

impl ConfigService {
    pub fn new(loaded: &Loaded) -> Self {
        Self {
            path: loaded.settings.config_path.clone(),
            state_dir: loaded.settings.state_dir.clone(),
            restore_root: loaded.settings.restore_root.clone(),
            read_only: loaded.settings.config_read_only,
            active: RwLock::new(Arc::new(Active {
                file: loaded.file.clone(),
                revision: loaded.revision.clone(),
            })),
            write_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn current(&self) -> Arc<Active> {
        self.active.read().expect("config lock").clone()
    }

    /// Effective restore root (fixed at startup).
    pub fn restore_root(&self) -> Option<&Path> {
        self.restore_root.as_deref()
    }

    pub fn read_only(&self) -> bool {
        self.read_only
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Records the active configuration as last-known-good in the state directory.
    pub fn save_last_good(&self) -> Result<(), ConfigError> {
        let cur = self.current();
        write_atomic(
            &self.state_dir.join(LAST_GOOD_FILE_NAME),
            cur.file.to_toml().as_bytes(),
        )
    }

    /// Applies `change` to a copy of the active configuration, validates the result and
    /// writes it atomically. `expected` is an optional revision (If-Match).
    pub async fn update<T: Send + 'static>(
        &self,
        expected: Option<&str>,
        change: impl FnOnce(&mut ConfigFile) -> Result<T, ConfigError> + Send + 'static,
    ) -> Result<(Arc<Active>, T), ConfigError> {
        if self.read_only {
            return Err(ConfigError::ReadOnly);
        }
        let _guard = self.write_lock.lock().await;
        let cur = self.current();
        if let Some(exp) = expected
            && exp != cur.revision
        {
            return Err(ConfigError::RevisionMismatch {
                current: cur.revision.clone(),
            });
        }
        let path = self.path.clone();
        let state_dir = self.state_dir.clone();
        let restore_root = self.restore_root.clone();
        let mut file = cur.file.clone();
        let cur_rev = cur.revision.clone();
        let (file, revision, out) = tokio::task::spawn_blocking(move || {
            // Never overwrite edits made directly to the file that were not reloaded yet.
            let (_, disk_rev) = read_file(&path)?;
            if disk_rev != cur_rev {
                return Err(ConfigError::ChangedOnDisk);
            }
            let out = change(&mut file)?;
            let issues = file.validate_with(Some(&state_dir), restore_root.as_deref());
            if !issues.is_empty() {
                return Err(ConfigError::Invalid(issues));
            }
            let text = file.to_toml();
            write_atomic(&path, text.as_bytes())?;
            write_atomic(&state_dir.join(LAST_GOOD_FILE_NAME), text.as_bytes())?;
            Ok((file, revision_of(text.as_bytes()), out))
        })
        .await
        .expect("config writer panicked")?;
        let active = Arc::new(Active { file, revision });
        *self.active.write().expect("config lock") = active.clone();
        Ok((active, out))
    }

    /// Re-reads and validates the file; on failure the active configuration stays.
    pub async fn reload(&self) -> Result<ReloadOutcome, ConfigError> {
        let _guard = self.write_lock.lock().await;
        let path = self.path.clone();
        let state_dir = self.state_dir.clone();
        let restore_root = self.restore_root.clone();
        let (file, revision) = tokio::task::spawn_blocking(move || {
            let (file, revision) = read_file(&path)?;
            let issues = file.validate_with(Some(&state_dir), restore_root.as_deref());
            if !issues.is_empty() {
                return Err(ConfigError::Invalid(issues));
            }
            Ok((file, revision))
        })
        .await
        .expect("config reader panicked")?;
        let cur = self.current();
        let outcome = ReloadOutcome {
            changed: revision != cur.revision,
            restart_required: file.server != cur.file.server || file.auth != cur.file.auth,
            revision: revision.clone(),
        };
        *self.active.write().expect("config lock") = Arc::new(Active { file, revision });
        let _ = self.save_last_good();
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../examples/config.toml");

    #[test]
    fn example_config_is_valid_and_round_trips() {
        let file = ConfigFile::parse(EXAMPLE, Path::new("example")).unwrap();
        assert_eq!(
            file.validate(Some(Path::new("/var/lib/backup-manager"))),
            vec![]
        );
        assert_eq!(file.repositories.len(), 2);
        assert_eq!(file.sources[0].destinations.len(), 2);
        let again = ConfigFile::parse(&file.to_toml(), Path::new("again")).unwrap();
        assert_eq!(again, file);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        let err = ConfigFile::parse("[server]\nlisten_addr = \"x\"\n", Path::new("c")).unwrap_err();
        assert!(err.to_string().contains("listen_addr"), "{err}");
    }

    #[test]
    fn precedence_cli_over_toml_over_defaults() {
        let file = ConfigFile::parse(
            "[server]\nlisten = \"0.0.0.0:9000\"\nlog_level = \"debug\"\n\
             [auth]\npassword_file = \"/toml/pw\"\n",
            Path::new("c"),
        )
        .unwrap();
        let o = Overrides {
            listen: Some("127.0.0.1:7000".parse().unwrap()),
            ..Default::default()
        };
        let s = resolve(&o, &file, "/c.toml".into()).unwrap();
        assert_eq!(s.listen.to_string(), "127.0.0.1:7000");
        assert_eq!(s.log_level, "debug");
        assert_eq!(s.state_dir, Path::new(DEFAULT_STATE_DIR));
        assert_eq!(
            s.auth,
            AuthSetting::Basic {
                password_file: "/toml/pw".into()
            }
        );
        let o = Overrides {
            admin_password_file: Some("/cli/pw".into()),
            ..Default::default()
        };
        let s = resolve(&o, &file, "/c.toml".into()).unwrap();
        assert_eq!(
            s.auth,
            AuthSetting::Basic {
                password_file: "/cli/pw".into()
            }
        );
        let o = Overrides {
            insecure: true,
            ..Default::default()
        };
        assert_eq!(
            resolve(&o, &file, "/c.toml".into()).unwrap().auth,
            AuthSetting::Insecure
        );
    }

    #[test]
    fn missing_admin_password_is_an_error() {
        let err = resolve(&Overrides::default(), &ConfigFile::default(), "/c".into()).unwrap_err();
        let ConfigError::Invalid(issues) = err else {
            panic!("{err}")
        };
        assert_eq!(issues[0].field, "auth.password_file");
    }

    #[test]
    fn zero_limits_are_rejected() {
        let file = ConfigFile::parse("[scheduler]\nmax_operations = 0\n", Path::new("c")).unwrap();
        assert_eq!(file.validate(None)[0].field, "scheduler.max_operations");
    }

    #[test]
    fn atomic_write_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub/config.toml");
        write_atomic(&p, b"a = 1\n").unwrap();
        write_atomic(&p, b"a = 2\n").unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "a = 2\n");
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_dir(p.parent().unwrap()).unwrap().count(), 1);
    }
}
