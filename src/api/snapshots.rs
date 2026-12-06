//! Snapshots, lazy tree browsing, file downloads and restores (PLAN.md §7).
//!
//! Every repository read runs on a dedicated thread holding a scheduler read lease, which is
//! released only when the thread is done with the repository: a check (or, later,
//! maintenance) waits for running reads, and new reads are refused while one waits.

use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::error::{ApiError, Problem};
use super::{ApiPath, Page};
use crate::domain::Repository;
use crate::engine::{
    self, CancelToken, EngineError, EntryKind, ErrorCategory, IndexedRepo, OpContext, SnapshotInfo,
};
use crate::ops::{OpKind, OpParams, Operation, RestoreParams, category, describe};
use crate::recovery::{self, ConflictMode, SnapshotPath};
use crate::scheduler::{JobFailure, ReadKind, ReadRefused, check_identity, identity_context};
use crate::secret;
use crate::server::AppState;

/// Download chunk size; at most [`DOWNLOAD_QUEUE`] chunks wait for a slow client.
const DOWNLOAD_CHUNK: usize = 256 * 1024;
const DOWNLOAD_QUEUE: usize = 4;
const MAX_RESTORE_PATHS: usize = 100;

// ---- Errors -----------------------------------------------------------------------------

impl From<ReadRefused> for ApiError {
    fn from(r: ReadRefused) -> Self {
        match r {
            ReadRefused::Busy => Self::new(
                StatusCode::CONFLICT,
                "repository_busy",
                "a check or maintenance runs or waits on this repository; try again later",
            )
            .with_header(header::RETRY_AFTER, "30"),
            ReadRefused::TooMany => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "too_many_reads",
                "too many concurrent repository reads; try again shortly",
            )
            .with_header(header::RETRY_AFTER, "1"),
            ReadRefused::ShuttingDown => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "shutting_down",
                "the service is shutting down",
            ),
        }
    }
}

/// Repository-side failure of a read: details go to the log, the category to the client.
fn unavailable(repo: Uuid, category: &str, detail: &str) -> ApiError {
    tracing::warn!(repository = %repo, category, detail, "repository read failed");
    ApiError::new(
        StatusCode::BAD_GATEWAY,
        "repository_unavailable",
        format!("{category}: {}", describe(category)),
    )
}

impl From<(Uuid, EngineError)> for ApiError {
    fn from((repo, e): (Uuid, EngineError)) -> Self {
        match e.category {
            ErrorCategory::NotFound => Self::new(StatusCode::NOT_FOUND, "not_found", e.message),
            ErrorCategory::UnsupportedNode => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsupported_node",
                e.message,
            ),
            ErrorCategory::UnsafeSnapshot => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unsafe_snapshot",
                e.message,
            ),
            ErrorCategory::Conflict => {
                Self::new(StatusCode::CONFLICT, "restore_conflict", e.message)
            }
            ErrorCategory::Destination => {
                tracing::warn!(error = %e.message, "restore target inspection failed");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "destination",
                    "the restore target could not be inspected; see server logs",
                )
            }
            ErrorCategory::Cancelled => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "cancelled",
                "the request was cancelled",
            ),
            c => unavailable(repo, crate::ops::engine_category(c), &e.message),
        }
    }
}

/// Error while getting a repository handle, before any request-specific work.
pub(super) enum OpenError {
    Engine(EngineError),
    Job(JobFailure),
}

impl From<EngineError> for OpenError {
    fn from(e: EngineError) -> Self {
        Self::Engine(e)
    }
}

pub(super) fn open_error(repo: Uuid, e: OpenError) -> ApiError {
    match e {
        OpenError::Engine(e) => (repo, e).into(),
        OpenError::Job(f) => match f.category {
            category::IDENTITY_CHANGED | category::IDENTITY_CONFLICT => {
                tracing::warn!(repository = %repo, detail = f.detail.as_deref().unwrap_or(""),
                    "repository identity refused");
                ApiError::new(StatusCode::CONFLICT, f.category, describe(f.category))
            }
            c => unavailable(repo, c, f.detail.as_deref().unwrap_or("")),
        },
    }
}

// ---- Repository access --------------------------------------------------------------------

