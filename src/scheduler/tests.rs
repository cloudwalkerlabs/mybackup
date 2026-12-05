//! Scheduler behaviour with a scriptable executor: fan-out, partial results, retries,
//! limits, exclusive operations, cancellation, restart recovery and schedule idempotence.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex as StdMutex};
use std::time::Duration;

use jiff::Timestamp;
use uuid::Uuid;

use super::*;
use crate::config::{AuthSetting, ConfigFile, Loaded, SchedulerSection, Settings};
use crate::domain::{BackendKind, Destination, Repository, Retention, SecretRef, Source};
use crate::ops::RunState;

#[derive(Default)]
struct FakeState {
    running: Vec<(OpKind, Uuid, Option<Uuid>)>,
    /// (kind, repository, source, attempt) in start order.
    started: Vec<(OpKind, Uuid, Option<Uuid>, u32)>,
    max_per_repo: HashMap<Uuid, usize>,
    max_per_source: HashMap<Uuid, usize>,
    max_total: usize,
    /// Jobs on these repositories block until released (or cancelled).
    held: HashSet<Uuid>,
    /// Scripted failures per repository, consumed in order.
    fail: HashMap<Uuid, VecDeque<JobFailure>>,
    /// Snapshots "committed" per run id, for reconciliation.
    committed: HashMap<Uuid, String>,
    /// Starts that overlapped an exclusive operation on the same repository.
    overlaps: usize,
}

#[derive(Default)]
struct Fake {
    s: StdMutex<FakeState>,
    cv: Condvar,
}

impl Fake {
    fn hold(&self, repo: Uuid) {
        self.s.lock().unwrap().held.insert(repo);
    }
    fn release(&self, repo: Uuid) {
        self.s.lock().unwrap().held.remove(&repo);
        self.cv.notify_all();
    }
    fn fail(&self, repo: Uuid, f: JobFailure) {
        self.s
            .lock()
            .unwrap()
            .fail
            .entry(repo)
            .or_default()
            .push_back(f);
    }
    fn started(&self) -> Vec<(OpKind, Uuid, Option<Uuid>, u32)> {
        self.s.lock().unwrap().started.clone()
    }
    fn running(&self) -> usize {
        self.s.lock().unwrap().running.len()
    }
    fn overlaps(&self) -> usize {
        self.s.lock().unwrap().overlaps
    }
}

impl Executor for Fake {
    fn execute(&self, input: &JobInput, ctx: &OpContext) -> Result<JobOutcome, JobFailure> {
        let (kind, source) = match &input.job {
            Job::Backup { source, .. } => (OpKind::Backup, Some(source.id)),
            Job::Init { .. } => (OpKind::Init, None),
            Job::Check { .. } => (OpKind::Check, None),
            Job::Restore { .. } => (OpKind::Restore, None),
            Job::Forget { .. } => (OpKind::Forget, None),
            Job::Prune { .. } => (OpKind::Prune, None),
        };
        let repo = input.job.repository().id;
        let mut s = self.s.lock().unwrap();
        if s.running
            .iter()
            .any(|r| r.1 == repo && (kind.is_exclusive() || r.0.is_exclusive()))
        {
            s.overlaps += 1;
        }
        s.running.push((kind, repo, source));
        s.started.push((kind, repo, source, input.attempt));
        let on_repo = s.running.iter().filter(|r| r.1 == repo).count();
        let m = s.max_per_repo.entry(repo).or_default();
        *m = (*m).max(on_repo);
        if let Some(src) = source {
            let n = s.running.iter().filter(|r| r.2 == Some(src)).count();
            let m = s.max_per_source.entry(src).or_default();
            *m = (*m).max(n);
        }
        s.max_total = s.max_total.max(s.running.len());
        while s.held.contains(&repo) && !ctx.cancel.is_cancelled() {
            s = self
                .cv
                .wait_timeout(s, Duration::from_millis(20))
                .unwrap()
                .0;
        }
        let i = s
            .running
            .iter()
            .position(|r| *r == (kind, repo, source))
            .unwrap();
        s.running.remove(i);
        if ctx.cancel.is_cancelled() {
            return Err(JobFailure::new(category::CANCELLED, "cancelled"));
        }
        if let Some(f) = s.fail.get_mut(&repo).and_then(VecDeque::pop_front) {
            return Err(f);
        }
        let snapshot = format!("{:064x}", Uuid::new_v4().as_u128());
        if let Job::Backup { run_id, .. } = &input.job {
            s.committed.insert(*run_id, snapshot.clone());
        }
        Ok(JobOutcome {
            snapshot_id: (kind == OpKind::Backup).then_some(snapshot),
            result: crate::ops::OpResult {
                item_errors: Some(0),
                bytes_processed: Some(100),
                ..Default::default()
            },
            identity: None,
        })
    }

    fn find_run_snapshot(
        &self,
        _repository: &Repository,
        _source_id: Uuid,
        run_id: Uuid,
    ) -> Result<Option<String>, JobFailure> {
        Ok(self.s.lock().unwrap().committed.get(&run_id).cloned())
    }
}

fn backend_error() -> JobFailure {
    JobFailure {
        category: "backend",
        detail: Some("connection reset".into()),
        retryable: true,
    }
}

fn repo(name: &str) -> Repository {
    Repository {
        id: Uuid::new_v4(),
        name: name.into(),
        backend: BackendKind::Local,
        location: format!("/repos/{name}"),
        s3: None,
        rest: None,
        password: SecretRef::file("/run/secrets/pw"),
        maintenance_cron: None,
        check_cron: None,
        keep_delete: "48h".into(),
        maintenance_overlap: false,
        check_read_data: false,
        timezone: "UTC".into(),
        shared: false,
    }
}

