//! Scheduler and supervisor (PLAN.md §5): persistent queue, cron ticks, fan-out, admission
//! under concurrency limits, bounded blocking workers, retries, cancellation, restart
//! recovery and graceful shutdown.
//!
//! The database is authoritative for queue state; the in-memory table only tracks worker
//! threads that are actually running. A worker's slot is released only when its thread has
//! returned, never because a waiter gave up (ADR 0003).

pub mod cron;
mod exec;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use tokio::sync::{Mutex, Notify};
use uuid::Uuid;

pub use exec::{
    EngineExecutor, Executor, Job, JobFailure, JobInput, JobOutcome, check_identity,
    prepare_target_check,
};

use crate::config::{ConfigService, SchedulerLimits};
use crate::domain;
use crate::engine::{CancelToken, OpContext, ProgressHandle};
use crate::events::EventBus;
use crate::metrics::Counters;
use crate::ops::{
    ForgetParams, OpError, OpKind, OpParams, OpState, Operation, Progress, RunState, category,
};
use crate::store::{
    self, Enqueued, Finish, NewOp, RepoSchedule, RepositoryIdentity, Store, StoreError,
};

/// How often the loop re-evaluates schedules and due retries without being woken.
const POLL: Duration = Duration::from_secs(5);
/// Progress events at most this often per operation.
const PROGRESS_EVENT_EVERY: Duration = Duration::from_secs(1);
/// Progress/heartbeat persisted at most this often per operation.
const PROGRESS_PERSIST_EVERY: Duration = Duration::from_secs(5);
const MAX_RETRY_DELAY_SECS: u64 = 3600;
/// Concurrent snapshot browsing requests (listing, trees, restore previews).
pub const BROWSE_SLOTS: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum SchedulerError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("source not found")]
    SourceNotFound,
    #[error("source is disabled")]
    SourceDisabled,
    #[error("source has no enabled destinations")]
    NoDestinations,
    #[error("destination {0} is not an enabled destination of this source")]
    UnknownDestination(usize),
    #[error("repository not found")]
    RepositoryNotFound,
    #[error("the service is shutting down")]
    ShuttingDown,
    #[error("{0}")]
    MaintenanceBlocked(&'static str),
    #[error("other programs write to this repository; prune is not allowed")]
    RepositoryShared,
    #[error("nothing to do: request forget, prune or both")]
    NothingRequested,
}

struct Worker {
    kind: OpKind,
    repository_id: Uuid,
    source_id: Option<Uuid>,
    run_id: Option<Uuid>,
    cancel: CancelToken,
    /// Cancelled because the service is stopping: put back in the queue afterwards.
    for_shutdown: bool,
}