pub(super) struct ReadTarget {
    pub repo: Repository,
    pub known: Option<String>,
    pub others: Vec<(String, Uuid)>,
}

pub(super) async fn read_target(st: &AppState, id: Uuid) -> Result<ReadTarget, ApiError> {
    let cur = st.config().current();
    let repo = cur
        .file
        .repositories
        .iter()
        .find(|r| r.id == id)
        .cloned()
        .ok_or_else(|| ApiError::not_found("repository"))?;
    let identities = st.store().identities().await?;
    let (known, others) = identity_context(&identities, &cur.file, &repo);
    Ok(ReadTarget {
        repo,
        known,
        others,
    })
}

/// A cached, current handle (blocking).
fn handle(st: &AppState, t: &ReadTarget) -> Result<Arc<IndexedRepo>, OpenError> {
    let key = serde_json::to_string(&t.repo).expect("repository serializes");
    st.read_cache().get(t.repo.id, &key, || {
        let spec = secret::repo_spec(&t.repo, None).map_err(|(field, status)| {
            OpenError::Job(JobFailure::new(
                category::SECRET_UNAVAILABLE,
                format!("{field}: {status}"),
            ))
        })?;
        let repo = engine::open(&spec, &OpContext::default())?;
        check_identity(t.known.as_deref(), &t.others, &repo.info()).map_err(OpenError::Job)?;
        Ok(repo.indexed()?)
    })
}

/// Runs `f` with a repository handle on a dedicated thread under a browse lease.
async fn browse<T: Send + 'static>(
    st: &AppState,
    id: Uuid,
    f: impl FnOnce(&IndexedRepo) -> Result<T, EngineError> + Send + 'static,
) -> Result<T, ApiError> {
    let target = read_target(st, id).await?;
    let lease = st.scheduler().acquire_read(id, ReadKind::Browse).await?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let st2 = st.clone();
    std::thread::Builder::new()
        .name("repo-browse".into())
        .spawn(move || {
            let _lease = lease;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                match handle(&st2, &target) {
                    Ok(h) => f(&h).map_err(|e| open_error(id, OpenError::Engine(e))),
                    Err(e) => Err(open_error(id, e)),
                }
            }))
            .unwrap_or_else(|_| Err(ApiError::internal()));
            let _ = tx.send(r);
        })
        .map_err(|_| ApiError::internal())?;
    rx.await.map_err(|_| ApiError::internal())?
}

// ---- Views ------------------------------------------------------------------------------

#[derive(Debug, Serialize, ToSchema)]
pub struct SnapshotTotals {
    pub files: u64,
    pub dirs: u64,
    /// Logical bytes of the files in the snapshot.
    pub bytes: u64,
    pub backup_start: String,
    pub backup_end: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SnapshotView {
    /// Full snapshot id (64 hex characters). Only meaningful within its repository.
    pub id: String,
    pub repository_id: Uuid,
    pub time: String,
    pub hostname: String,
    pub paths: Vec<String>,
    pub tags: Vec<String>,
    /// Source that made the snapshot (reserved source tag); absent for external snapshots.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<Uuid>,
    /// The tagged source is configured here. External and orphaned snapshots are browsable
    /// and restorable but never pruned automatically.
    pub managed: bool,
    /// Source items could not be read while backing up: the snapshot is incomplete.
    pub incomplete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_errors: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<SnapshotTotals>,
}

fn view(repo: Uuid, s: SnapshotInfo, configured: &[Uuid]) -> SnapshotView {
    let source_id = s.source_id.as_deref().and_then(|x| x.parse().ok());
    SnapshotView {
        repository_id: repo,
        time: crate::store::ts(s.time),
        managed: source_id.is_some_and(|id| configured.contains(&id)),
        incomplete: s.item_errors.unwrap_or(0) > 0,
        source_id,
        run_id: s.run_id.as_deref().and_then(|x| x.parse().ok()),
        item_errors: s.item_errors,
        summary: s.summary.map(|t| SnapshotTotals {
            files: t.files,
            dirs: t.dirs,
            bytes: t.bytes,
            backup_start: crate::store::ts(t.backup_start),
            backup_end: crate::store::ts(t.backup_end),
        }),
        id: s.id,
        hostname: s.hostname,
        paths: s.paths,
        tags: s.tags,
    }
}

fn configured_sources(st: &AppState) -> Vec<Uuid> {
    st.config()
        .current()
        .file
        .sources
        .iter()
        .map(|s| s.id)
        .collect()
}

fn check_snapshot_id(id: &str) -> Result<(), ApiError> {
    if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_snapshot_id",
            "snapshot ids are full 64-character hex ids",
        ))
    }
}