fn source(name: &str, repos: &[&Repository]) -> Source {
    Source {
        id: Uuid::new_v4(),
        name: name.into(),
        enabled: true,
        paths: vec![format!("/data/{name}").into()],
        exclude: vec![],
        timezone: "UTC".into(),
        max_backup_age: None,
        destinations: repos
            .iter()
            .map(|r| Destination {
                repository_id: r.id,
                cron: None,
                enabled: true,
                retention: Retention {
                    last: Some(1),
                    ..Default::default()
                },
                max_backup_age: None,
            })
            .collect(),
    }
}

struct T {
    _dir: tempfile::TempDir,
    store: Store,
    sched: Scheduler,
    fake: Arc<Fake>,
}

async fn setup(file: ConfigFile) -> T {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let fake = Arc::new(Fake::default());
    let sched = scheduler_on(&store, file, dir.path(), fake.clone());
    T {
        _dir: dir,
        store,
        sched,
        fake,
    }
}

fn scheduler_on(
    store: &Store,
    file: ConfigFile,
    dir: &std::path::Path,
    fake: Arc<Fake>,
) -> Scheduler {
    let loaded = Loaded {
        settings: Settings {
            config_path: dir.join("config.toml"),
            state_dir: dir.to_path_buf(),
            listen: "127.0.0.1:0".parse().unwrap(),
            log_level: "info".into(),
            auth: AuthSetting::Insecure,
            config_read_only: true,
            public_liveness: false,
            restore_root: Some(dir.join("restore")),
        },
        file,
        revision: "test".into(),
    };
    Scheduler::new(
        store.clone(),
        Arc::new(ConfigService::new(&loaded)),
        Arc::new(EventBus::default()),
        Arc::new(Counters::default()),
        fake,
    )
}

fn limits(max_ops: u32, per_source: u32, per_repo: u32) -> SchedulerSection {
    SchedulerSection {
        max_operations: Some(max_ops),
        max_backups_per_source: Some(per_source),
        max_backups_per_repository: Some(per_repo),
        retry_attempts: Some(3),
        retry_delay: Some("1s".into()),
        ..Default::default()
    }
}

async fn eventually<F, Fut>(what: &str, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..500 {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for: {what}");
}

async fn run_state(store: &Store, id: Uuid) -> RunState {
    store.run(id).await.unwrap().unwrap().state
}

async fn wait_run(store: &Store, id: Uuid) -> crate::ops::Run {
    eventually("run finished", || async {
        run_state(store, id).await.is_terminal()
    })
    .await;
    store.run(id).await.unwrap().unwrap()
}

#[tokio::test]
async fn one_destination_fails_other_succeeds_then_retry_only_failed() {
    let (a, b) = (repo("a"), repo("b"));
    let s = source("s", &[&a, &b]);
    let t = setup(ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone(), b.clone()],
        sources: vec![s.clone()],
        ..Default::default()
    })
    .await;
    t.fake
        .fail(b.id, JobFailure::new("credentials", "wrong password"));
    let _loop = t.sched.start().await.unwrap();

    let run = t
        .sched
        .enqueue_manual(s.id, &[], None)
        .await
        .unwrap()
        .run_id;
    let r = wait_run(&t.store, run).await;
    assert_eq!(r.state, RunState::Partial);
    let by_repo = |id| {
        r.destinations
            .iter()
            .find(|d| d.repository_id == id)
            .unwrap()
    };
    assert_eq!(by_repo(a.id).state, OpState::Succeeded);
    assert!(by_repo(a.id).snapshot_id.is_some());
    assert_eq!(by_repo(b.id).state, OpState::Failed);
    assert_eq!(
        by_repo(b.id).attempt,
        1,
        "credentials errors are not retried"
    );
    assert_eq!(
        by_repo(b.id).error.as_ref().unwrap().category,
        "credentials"
    );

    // Retry only the failed destination: repository A is not touched again.
    let retry = t
        .sched
        .enqueue_manual(s.id, &[b.id], None)
        .await
        .unwrap()
        .run_id;
    let r2 = wait_run(&t.store, retry).await;
    assert_eq!(r2.state, RunState::Succeeded);
    assert_eq!(r2.destinations.len(), 1);
    let a_runs = t.fake.started().iter().filter(|x| x.1 == a.id).count();
    assert_eq!(a_runs, 1);
    // The first run keeps its successful snapshot reference.
    let r = t.store.run(run).await.unwrap().unwrap();
    assert!(r.destinations.iter().any(|d| d.snapshot_id.is_some()));
}

#[tokio::test]
async fn retryable_failures_back_off_and_retry_the_failed_destination_only() {
    let (a, b) = (repo("a"), repo("b"));
    let s = source("s", &[&a, &b]);
    let t = setup(ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone(), b.clone()],
        sources: vec![s.clone()],
        ..Default::default()
    })
    .await;
    t.fake.fail(b.id, backend_error());
    t.fake.fail(b.id, backend_error());
    let _loop = t.sched.start().await.unwrap();
    let run = t
        .sched
        .enqueue_manual(s.id, &[], None)
        .await
        .unwrap()
        .run_id;

    // After the first failure the destination waits for its retry; the run is not done.
    eventually("retry_wait", || async {
        let r = t.store.run(run).await.unwrap().unwrap();
        r.destinations
            .iter()
            .any(|d| d.state == OpState::RetryWait && d.retry_at.is_some())
    })
    .await;
    assert_eq!(run_state(&t.store, run).await, RunState::Running);

    let r = wait_run(&t.store, run).await;
    assert_eq!(r.state, RunState::Succeeded);
    let b_op = r
        .destinations
        .iter()
        .find(|d| d.repository_id == b.id)
        .unwrap();
    assert_eq!(b_op.attempt, 3);
    let started = t.fake.started();
    assert_eq!(started.iter().filter(|x| x.1 == a.id).count(), 1);
    assert_eq!(
        started
            .iter()
            .filter(|x| x.1 == b.id)
            .map(|x| x.3)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
}

