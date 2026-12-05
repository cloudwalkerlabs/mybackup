use rustic_core::RusticError;

/// Coarse, stable error category exposed by the engine adapter.
///
/// Categories drive retry policy and user-facing messages, so they must not depend on
/// Rustic's internal error text. `rustic_core` 0.14 does not expose its `ErrorKind`
/// publicly (only `is_incorrect_password()` / `is_code()`), so classification here is
/// deliberately conservative: anything we cannot positively identify is `Backend`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCategory {
    /// Invalid adapter-level configuration (bad location, missing option).
    InvalidConfig,
    /// Wrong repository password / key.
    Credentials,
    /// `init` was requested but a repository config already exists.
    AlreadyInitialized,
    /// `open` was requested but no repository config exists.
    NotInitialized,
    /// Snapshot or path inside a snapshot not found.
    NotFound,
    /// Path refers to something that cannot be served for the requested action
    /// (e.g. downloading a directory or symlink).
    UnsupportedNode,
    /// The operation observed a cancellation request and stopped without committing.
    Cancelled,
    /// The snapshot contains entries that cannot be restored safely (unsafe or duplicate
    /// names); nothing was written.
    UnsafeSnapshot,
    /// The restore target holds data that conflicts with the restore.
    Conflict,
    /// The local restore destination failed (permissions, disk full, ...).
    Destination,
    /// I/O or remote backend failure; possibly retryable.
    Backend,
    /// A panic was caught inside the engine; treat the repository handle as poisoned.
    Panicked,
}

impl ErrorCategory {
    /// Whether automatic retry with backoff is reasonable (PLAN.md §5).
    pub fn is_retryable(self) -> bool {
        matches!(self, Self::Backend)
    }
}

/// Engine error. `message` is diagnostic text that may contain repository paths or
/// backend URLs: it is suitable for logs and the authenticated API, never for metrics labels.
/// It never contains secret values: Rustic does not echo passwords or S3 keys, and URL
/// credentials (REST basic auth) are redacted on construction.
#[derive(Debug, thiserror::Error)]
#[error("{category:?}: {message}")]
pub struct EngineError {
    pub category: ErrorCategory,
    pub message: String,
}

impl EngineError {
    pub fn new(category: ErrorCategory, message: impl Into<String>) -> Self {
        Self {
            category,
            message: super::location::redact_url_credentials(&message.into()),
        }
    }

    pub(crate) fn from_rustic(err: &RusticError, cancelled: bool) -> Self {
        let category = if cancelled {
            ErrorCategory::Cancelled
        } else if err.is_incorrect_password() {
            ErrorCategory::Credentials
        } else {
            ErrorCategory::Backend
        };
        Self::new(category, err.display_log())
    }
}

pub type EngineResult<T> = Result<T, EngineError>;