fn bad_path(msg: String) -> ApiError {
    ApiError::new(StatusCode::BAD_REQUEST, "invalid_snapshot_path", msg)
}

// ---- Snapshot lists -----------------------------------------------------------------------

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SnapshotQuery {
    /// Only snapshots of this source.
    pub source_id: Option<Uuid>,
    /// Maximum number of items (1–500, default 100), newest first.
    pub limit: Option<u32>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<String>,
}

/// Newest-first page after `cursor` (the id of the last item of the previous page).
fn page_of(
    mut snaps: Vec<SnapshotInfo>,
    cursor: Option<&str>,
    limit: usize,
) -> Result<(Vec<SnapshotInfo>, Option<String>), ApiError> {
    snaps.reverse();
    let start = match cursor {
        None => 0,
        Some(c) => {
            snaps.iter().position(|s| s.id == c).ok_or_else(|| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "invalid_cursor",
                    "the cursor snapshot no longer exists; start again",
                )
            })? + 1
        }
    };
    let rest: Vec<SnapshotInfo> = snaps.into_iter().skip(start).collect();
    let more = rest.len() > limit;
    let items: Vec<SnapshotInfo> = rest.into_iter().take(limit).collect();
    let next = more.then(|| items.last().map(|s| s.id.clone())).flatten();
    Ok((items, next))
}

/// All snapshots of a repository, including external ones, newest first. Read from the
/// repository (the repository is authoritative; nothing is cached in the database).
#[utoipa::path(get, path = "/repositories/{id}/snapshots", tag = "snapshots",
    params(("id" = Uuid, Path), SnapshotQuery),
    responses((status = 200, body = Page<SnapshotView>), (status = 404, body = Problem),
        (status = 409, body = Problem, description = "Repository busy or identity refused"),
        (status = 502, body = Problem, description = "Repository unavailable")))]
pub async fn list(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
    Query(q): Query<SnapshotQuery>,
) -> Result<Json<Page<SnapshotView>>, ApiError> {
    let limit = q.limit.unwrap_or(100).clamp(1, 500) as usize;
    let mut snaps = browse(&st, id, |h| h.snapshots()).await?;
    if let Some(src) = q.source_id {
        let src = src.to_string();
        snaps.retain(|s| s.source_id.as_deref() == Some(&src));
    }
    let (items, next) = page_of(snaps, q.cursor.as_deref(), limit)?;
    let configured = configured_sources(&st);
    Ok(Json(Page {
        items: items
            .into_iter()
            .map(|s| view(id, s, &configured))
            .collect(),
        next_cursor: next,
    }))
}

/// Snapshot metadata.
#[utoipa::path(get, path = "/repositories/{id}/snapshots/{snapshot_id}", tag = "snapshots",
    params(("id" = Uuid, Path), ("snapshot_id" = String, Path, description = "Full snapshot id")),
    responses((status = 200, body = SnapshotView), (status = 404, body = Problem),
        (status = 502, body = Problem)))]
pub async fn get(
    State(st): State<AppState>,
    ApiPath((id, snapshot)): ApiPath<(Uuid, String)>,
) -> Result<Json<SnapshotView>, ApiError> {
    check_snapshot_id(&snapshot)?;
    let s = browse(&st, id, move |h| h.snapshot_info(&snapshot)).await?;
    Ok(Json(view(id, s, &configured_sources(&st))))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SourceSnapshotQuery {
    /// Only this destination repository.
    pub repository_id: Option<Uuid>,
    /// Newest snapshots per repository (1–500, default 50).
    pub limit: Option<u32>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RepositorySnapshots {
    pub repository_id: Uuid,
    /// Newest first.
    pub snapshots: Vec<SnapshotView>,
    /// Snapshots of this source in the repository (`snapshots` may be truncated).
    pub total: usize,
    /// The repository could not be read; other repositories are still listed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<Problem>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SourceSnapshots {
    pub source_id: Uuid,
    /// One entry per destination repository. Snapshot ids differ between repositories.
    pub repositories: Vec<RepositorySnapshots>,
}

/// Snapshots of a source, grouped by destination repository. A repository that cannot be
/// read reports an error without hiding the others.
#[utoipa::path(get, path = "/sources/{id}/snapshots", tag = "snapshots",
    params(("id" = Uuid, Path), SourceSnapshotQuery),
    responses((status = 200, body = SourceSnapshots), (status = 404, body = Problem)))]
