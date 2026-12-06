//! Operational model: runs, operations, their states and API representations (PLAN.md §3, §6).
//!
//! The repository is authoritative for snapshots; these records are the queue and history
//! kept in SQLite.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::engine::ErrorCategory;
use crate::recovery::{ConflictMode, SnapshotPath};

/// What an operation does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OpKind {
    /// Back up one source into one repository (a run destination).
    Backup,
    /// Create a new repository at the configured location.
    Init,
    /// Integrity check (serialized like maintenance).
    Check,
    /// Restore snapshot contents into a directory below the restore root.
    Restore,
    /// Apply destination retention policies: remove snapshot files (data stays until prune).
    Forget,
    /// Remove unreferenced data. Unused packs are only marked; they are deleted by a later
    /// prune once older than the repository's `keep_delete` grace.
    Prune,
}

impl OpKind {
    pub const ALL: [OpKind; 6] = [
        OpKind::Backup,
        OpKind::Init,
        OpKind::Check,
        OpKind::Restore,
        OpKind::Forget,
        OpKind::Prune,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Backup => "backup",
            Self::Init => "init",
            Self::Check => "check",
            Self::Restore => "restore",
            Self::Forget => "forget",
            Self::Prune => "prune",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// Exclusive operations run alone on their repository: nothing else is admitted there
    /// while they run or wait (ADR 0002: maintenance and checks are serialized). Restores
    /// are reads and run alongside backups (ADR 0002 validated backup/read concurrency).
    pub fn is_exclusive(self) -> bool {
        matches!(self, Self::Init | Self::Check | Self::Forget | Self::Prune)
    }

    /// Maintenance that deletes repository files (snapshots or data).
    pub fn is_maintenance(self) -> bool {
        matches!(self, Self::Forget | Self::Prune)
    }
}

/// Operation state (PLAN.md §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OpState {
    Queued,
    Running,
    /// Waiting for an automatic retry after a retryable failure; see `retry_at`.
    RetryWait,
    /// Cancellation was requested while running; the worker has not returned yet.
    CancelRequested,
    Succeeded,
    Failed,
    Cancelled,
    /// The process stopped while the operation ran and no committed result was found.
    Interrupted,
}

impl OpState {
    pub const ALL: [OpState; 8] = [
        OpState::Queued,
        OpState::Running,
        OpState::RetryWait,
        OpState::CancelRequested,
        OpState::Succeeded,
        OpState::Failed,
        OpState::Cancelled,
        OpState::Interrupted,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::RetryWait => "retry_wait",
            Self::CancelRequested => "cancel_requested",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }
}

/// Run state: an aggregate of its destination operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Queued,
    Running,
    /// Every destination succeeded.
    Succeeded,
    /// Some destinations succeeded, others did not.
    Partial,
    /// No destination succeeded.
    Failed,
    /// Every destination was cancelled.
    Cancelled,
    /// No destination succeeded and at least one was interrupted by a restart.
    Interrupted,
}

impl RunState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::Queued,
            Self::Running,
            Self::Succeeded,
            Self::Partial,
            Self::Failed,
            Self::Cancelled,
            Self::Interrupted,
        ]
        .into_iter()
        .find(|k| k.as_str() == s)
    }

    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }

    /// Aggregates destination states (PLAN.md §3: success if all enabled targets succeed,
    /// partial if some do, failed if none do; cancellation is distinct).
    pub fn aggregate(ops: &[OpState]) -> Self {
        if ops.is_empty() {
            return Self::Cancelled;
        }
        if ops.iter().any(|s| !s.is_terminal()) {
            let started = ops.iter().any(|s| *s != OpState::Queued);
            return if started { Self::Running } else { Self::Queued };
        }
        let ok = ops.iter().filter(|s| **s == OpState::Succeeded).count();
        if ok == ops.len() {
            Self::Succeeded
        } else if ok > 0 {
            Self::Partial
        } else if ops.iter().all(|s| *s == OpState::Cancelled) {
            Self::Cancelled
        } else if ops.contains(&OpState::Failed) {
            Self::Failed
        } else if ops.contains(&OpState::Interrupted) {
            Self::Interrupted
        } else {
            Self::Cancelled
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Manual,
    Scheduled,
}

impl Trigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Scheduled => "scheduled",
        }
    }
}

/// Stable failure categories of operations. Engine categories plus scheduler-level ones.
pub mod category {
    pub const SECRET_UNAVAILABLE: &str = "secret_unavailable";
    pub const IDENTITY_CHANGED: &str = "identity_changed";
    pub const IDENTITY_CONFLICT: &str = "identity_conflict";
    pub const INTEGRITY: &str = "integrity";
    pub const CONFIG_REMOVED: &str = "config_removed";
    pub const INTERRUPTED: &str = "interrupted";
    pub const CANCELLED: &str = "cancelled";
    pub const PANICKED: &str = "panicked";
    pub const INTERNAL: &str = "internal";
    pub const INVALID_REQUEST: &str = "invalid_request";
    pub const MAINTENANCE_BLOCKED: &str = "maintenance_blocked";
    pub const REPOSITORY_SHARED: &str = "repository_shared";
}

