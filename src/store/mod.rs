//! SQLite operational state (runs, operations, audit, identities) with embedded migrations.
//!
//! Configuration lives in TOML; this database is an index/cache of operational facts and
//! never holds secret values.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use serde::Serialize;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};
use utoipa::ToSchema;

mod maintenance;
mod runs;

pub use maintenance::{MaintenanceBlock, RepoSchedule};
pub use runs::{DestinationEvidence, Enqueued, Finish, NewOp, OpFilter, RepositoryEvidence};

pub const DB_FILE_NAME: &str = "state.db";
/// Directory below the state directory holding copies taken before schema upgrades.
pub const DB_BACKUP_DIR: &str = "backups";

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// Newest state schema version this binary knows (the highest migration number).
pub fn schema_version() -> i64 {
    MIGRATOR.iter().map(|m| m.version).max().unwrap_or(0)
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("database migration failed: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error(
        "the state database has schema version {found}, written by a newer backup-manager \
         (this version supports up to {supported}); run the newer version, or restore the \
         copy in {DB_BACKUP_DIR}/ that was taken before the upgrade (see docs/upgrading.md)"
    )]
    NewerSchema { found: i64, supported: i64 },
    #[error("could not copy the state database before upgrading it to {}: {source}", path.display())]
    Backup {
        path: PathBuf,
        #[source]
        source: sqlx::Error,
    },
}

#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
}

#[derive(Debug, Clone, Copy)]
pub enum RevisionOrigin {
    Startup,
    Reload,
    Api,
}

impl RevisionOrigin {
    fn as_str(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::Reload => "reload",
            Self::Api => "api",
        }
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuditEvent {
    pub id: i64,
    pub at: String,
    pub action: String,
    pub target_kind: Option<String>,
    pub target_id: Option<String>,
    pub config_revision: Option<String>,
    #[schema(value_type = Object)]
    pub detail: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryIdentity {
    pub repository_id: String,
    pub location_key: String,
    pub engine_repository_id: String,
    pub format_version: u32,
    pub verified_at: String,
}

/// Current time as stored: RFC 3339 UTC with fixed microsecond precision, so that stored
/// timestamps compare correctly as strings.
pub fn now() -> String {
    ts(jiff::Timestamp::now())
}

pub fn ts(t: jiff::Timestamp) -> String {
    format!("{t:.6}")
}

impl Store {
    /// Opens (creating if needed) `<state_dir>/state.db` and applies migrations.
    ///
    /// Before an existing database is migrated, a consistent copy is written to
    /// `<state_dir>/backups/` so that a rollback to the previous release is possible. A
    /// database written by a newer release (unknown migrations) is refused untouched.
    pub async fn open(state_dir: &Path) -> Result<Self, StoreError> {
        Self::open_with(state_dir, &MIGRATOR).await
    }

    async fn open_with(state_dir: &Path, migrator: &Migrator) -> Result<Self, StoreError> {
        let opts = SqliteConnectOptions::from_str("sqlite://")?
            .filename(state_dir.join(DB_FILE_NAME))
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Full)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await?;
        if let Err(e) = prepare_upgrade(&pool, state_dir, migrator).await {
            pool.close().await;
            return Err(e);
        }
        migrator.run(&pool).await?;
        Ok(Self { pool })
    }

    pub async fn ping(&self) -> Result<(), StoreError> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;
        Ok(())
    }

    pub async fn close(&self) {
        self.pool.close().await;
    }

    pub async fn record_revision(
        &self,
        revision: &str,
        origin: RevisionOrigin,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO config_revisions (revision, activated_at, origin) VALUES (?, ?, ?)",
        )
        .bind(revision)
        .bind(now())
        .bind(origin.as_str())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn audit(
        &self,
        action: &str,
        target: Option<(&str, String)>,
        config_revision: Option<&str>,
        detail: serde_json::Value,
    ) -> Result<(), StoreError> {
        let (kind, id) = target.map_or((None, None), |(k, i)| (Some(k), Some(i)));
        sqlx::query(
            "INSERT INTO audit_events (at, action, target_kind, target_id, config_revision, detail) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(now())
        .bind(action)
        .bind(kind)
        .bind(id)
        .bind(config_revision)
        .bind(detail.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Most recent audit events first.
    pub async fn audit_events(&self, limit: u32) -> Result<Vec<AuditEvent>, StoreError> {
        let rows = sqlx::query(
            "SELECT id, at, action, target_kind, target_id, config_revision, detail \
             FROM audit_events ORDER BY id DESC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| AuditEvent {
                id: r.get(0),
                at: r.get(1),
                action: r.get(2),
                target_kind: r.get(3),
                target_id: r.get(4),
                config_revision: r.get(5),
                detail: serde_json::from_str(r.get::<&str, _>(6)).unwrap_or_default(),
            })
            .collect())
    }

    pub async fn config_revision_count(&self) -> Result<i64, StoreError> {
        Ok(sqlx::query("SELECT COUNT(*) FROM config_revisions")
            .fetch_one(&self.pool)
            .await?
            .get(0))
    }

    pub async fn put_identity(&self, id: &RepositoryIdentity) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO repository_identities \
             (repository_id, location_key, engine_repository_id, format_version, verified_at) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (repository_id) DO UPDATE SET location_key = excluded.location_key, \
             engine_repository_id = excluded.engine_repository_id, \
             format_version = excluded.format_version, verified_at = excluded.verified_at",
        )
        .bind(&id.repository_id)
        .bind(&id.location_key)
        .bind(&id.engine_repository_id)
        .bind(id.format_version)
        .bind(&id.verified_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn identities(&self) -> Result<Vec<RepositoryIdentity>, StoreError> {
        let rows = sqlx::query(
            "SELECT repository_id, location_key, engine_repository_id, format_version, verified_at \
             FROM repository_identities ORDER BY repository_id",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| RepositoryIdentity {
                repository_id: r.get(0),
                location_key: r.get(1),
                engine_repository_id: r.get(2),
                format_version: r.get(3),
                verified_at: r.get(4),
            })
            .collect())
    }