pub async fn list_for_source(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
    Query(q): Query<SourceSnapshotQuery>,
) -> Result<Json<SourceSnapshots>, ApiError> {
    let limit = q.limit.unwrap_or(50).clamp(1, 500) as usize;
    let cur = st.config().current();
    let source = cur
        .file
        .sources
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| ApiError::not_found("source"))?;
    let repos: Vec<Uuid> = source
        .destinations
        .iter()
        .map(|d| d.repository_id)
        .filter(|r| q.repository_id.is_none_or(|x| x == *r))
        .collect();
    if let Some(r) = q.repository_id
        && repos.is_empty()
    {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("repository {r} is not a destination of this source"),
        ));
    }
    let configured = configured_sources(&st);
    let tag = id.to_string();
    let mut out = Vec::with_capacity(repos.len());
    for repo in repos {
        let tag = tag.clone();
        let r = browse(&st, repo, move |h| {
            let mut v = h.snapshots()?;
            v.retain(|s| s.source_id.as_deref() == Some(&tag));
            Ok(v)
        })
        .await;
        out.push(match r {
            Ok(snaps) => {
                let total = snaps.len();
                RepositorySnapshots {
                    repository_id: repo,
                    snapshots: snaps
                        .into_iter()
                        .rev()
                        .take(limit)
                        .map(|s| view(repo, s, &configured))
                        .collect(),
                    total,
                    error: None,
                }
            }
            Err(e) => RepositorySnapshots {
                repository_id: repo,
                snapshots: vec![],
                total: 0,
                error: Some(e.problem()),
            },
        });
    }
    Ok(Json(SourceSnapshots {
        source_id: id,
        repositories: out,
    }))
}