pub fn engine_category(c: ErrorCategory) -> &'static str {
    match c {
        ErrorCategory::InvalidConfig => "invalid_config",
        ErrorCategory::Credentials => "credentials",
        ErrorCategory::AlreadyInitialized => "already_initialized",
        ErrorCategory::NotInitialized => "not_initialized",
        ErrorCategory::NotFound => "not_found",
        ErrorCategory::UnsupportedNode => "unsupported_node",
        ErrorCategory::Cancelled => category::CANCELLED,
        ErrorCategory::UnsafeSnapshot => "unsafe_snapshot",
        ErrorCategory::Conflict => "restore_conflict",
        ErrorCategory::Destination => "destination",
        ErrorCategory::Backend => "backend",
        ErrorCategory::Panicked => category::PANICKED,
    }
}

/// Human-readable explanation of a failure category, suitable for the UI.
pub fn describe(category: &str) -> &'static str {
    match category {
        "invalid_config" => "the storage backend rejected the configuration",
        "credentials" => "the repository password is wrong",
        "already_initialized" => "a repository already exists at this location",
        "not_initialized" => "no repository exists at this location yet; initialize it first",
        "not_found" => "not found",
        "backend" => "the storage backend could not be reached or failed",
        "unsupported_node" => "this kind of entry cannot be restored or downloaded",
        "unsafe_snapshot" => {
            "the snapshot contains entries that cannot be restored safely; nothing was written"
        }
        "restore_conflict" => "the restore target holds conflicting data; nothing was written",
        "destination" => "writing to the restore target failed; partial output may remain",
        category::CANCELLED => "cancelled",
        category::PANICKED => "internal engine error; the repository should be checked",
        category::SECRET_UNAVAILABLE => "a configured secret (password or key) is unavailable",
        category::IDENTITY_CHANGED => {
            "the repository at this location is not the one seen before (replaced or re-created)"
        }
        category::IDENTITY_CONFLICT => {
            "another configured repository points at the same storage; resolve the duplicate"
        }
        category::INTEGRITY => "the integrity check found problems",
        category::CONFIG_REMOVED => "the source, destination or repository was removed or disabled",
        category::INTERRUPTED => "the service stopped while this operation was running",
        category::INVALID_REQUEST => "the request cannot be carried out as given",
        category::MAINTENANCE_BLOCKED => {
            "maintenance is blocked until an integrity check succeeds (an earlier prune did not \
             finish cleanly, or the latest check failed)"
        }
        category::REPOSITORY_SHARED => {
            "other programs write to this repository; prune is not allowed"
        }
        _ => "internal error",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct OpError {
    /// Stable machine-readable category, e.g. `backend`, `credentials`, `not_initialized`.
    pub category: String,
    /// Human-readable explanation of the category.
    pub message: String,
    /// Diagnostic detail from the engine (may contain paths or URLs, never secrets).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl OpError {
    pub fn new(category: &str, detail: Option<String>) -> Self {
        Self {
            category: category.to_string(),
            message: describe(category).to_string(),
            detail,
        }
    }
}

/// Polled progress, persisted at a throttled cadence.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct Progress {
    /// Engine phase label, e.g. `backing up...`.
    pub phase: String,
    pub total: u64,
    pub done: u64,
    /// Bytes written to the repository so far (after deduplication and compression).
    pub uploaded_bytes: u64,
    /// Source items that could not be read so far.
    pub item_errors: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<BackupProgress>,
}

/// Logical source bytes accounted for by the backup archiver, including unchanged files.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct BackupProgress {
    pub bytes_processed: u64,
    /// Estimated source size. Omitted until the parallel size scan finishes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
    /// A sample of up to three open source files, included only in live progress events.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub current_files: Vec<String>,
}

/// Result details of a finished operation. Fields depend on the kind.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct OpResult {
    /// Backup: source items that could not be read. Non-zero means the snapshot is
    /// incomplete and does not count as a fully healthy backup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_errors: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_new: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_changed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_unmodified: Option<u64>,
    /// Logical bytes read from the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_processed: Option<u64>,
    /// Physical bytes added to the repository (after deduplication and compression).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_added: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_snapshot_id: Option<String>,
    /// Init/check/backup: the repository identity that was opened (full hex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_identity: Option<String>,
    /// Check: `metadata` or `full_data`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_depth: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<RestoreResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forget: Option<ForgetResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prune: Option<PruneResult>,
}

/// What a finished forget removed and why other snapshots stayed.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct ForgetResult {
    /// Snapshot ids removed.
    pub removed: Vec<String>,
    /// Managed snapshots kept by their destination's retention policy.
    pub kept: u64,
    /// Selected by the policy now but not in the approved list: kept.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_approved: Vec<String>,
    /// Approved, but the policy keeps them now (new configuration or snapshots): kept.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub no_longer_selected: Vec<String>,
    /// Snapshots no retention policy applies to (external, other or removed sources,
    /// disabled destinations): never touched.
    pub unmanaged: u64,
}