#[tokio::test]
async fn retries_are_bounded() {
    let a = repo("a");
    let s = source("s", &[&a]);
    let mut lim = limits(4, 2, 2);
    lim.retry_attempts = Some(2);
    let t = setup(ConfigFile {
        scheduler: lim,
        repositories: vec![a.clone()],
        sources: vec![s.clone()],
        ..Default::default()
    })
    .await;
    for _ in 0..5 {
        t.fake.fail(a.id, backend_error());
    }
    let _loop = t.sched.start().await.unwrap();
    let run = t
        .sched
        .enqueue_manual(s.id, &[], None)
        .await
        .unwrap()
        .run_id;
    let r = wait_run(&t.store, run).await;
    assert_eq!(r.state, RunState::Failed);
    assert_eq!(r.destinations[0].attempt, 2);
    assert_eq!(t.fake.started().len(), 2);
}

#[tokio::test]
async fn concurrent_backups_to_one_repository_respect_limits() {
    let r = repo("shared");
    let srcs: Vec<Source> = (0..4).map(|i| source(&format!("s{i}"), &[&r])).collect();
    let t = setup(ConfigFile {
        scheduler: limits(8, 2, 2),
        repositories: vec![r.clone()],
        sources: srcs.clone(),
        ..Default::default()
    })
    .await;
    t.fake.hold(r.id);
    let _loop = t.sched.start().await.unwrap();
    let mut runs = vec![];
    for s in &srcs {
        runs.push(
            t.sched
                .enqueue_manual(s.id, &[], None)
                .await
                .unwrap()
                .run_id,
        );
    }
    eventually("two running", || async { t.fake.running() == 2 }).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(t.fake.running(), 2, "per-repository limit");
    t.fake.release(r.id);
    for run in runs {
        assert_eq!(wait_run(&t.store, run).await.state, RunState::Succeeded);
    }
    assert_eq!(t.fake.s.lock().unwrap().max_per_repo[&r.id], 2);
}

#[tokio::test]
async fn per_source_and_global_limits() {
    let repos: Vec<Repository> = (0..4).map(|i| repo(&format!("r{i}"))).collect();
    let refs: Vec<&Repository> = repos.iter().collect();
    let s = source("s", &refs);
    let other = source("o", &refs);
    let t = setup(ConfigFile {
        scheduler: limits(3, 2, 2),
        repositories: repos.clone(),
        sources: vec![s.clone(), other.clone()],
        ..Default::default()
    })
    .await;
    for r in &repos {
        t.fake.hold(r.id);
    }
    let _loop = t.sched.start().await.unwrap();
    let run1 = t
        .sched
        .enqueue_manual(s.id, &[], None)
        .await
        .unwrap()
        .run_id;
    let run2 = t
        .sched
        .enqueue_manual(other.id, &[], None)
        .await
        .unwrap()
        .run_id;
    eventually("three running", || async { t.fake.running() == 3 }).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(t.fake.running(), 3, "global limit");
    for r in &repos {
        t.fake.release(r.id);
    }
    assert_eq!(wait_run(&t.store, run1).await.state, RunState::Succeeded);
    assert_eq!(wait_run(&t.store, run2).await.state, RunState::Succeeded);
    let st = t.fake.s.lock().unwrap();
    assert_eq!(st.max_per_source[&s.id], 2);
    assert!(st.max_per_source[&other.id] <= 2);
    assert!(st.max_total <= 3);
}

#[tokio::test]
async fn independent_repositories_progress_during_a_check() {
    let (a, b) = (repo("a"), repo("b"));
    let sa = source("sa", &[&a]);
    let sb = source("sb", &[&b]);
    let t = setup(ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone(), b.clone()],
        sources: vec![sa.clone(), sb.clone()],
        ..Default::default()
    })
    .await;
    t.fake.hold(a.id);
    let _loop = t.sched.start().await.unwrap();
    let (check, _) = t
        .sched
        .enqueue_repository_op(OpKind::Check, a.id, OpParams::default(), None)
        .await
        .unwrap();
    eventually("check running", || async { t.fake.running() == 1 }).await;

    let run_a = t
        .sched
        .enqueue_manual(sa.id, &[], None)
        .await
        .unwrap()
        .run_id;
    let run_b = t
        .sched
        .enqueue_manual(sb.id, &[], None)
        .await
        .unwrap()
        .run_id;
    // B is independent: it completes while A's check is still running.
    assert_eq!(wait_run(&t.store, run_b).await.state, RunState::Succeeded);
    assert_eq!(run_state(&t.store, run_a).await, RunState::Queued);
    assert_eq!(
        t.store.operation(check).await.unwrap().unwrap().state,
        OpState::Running
    );
    t.fake.release(a.id);
    assert_eq!(wait_run(&t.store, run_a).await.state, RunState::Succeeded);
}

#[tokio::test]
async fn a_waiting_check_is_not_starved_by_new_backups() {
    let a = repo("a");
    let s1 = source("s1", &[&a]);
    let s2 = source("s2", &[&a]);
    let t = setup(ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone()],
        sources: vec![s1.clone(), s2.clone()],
        ..Default::default()
    })
    .await;
    t.fake.hold(a.id);
    let _loop = t.sched.start().await.unwrap();
    let run1 = t
        .sched
        .enqueue_manual(s1.id, &[], None)
        .await
        .unwrap()
        .run_id;
    eventually("backup running", || async { t.fake.running() == 1 }).await;
    let (check, _) = t
        .sched
        .enqueue_repository_op(OpKind::Check, a.id, OpParams::default(), None)
        .await
        .unwrap();
    // The per-repository limit (2) would allow this backup, but the waiting check has
    // reserved the repository.
    let run2 = t
        .sched
        .enqueue_manual(s2.id, &[], None)
        .await
        .unwrap()
        .run_id;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(t.fake.running(), 1);
    t.fake.release(a.id);
    wait_run(&t.store, run2).await;
    let order: Vec<_> = t.fake.started().iter().map(|x| (x.0, x.2)).collect();
    assert_eq!(
        order,
        vec![
            (OpKind::Backup, Some(s1.id)),
            (OpKind::Check, None),
            (OpKind::Backup, Some(s2.id))
        ]
    );
    assert_eq!(wait_run(&t.store, run1).await.state, RunState::Succeeded);
    assert_eq!(
        t.store.operation(check).await.unwrap().unwrap().state,
        OpState::Succeeded
    );
}

