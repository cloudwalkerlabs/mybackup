//! Repository schedules (maintenance, checks) and the maintenance safety gate.

use sqlx::Row;
use uuid::Uuid;

use super::runs::NewOp;
use super::{Store, StoreError, now};

/// A repository schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoSchedule {
    /// `maintenance_cron`: forget, then prune.
    Maintenance,
    /// `check_cron`.
    Check,
}

impl RepoSchedule {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Maintenance => "maintenance",
            Self::Check => "check",
        }
    }
}

/// Why forget/prune may not run on a repository until a check succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaintenanceBlock {
    /// `prune_unfinished` or `check_failed`.
    pub code: &'static str,
    pub message: &'static str,
}

/// Failure categories of a prune that cannot have changed the repository: it failed before
/// writing anything (secrets, credentials, identity, configuration, refusals).
const BENIGN: &str = "'secret_unavailable', 'credentials', 'not_initialized', \
    'identity_changed', 'identity_conflict', 'config_removed', 'maintenance_blocked', \
    'repository_shared', 'invalid_request', 'invalid_config'";

impl Store {
    /// The state of a repository schedule: (cron, timezone, last handled tick).
    pub async fn repository_schedule_state(
        &self,
        repository_id: Uuid,
        schedule: RepoSchedule,
    ) -> Result<Option<(String, String, String)>, StoreError> {
        Ok(sqlx::query(
            "SELECT cron, timezone, last_tick FROM repository_schedule_state \
             WHERE repository_id = ? AND schedule = ?",
        )
        .bind(repository_id.to_string())
        .bind(schedule.as_str())
        .fetch_optional(&self.pool)
        .await?
        .map(|r| (r.get(0), r.get(1), r.get(2))))
    }

    /// Starts (or restarts, after it changed) tracking a repository schedule.
    pub async fn reset_repository_schedule(
        &self,
        repository_id: Uuid,
        schedule: RepoSchedule,
        cron: &str,
        timezone: &str,
        last_tick: &str,
    ) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT INTO repository_schedule_state (repository_id, schedule, cron, timezone, \
             last_tick) VALUES (?, ?, ?, ?, ?) ON CONFLICT (repository_id, schedule) DO UPDATE \
             SET cron = excluded.cron, timezone = excluded.timezone, \
             last_tick = excluded.last_tick",
        )
        .bind(repository_id.to_string())
        .bind(schedule.as_str())
        .bind(cron)
        .bind(timezone)
        .bind(last_tick)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Handles a due repository tick: advances the schedule and, in the same transaction,
    /// queues `ops` in order. An operation whose kind already waits or runs on the
    /// repository is coalesced (not queued again). Returns the ids queued.
    pub async fn enqueue_scheduled_repository_ops(
        &self,
        repository_id: Uuid,
        schedule: RepoSchedule,
        tick: &str,
        ops: &[NewOp],
    ) -> Result<Vec<Uuid>, StoreError> {
        let mut tx = self.immediate().await?;
        sqlx::query(
            "UPDATE repository_schedule_state SET last_tick = ? \
             WHERE repository_id = ? AND schedule = ?",
        )
        .bind(tick)
        .bind(repository_id.to_string())
        .bind(schedule.as_str())
        .execute(&mut *tx)
        .await?;
        let mut ids = vec![];
        for op in ops {
            let pending = sqlx::query(
                "SELECT 1 FROM operations WHERE repository_id = ? AND kind = ? \
                 AND state IN ('queued', 'retry_wait', 'running', 'cancel_requested') LIMIT 1",
            )
            .bind(repository_id.to_string())
            .bind(op.kind.as_str())
            .fetch_optional(&mut *tx)
            .await?
            .is_some();
            if pending {
                continue;
            }
            let id = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO operations (id, kind, repository_id, state, params, max_attempts, \
                 created_at) VALUES (?, ?, ?, 'queued', ?, ?, ?)",
            )
            .bind(id.to_string())
            .bind(op.kind.as_str())
            .bind(repository_id.to_string())
            .bind(serde_json::to_string(&op.params).expect("params serialize"))
            .bind(op.max_attempts)
            .bind(now())
            .execute(&mut *tx)
            .await?;
            ids.push(id);
        }
        tx.commit().await?;
        Ok(ids)
    }

    /// Whether forget/prune must wait for a successful check (PLAN.md §5: a maintenance
    /// crash requires a check before further destructive operations; PLAN.md §11: never
    /// maintain a repository with known integrity problems).
    pub async fn maintenance_blocked(
        &self,
        repository_id: Uuid,
    ) -> Result<Option<MaintenanceBlock>, StoreError> {
        let repo = repository_id.to_string();
        let last_check: Option<(String, String, Option<String>)> = sqlx::query(
            "SELECT finished_at, state, error_category FROM operations \
             WHERE repository_id = ? AND kind = 'check' AND state IN ('succeeded', 'failed') \
             ORDER BY finished_at DESC LIMIT 1",
        )
        .bind(&repo)
        .fetch_optional(&self.pool)
        .await?
        .map(|r| (r.get(0), r.get(1), r.get(2)));
        if let Some((_, state, cat)) = &last_check
            && state == "failed"
            && matches!(cat.as_deref(), Some("integrity" | "panicked"))
        {
            return Ok(Some(MaintenanceBlock {
                code: "check_failed",
                message: "the latest integrity check found problems",
            }));
        }
        let last_ok_check = sqlx::query(
            "SELECT MAX(finished_at) FROM operations \
             WHERE repository_id = ? AND kind = 'check' AND state = 'succeeded'",
        )
        .bind(&repo)
        .fetch_one(&self.pool)
        .await?
        .get::<Option<String>, _>(0);
        let unclean = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT MAX(finished_at) FROM operations WHERE repository_id = ? \
             AND started_at IS NOT NULL AND ( \
               (kind = 'prune' AND state IN ('failed', 'cancelled', 'interrupted') \
                AND COALESCE(error_category, '') NOT IN ({BENIGN})) \
               OR (kind IN ('forget', 'prune') AND error_category = 'panicked'))"
        )))
        .bind(&repo)
        .fetch_one(&self.pool)
        .await?
        .get::<Option<String>, _>(0);
        Ok(match (unclean, last_ok_check) {
            (Some(u), Some(c)) if u <= c => None,
            (Some(_), _) => Some(MaintenanceBlock {
                code: "prune_unfinished",
                message: "a prune did not finish cleanly; an integrity check must succeed first",
            }),
            (None, _) => None,
        })
    }

    /// Repositories with forget, prune or check history (candidates for a block).
    pub(super) async fn maintained_repositories(&self) -> Result<Vec<Uuid>, StoreError> {
        Ok(sqlx::query(
            "SELECT DISTINCT repository_id FROM operations \
             WHERE kind IN ('forget', 'prune', 'check')",
        )
        .fetch_all(&self.pool)
        .await?
        .iter()
        .filter_map(|r| r.get::<String, _>(0).parse().ok())
        .collect())
    }
}
