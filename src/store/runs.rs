//! Runs, operations, schedule state and repository evidence.
//!
//! Multi-statement changes run in `BEGIN IMMEDIATE` transactions so concurrent writers
//! queue on SQLite's lock (busy timeout) instead of failing a read-to-write upgrade.

use std::collections::HashMap;

use jiff::Timestamp;
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, Sqlite, Transaction};
use uuid::Uuid;

use super::{Store, StoreError, now, ts};
use crate::domain::Source;
use crate::ops::{
    OpError, OpKind, OpParams, OpResult, OpState, Operation, Progress, Run, RunState, Trigger,
    category,
};
use crate::scheduler::cron::Schedule;

const OP_COLS: &str = "seq, id, kind, run_id, source_id, repository_id, state, params, attempt, \
    max_attempts, not_before, cancel_requested, config_revision, created_at, started_at, \
    heartbeat_at, finished_at, error_category, error_detail, snapshot_id, progress, result, \
    reconciled";
const RUN_COLS: &str =
    "seq, id, source_id, trigger, scheduled_for, state, created_at, started_at, finished_at";

/// How a run request was satisfied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enqueued {
    /// A new run was queued.
    Created,
    /// Merged into a run of the same source that had not started yet.
    Coalesced,
    /// The idempotency key matched an earlier request.
    Idempotent,
}

/// A new standalone (non-run) operation.
#[derive(Debug, Clone)]
pub struct NewOp {
    pub kind: OpKind,
    pub repository_id: Uuid,
    pub params: OpParams,
    pub max_attempts: u32,
    /// Client-chosen key: a repeated request returns the operation created first.
    pub idempotency_key: Option<String>,
}