/// Repository reads served outside the queue (browsing, downloads). Exclusive operations
/// wait for them; new ones are refused while an exclusive operation runs or waits.
#[derive(Default)]
struct Reads {
    by_repo: HashMap<Uuid, usize>,
    browse: usize,
    downloads: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadKind {
    Browse,
    Download,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadRefused {
    /// An exclusive operation (check, init, later maintenance) runs or waits on the repository.
    Busy,
    /// The concurrency limit for this kind of read is reached.
    TooMany,
    ShuttingDown,
}

/// A repository read reservation. Released on drop, i.e. only when the thread that holds it
/// is done with the repository (PLAN.md §7: keep the read reservation until the stream ends).
pub struct ReadLease {
    inner: Arc<Inner>,
    repository_id: Uuid,
    kind: ReadKind,
}

impl Drop for ReadLease {
    fn drop(&mut self) {
        {
            let mut r = self.inner.reads.lock().expect("reads lock");
            if let Some(n) = r.by_repo.get_mut(&self.repository_id) {
                *n -= 1;
                if *n == 0 {
                    r.by_repo.remove(&self.repository_id);
                }
            }
            match self.kind {
                ReadKind::Browse => r.browse -= 1,
                ReadKind::Download => r.downloads -= 1,
            }
        }
        // A check may have been waiting for this read.
        self.inner.wake.notify_one();
    }
}

struct Inner {
    reads: std::sync::Mutex<Reads>,
    store: Store,
    config: Arc<ConfigService>,
    events: Arc<EventBus>,
    counters: Arc<Counters>,
    executor: Arc<dyn Executor>,
    /// Running workers. Also serializes admission against cancellation.
    workers: Mutex<HashMap<Uuid, Worker>>,
    wake: Notify,
    worker_done: Notify,
    stopping: AtomicBool,
    /// Unix seconds of the last completed loop iteration (0 = never).
    last_tick: AtomicI64,
}

#[derive(Clone)]
pub struct Scheduler(Arc<Inner>);

/// A manual run request was accepted.
#[derive(Debug, Clone, Copy)]
pub struct Accepted {
    pub run_id: Uuid,
    pub disposition: Enqueued,
}

fn retry_delay(limits: &SchedulerLimits, attempt: u32) -> Duration {
    let base = limits
        .retry_delay_secs
        .saturating_mul(1u64 << attempt.saturating_sub(1).min(20))
        .min(MAX_RETRY_DELAY_SECS);
    // ±20% jitter so retries of many destinations do not align.
    let r = (Uuid::new_v4().as_u128() % 1000) as f64 / 1000.0;
    Duration::from_secs_f64(base as f64 * (0.8 + 0.4 * r))
}

fn progress_of(h: &ProgressHandle) -> Progress {
    let p = h.snapshot();
    Progress {
        phase: p.phase,
        total: p.total,
        done: p.done,
        uploaded_bytes: p.uploaded_bytes,
        item_errors: p.item_errors,
    }
}

impl Scheduler {
    pub fn new(
        store: Store,
        config: Arc<ConfigService>,
        events: Arc<EventBus>,
        counters: Arc<Counters>,
        executor: Arc<dyn Executor>,
    ) -> Self {
        Self(Arc::new(Inner {
            reads: std::sync::Mutex::new(Reads::default()),
            store,
            config,
            events,
            counters,
            executor,
            workers: Mutex::new(HashMap::new()),
            wake: Notify::new(),
            worker_done: Notify::new(),
            stopping: AtomicBool::new(false),
            last_tick: AtomicI64::new(0),
        }))
    }

    fn limits(&self) -> SchedulerLimits {
        SchedulerLimits::from_section(&self.0.config.current().file.scheduler)
    }

    /// Unix time of the last scheduler loop iteration, if any.
    pub fn last_tick(&self) -> Option<i64> {
        Some(self.0.last_tick.load(Ordering::SeqCst)).filter(|t| *t > 0)
    }

    pub fn is_stopping(&self) -> bool {
        self.0.stopping.load(Ordering::SeqCst)
    }

    /// Recovers from the previous process and starts the loop.
    pub async fn start(&self) -> Result<tokio::task::JoinHandle<()>, StoreError> {
        let interrupted = self.0.store.interrupt_unfinished().await?;
        if !interrupted.is_empty() {
            tracing::warn!(
                count = interrupted.len(),
                "operations were running when the service stopped; marked interrupted"
            );
            for op in &interrupted {
                self.publish_op(op.id).await;
                if op.kind == OpKind::Prune {
                    self.queue_check_after_prune(op.repository_id).await;
                }
            }
            self.spawn_reconcile(interrupted);
        }
        // Starting counts as a tick: readiness must not flap before the loop's first pass.
        self.0
            .last_tick
            .store(Timestamp::now().as_second(), Ordering::SeqCst);
        let me = self.clone();
        Ok(tokio::spawn(async move { me.run_loop().await }))
    }

    /// Looks for snapshots committed by interrupted backups. Reads only; runs on one
    /// blocking thread so it never competes with the async runtime.
    fn spawn_reconcile(&self, ops: Vec<Operation>) {
        let cur = self.0.config.current();
        let jobs: Vec<_> = ops
            .into_iter()
            .filter(|o| o.kind == OpKind::Backup)
            .filter_map(|o| {
                let repo = cur
                    .file
                    .repositories
                    .iter()
                    .find(|r| r.id == o.repository_id)?
                    .clone();
                Some((o.id, repo, o.source_id?, o.run_id?))
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        let me = self.clone();
        let handle = tokio::runtime::Handle::current();
        let spawned = std::thread::Builder::new()
            .name("reconcile".into())
            .spawn(move || {
                for (op_id, repo, source_id, run_id) in jobs {
                    match me.0.executor.find_run_snapshot(&repo, source_id, run_id) {
                        Ok(Some(snapshot)) => {
                            tracing::info!(operation = %op_id, %snapshot,
                                "interrupted backup had committed its snapshot");
                            handle.block_on(async {
                                if let Err(e) = me.0.store.mark_reconciled(op_id, &snapshot).await {
                                    tracing::error!(error = %e, "recording reconciliation failed");
                                }
                                me.publish_op(op_id).await;
                            });
                        }
                        Ok(None) => {
                            tracing::info!(operation = %op_id,
                                "interrupted backup committed no snapshot");
                        }
                        Err(e) => tracing::warn!(operation = %op_id, category = e.category,
                            "could not reconcile interrupted backup; it stays interrupted"),
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::error!(error = %e, "cannot start reconciliation thread");
        }
    }

    async fn run_loop(self) {
        while !self.is_stopping() {
            let now = Timestamp::now();
            if let Err(e) = self.schedule_due(now).await {
                tracing::error!(error = %e, "evaluating schedules failed");
            }
            if let Err(e) = self.admit().await {
                tracing::error!(error = %e, "admitting operations failed");
            }
            self.0.last_tick.store(now.as_second(), Ordering::SeqCst);
            let wait = match self.0.store.next_retry_at().await {
                Ok(Some(at)) => at
                    .parse::<Timestamp>()
                    .ok()
                    .and_then(|at| Duration::try_from(at - Timestamp::now()).ok())
                    .map(|d| d.min(POLL))
                    .unwrap_or(POLL),
                _ => POLL,
            };
            tokio::select! {
                _ = self.0.wake.notified() => {}
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// Queues scheduled runs whose cron instant has passed. Missed instants coalesce into
    /// one; the tick is persisted with the run so a restart cannot repeat it.
    pub async fn schedule_due(&self, now: Timestamp) -> Result<(), StoreError> {
        let cur = self.0.config.current();
        let attempts = self.limits().retry_attempts;
        for s in cur.file.sources.iter().filter(|s| s.enabled) {
            let Some(expr) = &s.cron else { continue };
            let Ok(sched) = cron::Schedule::parse(expr, &s.timezone) else {
                continue;
            };
            let last = match self.0.store.schedule_state(s.id).await? {
                Some((c, tz, last)) if &c == expr && tz == s.timezone => last.parse().ok(),
                _ => None,
            };
            let Some(last) = last else {
                // New or changed schedule: start counting from now, no backfill.
                self.0
                    .store
                    .reset_schedule(s.id, expr, &s.timezone, &store::ts(now))
                    .await?;
                continue;
            };
            let Some(tick) = sched.due(last, now) else {
                continue;
            };
            let repos: Vec<Uuid> = s
                .destinations
                .iter()
                .filter(|d| d.enabled)
                .filter(|d| {
                    cur.file
                        .repositories
                        .iter()
                        .any(|r| r.id == d.repository_id)
                })
                .map(|d| d.repository_id)
                .collect();
            match self
                .0
                .store
                .enqueue_scheduled_run(s.id, &store::ts(tick), &repos, attempts)
                .await?
            {
                Some(run) => {
                    tracing::info!(source = %s.id, %run, tick = %tick, "scheduled run queued");
                    self.publish_run(run).await;
                }
                None => tracing::info!(source = %s.id, tick = %tick,
                    "scheduled tick coalesced with a queued run (or no enabled destinations)"),
            }
        }
        for r in &cur.file.repositories {
            for (schedule, expr) in [
                (RepoSchedule::Maintenance, &r.maintenance_cron),
                (RepoSchedule::Check, &r.check_cron),
            ] {
                let Some(expr) = expr else { continue };
                self.repository_tick(r, schedule, expr, now, attempts)
                    .await?;
            }
        }
        Ok(())
    }

    /// One repository schedule: queues forget + prune (maintenance) or a check when due.
    async fn repository_tick(
        &self,
        r: &domain::Repository,
        schedule: RepoSchedule,
        expr: &str,
        now: Timestamp,
        attempts: u32,
    ) -> Result<(), StoreError> {
        let Ok(sched) = cron::Schedule::parse(expr, &r.timezone) else {
            return Ok(());
        };
        let last = match self
            .0
            .store
            .repository_schedule_state(r.id, schedule)
            .await?
        {
            Some((c, tz, last)) if c == expr && tz == r.timezone => last.parse().ok(),
            _ => None,
        };
        let Some(last) = last else {
            self.0
                .store
                .reset_repository_schedule(r.id, schedule, expr, &r.timezone, &store::ts(now))
                .await?;
            return Ok(());
        };
        let Some(tick) = sched.due(last, now) else {
            return Ok(());
        };
        let params = OpParams {
            scheduled_for: Some(store::ts(tick)),
            ..Default::default()
        };
        let op = |kind, params: OpParams, max_attempts| NewOp {
            kind,
            repository_id: r.id,
            params,
            max_attempts,
            idempotency_key: None,
        };
        let ops = match schedule {
            RepoSchedule::Maintenance => vec![
                op(
                    OpKind::Forget,
                    OpParams {
                        forget: Some(ForgetParams::default()),
                        ..params.clone()
                    },
                    attempts,
                ),
                op(OpKind::Prune, params, 1),
            ],
            RepoSchedule::Check => vec![op(
                OpKind::Check,
                OpParams {
                    read_data: r.check_read_data,
                    ..params
                },
                attempts,
            )],
        };
        let ids = self
            .0
            .store
            .enqueue_scheduled_repository_ops(r.id, schedule, &store::ts(tick), &ops)
            .await?;
        tracing::info!(repository = %r.id, schedule = schedule.as_str(), tick = %tick,
            queued = ids.len(), "repository schedule due");
        for id in ids {
            self.publish_op(id).await;
        }
        Ok(())
    }

    /// Queues the metadata check that must succeed before the next forget/prune, after a
    /// prune that did not finish cleanly (PLAN.md §5). Deduplicated with a pending one.
    async fn queue_check_after_prune(&self, repository_id: Uuid) {
        let new = NewOp {
            kind: OpKind::Check,
            repository_id,
            params: OpParams {
                reason: Some("prune_unfinished".into()),
                ..Default::default()
            },
            max_attempts: self.limits().retry_attempts,
            idempotency_key: None,
        };
        match self.0.store.enqueue_op(&new).await {
            Ok((id, created)) => {
                if created {
                    tracing::warn!(repository = %repository_id, operation = %id,
                        "prune did not finish cleanly; integrity check queued");
                    self.publish_op(id).await;
                }
                self.0.wake.notify_one();
            }
            Err(e) => tracing::error!(error = %e, "queuing a check after prune failed"),
        }
    }

    /// Queues maintenance of a repository: a forget (limited to `approved` snapshot ids if
    /// given) and/or a prune, in that order. Returns (operation ids, newly queued).
    pub async fn enqueue_maintenance(
        &self,
        repository_id: Uuid,
        forget: Option<ForgetParams>,
        prune: bool,
        idempotency_key: Option<String>,
    ) -> Result<Vec<(Uuid, bool)>, SchedulerError> {
        if forget.is_none() && !prune {
            return Err(SchedulerError::NothingRequested);
        }
        let repo = self
            .0
            .config
            .current()
            .file
            .repositories
            .iter()
            .find(|r| r.id == repository_id)
            .cloned()
            .ok_or(SchedulerError::RepositoryNotFound)?;
        if prune && repo.shared {
            return Err(SchedulerError::RepositoryShared);
        }
        if let Some(b) = self.0.store.maintenance_blocked(repository_id).await? {
            return Err(SchedulerError::MaintenanceBlocked(b.message));
        }
        let mut out = vec![];
        if let Some(f) = forget {
            let params = OpParams {
                forget: Some(f),
                ..Default::default()
            };
            out.push(
                self.enqueue_repository_op(
                    OpKind::Forget,
                    repository_id,
                    params,
                    idempotency_key.clone(),
                )
                .await?,
            );
        }
        if prune {
            out.push(
                self.enqueue_repository_op(
                    OpKind::Prune,
                    repository_id,
                    OpParams::default(),
                    idempotency_key,
                )
                .await?,
            );
        }
        Ok(out)
    }

    /// Queues a manual run. `repos` empty means every enabled destination.
    pub async fn enqueue_manual(
        &self,
        source_id: Uuid,
        repos: &[Uuid],
        idempotency_key: Option<&str>,
    ) -> Result<Accepted, SchedulerError> {
        if self.is_stopping() {
            return Err(SchedulerError::ShuttingDown);
        }
        let cur = self.0.config.current();
        let source = cur
            .file
            .sources
            .iter()
            .find(|s| s.id == source_id)
            .ok_or(SchedulerError::SourceNotFound)?;
        if !source.enabled {
            return Err(SchedulerError::SourceDisabled);
        }
        let enabled: Vec<Uuid> = source
            .destinations
            .iter()
            .filter(|d| d.enabled)
            .map(|d| d.repository_id)
            .collect();
        let targets = if repos.is_empty() {
            enabled.clone()
        } else {
            for (i, r) in repos.iter().enumerate() {
                if !enabled.contains(r) {
                    return Err(SchedulerError::UnknownDestination(i));
                }
            }
            let mut v: Vec<Uuid> = Vec::with_capacity(repos.len());
            for r in repos {
                if !v.contains(r) {
                    v.push(*r);
                }
            }
            v
        };
        if targets.is_empty() {
            return Err(SchedulerError::NoDestinations);
        }
        let (run_id, disposition) = self
            .0
            .store
            .enqueue_manual_run(
                source_id,
                &targets,
                idempotency_key,
                self.limits().retry_attempts,
            )
            .await?;
        if disposition != Enqueued::Idempotent {
            tracing::info!(source = %source_id, run = %run_id, ?disposition, "manual run");
            self.publish_run(run_id).await;
        }
        self.0.wake.notify_one();
        Ok(Accepted {
            run_id,
            disposition,
        })
    }

    /// Queues a repository init or check. Returns (operation id, newly queued).
    pub async fn enqueue_repository_op(
        &self,
        kind: OpKind,
        repository_id: Uuid,
        params: OpParams,
        idempotency_key: Option<String>,
    ) -> Result<(Uuid, bool), SchedulerError> {
        if self.is_stopping() {
            return Err(SchedulerError::ShuttingDown);
        }
        if !self
            .0
            .config
            .current()
            .file
            .repositories
            .iter()
            .any(|r| r.id == repository_id)
        {
            return Err(SchedulerError::RepositoryNotFound);
        }
        let max_attempts = match kind {
            // Init is not retried: a partly written repository needs a human decision.
            // Neither is a restore: a retry would meet the partial output of the first try.
            // Nor a prune: a failed prune needs a check first (PLAN.md §5).
            OpKind::Init | OpKind::Restore | OpKind::Prune => 1,
            _ => self.limits().retry_attempts,
        };
        let (id, created) = self
            .0
            .store
            .enqueue_op(&NewOp {
                kind,
                repository_id,
                params,
                max_attempts,
                idempotency_key,
            })
            .await?;
        if created {
            tracing::info!(operation = %id, kind = kind.as_str(), repository = %repository_id, "queued");
            self.publish_op(id).await;
        }
        self.0.wake.notify_one();
        Ok((id, created))
    }

    /// Reserves a read of `repository_id` for browsing or a download. Refused while an
    /// exclusive operation runs or waits there, so reads cannot starve it.
    pub async fn acquire_read(
        &self,
        repository_id: Uuid,
        kind: ReadKind,
    ) -> Result<ReadLease, ReadRefused> {
        if self.is_stopping() {
            return Err(ReadRefused::ShuttingDown);
        }
        // Same lock as admission: no exclusive operation can start between check and insert.
        let workers = self.0.workers.lock().await;
        if workers
            .values()
            .any(|w| w.repository_id == repository_id && w.kind.is_exclusive())
        {
            return Err(ReadRefused::Busy);
        }
        match self
            .0
            .store
            .exclusive_waiting(repository_id, &store::now())
            .await
        {
            Ok(false) => {}
            Ok(true) => return Err(ReadRefused::Busy),
            Err(e) => {
                tracing::error!(error = %e, "checking for waiting operations failed");
                return Err(ReadRefused::Busy);
            }
        }
        let limits = self.limits();
        let mut r = self.0.reads.lock().expect("reads lock");
        match kind {
            ReadKind::Browse if r.browse >= BROWSE_SLOTS => return Err(ReadRefused::TooMany),
            ReadKind::Download if r.downloads >= limits.max_downloads as usize => {
                return Err(ReadRefused::TooMany);
            }
            ReadKind::Browse => r.browse += 1,
            ReadKind::Download => r.downloads += 1,
        }
        *r.by_repo.entry(repository_id).or_default() += 1;
        drop(r);
        drop(workers);
        Ok(ReadLease {
            inner: self.0.clone(),
            repository_id,
            kind,
        })
    }

    fn reads_on(&self, repository_id: Uuid) -> usize {
        self.0
            .reads
            .lock()
            .expect("reads lock")
            .by_repo
            .get(&repository_id)
            .copied()
            .unwrap_or(0)
    }

    /// Requests cancellation of an operation; see [`Store::request_cancel`].
    pub async fn cancel(&self, op_id: Uuid) -> Result<Option<OpState>, StoreError> {
        let workers = self.0.workers.lock().await;
        let state = self.0.store.request_cancel(op_id).await?;
        if state == Some(OpState::CancelRequested)
            && let Some(w) = workers.get(&op_id)
        {
            w.cancel.cancel();
        }
        drop(workers);
        if state.is_some() {
            self.publish_op(op_id).await;
        }
        Ok(state)
    }

    /// Requests cancellation of every unfinished operation of a run.
    pub async fn cancel_run(&self, run_id: Uuid) -> Result<(), StoreError> {
        for op in self.0.store.unfinished_ops_of_run(run_id).await? {
            self.cancel(op).await?;
        }
        Ok(())
    }

    async fn finish_without_running(&self, op: &Operation, f: Finish) -> Result<(), StoreError> {
        let change = self.0.store.finish_op(op.id, &f).await?;
        self.after_change(op.id, change).await;
        Ok(())
    }

    /// One admission pass over waiting operations in FIFO order.
    pub async fn admit(&self) -> Result<(), StoreError> {
        let mut workers = self.0.workers.lock().await;
        if self.is_stopping() {
            return Ok(());
        }
        let cur = self.0.config.current();
        let limits = SchedulerLimits::from_section(&cur.file.scheduler);
        let waiting = self.0.store.admissible_ops(&store::now()).await?;
        if waiting.is_empty() {
            return Ok(());
        }
        let identities = self.0.store.identities().await?;
        // Repositories where an exclusive operation is waiting: nothing new is admitted
        // there until it ran (no starvation of maintenance/checks).
        let mut reserved: HashSet<Uuid> = HashSet::new();
        for op in waiting {
            if workers.len() >= limits.max_operations as usize {
                break;
            }
            let repo = op.repository_id;
            let on_repo = || workers.values().filter(move |w| w.repository_id == repo);
            if op.kind.is_exclusive() {
                if on_repo().next().is_some() || reserved.contains(&repo) || self.reads_on(repo) > 0
                {
                    reserved.insert(repo);
                    continue;
                }
            } else if op.kind == OpKind::Restore {
                if reserved.contains(&repo)
                    || on_repo().any(|w| w.kind.is_exclusive())
                    || workers
                        .values()
                        .filter(|w| w.kind == OpKind::Restore)
                        .count()
                        >= limits.max_restores as usize
                {
                    continue;
                }
            } else {
                if reserved.contains(&repo) || on_repo().any(|w| w.kind.is_exclusive()) {
                    continue;
                }
                let backups_on_repo = on_repo().filter(|w| w.kind == OpKind::Backup).count();
                let of_source = || {
                    workers
                        .values()
                        .filter(|w| w.kind == OpKind::Backup && w.source_id == op.source_id)
                };
                if backups_on_repo >= limits.max_backups_per_repository as usize
                    || of_source().count() >= limits.max_backups_per_source as usize
                    // One logical run per source at a time (PLAN.md §5).
                    || of_source().any(|w| w.run_id != op.run_id)
                {
                    continue;
                }
            }
            if op.kind.is_maintenance()
                && let Some(b) = self.0.store.maintenance_blocked(repo).await?
            {
                tracing::warn!(operation = %op.id, repository = %repo, code = b.code,
                    "maintenance refused until a check succeeds");
                self.finish_without_running(
                    &op,
                    Finish {
                        state: OpState::Failed,
                        error: Some(OpError::new(
                            category::MAINTENANCE_BLOCKED,
                            Some(b.message.into()),
                        )),
                        snapshot_id: None,
                        result: None,
                        retry_at: None,
                    },
                )
                .await?;
                continue;
            }
            let job = match resolve_job(&cur.file, self.0.config.restore_root(), &op) {
                Ok(job) => job,
                Err(()) => {
                    tracing::info!(operation = %op.id, "configuration removed; not running");
                    self.finish_without_running(
                        &op,
                        Finish {
                            state: OpState::Cancelled,
                            error: Some(OpError::new(category::CONFIG_REMOVED, None)),
                            snapshot_id: None,
                            result: None,
                            retry_at: None,
                        },
                    )
                    .await?;
                    continue;
                }
            };
            if !self.0.store.claim_op(op.id, &cur.revision).await? {
                continue; // cancelled meanwhile
            }
            let (known_identity, other_identities) =
                identity_context(&identities, &cur.file, job.repository());
            let input = JobInput {
                attempt: op.attempt + 1,
                known_identity,
                other_identities,
                job,
            };
            let ctx = OpContext::default();
            workers.insert(
                op.id,
                Worker {
                    kind: op.kind,
                    repository_id: repo,
                    source_id: op.source_id,
                    run_id: op.run_id,
                    cancel: ctx.cancel.clone(),
                    for_shutdown: false,
                },
            );
            tracing::info!(operation = %op.id, kind = op.kind.as_str(), repository = %repo,
                attempt = input.attempt, "operation started");
            self.spawn_worker(op, input, ctx, limits.clone());
        }
        drop(workers);
        Ok(())
    }

    fn spawn_worker(
        &self,
        op: Operation,
        input: JobInput,
        ctx: OpContext,
        limits: SchedulerLimits,
    ) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let executor = self.0.executor.clone();
        let progress = ctx.progress.clone();
        let thread_ctx = ctx.clone();
        let thread_input = input.clone();
        let spawned = std::thread::Builder::new()
            .name(format!("op-{}", op.kind.as_str()))
            .spawn(move || {
                let r = catch_unwind(AssertUnwindSafe(|| {
                    executor.execute(&thread_input, &thread_ctx)
                }));
                let _ = tx.send(r.unwrap_or_else(|_| {
                    Err(JobFailure::new(category::PANICKED, "worker panicked"))
                }));
            });
        let op_id = op.id;
        let me = self.clone();
        tokio::spawn(async move {
            me.publish_op_and_run(op_id).await;
            let started = Instant::now();
            let result = match spawned {
                Ok(_) => me.supervise(op.id, rx, &progress).await,
                Err(e) => Err(JobFailure::new(category::INTERNAL, format!("spawn: {e}"))),
            };
            me.complete(op, input, result, started.elapsed(), &limits)
                .await;
        });
    }

    /// Waits for the worker thread, publishing and persisting progress meanwhile.
    async fn supervise(
        &self,
        op_id: Uuid,
        mut rx: tokio::sync::oneshot::Receiver<Result<JobOutcome, JobFailure>>,
        progress: &ProgressHandle,
    ) -> Result<JobOutcome, JobFailure> {
        let mut tick = tokio::time::interval(PROGRESS_EVENT_EVERY);
        let mut last_sent: Option<Progress> = None;
        let mut last_persist = Instant::now();
        loop {
            tokio::select! {
                r = &mut rx => {
                    // Sender dropped without a value: the thread died outside catch_unwind.
                    return r.unwrap_or_else(|_| Err(JobFailure::new(category::PANICKED, "worker thread ended")));
                }
                _ = tick.tick() => {
                    let p = progress_of(progress);
                    if last_sent.as_ref() != Some(&p) && p != Progress::default() {
                        self.0.events.publish("progress", serde_json::json!({
                            "operation_id": op_id, "progress": &p,
                        }));
                        last_sent = Some(p.clone());
                    }
                    if last_persist.elapsed() >= PROGRESS_PERSIST_EVERY {
                        last_persist = Instant::now();
                        if let Err(e) = self.0.store.heartbeat(op_id, &p).await {
                            tracing::warn!(error = %e, "persisting progress failed");
                        }
                    }
                }
            }
        }
    }

    /// Records the outcome after the worker thread returned, then frees its slot.
    async fn complete(
        &self,
        op: Operation,
        input: JobInput,
        result: Result<JobOutcome, JobFailure>,
        elapsed: Duration,
        limits: &SchedulerLimits,
    ) {
        let for_shutdown = self
            .0
            .workers
            .lock()
            .await
            .get(&op.id)
            .is_some_and(|w| w.for_shutdown);
        let attempt = op.attempt + 1;
        let cancel_requested = self
            .0
            .store
            .operation(op.id)
            .await
            .ok()
            .flatten()
            .is_some_and(|o| o.cancel_requested);
        let finish = match &result {
            Ok(out) => Finish {
                state: OpState::Succeeded,
                error: None,
                snapshot_id: out.snapshot_id.clone(),
                result: Some(out.result.clone()),
                retry_at: None,
            },
            // A restore stopped part-way left partial output: report it, never re-run it.
            // A prune stopped part-way needs a check before the next one.
            Err(f)
                if f.category == category::CANCELLED
                    && for_shutdown
                    && matches!(op.kind, OpKind::Restore | OpKind::Prune) =>
            {
                let detail = if op.kind == OpKind::Restore {
                    "the service stopped during the restore; the target may hold partial output"
                } else {
                    "the service stopped during the prune; a check runs before further maintenance"
                };
                Finish {
                    state: OpState::Interrupted,
                    error: Some(OpError::new(category::INTERRUPTED, Some(detail.into()))),
                    snapshot_id: None,
                    result: None,
                    retry_at: None,
                }
            }
            Err(f) if f.category == category::CANCELLED && for_shutdown && !cancel_requested => {
                Finish {
                    state: OpState::Queued,
                    error: None,
                    snapshot_id: None,
                    result: None,
                    retry_at: None,
                }
            }
            Err(f) => {
                let retry = f.retryable
                    && !cancel_requested
                    && !for_shutdown
                    && attempt < op.max_attempts.min(limits.retry_attempts.max(1));
                let retry_at =
                    retry.then(|| store::ts(Timestamp::now() + retry_delay(limits, attempt)));
                Finish {
                    state: if retry {
                        OpState::RetryWait
                    } else if f.category == category::CANCELLED {
                        OpState::Cancelled
                    } else {
                        OpState::Failed
                    },
                    error: Some(OpError::new(f.category, f.detail.clone())),
                    snapshot_id: None,
                    result: None,
                    retry_at,
                }
            }
        };
        match &result {
            Ok(_) => tracing::info!(operation = %op.id, kind = op.kind.as_str(),
                secs = elapsed.as_secs(), "operation succeeded"),
            Err(f) => tracing::warn!(operation = %op.id, kind = op.kind.as_str(),
                category = f.category, detail = f.detail.as_deref().unwrap_or(""),
                next = finish.state.as_str(), "operation did not succeed"),
        }
        let change = if finish.state == OpState::Queued {
            self.0.store.requeue(op.id).await.map(|_| None)
        } else {
            self.0.store.finish_op(op.id, &finish).await
        };
        let change = match change {
            Ok(c) => c,
            Err(e) => {
                // The DB keeps `running`; the next start marks it interrupted.
                tracing::error!(operation = %op.id, error = %e, "recording outcome failed");
                None
            }
        };
        self.record_evidence(&op, &input, &result).await;
        if op.kind == OpKind::Prune
            && finish.state != OpState::Succeeded
            && self
                .0
                .store
                .maintenance_blocked(op.repository_id)
                .await
                .ok()
                .flatten()
                .is_some()
        {
            self.queue_check_after_prune(op.repository_id).await;
        }
        if finish.state.is_terminal() || finish.state == OpState::RetryWait {
            let label = match finish.state {
                OpState::RetryWait => "failed",
                s => s.as_str(),
            };
            self.0
                .counters
                .operation_finished(op.kind, label, elapsed.as_secs_f64());
            if op.kind == OpKind::Backup
                && let Some(source) = op.source_id
            {
                let bytes = result.as_ref().ok().and_then(|o| o.result.bytes_processed);
                self.0
                    .counters
                    .backup_finished(source, op.repository_id, label, bytes);
            }
        }
        self.0.workers.lock().await.remove(&op.id);
        self.0.worker_done.notify_waiters();
        self.after_change(op.id, change).await;
        self.0.wake.notify_one();
    }

    /// Connectivity evidence and first-seen repository identity.
    async fn record_evidence(
        &self,
        op: &Operation,
        input: &JobInput,
        result: &Result<JobOutcome, JobFailure>,
    ) {
        let category = match result {
            Ok(_) => None,
            Err(f) => match f.category {
                category::CANCELLED
                | category::CONFIG_REMOVED
                | category::PANICKED
                | category::INTERNAL => return,
                // The repository opened fine; the finding is about its contents or about
                // the restore target.
                category::INTEGRITY
                | category::INVALID_REQUEST
                | "unsafe_snapshot"
                | "restore_conflict"
                | "destination"
                | "not_found"
                | "unsupported_node" => None,
                c => Some(c),
            },
        };
        if let Err(e) = self
            .0
            .store
            .record_repository_access(op.repository_id, category)
            .await
        {
            tracing::warn!(error = %e, "recording repository access failed");
        }
        if let Ok(JobOutcome {
            identity: Some(info),
            ..
        }) = result
            && input.known_identity.is_none()
        {
            let id = RepositoryIdentity {
                repository_id: op.repository_id.to_string(),
                location_key: domain::location_key(input.job.repository()).unwrap_or_default(),
                engine_repository_id: info.repository_id.clone(),
                format_version: info.format_version,
                verified_at: store::now(),
            };
            if let Err(e) = self.0.store.put_identity(&id).await {
                tracing::warn!(error = %e, "recording repository identity failed");
            }
        }
    }

    async fn after_change(&self, op_id: Uuid, change: Option<(Uuid, RunState, RunState)>) {
        self.publish_op(op_id).await;
        if let Some((run, old, new)) = change
            && old != new
        {
            if new.is_terminal() {
                tracing::info!(%run, state = new.as_str(), "run finished");
            }
            self.publish_run(run).await;
        }
    }

    async fn publish_op(&self, id: Uuid) {
        if let Ok(Some(op)) = self.0.store.operation(id).await {
            self.0.events.publish("operation", &op);
        }
    }

    async fn publish_run(&self, id: Uuid) {
        if let Ok(Some(run)) = self.0.store.run(id).await {
            self.0.events.publish("run", &run);
        }
    }

    async fn publish_op_and_run(&self, id: Uuid) {
        if let Ok(Some(op)) = self.0.store.operation(id).await {
            self.0.events.publish("operation", &op);
            if let Some(run) = op.run_id {
                self.publish_run(run).await;
            }
        }
    }

    /// Number of running workers.
    pub async fn running(&self) -> usize {
        self.0.workers.lock().await.len()
    }

    /// Stops admission, cancels running operations and waits up to `grace` for their
    /// threads to return. Operations cancelled this way go back to the queue (a cancelled
    /// backup commits nothing and resumes through deduplication). Workers still running
    /// after `grace` stay `running` in the database and are reconciled on the next start.
    pub async fn shutdown(&self, grace: Duration) {
        self.0.stopping.store(true, Ordering::SeqCst);
        self.0.wake.notify_one(); // stored if the loop is not waiting right now
        {
            let mut workers = self.0.workers.lock().await;
            for w in workers.values_mut() {
                w.for_shutdown = true;
                w.cancel.cancel();
            }
            if !workers.is_empty() {
                tracing::info!(
                    running = workers.len(),
                    "cancelling running operations for shutdown"
                );
            }
        }
        let deadline = tokio::time::Instant::now() + grace;
        loop {
            let done = self.0.worker_done.notified();
            if self.0.workers.lock().await.is_empty() {
                return;
            }
            if tokio::time::timeout_at(deadline, done).await.is_err() {
                let left = self.0.workers.lock().await.len();
                tracing::warn!(
                    running = left,
                    "operations did not stop in time; they will be reconciled on next start"
                );
                return;
            }
        }
    }
}

/// The identity recorded for `repo` at its current location, and the identities of the other
/// configured repositories (engine id, repository id).
pub fn identity_context(
    identities: &[RepositoryIdentity],
    file: &crate::config::ConfigFile,
    repo: &domain::Repository,
) -> (Option<String>, Vec<(String, Uuid)>) {
    let location = domain::location_key(repo).unwrap_or_default();
    let id = repo.id.to_string();
    let known = identities
        .iter()
        .find(|i| i.repository_id == id && i.location_key == location)
        .map(|i| i.engine_repository_id.clone());
    let others = identities
        .iter()
        .filter(|i| i.repository_id != id)
        .filter_map(|i| {
            Some((
                i.engine_repository_id.clone(),
                i.repository_id.parse().ok()?,
            ))
        })
        .filter(|(_, other)| file.repositories.iter().any(|r| r.id == *other))
        .collect();
    (known, others)
}

/// The job for an operation under the current configuration; `Err` if what it refers to
/// was removed or disabled.
fn resolve_job(
    file: &crate::config::ConfigFile,
    restore_root: Option<&std::path::Path>,
    op: &Operation,
) -> Result<Job, ()> {
    let repository = file
        .repositories
        .iter()
        .find(|r| r.id == op.repository_id)
        .ok_or(())?
        .clone();
    Ok(match op.kind {
        OpKind::Init => Job::Init { repository },
        OpKind::Restore => Job::Restore {
            repository,
            params: op.params.restore.clone().ok_or(())?,
            root: restore_root.ok_or(())?.to_path_buf(),
        },
        OpKind::Check => Job::Check {
            repository,
            read_data: op.params.read_data,
        },
        OpKind::Forget => Job::Forget {
            scopes: crate::maintenance::scopes(file, repository.id),
            approved: op.params.forget.as_ref().and_then(|f| f.approved.clone()),
            repository,
        },
        OpKind::Prune => Job::Prune { repository },
        OpKind::Backup => {
            let source = file
                .sources
                .iter()
                .find(|s| Some(s.id) == op.source_id && s.enabled)
                .ok_or(())?;
            if !source
                .destinations
                .iter()
                .any(|d| d.repository_id == op.repository_id && d.enabled)
            {
                return Err(());
            }
            Job::Backup {
                source: Box::new(source.clone()),
                repository,
                run_id: op.run_id.ok_or(())?,
            }
        }
    })
}