// ---- Tree -------------------------------------------------------------------------------

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PathQuery {
    /// Path inside the snapshot (UTF-8), e.g. `/data/apps`. Default `/`.
    pub path: Option<String>,
    /// Lossless path token from a tree entry (use for names that are not UTF-8).
    pub token: Option<String>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct TreeQuery {
    /// Path inside the snapshot (UTF-8), e.g. `/data/apps`. Default `/`.
    pub path: Option<String>,
    /// Lossless path token from a tree entry (use for names that are not UTF-8).
    pub token: Option<String>,
    /// Maximum entries (1–1000, default 200).
    pub limit: Option<u32>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EntryType {
    File,
    Dir,
    Symlink,
    /// Device, FIFO or socket.
    Other,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TreeEntry {
    /// File name for display (invalid UTF-8 replaced by U+FFFD; escape before rendering).
    pub name: String,
    #[serde(flatten)]
    pub path: SnapshotPath,
    #[serde(rename = "type")]
    pub kind: EntryType,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mtime: Option<String>,
    /// Unix permission bits including setuid/setgid/sticky (`0o7777`), as a number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    /// A directory with a listable subtree.
    pub has_children: bool,
    /// Symlink target as stored (never followed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link_target: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TreeListing {
    pub snapshot_id: String,
    pub directory: SnapshotPath,
    /// Sorted by raw name bytes.
    pub entries: Vec<TreeEntry>,
    /// Pass as `cursor` for the next page; absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// Immediate children of a directory in a snapshot, paginated. Paths address the snapshot
/// only; the host filesystem is never touched.
#[utoipa::path(get, path = "/repositories/{id}/snapshots/{snapshot_id}/tree", tag = "snapshots",
    params(("id" = Uuid, Path), ("snapshot_id" = String, Path), TreeQuery),
    responses((status = 200, body = TreeListing), (status = 400, body = Problem),
        (status = 404, body = Problem),
        (status = 422, body = Problem, description = "Not a directory")))]
pub async fn tree(
    State(st): State<AppState>,
    ApiPath((id, snapshot)): ApiPath<(Uuid, String)>,
    Query(q): Query<TreeQuery>,
) -> Result<Json<TreeListing>, ApiError> {
    check_snapshot_id(&snapshot)?;
    let dir = recovery::parse_path(q.path.as_deref(), q.token.as_deref()).map_err(bad_path)?;
    let after: Option<Vec<u8>> = match &q.cursor {
        None => None,
        Some(c) => Some(
            base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, c).map_err(
                |_| ApiError::new(StatusCode::BAD_REQUEST, "invalid_cursor", "bad cursor"),
            )?,
        ),
    };
    let limit = q.limit.unwrap_or(200).clamp(1, 1000) as usize;
    let (sid, d) = (snapshot.clone(), dir.clone());
    let entries = browse(&st, id, move |h| {
        h.list_dir(&sid, &d).map_err(|e| match e.category {
            ErrorCategory::UnsupportedNode => {
                EngineError::new(ErrorCategory::UnsupportedNode, "not a directory")
            }
            _ => e,
        })
    })
    .await?;
    let mut rest = entries
        .into_iter()
        .filter(|e| {
            after
                .as_ref()
                .is_none_or(|a| e.name.as_bytes() > a.as_slice())
        })
        .peekable();
    let mut out = Vec::new();
    while out.len() < limit {
        let Some(e) = rest.next() else { break };
        out.push(TreeEntry {
            name: e.name.to_string_lossy().into_owned(),
            path: SnapshotPath::new(&dir.join(&e.name)),
            kind: match e.kind {
                EntryKind::File => EntryType::File,
                EntryKind::Dir => EntryType::Dir,
                EntryKind::Symlink => EntryType::Symlink,
                EntryKind::Other => EntryType::Other,
            },
            size: e.size,
            mtime: e.mtime.map(crate::store::ts),
            mode: e.mode,
            has_children: e.has_children,
            link_target: e.link_target.map(|t| t.to_string_lossy().into_owned()),
        });
    }
    let next_cursor = rest.peek().is_some().then(|| {
        let last = out.last().expect("limit >= 1");
        let name = Path::new(&last.path.raw().unwrap_or_default())
            .file_name()
            .map(|n| n.as_bytes().to_vec())
            .unwrap_or_default();
        base64::Engine::encode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, name)
    });
    Ok(Json(TreeListing {
        snapshot_id: snapshot,
        directory: SnapshotPath::new(&dir),
        entries: out,
        next_cursor,
    }))
}

// ---- Download ---------------------------------------------------------------------------

/// `Content-Disposition: attachment` with an ASCII fallback and the exact UTF-8 name.
fn content_disposition(name: &OsStr) -> HeaderValue {
    let lossy = name.to_string_lossy();
    let ascii: String = lossy
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " ._-+()[]".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let ascii = if ascii.trim().is_empty() {
        "download".to_string()
    } else {
        ascii
    };
    let mut v = format!("attachment; filename=\"{ascii}\"");
    if let Some(utf8) = name.to_str() {
        let enc: String = utf8
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        v.push_str(&format!("; filename*=UTF-8''{enc}"));
    }
    HeaderValue::from_str(&v).unwrap_or(HeaderValue::from_static("attachment"))
}

/// Writes into the response body channel; blocks while the client is slow (backpressure).
struct BodyWriter(tokio::sync::mpsc::Sender<Result<Bytes, std::io::Error>>);

impl Write for BodyWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .blocking_send(Ok(Bytes::copy_from_slice(buf)))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "client went away"))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Download a regular file from a snapshot. Streams in bounded chunks with backpressure
/// (no buffering of the whole file); symlinks are not followed. If reading fails after the
/// headers were sent, the connection is closed before `Content-Length` bytes: the download is
/// incomplete and never looks successful.
#[utoipa::path(get, path = "/repositories/{id}/snapshots/{snapshot_id}/file", tag = "snapshots",
    params(("id" = Uuid, Path), ("snapshot_id" = String, Path), PathQuery),
    responses(
        (status = 200, content_type = "application/octet-stream", description = "File content",
            headers(("Content-Disposition" = String), ("Content-Length" = u64))),
        (status = 400, body = Problem), (status = 404, body = Problem),
        (status = 422, body = Problem, description = "Not a regular file"),
        (status = 503, body = Problem, description = "Too many downloads")))]