    pub async fn delete_identity(&self, repository_id: &str) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM repository_identities WHERE repository_id = ?")
            .bind(repository_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

/// Refuses a database from a newer release and backs up one that is about to be migrated.
async fn prepare_upgrade(
    pool: &SqlitePool,
    state_dir: &Path,
    migrator: &Migrator,
) -> Result<(), StoreError> {
    let tracked: Option<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_optional(pool)
    .await?;
    if tracked.is_none() {
        return Ok(()); // fresh database
    }
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success = 1")
            .fetch_all(pool)
            .await?;
    let Some(&found) = applied.iter().max() else {
        return Ok(());
    };
    let known: Vec<i64> = migrator.iter().map(|m| m.version).collect();
    let supported = known.iter().copied().max().unwrap_or(0);
    if applied.iter().any(|v| !known.contains(v)) {
        return Err(StoreError::NewerSchema { found, supported });
    }
    if known.iter().all(|v| applied.contains(v)) {
        return Ok(()); // up to date
    }
    let dir = state_dir.join(DB_BACKUP_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| StoreError::Backup {
        path: dir.clone(),
        source: sqlx::Error::Io(e),
    })?;
    let stamp = jiff::Timestamp::now().strftime("%Y%m%dT%H%M%SZ");
    let path = dir.join(format!("state-schema{found}-{stamp}.db"));
    // VACUUM INTO writes a consistent, compacted copy (WAL contents included).
    sqlx::query("VACUUM INTO ?")
        .bind(path.to_string_lossy().into_owned())
        .execute(pool)
        .await
        .map_err(|source| StoreError::Backup {
            path: path.clone(),
            source,
        })?;
    tracing::info!(
        from = found,
        to = supported,
        backup = %path.display(),
        "upgrading the state database schema; a copy of the previous one was saved"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    /// A migrator that knows only the first `n` migrations (an older release).
    fn older(n: usize) -> Migrator {
        Migrator {
            migrations: Cow::Owned(MIGRATOR.migrations[..n].to_vec()),
            ..Migrator::DEFAULT
        }
    }

    fn backups(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir.join(DB_BACKUP_DIR))
            .map(|d| d.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn upgrade_keeps_a_copy_of_the_previous_schema() {
        let dir = tempfile::tempdir().unwrap();
        let n = MIGRATOR.migrations.len();
        assert!(n >= 2);
        let old = Store::open_with(dir.path(), &older(n - 1)).await.unwrap();
        old.record_revision("before-upgrade", RevisionOrigin::Startup)
            .await
            .unwrap();
        old.close().await;
        // Reopening with the same release does not copy anything.
        Store::open_with(dir.path(), &older(n - 1))
            .await
            .unwrap()
            .close()
            .await;
        assert!(backups(dir.path()).is_empty());

        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(store.config_revision_count().await.unwrap(), 1);
        store.close().await;
        let copies = backups(dir.path());
        assert_eq!(copies.len(), 1, "{copies:?}");
        let name = copies[0].file_name().unwrap().to_str().unwrap().to_string();
        let prev = MIGRATOR.migrations[n - 2].version;
        assert!(name.starts_with(&format!("state-schema{prev}-")), "{name}");

        // The copy is a working database of the previous release (rollback).
        let rollback = tempfile::tempdir().unwrap();
        std::fs::copy(&copies[0], rollback.path().join(DB_FILE_NAME)).unwrap();
        let old = Store::open_with(rollback.path(), &older(n - 1))
            .await
            .unwrap();
        assert_eq!(old.config_revision_count().await.unwrap(), 1);
        old.close().await;
        assert!(backups(rollback.path()).is_empty());

        // Fresh databases and up-to-date ones are not copied.
        Store::open(dir.path()).await.unwrap().close().await;
        assert_eq!(backups(dir.path()).len(), 1);
        let fresh = tempfile::tempdir().unwrap();
        Store::open(fresh.path()).await.unwrap().close().await;
        assert!(backups(fresh.path()).is_empty());
    }

    #[tokio::test]
    async fn database_from_a_newer_release_is_refused_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let n = MIGRATOR.migrations.len();
        Store::open(dir.path()).await.unwrap().close().await;
        let err = Store::open_with(dir.path(), &older(n - 1))
            .await
            .err()
            .expect("older release must refuse a newer schema");
        match &err {
            StoreError::NewerSchema { found, supported } => {
                assert_eq!(*found, schema_version());
                assert_eq!(*supported, MIGRATOR.migrations[n - 2].version);
            }
            other => panic!("unexpected error {other}"),
        }
        assert!(err.to_string().contains("restore the copy"), "{err}");
        // Still usable by the release that wrote it.
        Store::open(dir.path()).await.unwrap().close().await;
        assert!(backups(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn migrations_apply_and_state_persists() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        store
            .record_revision("abc", RevisionOrigin::Startup)
            .await
            .unwrap();
        store
            .audit(
                "source.create",
                Some(("source", "s1".into())),
                Some("abc"),
                serde_json::json!({"name": "x"}),
            )
            .await
            .unwrap();
        store.close().await;

        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(store.config_revision_count().await.unwrap(), 1);
        let ev = store.audit_events(10).await.unwrap();
        assert_eq!(ev[0].action, "source.create");
        assert_eq!(ev[0].detail["name"], "x");
    }
}