#[tokio::test]
async fn one_logical_run_per_source_and_manual_runs_coalesce() {
    let a = repo("a");
    let s = source("s", &[&a]);
    let t = setup(ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone()],
        sources: vec![s.clone()],
        ..Default::default()
    })
    .await;
    t.fake.hold(a.id);
    let _loop = t.sched.start().await.unwrap();
    let first = t.sched.enqueue_manual(s.id, &[], None).await.unwrap();
    eventually("running", || async { t.fake.running() == 1 }).await;
    let second = t.sched.enqueue_manual(s.id, &[], None).await.unwrap();
    assert_eq!(second.disposition, Enqueued::Created);
    let third = t.sched.enqueue_manual(s.id, &[], Some("k1")).await.unwrap();
    assert_eq!(third.disposition, Enqueued::Coalesced);
    assert_eq!(third.run_id, second.run_id);
    let again = t.sched.enqueue_manual(s.id, &[], Some("k1")).await.unwrap();
    assert_eq!(again.disposition, Enqueued::Idempotent);
    assert_eq!(again.run_id, second.run_id);
    tokio::time::sleep(Duration::from_millis(200)).await;
    // The second run waits for the first even though limits would allow it.
    assert_eq!(t.fake.running(), 1);
    assert_eq!(run_state(&t.store, second.run_id).await, RunState::Queued);
    t.fake.release(a.id);
    wait_run(&t.store, first.run_id).await;
    wait_run(&t.store, second.run_id).await;
    assert_eq!(t.fake.started().len(), 2);
}

#[tokio::test]
async fn cancellation_reports_the_actual_outcome() {
    let a = repo("a");
    let s = source("s", &[&a]);
    let t = setup(ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone()],
        sources: vec![s.clone()],
        ..Default::default()
    })
    .await;
    t.fake.hold(a.id);
    let _loop = t.sched.start().await.unwrap();
    let run = t
        .sched
        .enqueue_manual(s.id, &[], None)
        .await
        .unwrap()
        .run_id;
    eventually("running", || async { t.fake.running() == 1 }).await;
    let queued = t
        .sched
        .enqueue_manual(s.id, &[], None)
        .await
        .unwrap()
        .run_id;
    // A run that has not started is cancelled at once.
    t.sched.cancel_run(queued).await.unwrap();
    assert_eq!(run_state(&t.store, queued).await, RunState::Cancelled);

    let op = t.store.run(run).await.unwrap().unwrap().destinations[0].id;
    assert_eq!(
        t.sched.cancel(op).await.unwrap(),
        Some(OpState::CancelRequested)
    );
    assert_eq!(wait_run(&t.store, run).await.state, RunState::Cancelled);
    assert_eq!(
        t.store
            .operation(op)
            .await
            .unwrap()
            .unwrap()
            .error
            .unwrap()
            .category,
        "cancelled"
    );
    assert_eq!(
        t.fake.started().len(),
        1,
        "a cancelled queued run never starts"
    );
}

#[tokio::test]
async fn restart_marks_running_operations_interrupted_and_reconciles_committed_ones() {
    let (a, b) = (repo("a"), repo("b"));
    let s = source("s", &[&a, &b]);
    let file = ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone(), b.clone()],
        sources: vec![s.clone()],
        ..Default::default()
    };
    let t = setup(file).await;
    // Simulate a crash: both destinations were claimed (running) and the process died.
    let (run, _) = t
        .store
        .enqueue_manual_run(s.id, &[a.id, b.id], None, 3)
        .await
        .unwrap();
    let ops = t.store.run(run).await.unwrap().unwrap().destinations;
    for o in &ops {
        assert!(t.store.claim_op(o.id, "rev").await.unwrap());
    }
    assert_eq!(run_state(&t.store, run).await, RunState::Running);
    // Repository A had committed the run's snapshot before the crash; B had not.
    let committed = "c".repeat(64);
    let sched = Scheduler::new(
        t.store.clone(),
        t.sched.0.config.clone(),
        Arc::new(EventBus::default()),
        Arc::new(Counters::default()),
        Arc::new(FakeReconcile {
            committed_repo: a.id,
            snapshot: committed.clone(),
        }),
    );
    let _loop = sched.start().await.unwrap();
    let by = |r: &crate::ops::Run, id| {
        r.destinations
            .iter()
            .find(|d| d.repository_id == id)
            .cloned()
            .unwrap()
    };
    eventually("reconciled", || async {
        let r = t.store.run(run).await.unwrap().unwrap();
        by(&r, a.id).state == OpState::Succeeded
    })
    .await;
    let r = t.store.run(run).await.unwrap().unwrap();
    assert!(by(&r, a.id).reconciled);
    assert_eq!(
        by(&r, a.id).snapshot_id.as_deref(),
        Some(committed.as_str())
    );
    assert_eq!(by(&r, b.id).state, OpState::Interrupted);
    assert_eq!(by(&r, b.id).error.unwrap().category, "interrupted");
    // Never a false success: the run is partial, not succeeded.
    assert_eq!(r.state, RunState::Partial);
}

/// Reconciliation-only executor: repository `committed_repo` holds the snapshot.
struct FakeReconcile {
    committed_repo: Uuid,
    snapshot: String,
}