/// What a finished prune did. Data is never deleted at once (ADR 0002).
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct PruneResult {
    /// Unused packs marked for deletion; deleted by a later prune after `keep_delete`.
    pub packs_marked: u64,
    /// Partly used packs whose live data was rewritten into new packs.
    pub packs_repacked: u64,
    /// Packs marked by an earlier prune, older than the grace, now deleted.
    pub marked_packs_deleted: u64,
    /// Packs marked by an earlier prune that are referenced again and were recovered.
    pub marked_packs_recovered: u64,
    /// Bytes of data no snapshot references (freed once the marked packs are deleted).
    pub bytes_unused: u64,
    /// Deletion grace used, e.g. `48h`.
    pub keep_delete: String,
}
/// What a finished restore wrote.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct RestoreResult {
    /// Files written (new or changed).
    pub files_restored: u64,
    /// Existing files that already matched (overwrite mode) and were left alone.
    pub files_unchanged: u64,
    pub dirs_created: u64,
    pub symlinks: u64,
    /// Bytes written.
    pub bytes_restored: u64,
    /// Devices, FIFOs and sockets in the selection; never restored.
    pub special_skipped: u64,
}

/// Restore parameters, fixed when the restore is queued.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct RestoreParams {
    /// Full snapshot id.
    pub snapshot_id: String,
    /// Restored snapshot paths (`/` for everything). Each keeps its full snapshot path
    /// below `target`.
    pub paths: Vec<SnapshotPath>,
    /// Absolute directory the snapshot paths are restored into (below the restore root).
    pub target: String,
    pub conflict: ConflictMode,
}

/// Forget parameters, fixed when the forget is queued.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct ForgetParams {
    /// Snapshot ids approved from a preview: only these may be removed, and only if the
    /// policy still selects them when the forget runs. Absent: apply the policy as it is
    /// then (scheduled maintenance).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved: Option<Vec<String>>,
}

/// Operation parameters.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct OpParams {
    /// Check: read and verify all pack data, not only metadata.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_data: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<RestoreParams>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forget: Option<ForgetParams>,
    /// Queued by a repository schedule for this cron instant (UTC).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_for: Option<String>,
    /// Queued automatically, e.g. a check after a prune that did not finish cleanly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// An operation as stored and returned by the API.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Operation {
    pub id: Uuid,
    pub kind: OpKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_id: Option<Uuid>,
    pub repository_id: Uuid,
    pub state: OpState,
    pub params: OpParams,
    /// Attempts started so far.
    pub attempt: u32,
    pub max_attempts: u32,
    /// When the next automatic attempt is due (state `retry_wait`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<String>,
    pub cancel_requested: bool,
    /// Configuration revision the latest attempt ran with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_revision: Option<String>,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heartbeat_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<OpError>,
    /// Full snapshot id created by a backup.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<Progress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<OpResult>,
    /// The outcome was established after a restart (e.g. a committed snapshot was found).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reconciled: bool,
    /// Opaque pagination cursor.
    #[serde(skip)]
    pub seq: i64,
}

impl Operation {
    /// Backup succeeded with unreadable items: the snapshot is incomplete.
    pub fn is_incomplete(&self) -> bool {
        self.state == OpState::Succeeded
            && self
                .result
                .as_ref()
                .and_then(|r| r.item_errors)
                .unwrap_or(0)
                > 0
    }
}

/// A run with its destination operations.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Run {
    pub id: Uuid,
    pub source_id: Uuid,
    pub trigger: Trigger,
    /// Cron instant of a scheduled run (UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_for: Option<String>,
    pub state: RunState,
    /// Some destination succeeded with unreadable source items.
    pub incomplete: bool,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    pub destinations: Vec<Operation>,
    #[serde(skip)]
    pub seq: i64,
}

#[cfg(test)]
mod tests {
    use super::OpState::*;
    use super::RunState;

    #[test]
    fn run_aggregation() {
        let agg = RunState::aggregate;
        assert_eq!(agg(&[Queued, Queued]), RunState::Queued);
        assert_eq!(agg(&[Succeeded, Queued]), RunState::Running);
        assert_eq!(agg(&[RetryWait, Failed]), RunState::Running);
        assert_eq!(agg(&[Succeeded, Succeeded]), RunState::Succeeded);
        assert_eq!(agg(&[Succeeded, Failed]), RunState::Partial);
        assert_eq!(agg(&[Succeeded, Cancelled]), RunState::Partial);
        assert_eq!(agg(&[Failed, Cancelled]), RunState::Failed);
        assert_eq!(agg(&[Cancelled, Cancelled]), RunState::Cancelled);
        assert_eq!(agg(&[Interrupted, Cancelled]), RunState::Interrupted);
        assert_eq!(agg(&[Interrupted, Failed]), RunState::Failed);
    }
}