pub async fn file(
    State(st): State<AppState>,
    ApiPath((id, snapshot)): ApiPath<(Uuid, String)>,
    Query(q): Query<PathQuery>,
) -> Result<Response, ApiError> {
    check_snapshot_id(&snapshot)?;
    let path = recovery::parse_path(q.path.as_deref(), q.token.as_deref()).map_err(bad_path)?;
    let target = read_target(&st, id).await?;
    let lease = st.scheduler().acquire_read(id, ReadKind::Download).await?;
    let (meta_tx, meta_rx) = tokio::sync::oneshot::channel();
    let (body_tx, body_rx) = tokio::sync::mpsc::channel(DOWNLOAD_QUEUE);
    let cancel = CancelToken::new();
    // Ends the stream when the service stops (graceful shutdown waits for responses).
    let mut stopping = st.stopping();
    let (watch_cancel, watch_tx) = (cancel.clone(), body_tx.clone());
    tokio::spawn(async move {
        tokio::select! {
            _ = async { let _ = stopping.wait_for(|s| *s).await; } => watch_cancel.cancel(),
            _ = watch_tx.closed() => {}
        }
    });
    let st2 = st.clone();
    std::thread::Builder::new()
        .name("repo-download".into())
        .spawn(move || {
            let _lease = lease;
            let h = match handle(&st2, &target) {
                Ok(h) => h,
                Err(e) => {
                    let _ = meta_tx.send(Err(open_error(id, e)));
                    return;
                }
            };
            let f = match h.file(&snapshot, &path) {
                Ok(f) => f,
                Err(e) => {
                    let _ = meta_tx.send(Err((id, e).into()));
                    return;
                }
            };
            if meta_tx.send(Ok((f.name.clone(), f.size))).is_err() {
                return;
            }
            let mut w = BodyWriter(body_tx.clone());
            match h.stream_file(&f, &mut w, DOWNLOAD_CHUNK, &cancel) {
                Ok(n) => tracing::info!(repository = %id, snapshot = %snapshot, bytes = n,
                    "download finished"),
                Err(e) => {
                    tracing::warn!(repository = %id, snapshot = %snapshot,
                        category = crate::ops::engine_category(e.category), error = %e.message,
                        "download failed; the response was cut short");
                    let _ = body_tx.blocking_send(Err(std::io::Error::other("download failed")));
                }
            }
        })
        .map_err(|_| ApiError::internal())?;
    let (name, size) = meta_rx.await.map_err(|_| ApiError::internal())??;
    let stream = tokio_stream::wrappers::ReceiverStream::new(body_rx);
    let mut res = Body::from_stream(stream).into_response();
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
    h.insert(header::CONTENT_DISPOSITION, content_disposition(&name));
    Ok(res)
}

// ---- Restore ------------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RestoreRequest {
    /// Snapshot paths to restore (UTF-8). Default: the whole snapshot (`/`).
    #[serde(default)]
    pub paths: Vec<String>,
    /// Snapshot paths as lossless tokens from tree entries (for names that are not UTF-8).
    #[serde(default)]
    pub tokens: Vec<String>,
    /// Directory below the restore root, e.g. `incident-42/app`. Default: a new directory
    /// named after the time and snapshot. Each snapshot path keeps its full path below it.
    pub target: Option<String>,
    #[serde(default)]
    pub conflict: ConflictMode,
}

struct ValidRestore {
    paths: Vec<PathBuf>,
    target: PathBuf,
    root: PathBuf,
}