impl Executor for FakeReconcile {
    fn execute(&self, _: &JobInput, _: &OpContext) -> Result<JobOutcome, JobFailure> {
        Err(JobFailure::new(category::INTERNAL, "not used"))
    }
    fn find_run_snapshot(
        &self,
        repository: &Repository,
        _: Uuid,
        _: Uuid,
    ) -> Result<Option<String>, JobFailure> {
        Ok((repository.id == self.committed_repo).then(|| self.snapshot.clone()))
    }
}

#[tokio::test]
async fn scheduled_ticks_are_not_duplicated_across_restarts() {
    let a = repo("a");
    let mut s = source("s", &[&a]);
    s.destinations[0].cron = Some("*/10 * * * *".into());
    let file = ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone()],
        sources: vec![s.clone()],
        ..Default::default()
    };
    let t = setup(file.clone()).await;
    let at = |s: &str| s.parse::<Timestamp>().unwrap();
    let runs = || async { t.store.runs(s.id, None, 100).await.unwrap() };

    // First sight of the schedule: start counting, no backfill.
    t.sched
        .schedule_due(at("2026-03-01T00:05:00Z"))
        .await
        .unwrap();
    assert!(runs().await.is_empty());
    t.sched
        .schedule_due(at("2026-03-01T00:09:59Z"))
        .await
        .unwrap();
    assert!(runs().await.is_empty());
    // Tick at 00:10.
    t.sched
        .schedule_due(at("2026-03-01T00:10:01Z"))
        .await
        .unwrap();
    t.sched
        .schedule_due(at("2026-03-01T00:10:02Z"))
        .await
        .unwrap();
    let r = runs().await;
    assert_eq!(r.len(), 1);
    assert_eq!(
        r[0].scheduled_for.as_deref(),
        Some("2026-03-01T00:10:00.000000Z")
    );

    // "Restart": a new scheduler on the same database evaluates the same instant again.
    let again = scheduler_on(&t.store, file.clone(), t._dir.path(), t.fake.clone());
    again
        .schedule_due(at("2026-03-01T00:10:03Z"))
        .await
        .unwrap();
    assert_eq!(runs().await.len(), 1, "no duplicate after restart");

    // Downtime spanning several ticks while the run is still queued: coalesced, and the
    // schedule moves on to the latest instant.
    again
        .schedule_due(at("2026-03-01T00:45:00Z"))
        .await
        .unwrap();
    assert_eq!(runs().await.len(), 1);

    // Once the queued run is done, the next tick creates exactly one new run. (Admission
    // is driven by hand: the loop would evaluate schedules at the real current time.)
    again.admit().await.unwrap();
    wait_run(&t.store, r[0].id).await;
    again
        .schedule_due(at("2026-03-01T01:31:00Z"))
        .await
        .unwrap();
    let r = runs().await;
    assert_eq!(r.len(), 2);
    assert_eq!(
        r[0].scheduled_for.as_deref(),
        Some("2026-03-01T01:30:00.000000Z")
    );
    assert_eq!(r[0].trigger, crate::ops::Trigger::Scheduled);
}

#[tokio::test]
async fn destination_schedules_only_queue_due_repositories() {
    let local = repo("local");
    let offsite = repo("offsite");
    let manual = repo("manual");
    let mut source = source("documents", &[&local, &offsite, &manual]);
    source.destinations[0].cron = Some("*/10 * * * *".into());
    source.destinations[1].cron = Some("15,30 * * * *".into());
    let mut file = ConfigFile {
        repositories: vec![local.clone(), offsite.clone(), manual],
        sources: vec![source.clone()],
        ..Default::default()
    };
    let t = setup(file.clone()).await;
    let id = source.id;
    let at = |time: &str| time.parse::<Timestamp>().unwrap();
    let store = &t.store;
    let repos_for = |run| async move {
        let mut ids: Vec<_> = store
            .operations(&store::OpFilter {
                source_id: Some(id),
                limit: 100,
                ..Default::default()
            })
            .await
            .unwrap()
            .into_iter()
            .filter(|op| op.run_id == Some(run))
            .map(|op| op.repository_id)
            .collect();
        ids.sort_unstable();
        ids
    };

    // Record the new schedules, then catch up only the local repository.
    t.sched
        .schedule_due(at("2026-03-01T00:05:00Z"))
        .await
        .unwrap();
    assert!(t.store.runs(id, None, 10).await.unwrap().is_empty());
    t.sched
        .schedule_due(at("2026-03-01T00:10:01Z"))
        .await
        .unwrap();
    let first = t.store.runs(id, None, 10).await.unwrap()[0].id;
    assert_eq!(repos_for(first).await, vec![local.id]);

    // The offsite tick arrives while the first run is still queued. It must be added
    // to that run exactly once, including if the scheduler restarts.
    t.sched
        .schedule_due(at("2026-03-01T00:15:01Z"))
        .await
        .unwrap();
    let restarted = scheduler_on(&t.store, file.clone(), t._dir.path(), t.fake.clone());
    restarted
        .schedule_due(at("2026-03-01T00:15:02Z"))
        .await
        .unwrap();
    assert_eq!(t.store.runs(id, None, 10).await.unwrap().len(), 1);
    let mut both = vec![local.id, offsite.id];
    both.sort_unstable();
    assert_eq!(repos_for(first).await, both);
    restarted.admit().await.unwrap();
    wait_run(&t.store, first).await;

    // At an aligned tick, one run contains both destinations.
    restarted
        .schedule_due(at("2026-03-01T00:30:01Z"))
        .await
        .unwrap();
    let runs = t.store.runs(id, None, 10).await.unwrap();
    assert_eq!(runs.len(), 2);
    assert_eq!(repos_for(runs[0].id).await, both);
    restarted.admit().await.unwrap();
    wait_run(&t.store, runs[0].id).await;

    // Switching the local repository to manual leaves the offsite schedule running.
    file.sources[0].destinations[0].cron = None;
    let updated = scheduler_on(&t.store, file, t._dir.path(), t.fake.clone());
    updated
        .schedule_due(at("2026-03-01T01:15:01Z"))
        .await
        .unwrap();
    let runs = t.store.runs(id, None, 10).await.unwrap();
    assert_eq!(runs.len(), 3);
    assert_eq!(repos_for(runs[0].id).await, vec![offsite.id]);
}