/// Outcome of one attempt.
#[derive(Debug, Clone)]
pub struct Finish {
    pub state: OpState,
    pub error: Option<OpError>,
    pub snapshot_id: Option<String>,
    pub result: Option<OpResult>,
    /// For `retry_wait`: when the next attempt is due.
    pub retry_at: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct OpFilter {
    pub state: Option<OpState>,
    pub kind: Option<OpKind>,
    pub repository_id: Option<Uuid>,
    pub source_id: Option<Uuid>,
    /// Only operations older than this cursor.
    pub before: Option<i64>,
    pub limit: u32,
}

/// Latest backup evidence for one source → repository destination.
#[derive(Debug, Clone, Default)]
pub struct DestinationEvidence {
    pub last_success_at: Option<String>,
    pub last_success_snapshot: Option<String>,
    pub last_success_item_errors: u64,
    pub last_success_bytes_processed: Option<u64>,
    pub last_attempt_at: Option<String>,
    pub last_attempt_state: Option<OpState>,
    pub last_error_category: Option<String>,
    /// A backup is queued, running or waiting to retry.
    pub active: Option<OpState>,
}

#[derive(Debug, Clone, Default)]
pub struct RepositoryEvidence {
    pub last_ok_at: Option<String>,
    pub last_error_at: Option<String>,
    pub last_error_category: Option<String>,
    pub last_check_at: Option<String>,
    pub last_check_ok: Option<bool>,
    pub last_check_depth: Option<String>,
    pub last_check_success_at: Option<String>,
    pub last_full_check_success_at: Option<String>,
    /// An engine panic happened after the last successful check.
    pub panicked_since_check: bool,
    pub last_forget_success_at: Option<String>,
    pub last_prune_success_at: Option<String>,
    /// Latest finished forget or prune: (kind, state, error category, finished at).
    pub last_maintenance: Option<(OpKind, OpState, Option<String>, String)>,
    /// Forget/prune refused until a check succeeds.
    pub maintenance_blocked: Option<super::MaintenanceBlock>,
}

fn uuid(s: Option<String>) -> Option<Uuid> {
    s.and_then(|s| s.parse().ok())
}

fn json<T: serde::de::DeserializeOwned>(s: Option<String>) -> Option<T> {
    s.and_then(|s| serde_json::from_str(&s).ok())
}

fn op_from_row(r: &SqliteRow) -> Operation {
    let category: Option<String> = r.get("error_category");
    let detail: Option<String> = r.get("error_detail");
    Operation {
        seq: r.get("seq"),
        id: r.get::<String, _>("id").parse().unwrap_or_default(),
        kind: OpKind::parse(r.get("kind")).unwrap_or(OpKind::Backup),
        run_id: uuid(r.get("run_id")),
        source_id: uuid(r.get("source_id")),
        repository_id: r
            .get::<String, _>("repository_id")
            .parse()
            .unwrap_or_default(),
        state: OpState::parse(r.get("state")).unwrap_or(OpState::Failed),
        params: json(r.get("params")).unwrap_or_default(),
        attempt: r.get("attempt"),
        max_attempts: r.get("max_attempts"),
        retry_at: r.get("not_before"),
        cancel_requested: r.get::<i64, _>("cancel_requested") != 0,
        config_revision: r.get("config_revision"),
        created_at: r.get("created_at"),
        started_at: r.get("started_at"),
        heartbeat_at: r.get("heartbeat_at"),
        finished_at: r.get("finished_at"),
        error: category.map(|c| OpError::new(&c, detail)),
        snapshot_id: r.get("snapshot_id"),
        progress: json::<Progress>(r.get("progress")),
        result: json::<OpResult>(r.get("result")),
        reconciled: r.get::<i64, _>("reconciled") != 0,
    }
}

fn run_from_row(r: &SqliteRow, destinations: Vec<Operation>) -> Run {
    Run {
        seq: r.get("seq"),
        id: r.get::<String, _>("id").parse().unwrap_or_default(),
        source_id: r.get::<String, _>("source_id").parse().unwrap_or_default(),
        trigger: if r.get::<&str, _>("trigger") == "scheduled" {
            Trigger::Scheduled
        } else {
            Trigger::Manual
        },
        scheduled_for: r.get("scheduled_for"),
        state: RunState::parse(r.get("state")).unwrap_or(RunState::Failed),
        incomplete: destinations.iter().any(Operation::is_incomplete),
        created_at: r.get("created_at"),
        started_at: r.get("started_at"),
        finished_at: r.get("finished_at"),
        destinations,
    }
}

async fn insert_backup_op(
    tx: &mut Transaction<'_, Sqlite>,
    run_id: Uuid,
    source_id: Uuid,
    repository_id: Uuid,
    max_attempts: u32,
    at: &str,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO operations (id, kind, run_id, source_id, repository_id, state, \
         max_attempts, created_at) VALUES (?, 'backup', ?, ?, ?, 'queued', ?, ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(run_id.to_string())
    .bind(source_id.to_string())
    .bind(repository_id.to_string())
    .bind(max_attempts)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn insert_run(
    tx: &mut Transaction<'_, Sqlite>,
    source_id: Uuid,
    trigger: Trigger,
    scheduled_for: Option<&str>,
    idempotency_key: Option<&str>,
    repos: &[Uuid],
    max_attempts: u32,
) -> Result<Option<Uuid>, StoreError> {
    let id = Uuid::new_v4();
    let at = now();
    let inserted = sqlx::query(
        "INSERT INTO runs (id, source_id, trigger, scheduled_for, idempotency_key, state, \
         created_at) VALUES (?, ?, ?, ?, ?, 'queued', ?) ON CONFLICT DO NOTHING",
    )
    .bind(id.to_string())
    .bind(source_id.to_string())
    .bind(trigger.as_str())
    .bind(scheduled_for)
    .bind(idempotency_key)
    .bind(&at)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if inserted == 0 {
        return Ok(None);
    }
    for r in repos {
        insert_backup_op(tx, id, source_id, *r, max_attempts, &at).await?;
    }
    Ok(Some(id))
}

async fn queued_run_of(
    tx: &mut Transaction<'_, Sqlite>,
    source_id: Uuid,
) -> Result<Option<Uuid>, StoreError> {
    let row = sqlx::query(
        "SELECT id FROM runs WHERE source_id = ? AND state = 'queued' ORDER BY seq LIMIT 1",
    )
    .bind(source_id.to_string())
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.and_then(|r| r.get::<String, _>(0).parse().ok()))
}

/// Adds missing destinations to a queued run. Returns whether it changed.
async fn add_backup_ops(
    tx: &mut Transaction<'_, Sqlite>,
    run_id: Uuid,
    source_id: Uuid,
    repos: &[Uuid],
    max_attempts: u32,
) -> Result<bool, StoreError> {
    let have: Vec<String> =
        sqlx::query_scalar("SELECT repository_id FROM operations WHERE run_id = ?")
            .bind(run_id.to_string())
            .fetch_all(&mut **tx)
            .await?;
    let at = now();
    let mut changed = false;
    for r in repos {
        if !have.contains(&r.to_string()) {
            insert_backup_op(tx, run_id, source_id, *r, max_attempts, &at).await?;
            changed = true;
        }
    }
    Ok(changed)
}

async fn refresh_run_tx(
    tx: &mut Transaction<'_, Sqlite>,
    run_id: &str,
) -> Result<Option<(RunState, RunState)>, StoreError> {
    let Some(row) = sqlx::query("SELECT state FROM runs WHERE id = ?")
        .bind(run_id)
        .fetch_optional(&mut **tx)
        .await?
    else {
        return Ok(None);
    };
    let old = RunState::parse(row.get(0)).unwrap_or(RunState::Queued);
    let states: Vec<OpState> = sqlx::query("SELECT state FROM operations WHERE run_id = ?")
        .bind(run_id)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .filter_map(|r| OpState::parse(r.get(0)))
        .collect();
    let new = RunState::aggregate(&states);
    let at = now();
    sqlx::query(
        "UPDATE runs SET state = ?, \
         started_at = CASE WHEN ? <> 'queued' THEN COALESCE(started_at, ?) ELSE started_at END, \
         finished_at = CASE WHEN ? THEN COALESCE(finished_at, ?) ELSE NULL END \
         WHERE id = ?",
    )
    .bind(new.as_str())
    .bind(new.as_str())
    .bind(&at)
    .bind(new.is_terminal())
    .bind(&at)
    .bind(run_id)
    .execute(&mut **tx)
    .await?;
    Ok(Some((old, new)))
}

impl Store {
    pub(super) async fn immediate(&self) -> Result<Transaction<'static, Sqlite>, StoreError> {
        Ok(self.pool.begin_with("BEGIN IMMEDIATE").await?)
    }

    /// Queues a manual run of `source_id` for the given destinations. Coalesces with a
    /// queued (not yet started) run of the same source, adding missing destinations to it.
    pub async fn enqueue_manual_run(
        &self,
        source_id: Uuid,
        repos: &[Uuid],
        idempotency_key: Option<&str>,
        max_attempts: u32,
    ) -> Result<(Uuid, Enqueued), StoreError> {
        let mut tx = self.immediate().await?;
        if let Some(key) = idempotency_key
            && let Some(row) =
                sqlx::query("SELECT id FROM runs WHERE source_id = ? AND idempotency_key = ?")
                    .bind(source_id.to_string())
                    .bind(key)
                    .fetch_optional(&mut *tx)
                    .await?
        {
            tx.commit().await?;
            let id: String = row.get(0);
            return Ok((id.parse().unwrap_or_default(), Enqueued::Idempotent));
        }
        if let Some(run_id) = queued_run_of(&mut tx, source_id).await? {
            add_backup_ops(&mut tx, run_id, source_id, repos, max_attempts).await?;
            if let Some(key) = idempotency_key {
                sqlx::query(
                    "UPDATE runs SET idempotency_key = ? WHERE id = ? AND idempotency_key IS NULL",
                )
                .bind(key)
                .bind(run_id.to_string())
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            return Ok((run_id, Enqueued::Coalesced));
        }
        let id = insert_run(
            &mut tx,
            source_id,
            Trigger::Manual,
            None,
            idempotency_key,
            repos,
            max_attempts,
        )
        .await?
        .expect("manual runs have no unique schedule key");
        tx.commit().await?;
        Ok((id, Enqueued::Created))
    }

    /// Evaluates one source's destination schedules and commits cursor updates with
    /// their queued work. Missed ticks coalesce independently for each destination.
    pub async fn schedule_backups(
        &self,
        source: &Source,
        observed_at: Timestamp,
        max_attempts: u32,
    ) -> Result<Option<Uuid>, StoreError> {
        let source_id = source.id.to_string();
        let mut tx = self.immediate().await?;
        let states: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT repository_id, cron, timezone, last_tick FROM destination_schedule_state \
             WHERE source_id = ?",
        )
        .bind(&source_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut states: HashMap<_, _> = states
            .into_iter()
            .map(|(id, cron, timezone, tick)| (id, (cron, timezone, tick)))
            .collect();
        let mut repos = Vec::new();
        let mut latest: Option<Timestamp> = None;
        for dest in source.destinations.iter().filter(|d| d.enabled) {
            let Some(expr) = dest.cron.as_deref() else {
                continue;
            };
            let Ok(schedule) = Schedule::parse(expr, &source.timezone) else {
                continue;
            };
            let repo_id = dest.repository_id.to_string();
            let last = states
                .remove(&repo_id)
                .filter(|(cron, zone, _)| cron == expr && zone == &source.timezone)
                .and_then(|(_, _, tick)| tick.parse().ok());
            let cursor = if let Some(last) = last {
                let Some(tick) = schedule.due(last, observed_at) else {
                    continue;
                };
                latest = Some(latest.map_or(tick, |old| old.max(tick)));
                repos.push(dest.repository_id);
                tick
            } else {
                observed_at
            };
            sqlx::query(
                "INSERT INTO destination_schedule_state (source_id, repository_id, cron, timezone, \
                 last_tick) VALUES (?, ?, ?, ?, ?) ON CONFLICT (source_id, repository_id) \
                 DO UPDATE SET cron = excluded.cron, timezone = excluded.timezone, \
                 last_tick = excluded.last_tick",
            )
            .bind(&source_id)
            .bind(repo_id)
            .bind(expr)
            .bind(&source.timezone)
            .bind(ts(cursor))
            .execute(&mut *tx)
            .await?;
        }
        for repo_id in states.keys() {
            sqlx::query(
                "DELETE FROM destination_schedule_state WHERE source_id = ? AND repository_id = ?",
            )
            .bind(&source_id)
            .bind(repo_id)
            .execute(&mut *tx)
            .await?;
        }
        let run = if let Some(tick) = latest {
            if let Some(run) = queued_run_of(&mut tx, source.id).await? {
                add_backup_ops(&mut tx, run, source.id, &repos, max_attempts)
                    .await?
                    .then_some(run)
            } else {
                insert_run(
                    &mut tx,
                    source.id,
                    Trigger::Scheduled,
                    Some(&ts(tick)),
                    None,
                    &repos,
                    max_attempts,
                )
                .await?
            }
        } else {
            None
        };
        tx.commit().await?;
        Ok(run)
    }

    /// Queues a standalone operation (init, check). An identical operation that has not
    /// finished yet is returned instead of queuing a duplicate.
    pub async fn enqueue_op(&self, op: &NewOp) -> Result<(Uuid, bool), StoreError> {
        let mut tx = self.immediate().await?;
        let params = serde_json::to_string(&op.params).expect("params serialize");
        if let Some(key) = &op.idempotency_key
            && let Some(row) = sqlx::query(
                "SELECT id FROM operations WHERE repository_id = ? AND kind = ? \
                 AND idempotency_key = ?",
            )
            .bind(op.repository_id.to_string())
            .bind(op.kind.as_str())
            .bind(key)
            .fetch_optional(&mut *tx)
            .await?
        {
            tx.commit().await?;
            return Ok((row.get::<String, _>(0).parse().unwrap_or_default(), false));
        }
        if let Some(row) = sqlx::query(
            "SELECT id FROM operations WHERE kind = ? AND repository_id = ? AND params = ? \
             AND state IN ('queued', 'retry_wait', 'running', 'cancel_requested') LIMIT 1",
        )
        .bind(op.kind.as_str())
        .bind(op.repository_id.to_string())
        .bind(&params)
        .fetch_optional(&mut *tx)
        .await?
        {
            tx.commit().await?;
            return Ok((row.get::<String, _>(0).parse().unwrap_or_default(), false));
        }
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO operations (id, kind, repository_id, state, params, max_attempts, \
             created_at, idempotency_key) VALUES (?, ?, ?, 'queued', ?, ?, ?, ?)",
        )
        .bind(id.to_string())
        .bind(op.kind.as_str())
        .bind(op.repository_id.to_string())
        .bind(&params)
        .bind(op.max_attempts)
        .bind(now())
        .bind(&op.idempotency_key)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok((id, true))
    }

    /// Operations waiting for admission (queued, or retry_wait due by `at`), FIFO.
    pub async fn admissible_ops(&self, at: &str) -> Result<Vec<Operation>, StoreError> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {OP_COLS} FROM operations WHERE state = 'queued' \
             OR (state = 'retry_wait' AND not_before <= ?) ORDER BY seq"
        )))
        .bind(at)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(op_from_row).collect())
    }

    /// Whether an exclusive operation (init, check, forget, prune) waits for admission on a repository.
    pub async fn exclusive_waiting(
        &self,
        repository_id: Uuid,
        at: &str,
    ) -> Result<bool, StoreError> {
        Ok(sqlx::query(
            "SELECT 1 FROM operations WHERE repository_id = ? \
             AND kind IN ('init', 'check', 'forget', 'prune') \
             AND (state = 'queued' OR (state = 'retry_wait' AND not_before <= ?)) LIMIT 1",
        )
        .bind(repository_id.to_string())
        .bind(at)
        .fetch_optional(&self.pool)
        .await?
        .is_some())
    }

    /// Earliest pending retry, to know when to wake up.
    pub async fn next_retry_at(&self) -> Result<Option<String>, StoreError> {
        Ok(
            sqlx::query("SELECT MIN(not_before) FROM operations WHERE state = 'retry_wait'")
                .fetch_one(&self.pool)
                .await?
                .get(0),
        )
    }

    /// Atomically claims a waiting operation for a new attempt. Returns false if it was
    /// cancelled or claimed meanwhile.
    pub async fn claim_op(&self, id: Uuid, config_revision: &str) -> Result<bool, StoreError> {
        let mut tx = self.immediate().await?;
        let at = now();
        let n = sqlx::query(
            "UPDATE operations SET state = 'running', attempt = attempt + 1, started_at = ?, \
             heartbeat_at = ?, finished_at = NULL, not_before = NULL, config_revision = ?, \
             error_category = NULL, error_detail = NULL, progress = NULL \
             WHERE id = ? AND state IN ('queued', 'retry_wait') AND cancel_requested = 0",
        )
        .bind(&at)
        .bind(&at)
        .bind(config_revision)
        .bind(id.to_string())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n > 0
            && let Some(r) = self.run_of_tx(&mut tx, id).await?
        {
            refresh_run_tx(&mut tx, &r).await?;
        }
        tx.commit().await?;
        Ok(n > 0)
    }

    async fn run_of_tx(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        op_id: Uuid,
    ) -> Result<Option<String>, StoreError> {
        Ok(sqlx::query("SELECT run_id FROM operations WHERE id = ?")
            .bind(op_id.to_string())
            .fetch_optional(&mut **tx)
            .await?
            .and_then(|r| r.get(0)))
    }

    pub async fn heartbeat(&self, id: Uuid, progress: &Progress) -> Result<(), StoreError> {
        sqlx::query("UPDATE operations SET heartbeat_at = ?, progress = ? WHERE id = ?")
            .bind(now())
            .bind(serde_json::to_string(progress).expect("progress serializes"))
            .bind(id.to_string())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Records the outcome of an attempt and refreshes the run. Returns the run state change.
    pub async fn finish_op(
        &self,
        id: Uuid,
        f: &Finish,
    ) -> Result<Option<(Uuid, RunState, RunState)>, StoreError> {
        let mut tx = self.immediate().await?;
        let at = now();
        sqlx::query(
            "UPDATE operations SET state = ?, finished_at = ?, heartbeat_at = ?, not_before = ?, \
             error_category = ?, error_detail = ?, snapshot_id = COALESCE(?, snapshot_id), \
             result = COALESCE(?, result) WHERE id = ?",
        )
        .bind(f.state.as_str())
        .bind(f.state.is_terminal().then_some(&at))
        .bind(&at)
        .bind(&f.retry_at)
        .bind(f.error.as_ref().map(|e| e.category.clone()))
        .bind(f.error.as_ref().and_then(|e| e.detail.clone()))
        .bind(&f.snapshot_id)
        .bind(
            f.result
                .as_ref()
                .map(|r| serde_json::to_string(r).expect("result serializes")),
        )
        .bind(id.to_string())
        .execute(&mut *tx)
        .await?;
        let change = match self.run_of_tx(&mut tx, id).await? {
            Some(r) => refresh_run_tx(&mut tx, &r)
                .await?
                .map(|(a, b)| (r.parse().unwrap_or_default(), a, b)),
            None => None,
        };
        tx.commit().await?;
        Ok(change)
    }

    /// Requests cancellation. Waiting operations are cancelled at once; running ones move to
    /// `cancel_requested` and keep that state until the worker reports the actual outcome.
    /// Returns the operation's state afterwards, or `None` if it does not exist.
    pub async fn request_cancel(&self, id: Uuid) -> Result<Option<OpState>, StoreError> {
        let mut tx = self.immediate().await?;
        let Some(row) = sqlx::query("SELECT state FROM operations WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&mut *tx)
            .await?
        else {
            return Ok(None);
        };
        let state = OpState::parse(row.get(0)).unwrap_or(OpState::Failed);
        let new = match state {
            OpState::Queued | OpState::RetryWait => OpState::Cancelled,
            OpState::Running | OpState::CancelRequested => OpState::CancelRequested,
            s => s,
        };
        if new != state || state == OpState::Running {
            let at = now();
            sqlx::query(
                "UPDATE operations SET state = ?, cancel_requested = 1, \
                 finished_at = CASE WHEN ? THEN ? ELSE finished_at END, not_before = NULL, \
                 error_category = CASE WHEN ? THEN ? ELSE error_category END WHERE id = ?",
            )
            .bind(new.as_str())
            .bind(new.is_terminal())
            .bind(&at)
            .bind(new.is_terminal())
            .bind(category::CANCELLED)
            .bind(id.to_string())
            .execute(&mut *tx)
            .await?;
            if let Some(r) = self.run_of_tx(&mut tx, id).await? {
                refresh_run_tx(&mut tx, &r).await?;
            }
        }
        tx.commit().await?;
        Ok(Some(new))
    }

    /// At startup: operations that were running when the process stopped have no known
    /// outcome. Marks them `interrupted` (never success) and returns them for reconciliation.
    pub async fn interrupt_unfinished(&self) -> Result<Vec<Operation>, StoreError> {
        let mut tx = self.immediate().await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {OP_COLS} FROM operations WHERE state IN ('running', 'cancel_requested') \
             ORDER BY seq"
        )))
        .fetch_all(&mut *tx)
        .await?;
        let ops: Vec<Operation> = rows.iter().map(op_from_row).collect();
        let at = now();
        for op in &ops {
            sqlx::query(
                "UPDATE operations SET state = 'interrupted', finished_at = ?, \
                 error_category = ?, error_detail = NULL WHERE id = ?",
            )
            .bind(&at)
            .bind(category::INTERRUPTED)
            .bind(op.id.to_string())
            .execute(&mut *tx)
            .await?;
            if let Some(r) = op.run_id {
                refresh_run_tx(&mut tx, &r.to_string()).await?;
            }
        }
        tx.commit().await?;
        Ok(ops)
    }

    /// An interrupted backup whose snapshot turned out to be committed.
    pub async fn mark_reconciled(&self, id: Uuid, snapshot_id: &str) -> Result<(), StoreError> {
        let mut tx = self.immediate().await?;
        sqlx::query(
            "UPDATE operations SET state = 'succeeded', reconciled = 1, snapshot_id = ?, \
             error_category = NULL WHERE id = ? AND state = 'interrupted'",
        )
        .bind(snapshot_id)
        .bind(id.to_string())
        .execute(&mut *tx)
        .await?;
        if let Some(r) = self.run_of_tx(&mut tx, id).await? {
            refresh_run_tx(&mut tx, &r).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Puts an operation that was cancelled for shutdown back in the queue: a cancelled
    /// backup commits no snapshot (ADR 0003), so running it again is safe and resumes via
    /// deduplication. The interrupted attempt does not count against retries.
    pub async fn requeue(&self, id: Uuid) -> Result<(), StoreError> {
        let mut tx = self.immediate().await?;
        sqlx::query(
            "UPDATE operations SET state = 'queued', attempt = MAX(attempt - 1, 0), \
             finished_at = NULL, error_category = NULL, error_detail = NULL, progress = NULL \
             WHERE id = ? AND cancel_requested = 0",
        )
        .bind(id.to_string())
        .execute(&mut *tx)
        .await?;
        if let Some(r) = self.run_of_tx(&mut tx, id).await? {
            refresh_run_tx(&mut tx, &r).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn operation(&self, id: Uuid) -> Result<Option<Operation>, StoreError> {
        Ok(sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {OP_COLS} FROM operations WHERE id = ?"
        )))
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await?
        .as_ref()
        .map(op_from_row))
    }

    /// Operations, newest first.
    pub async fn operations(&self, f: &OpFilter) -> Result<Vec<Operation>, StoreError> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {OP_COLS} FROM operations WHERE (? IS NULL OR state = ?) \
             AND (? IS NULL OR kind = ?) AND (? IS NULL OR repository_id = ?) \
             AND (? IS NULL OR source_id = ?) AND (? IS NULL OR seq < ?) \
             ORDER BY seq DESC LIMIT ?"
        )))
        .bind(f.state.map(OpState::as_str))
        .bind(f.state.map(OpState::as_str))
        .bind(f.kind.map(OpKind::as_str))
        .bind(f.kind.map(OpKind::as_str))
        .bind(f.repository_id.map(|u| u.to_string()))
        .bind(f.repository_id.map(|u| u.to_string()))
        .bind(f.source_id.map(|u| u.to_string()))
        .bind(f.source_id.map(|u| u.to_string()))
        .bind(f.before)
        .bind(f.before)
        .bind(f.limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(op_from_row).collect())
    }

    async fn run_ops(&self, run_id: &str) -> Result<Vec<Operation>, StoreError> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {OP_COLS} FROM operations WHERE run_id = ? ORDER BY seq"
        )))
        .bind(run_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.iter().map(op_from_row).collect())
    }

    pub async fn run(&self, id: Uuid) -> Result<Option<Run>, StoreError> {
        let Some(row) = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {RUN_COLS} FROM runs WHERE id = ?"
        )))
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(None);
        };
        let ops = self.run_ops(&id.to_string()).await?;
        Ok(Some(run_from_row(&row, ops)))
    }

    /// Runs of a source, newest first.
    pub async fn runs(
        &self,
        source_id: Uuid,
        before: Option<i64>,
        limit: u32,
    ) -> Result<Vec<Run>, StoreError> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {RUN_COLS} FROM runs WHERE source_id = ? AND (? IS NULL OR seq < ?) \
             ORDER BY seq DESC LIMIT ?"
        )))
        .bind(source_id.to_string())
        .bind(before)
        .bind(before)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let ops = self.run_ops(r.get("id")).await?;
            out.push(run_from_row(r, ops));
        }
        Ok(out)
    }

    /// Operation ids of a run that have not finished.
    pub async fn unfinished_ops_of_run(&self, run_id: Uuid) -> Result<Vec<Uuid>, StoreError> {
        Ok(sqlx::query(
            "SELECT id FROM operations WHERE run_id = ? \
             AND state IN ('queued', 'retry_wait', 'running', 'cancel_requested')",
        )
        .bind(run_id.to_string())
        .fetch_all(&self.pool)
        .await?
        .iter()
        .filter_map(|r| r.get::<String, _>(0).parse().ok())
        .collect())
    }

    /// Backup evidence per (source, repository).
    pub async fn destination_evidence(
        &self,
    ) -> Result<std::collections::HashMap<(Uuid, Uuid), DestinationEvidence>, StoreError> {
        let mut out: std::collections::HashMap<(Uuid, Uuid), DestinationEvidence> =
            Default::default();
        let key = |r: &SqliteRow| -> Option<(Uuid, Uuid)> {
            Some((
                r.get::<Option<String>, _>(0)?.parse().ok()?,
                r.get::<String, _>(1).parse().ok()?,
            ))
        };
        // SQLite returns the bare columns of the row holding MAX().
        for r in sqlx::query(
            "SELECT source_id, repository_id, MAX(finished_at), snapshot_id, \
             COALESCE(json_extract(result, '$.item_errors'), 0), \
             json_extract(result, '$.bytes_processed') FROM operations \
             WHERE kind = 'backup' AND state = 'succeeded' GROUP BY source_id, repository_id",
        )
        .fetch_all(&self.pool)
        .await?
        {
            if let Some(k) = key(&r) {
                let e = out.entry(k).or_default();
                e.last_success_at = r.get(2);
                e.last_success_snapshot = r.get(3);
                e.last_success_item_errors = r.get::<i64, _>(4).max(0) as u64;
                e.last_success_bytes_processed =
                    r.get::<Option<i64>, _>(5).and_then(|n| n.try_into().ok());
            }
        }
        for r in sqlx::query(
            "SELECT source_id, repository_id, MAX(finished_at), state, error_category \
             FROM operations WHERE kind = 'backup' AND finished_at IS NOT NULL \
             AND state IN ('succeeded', 'failed', 'cancelled', 'interrupted') \
             GROUP BY source_id, repository_id",
        )
        .fetch_all(&self.pool)
        .await?
        {
            if let Some(k) = key(&r) {
                let e = out.entry(k).or_default();
                e.last_attempt_at = r.get(2);
                e.last_attempt_state = OpState::parse(r.get(3));
                e.last_error_category = r.get(4);
            }
        }
        for r in sqlx::query(
            "SELECT source_id, repository_id, MAX(seq), state FROM operations \
             WHERE kind = 'backup' \
             AND state IN ('queued', 'retry_wait', 'running', 'cancel_requested') \
             GROUP BY source_id, repository_id",
        )
        .fetch_all(&self.pool)
        .await?
        {
            if let Some(k) = key(&r) {
                out.entry(k).or_default().active = OpState::parse(r.get(3));
            }
        }
        Ok(out)
    }

    /// Records connectivity evidence for a repository.
    pub async fn record_repository_access(
        &self,
        repository_id: Uuid,
        error_category: Option<&str>,
    ) -> Result<(), StoreError> {
        let at = now();
        let (ok, err) = match error_category {
            None => (Some(at.as_str()), None),
            Some(_) => (None, Some(at.as_str())),
        };
        sqlx::query(
            "INSERT INTO repository_status (repository_id, last_ok_at, last_error_at, \
             last_error_category) VALUES (?, ?, ?, ?) ON CONFLICT (repository_id) DO UPDATE SET \
             last_ok_at = COALESCE(excluded.last_ok_at, last_ok_at), \
             last_error_at = CASE WHEN excluded.last_error_at IS NULL THEN last_error_at \
               ELSE excluded.last_error_at END, \
             last_error_category = CASE WHEN excluded.last_error_at IS NULL \
               THEN last_error_category ELSE excluded.last_error_category END",
        )
        .bind(repository_id.to_string())
        .bind(ok)
        .bind(err)
        .bind(error_category)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Connectivity and integrity-check evidence per repository.
    pub async fn repository_evidence(
        &self,
    ) -> Result<std::collections::HashMap<Uuid, RepositoryEvidence>, StoreError> {
        let mut out: std::collections::HashMap<Uuid, RepositoryEvidence> = Default::default();
        for r in sqlx::query(
            "SELECT repository_id, last_ok_at, last_error_at, last_error_category \
             FROM repository_status",
        )
        .fetch_all(&self.pool)
        .await?
        {
            if let Ok(id) = r.get::<String, _>(0).parse() {
                let e = out.entry(id).or_default();
                e.last_ok_at = r.get(1);
                e.last_error_at = r.get(2);
                e.last_error_category = r.get(3);
            }
        }
        for r in sqlx::query(
            "SELECT repository_id, MAX(finished_at), state, \
             CASE WHEN json_extract(params, '$.read_data') THEN 'full_data' ELSE 'metadata' END \
             FROM operations WHERE kind = 'check' AND state IN ('succeeded', 'failed') \
             GROUP BY repository_id",
        )
        .fetch_all(&self.pool)
        .await?
        {
            if let Ok(id) = r.get::<String, _>(0).parse() {
                let e = out.entry(id).or_default();
                e.last_check_at = r.get(1);
                e.last_check_ok = Some(r.get::<&str, _>(2) == "succeeded");
                e.last_check_depth = r.get(3);
            }
        }
        for (depth_filter, full) in [("1", false), ("json_extract(params, '$.read_data')", true)] {
            for r in sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT repository_id, MAX(finished_at) FROM operations \
                 WHERE kind = 'check' AND state = 'succeeded' AND {depth_filter} \
                 GROUP BY repository_id"
            )))
            .fetch_all(&self.pool)
            .await?
            {
                if let Ok(id) = r.get::<String, _>(0).parse() {
                    let e = out.entry(id).or_default();
                    if full {
                        e.last_full_check_success_at = r.get(1);
                    } else {
                        e.last_check_success_at = r.get(1);
                    }
                }
            }
        }
        for r in sqlx::query(
            "SELECT repository_id, MAX(finished_at) FROM operations \
             WHERE error_category = 'panicked' GROUP BY repository_id",
        )
        .fetch_all(&self.pool)
        .await?
        {
            if let Ok(id) = r.get::<String, _>(0).parse::<Uuid>() {
                let at: Option<String> = r.get(1);
                let e = out.entry(id).or_default();
                e.panicked_since_check = match (&at, &e.last_check_success_at) {
                    (Some(p), Some(c)) => p > c,
                    (Some(_), None) => true,
                    _ => false,
                };
            }
        }
        for r in sqlx::query(
            "SELECT repository_id, kind, MAX(finished_at) FROM operations \
             WHERE kind IN ('forget', 'prune') AND state = 'succeeded' \
             GROUP BY repository_id, kind",
        )
        .fetch_all(&self.pool)
        .await?
        {
            if let Ok(id) = r.get::<String, _>(0).parse() {
                let e = out.entry(id).or_default();
                if r.get::<&str, _>(1) == "forget" {
                    e.last_forget_success_at = r.get(2);
                } else {
                    e.last_prune_success_at = r.get(2);
                }
            }
        }
        // Latest finished forget/prune per repository (bare column of MAX() in SQLite).
        for r in sqlx::query(
            "SELECT repository_id, kind, state, error_category, MAX(finished_at) \
             FROM operations WHERE kind IN ('forget', 'prune') \
             AND state IN ('succeeded', 'failed', 'interrupted') GROUP BY repository_id",
        )
        .fetch_all(&self.pool)
        .await?
        {
            if let (Ok(id), Some(kind), Some(state), Some(at)) = (
                r.get::<String, _>(0).parse(),
                OpKind::parse(r.get(1)),
                OpState::parse(r.get(2)),
                r.get::<Option<String>, _>(4),
            ) {
                out.entry(id).or_default().last_maintenance = Some((kind, state, r.get(3), at));
            }
        }
        for id in self.maintained_repositories().await? {
            if let Some(b) = self.maintenance_blocked(id).await? {
                out.entry(id).or_default().maintenance_blocked = Some(b);
            }
        }
        Ok(out)
    }

    /// Counts of unfinished operations by (kind, state), for metrics.
    pub async fn unfinished_counts(&self) -> Result<Vec<(OpKind, OpState, i64)>, StoreError> {
        Ok(sqlx::query(
            "SELECT kind, state, COUNT(*) FROM operations \
             WHERE state IN ('queued', 'retry_wait', 'running', 'cancel_requested') \
             GROUP BY kind, state",
        )
        .fetch_all(&self.pool)
        .await?
        .iter()
        .filter_map(|r| {
            Some((
                OpKind::parse(r.get(0))?,
                OpState::parse(r.get(1))?,
                r.get(2),
            ))
        })
        .collect())
    }
}