fn validate_restore(
    st: &AppState,
    snapshot: &str,
    r: &RestoreRequest,
) -> Result<ValidRestore, ApiError> {
    check_snapshot_id(snapshot)?;
    let root = st
        .config()
        .restore_root()
        .map(Path::to_path_buf)
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::CONFLICT,
                "restore_disabled",
                "no restore root is configured (--restore-root / [server] restore_root)",
            )
        })?;
    let mut issues = Vec::new();
    let mut paths = Vec::new();
    for (i, p) in r.paths.iter().enumerate() {
        match recovery::normalize(Path::new(p)) {
            Ok(p) => paths.push(p),
            Err(m) => issues.push((format!("paths[{i}]"), m)),
        }
    }
    for (i, t) in r.tokens.iter().enumerate() {
        match recovery::decode_token(t) {
            Ok(p) => paths.push(p),
            Err(m) => issues.push((format!("tokens[{i}]"), m)),
        }
    }
    if paths.len() > MAX_RESTORE_PATHS {
        issues.push(("paths".into(), format!("at most {MAX_RESTORE_PATHS} paths")));
    }
    if paths.is_empty() {
        paths.push(PathBuf::from("/"));
    }
    for (i, a) in paths.iter().enumerate() {
        if paths[i + 1..]
            .iter()
            .any(|b| a.starts_with(b) || b.starts_with(a))
        {
            issues.push((
                "paths".into(),
                "selected paths overlap; select each path once".into(),
            ));
            break;
        }
    }
    let target = match recovery::resolve_target(
        &root,
        r.target.as_deref(),
        snapshot,
        jiff::Timestamp::now(),
    ) {
        Ok(t) => Some(t),
        Err(m) => {
            issues.push(("target".into(), m));
            None
        }
    };
    if !issues.is_empty() {
        return Err(ApiError {
            errors: issues
                .into_iter()
                .map(|(field, message)| crate::domain::Issue { field, message })
                .collect(),
            ..ApiError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation_failed",
                "the request is invalid",
            )
        });
    }
    Ok(ValidRestore {
        paths,
        target: target.expect("no issues"),
        root,
    })
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RestorePreview {
    pub snapshot_id: String,
    pub paths: Vec<SnapshotPath>,
    /// Absolute target directory.
    pub target: String,
    /// Target relative to the restore root: send it as `target` to restore into exactly
    /// this directory.
    pub target_relative: String,
    pub conflict: ConflictMode,
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    /// Devices, FIFOs and sockets: skipped.
    pub special_skipped: u64,
    /// Bytes to write at most.
    pub bytes: u64,
    pub target_exists: bool,
    pub target_nonempty: bool,
    /// Entries already present at their restore path (overwritten if they differ).
    pub existing: u64,
    pub symlink_conflicts: u64,
    pub type_conflicts: u64,
    /// Free space on the target's filesystem.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_bytes: Option<u64>,
    /// Whether `POST .../restore` with the same request would be accepted to run.
    pub can_restore: bool,
    /// Reasons it cannot (conflicts, space).
    pub problems: Vec<String>,
}

/// Free bytes available to unprivileged users on the filesystem holding `p` (or its nearest
/// existing ancestor).
fn free_bytes(p: &Path) -> Option<u64> {
    let mut cur = p;
    loop {
        if let Ok(s) = nix::sys::statvfs::statvfs(cur) {
            // statvfs field widths are platform-specific (`fsblkcnt_t` is u32 on macOS, u64 on
            // Linux), so widen explicitly; the conversions are no-ops on Linux.
            #[allow(clippy::useless_conversion)]
            let (avail, frag) = (
                u64::from(s.blocks_available()),
                u64::from(s.fragment_size()),
            );
            return avail.checked_mul(frag);
        }
        cur = cur.parent()?;
    }
}

/// Check a restore without writing: unsafe snapshot entries, conflicts with what the target
/// already holds (existing files, symlinks in the way, type mismatches) and free space.
#[utoipa::path(post, path = "/repositories/{id}/snapshots/{snapshot_id}/restore/preview",
    tag = "snapshots", params(("id" = Uuid, Path), ("snapshot_id" = String, Path)),
    request_body = RestoreRequest,
    responses((status = 200, body = RestorePreview), (status = 404, body = Problem),
        (status = 409, body = Problem, description = "Restores disabled or repository busy"),
        (status = 422, body = Problem)))]