#[tokio::test]
async fn shutdown_cancels_running_work_and_requeues_it() {
    let a = repo("a");
    let s = source("s", &[&a]);
    let t = setup(ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone()],
        sources: vec![s.clone()],
        ..Default::default()
    })
    .await;
    t.fake.hold(a.id);
    let lp = t.sched.start().await.unwrap();
    let run = t
        .sched
        .enqueue_manual(s.id, &[], None)
        .await
        .unwrap()
        .run_id;
    eventually("running", || async { t.fake.running() == 1 }).await;
    t.sched.shutdown(Duration::from_secs(5)).await;
    lp.await.unwrap();
    let r = t.store.run(run).await.unwrap().unwrap();
    assert_eq!(
        r.destinations[0].state,
        OpState::Queued,
        "requeued for the next start"
    );
    assert_eq!(
        r.destinations[0].attempt, 0,
        "a shutdown does not use up an attempt"
    );
    assert_eq!(r.state, RunState::Queued);
    assert!(matches!(
        t.sched.enqueue_manual(s.id, &[], None).await,
        Err(SchedulerError::ShuttingDown)
    ));
}

#[tokio::test]
async fn removed_configuration_cancels_queued_work() {
    let a = repo("a");
    let s = source("s", &[&a]);
    let t = setup(ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone()],
        sources: vec![],
        ..Default::default()
    })
    .await;
    // Queued for a source that is not (any longer) configured.
    let (run, _) = t
        .store
        .enqueue_manual_run(s.id, &[a.id], None, 3)
        .await
        .unwrap();
    let _loop = t.sched.start().await.unwrap();
    let r = wait_run(&t.store, run).await;
    assert_eq!(r.state, RunState::Cancelled);
    assert_eq!(
        r.destinations[0].error.as_ref().unwrap().category,
        category::CONFIG_REMOVED
    );
    assert!(t.fake.started().is_empty());
}

