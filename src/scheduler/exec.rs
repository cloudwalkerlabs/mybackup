//! Job execution on a dedicated blocking thread. [`EngineExecutor`] is the production
//! implementation; tests substitute their own [`Executor`].

use uuid::Uuid;

use crate::domain::{Repository, Source};
use crate::engine::{
    self, BackupRequest, CheckDepth, EngineError, ErrorCategory, OpContext, OpenRepo, RepoInfo,
};
use crate::ops::{OpResult, category, engine_category};
use crate::secret;

#[derive(Debug, Clone)]
pub enum Job {
    Backup {
        source: Box<Source>,
        repository: Repository,
        run_id: Uuid,
    },
    Init {
        repository: Repository,
    },
    Check {
        repository: Repository,
        read_data: bool,
    },
}

impl Job {
    pub fn repository(&self) -> &Repository {
        match self {
            Self::Backup { repository, .. }
            | Self::Init { repository }
            | Self::Check { repository, .. } => repository,
        }
    }
}

/// Everything a job needs, captured before the worker thread starts.
#[derive(Debug, Clone)]
pub struct JobInput {
    pub job: Job,
    /// 1 for the first attempt.
    pub attempt: u32,
    /// Identity recorded earlier for this repository at its current location.
    pub known_identity: Option<String>,
    /// Identities recorded for *other* configured repositories: (engine id, repository id).
    pub other_identities: Vec<(String, Uuid)>,
}

#[derive(Debug, Clone, Default)]
pub struct JobOutcome {
    pub snapshot_id: Option<String>,
    pub result: OpResult,
    /// Repository identity observed while running (to record when none is known yet).
    pub identity: Option<RepoInfo>,
}

#[derive(Debug, Clone)]
pub struct JobFailure {
    pub category: &'static str,
    pub detail: Option<String>,
    pub retryable: bool,
}

impl JobFailure {
    pub fn new(category: &'static str, detail: impl Into<String>) -> Self {
        Self {
            category,
            detail: Some(detail.into()),
            retryable: false,
        }
    }
}

impl From<EngineError> for JobFailure {
    fn from(e: EngineError) -> Self {
        Self {
            category: engine_category(e.category),
            retryable: e.category.is_retryable(),
            detail: Some(e.message),
        }
    }
}

/// Runs jobs. Called on dedicated blocking threads; may block for hours.
pub trait Executor: Send + Sync + 'static {
    fn execute(&self, input: &JobInput, ctx: &OpContext) -> Result<JobOutcome, JobFailure>;

    /// After a restart: the snapshot committed by `run_id` for `source_id`, if any.
    fn find_run_snapshot(
        &self,
        repository: &Repository,
        source_id: Uuid,
        run_id: Uuid,
    ) -> Result<Option<String>, JobFailure>;
}

/// Executes jobs with the Rustic adapter.
#[derive(Debug, Default)]
pub struct EngineExecutor;

fn spec(r: &Repository) -> Result<engine::RepoSpec, JobFailure> {
    secret::repo_spec(r, None).map_err(|(field, status)| {
        JobFailure::new(category::SECRET_UNAVAILABLE, format!("{field}: {status}"))
    })
}

/// Refuses to touch a repository whose identity changed at this location, or that another
/// configured repository also points at (an alias or a clone; ADR 0005).
fn verify_identity(input: &JobInput, info: &RepoInfo) -> Result<(), JobFailure> {
    if let Some(known) = &input.known_identity
        && known != &info.repository_id
    {
        return Err(JobFailure::new(
            category::IDENTITY_CHANGED,
            format!(
                "expected repository {known}, found {} at this location",
                info.repository_id
            ),
        ));
    }
    if let Some((_, other)) = input
        .other_identities
        .iter()
        .find(|(id, _)| id == &info.repository_id)
    {
        return Err(JobFailure::new(
            category::IDENTITY_CONFLICT,
            format!("configured repository {other} has the same repository identity"),
        ));
    }
    Ok(())
}

fn run_snapshot(
    repo: &OpenRepo,
    source_id: Uuid,
    run_id: Uuid,
) -> Result<Option<String>, JobFailure> {
    let (sid, rid) = (source_id.to_string(), run_id.to_string());
    Ok(repo
        .snapshots()?
        .into_iter()
        .rev()
        .find(|s| s.source_id.as_deref() == Some(&sid) && s.run_id.as_deref() == Some(&rid))
        .map(|s| s.id))
}

fn identity_result(info: &RepoInfo) -> OpResult {
    OpResult {
        repository_identity: Some(info.repository_id.clone()),
        ..Default::default()
    }
}

impl Executor for EngineExecutor {
    fn execute(&self, input: &JobInput, ctx: &OpContext) -> Result<JobOutcome, JobFailure> {
        let spec = spec(input.job.repository())?;
        match &input.job {
            Job::Init { .. } => {
                let info = engine::init(&spec, ctx)?;
                Ok(JobOutcome {
                    result: identity_result(&info),
                    identity: Some(info),
                    snapshot_id: None,
                })
            }
            Job::Check { read_data, .. } => {
                let repo = engine::open(&spec, ctx)?;
                let info = repo.info();
                verify_identity(input, &info)?;
                let depth = if *read_data {
                    CheckDepth::FullData
                } else {
                    CheckDepth::Metadata
                };
                repo.check(depth).map_err(|e| match e.category {
                    ErrorCategory::Cancelled | ErrorCategory::Panicked => JobFailure::from(e),
                    // The repository opened; a failing check is an integrity finding.
                    _ => JobFailure::new(category::INTEGRITY, e.message),
                })?;
                Ok(JobOutcome {
                    result: OpResult {
                        check_depth: Some(if *read_data { "full_data" } else { "metadata" }.into()),
                        ..identity_result(&info)
                    },
                    identity: Some(info),
                    snapshot_id: None,
                })
            }
            Job::Backup { source, run_id, .. } => {
                let repo = engine::open(&spec, ctx)?;
                let info = repo.info();
                verify_identity(input, &info)?;
                // A previous attempt may have committed its snapshot before failing (e.g. a
                // lost response): never back up twice for one run (PLAN.md §5).
                if input.attempt > 1
                    && let Some(id) = run_snapshot(&repo, source.id, *run_id)?
                {
                    return Ok(JobOutcome {
                        snapshot_id: Some(id),
                        result: identity_result(&info),
                        identity: Some(info),
                    });
                }
                let out = repo.backup(&BackupRequest {
                    source_id: source.id.to_string(),
                    run_id: Some(run_id.to_string()),
                    paths: source.paths.clone(),
                    excludes: source.exclude.clone(),
                    hostname: None,
                })?;
                Ok(JobOutcome {
                    snapshot_id: Some(out.snapshot_id),
                    result: OpResult {
                        item_errors: Some(out.item_errors),
                        files_new: Some(out.files_new),
                        files_changed: Some(out.files_changed),
                        files_unmodified: Some(out.files_unmodified),
                        bytes_processed: Some(out.bytes_processed),
                        bytes_added: Some(out.bytes_added_packed),
                        parent_snapshot_id: out.parent_snapshot_id,
                        ..identity_result(&info)
                    },
                    identity: Some(info),
                })
            }
        }
    }

    fn find_run_snapshot(
        &self,
        repository: &Repository,
        source_id: Uuid,
        run_id: Uuid,
    ) -> Result<Option<String>, JobFailure> {
        let repo = engine::open(&spec(repository)?, &OpContext::default())?;
        run_snapshot(&repo, source_id, run_id)
    }
}
