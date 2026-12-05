//! SQLite operational state (runs, operations, audit, identities) with embedded migrations.
//!
//! Configuration lives in TOML; this database is an index/cache of operational facts and
//! never holds secret values.

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use serde::Serialize;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Row, SqlitePool};
use utoipa::ToSchema;

mod maintenance;
mod runs;

pub use maintenance::{MaintenanceBlock, RepoSchedule};
pub use runs::{DestinationEvidence, Enqueued, Finish, NewOp, OpFilter, RepositoryEvidence};

pub const DB_FILE_NAME: &str = "state.db";

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("database migration failed: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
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
    pub async fn open(state_dir: &Path) -> Result<Self, StoreError> {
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
        sqlx::migrate!("./migrations").run(&pool).await?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