pub async fn restore_preview(
    State(st): State<AppState>,
    ApiPath((id, snapshot)): ApiPath<(Uuid, String)>,
    super::ApiJson(req): super::ApiJson<RestoreRequest>,
) -> Result<Json<RestorePreview>, ApiError> {
    let v = validate_restore(&st, &snapshot, &req)?;
    let (sid, paths, target, root) = (
        snapshot.clone(),
        v.paths.clone(),
        v.target.clone(),
        v.root.clone(),
    );
    let insp = browse(&st, id, move |h| {
        // The restore refuses symlinks on the way to its target; so does the preview,
        // before looking at anything through one.
        crate::scheduler::prepare_target_check(&root, &target)?;
        h.inspect_restore(&sid, &paths, &target)
    })
    .await?;
    let free = free_bytes(&v.target);
    let mut problems: Vec<String> = insp.refusal(req.conflict.into()).into_iter().collect();
    if let Some(f) = free
        && insp.bytes > f
    {
        problems.push(format!(
            "not enough free space: {} bytes needed, {f} available",
            insp.bytes
        ));
    }
    Ok(Json(RestorePreview {
        snapshot_id: snapshot,
        paths: v.paths.iter().map(|p| SnapshotPath::new(p)).collect(),
        target: v.target.to_string_lossy().into_owned(),
        target_relative: v
            .target
            .strip_prefix(&v.root)
            .unwrap_or(&v.target)
            .to_string_lossy()
            .into_owned(),
        conflict: req.conflict,
        files: insp.files,
        dirs: insp.dirs,
        symlinks: insp.symlinks,
        special_skipped: insp.special_skipped,
        bytes: insp.bytes,
        target_exists: insp.target_exists,
        target_nonempty: insp.target_nonempty,
        existing: insp.existing,
        symlink_conflicts: insp.symlink_conflicts,
        type_conflicts: insp.type_conflicts,
        free_bytes: free,
        can_restore: problems.is_empty(),
        problems,
    }))
}

/// Queue a restore into a directory below the restore root. The snapshot, paths and
/// conflicts are validated again when it runs; nothing is written if that fails. A restore
/// that fails, is cancelled or is interrupted part-way leaves partial output in the target
/// (reported in the operation); it is never retried automatically.
#[utoipa::path(post, path = "/repositories/{id}/snapshots/{snapshot_id}/restore",
    tag = "snapshots",
    params(("id" = Uuid, Path), ("snapshot_id" = String, Path),
        ("Idempotency-Key" = Option<String>, Header, description = "Repeats return the same operation")),
    request_body = RestoreRequest,
    responses((status = 202, body = Operation, headers(("Location" = String))),
        (status = 404, body = Problem),
        (status = 409, body = Problem, description = "Restores disabled"),
        (status = 422, body = Problem)))]
pub async fn restore(
    State(st): State<AppState>,
    ApiPath((id, snapshot)): ApiPath<(Uuid, String)>,
    headers: HeaderMap,
    super::ApiJson(req): super::ApiJson<RestoreRequest>,
) -> Result<(StatusCode, HeaderMap, Json<Operation>), ApiError> {
    if !st
        .config()
        .current()
        .file
        .repositories
        .iter()
        .any(|r| r.id == id)
    {
        return Err(ApiError::not_found("repository"));
    }
    let v = validate_restore(&st, &snapshot, &req)?;
    let target = v.target.to_str().map(str::to_string).ok_or_else(|| {
        ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
            "target must be UTF-8",
        )
    })?;
    let key = super::runs::idempotency_key(&headers)?;
    let params = OpParams {
        restore: Some(RestoreParams {
            snapshot_id: snapshot.clone(),
            paths: v.paths.iter().map(|p| SnapshotPath::new(p)).collect(),
            target: target.clone(),
            conflict: req.conflict,
        }),
        ..Default::default()
    };
    let (op_id, created) = st
        .scheduler()
        .enqueue_repository_op(OpKind::Restore, id, params, key)
        .await?;
    if created {
        st.audit(
            "repository.restore",
            ("repository", id),
            serde_json::json!({"operation": op_id, "snapshot": snapshot, "target": target,
                "paths": v.paths.len(), "conflict": req.conflict}),
        )
        .await;
    }
    let op = st
        .store()
        .operation(op_id)
        .await?
        .ok_or_else(ApiError::internal)?;
    let mut h = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&format!("/api/v1/operations/{op_id}")) {
        h.insert(header::LOCATION, v);
    }
    Ok((StatusCode::ACCEPTED, h, Json(op)))
}