fn restore_params(target: &str) -> OpParams {
    OpParams {
        restore: Some(crate::ops::RestoreParams {
            snapshot_id: "ab".repeat(32),
            paths: vec![crate::recovery::SnapshotPath::new(std::path::Path::new(
                "/",
            ))],
            target: target.into(),
            conflict: crate::recovery::ConflictMode::Fail,
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn reads_hold_off_exclusive_operations_and_are_refused_while_one_waits() {
    let (a, b) = (repo("a"), repo("b"));
    let t = setup(ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone(), b.clone()],
        ..Default::default()
    })
    .await;
    let _loop = t.sched.start().await.unwrap();
    let lease = t
        .sched
        .acquire_read(a.id, ReadKind::Download)
        .await
        .unwrap();
    let (check, _) = t
        .sched
        .enqueue_repository_op(OpKind::Check, a.id, OpParams::default(), None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(t.fake.started().is_empty(), "the check waits for the read");
    // New reads cannot starve the waiting check; other repositories are unaffected.
    assert_eq!(
        t.sched.acquire_read(a.id, ReadKind::Browse).await.err(),
        Some(ReadRefused::Busy)
    );
    let other = t.sched.acquire_read(b.id, ReadKind::Browse).await.unwrap();
    drop(lease);
    eventually("check finished", || async {
        t.store.operation(check).await.unwrap().unwrap().state == OpState::Succeeded
    })
    .await;
    let again = t.sched.acquire_read(a.id, ReadKind::Browse).await.unwrap();

    // Browse slots are bounded; downloads have their own limit (default 4).
    let mut held = vec![other, again];
    while held.len() < BROWSE_SLOTS {
        held.push(t.sched.acquire_read(b.id, ReadKind::Browse).await.unwrap());
    }
    assert_eq!(
        t.sched.acquire_read(b.id, ReadKind::Browse).await.err(),
        Some(ReadRefused::TooMany)
    );
    let downloads: Vec<_> = futures_util::future::join_all(
        (0..4).map(|_| t.sched.acquire_read(b.id, ReadKind::Download)),
    )
    .await
    .into_iter()
    .map(Result::unwrap)
    .collect();
    assert_eq!(
        t.sched.acquire_read(b.id, ReadKind::Download).await.err(),
        Some(ReadRefused::TooMany)
    );
    drop(held);
    drop(downloads);
    t.sched
        .acquire_read(b.id, ReadKind::Download)
        .await
        .unwrap();
}

#[tokio::test]
async fn restores_are_limited_run_beside_backups_and_are_never_requeued() {
    let a = repo("a");
    let s = source("s", &[&a]);
    let t = setup(ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone()],
        sources: vec![s.clone()],
        ..Default::default()
    })
    .await;
    t.fake.hold(a.id);
    let lp = t.sched.start().await.unwrap();
    let (r1, _) = t
        .sched
        .enqueue_repository_op(OpKind::Restore, a.id, restore_params("/r/one"), None)
        .await
        .unwrap();
    let (r2, _) = t
        .sched
        .enqueue_repository_op(
            OpKind::Restore,
            a.id,
            restore_params("/r/two"),
            Some("k".into()),
        )
        .await
        .unwrap();
    let (r2_again, created) = t
        .sched
        .enqueue_repository_op(
            OpKind::Restore,
            a.id,
            restore_params("/r/other"),
            Some("k".into()),
        )
        .await
        .unwrap();
    assert_eq!((r2_again, created), (r2, false), "idempotency key");
    eventually("one restore running", || async { t.fake.running() == 1 }).await;
    // A backup runs beside the restore (reads and backups may overlap; ADR 0002) ...
    let run = t
        .sched
        .enqueue_manual(s.id, &[], None)
        .await
        .unwrap()
        .run_id;
    eventually("backup running too", || async { t.fake.running() == 2 }).await;
    // ... but the second restore waits for the first (max_restores = 1).
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(t.fake.running(), 2);
    let op = t.store.operation(r1).await.unwrap().unwrap();
    assert_eq!((op.state, op.max_attempts), (OpState::Running, 1));

    t.sched.shutdown(Duration::from_secs(5)).await;
    lp.await.unwrap();
    let op = t.store.operation(r1).await.unwrap().unwrap();
    assert_eq!(
        op.state,
        OpState::Interrupted,
        "partial output: never re-run"
    );
    assert_eq!(op.error.unwrap().category, category::INTERRUPTED);
    assert_eq!(
        t.store.operation(r2).await.unwrap().unwrap().state,
        OpState::Queued
    );
    let r = t.store.run(run).await.unwrap().unwrap();
    assert_eq!(
        r.destinations[0].state,
        OpState::Queued,
        "backups are requeued"
    );
}

// ---- M4: maintenance -----------------------------------------------------------------------

async fn op_state(store: &Store, id: Uuid) -> OpState {
    store.operation(id).await.unwrap().unwrap().state
}

async fn wait_op(store: &Store, id: Uuid) -> Operation {
    eventually("operation finished", || async {
        op_state(store, id).await.is_terminal()
    })
    .await;
    store.operation(id).await.unwrap().unwrap()
}

async fn ops_of(store: &Store, repo: Uuid, kind: OpKind) -> Vec<Operation> {
    store
        .operations(&store::OpFilter {
            repository_id: Some(repo),
            kind: Some(kind),
            limit: 100,
            ..Default::default()
        })
        .await
        .unwrap()
}

fn integrity_error() -> JobFailure {
    JobFailure::new(category::INTEGRITY, "pack missing")
}

#[tokio::test]
async fn maintenance_waits_for_running_work_and_new_work_waits_for_it() {
    let (a, b) = (repo("a"), repo("b"));
    let s1 = source("s1", &[&a]);
    let s2 = source("s2", &[&a]);
    let s3 = source("s3", &[&b]);
    let t = setup(ConfigFile {
        scheduler: limits(8, 2, 4),
        repositories: vec![a.clone(), b.clone()],
        sources: vec![s1.clone(), s2.clone(), s3.clone()],
        ..Default::default()
    })
    .await;
    t.fake.hold(a.id);
    let _loop = t.sched.start().await.unwrap();
    let run1 = t
        .sched
        .enqueue_manual(s1.id, &[], None)
        .await
        .unwrap()
        .run_id;
    eventually("backup running", || async { t.fake.running() == 1 }).await;
    let read = t
        .sched
        .acquire_read(a.id, ReadKind::Download)
        .await
        .unwrap();

    let queued = t
        .sched
        .enqueue_maintenance(a.id, Some(ForgetParams::default()), true, None)
        .await
        .unwrap();
    let (forget, prune) = (queued[0].0, queued[1].0);
    // While maintenance waits: new backups and reads of the repository wait or are refused
    // (no starvation), other repositories are unaffected.
    let run2 = t
        .sched
        .enqueue_manual(s2.id, &[], None)
        .await
        .unwrap()
        .run_id;
    assert!(matches!(
        t.sched.acquire_read(a.id, ReadKind::Browse).await,
        Err(ReadRefused::Busy)
    ));
    let run3 = t
        .sched
        .enqueue_manual(s3.id, &[], None)
        .await
        .unwrap()
        .run_id;
    assert_eq!(wait_run(&t.store, run3).await.state, RunState::Succeeded);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(op_state(&t.store, forget).await, OpState::Queued);

    t.fake.release(a.id);
    wait_run(&t.store, run1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        op_state(&t.store, forget).await,
        OpState::Queued,
        "an open download still holds the repository"
    );
    drop(read);
    assert_eq!(wait_op(&t.store, prune).await.state, OpState::Succeeded);
    assert_eq!(wait_run(&t.store, run2).await.state, RunState::Succeeded);
    let order: Vec<_> = t
        .fake
        .started()
        .iter()
        .filter(|x| x.1 == a.id)
        .map(|x| (x.0, x.2))
        .collect();
    assert_eq!(
        order,
        vec![
            (OpKind::Backup, Some(s1.id)),
            (OpKind::Forget, None),
            (OpKind::Prune, None),
            (OpKind::Backup, Some(s2.id)),
        ]
    );
    assert_eq!(t.fake.overlaps(), 0, "nothing overlapped forget or prune");
}

#[tokio::test]
async fn destructive_operations_never_overlap() {
    let a = repo("a");
    let sources: Vec<Source> = (0..4).map(|i| source(&format!("s{i}"), &[&a])).collect();
    let t = setup(ConfigFile {
        scheduler: limits(8, 2, 4),
        repositories: vec![a.clone()],
        sources: sources.clone(),
        ..Default::default()
    })
    .await;
    let _loop = t.sched.start().await.unwrap();
    let mut last = vec![];
    for round in 0..3 {
        for s in &sources {
            t.sched.enqueue_manual(s.id, &[], None).await.unwrap();
        }
        last = t
            .sched
            .enqueue_maintenance(a.id, Some(ForgetParams::default()), true, None)
            .await
            .unwrap();
        t.sched
            .enqueue_repository_op(
                OpKind::Check,
                a.id,
                OpParams {
                    read_data: round % 2 == 1,
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
    }
    for (id, _) in last {
        wait_op(&t.store, id).await;
    }
    eventually("queue drained", || async {
        t.store.unfinished_counts().await.unwrap().is_empty()
    })
    .await;
    assert_eq!(t.fake.overlaps(), 0);
    assert!(
        t.fake
            .started()
            .iter()
            .filter(|x| x.0 == OpKind::Prune)
            .count()
            >= 1
    );
}

#[tokio::test]
async fn interrupted_prune_blocks_maintenance_until_a_check_succeeds() {
    let a = repo("a");
    let file = ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone()],
        ..Default::default()
    };
    let t = setup(file.clone()).await;
    t.fake.hold(a.id);
    let lp = t.sched.start().await.unwrap();
    let prune = t
        .sched
        .enqueue_maintenance(a.id, None, true, None)
        .await
        .unwrap()[0]
        .0;
    eventually("prune running", || async { t.fake.running() == 1 }).await;
    t.sched.shutdown(Duration::from_secs(5)).await;
    lp.await.unwrap();
    let p = t.store.operation(prune).await.unwrap().unwrap();
    assert_eq!(p.state, OpState::Interrupted, "a prune is never requeued");
    let checks = ops_of(&t.store, a.id, OpKind::Check).await;
    assert_eq!(checks.len(), 1, "a check was queued");
    assert_eq!(checks[0].params.reason.as_deref(), Some("prune_unfinished"));

    // Next start: maintenance is refused until the check succeeded.
    t.fake.release(a.id);
    let again = scheduler_on(&t.store, file, t._dir.path(), t.fake.clone());
    assert!(matches!(
        again
            .enqueue_maintenance(a.id, Some(ForgetParams::default()), false, None)
            .await,
        Err(SchedulerError::MaintenanceBlocked(_))
    ));
    let _loop = again.start().await.unwrap();
    assert_eq!(
        wait_op(&t.store, checks[0].id).await.state,
        OpState::Succeeded
    );
    let ok = again
        .enqueue_maintenance(a.id, Some(ForgetParams::default()), true, None)
        .await
        .unwrap();
    for (id, _) in ok {
        assert_eq!(wait_op(&t.store, id).await.state, OpState::Succeeded);
    }
}

#[tokio::test]
async fn failed_check_refuses_queued_maintenance() {
    let a = repo("a");
    let t = setup(ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone()],
        ..Default::default()
    })
    .await;
    t.fake.fail(a.id, integrity_error());
    let _loop = t.sched.start().await.unwrap();
    let (check, _) = t
        .sched
        .enqueue_repository_op(OpKind::Check, a.id, OpParams::default(), None)
        .await
        .unwrap();
    // Queued behind the check, as a scheduled maintenance would be.
    let (forget, _) = t
        .sched
        .enqueue_repository_op(
            OpKind::Forget,
            a.id,
            OpParams {
                forget: Some(ForgetParams::default()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(wait_op(&t.store, check).await.state, OpState::Failed);
    let f = wait_op(&t.store, forget).await;
    assert_eq!(f.state, OpState::Failed);
    assert_eq!(
        f.error.unwrap().category,
        category::MAINTENANCE_BLOCKED,
        "refused without running"
    );
    assert!(t.fake.started().iter().all(|x| x.0 != OpKind::Forget));
    // A shared repository refuses prune up front.
    let mut cfg = t.sched.0.config.current().file.clone();
    cfg.repositories[0].shared = true;
    let shared = scheduler_on(&t.store, cfg, t._dir.path(), t.fake.clone());
    assert!(matches!(
        shared.enqueue_maintenance(a.id, None, true, None).await,
        Err(SchedulerError::RepositoryShared)
    ));
}

#[tokio::test]
async fn repository_schedules_queue_maintenance_and_checks_once() {
    let mut a = repo("a");
    a.timezone = "Australia/Melbourne".into(); // UTC+11 in March
    a.maintenance_cron = Some("0 3 * * *".into());
    a.check_cron = Some("30 3 * * *".into());
    a.check_read_data = true;
    let file = ConfigFile {
        scheduler: limits(4, 2, 2),
        repositories: vec![a.clone()],
        ..Default::default()
    };
    let t = setup(file.clone()).await;
    let at = |s: &str| s.parse::<Timestamp>().unwrap();
    let count = |kind| {
        let store = t.store.clone();
        async move { ops_of(&store, a.id, kind).await.len() }
    };

    t.sched
        .schedule_due(at("2026-03-01T15:00:00Z"))
        .await
        .unwrap();
    assert_eq!(count(OpKind::Forget).await, 0, "no backfill");
    t.sched
        .schedule_due(at("2026-03-01T16:00:01Z"))
        .await
        .unwrap();
    t.sched
        .schedule_due(at("2026-03-01T16:00:02Z"))
        .await
        .unwrap();
    let forget = ops_of(&t.store, a.id, OpKind::Forget).await;
    assert_eq!(forget.len(), 1);
    assert_eq!(
        forget[0].params.scheduled_for.as_deref(),
        Some("2026-03-01T16:00:00.000000Z"),
        "03:00 in Melbourne"
    );
    assert_eq!(
        forget[0].params.forget,
        Some(ForgetParams::default()),
        "unattended: the policy at run time"
    );
    assert_eq!(count(OpKind::Prune).await, 1);
    assert_eq!(count(OpKind::Check).await, 0);

    // Restart: the same instant is not handled twice.
    let again = scheduler_on(&t.store, file, t._dir.path(), t.fake.clone());
    again
        .schedule_due(at("2026-03-01T16:00:03Z"))
        .await
        .unwrap();
    assert_eq!(count(OpKind::Forget).await, 1);
    again
        .schedule_due(at("2026-03-01T16:31:00Z"))
        .await
        .unwrap();
    let checks = ops_of(&t.store, a.id, OpKind::Check).await;
    assert_eq!(checks.len(), 1);
    assert!(checks[0].params.read_data);

    // Days later with everything still queued: coalesced, schedules move on.
    again
        .schedule_due(at("2026-03-05T17:00:00Z"))
        .await
        .unwrap();
    assert_eq!(count(OpKind::Forget).await, 1);
    assert_eq!(count(OpKind::Check).await, 1);
    let (_, _, last) = t
        .store
        .repository_schedule_state(a.id, RepoSchedule::Maintenance)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(last, "2026-03-05T16:00:00.000000Z");
}
