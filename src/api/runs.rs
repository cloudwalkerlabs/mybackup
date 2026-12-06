//! Runs, operations, repository init/check and the event stream.

use std::convert::Infallible;
use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::error::{ApiError, Problem};
use super::{ApiPath, Page, page};
use crate::domain::Issue;
use crate::ops::{OpKind, OpParams, OpState, Operation, Run};
use crate::scheduler::SchedulerError;
use crate::server::AppState;
use crate::store::{Enqueued, OpFilter};

const IDEMPOTENCY_HEADER: &str = "idempotency-key";
const MAX_IDEMPOTENCY_KEY: usize = 200;

impl From<SchedulerError> for ApiError {
    fn from(e: SchedulerError) -> Self {
        match e {
            SchedulerError::Store(e) => e.into(),
            SchedulerError::SourceNotFound => Self::not_found("source"),
            SchedulerError::RepositoryNotFound => Self::not_found("repository"),
            SchedulerError::SourceDisabled => {
                Self::new(StatusCode::CONFLICT, "source_disabled", e.to_string())
            }
            SchedulerError::NoDestinations => {
                Self::new(StatusCode::CONFLICT, "no_destinations", e.to_string())
            }
            SchedulerError::UnknownDestination(i) => Self {
                errors: vec![Issue {
                    field: format!("destinations[{i}]"),
                    message: "not an enabled destination of this source".into(),
                }],
                ..Self::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "validation_failed",
                    "the request is invalid",
                )
            },
            SchedulerError::ShuttingDown => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "shutting_down",
                e.to_string(),
            ),
            SchedulerError::MaintenanceBlocked(_) => {
                Self::new(StatusCode::CONFLICT, "maintenance_blocked", e.to_string())
            }
            SchedulerError::RepositoryShared => {
                Self::new(StatusCode::CONFLICT, "repository_shared", e.to_string())
            }
            SchedulerError::NothingRequested => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "nothing_requested",
                e.to_string(),
            ),
        }
    }
}

fn location(path: String) -> HeaderMap {
    let mut h = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&path) {
        h.insert(header::LOCATION, v);
    }
    h
}

/// Optional JSON body: empty means defaults.
pub(super) fn optional_body<T: serde::de::DeserializeOwned + Default>(
    b: &Bytes,
) -> Result<T, ApiError> {
    if b.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(b)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "invalid_body", e.to_string()))
}

/// The optional `Idempotency-Key` header.
pub fn idempotency_key(headers: &HeaderMap) -> Result<Option<String>, ApiError> {
    match headers.get(IDEMPOTENCY_HEADER) {
        None => Ok(None),
        Some(v) => match v.to_str() {
            Ok(k) if !k.trim().is_empty() && k.len() <= MAX_IDEMPOTENCY_KEY => {
                Ok(Some(k.trim().to_string()))
            }
            _ => Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_header",
                "Idempotency-Key must be 1-200 visible ASCII characters",
            )),
        },
    }
}

#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RunRequest {
    /// Repository ids of the destinations to back up; all enabled destinations when
    /// omitted. Use this to retry only the destinations that failed.
    #[serde(default)]
    pub destinations: Vec<Uuid>,
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    /// A new run was queued.
    Created,
    /// Merged into a queued run of this source that had not started yet.
    Coalesced,
    /// The `Idempotency-Key` matched an earlier request; nothing new was queued.
    Idempotent,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RunAccepted {
    pub disposition: Disposition,
    pub run: Run,
}

/// Trigger a backup of a source to all or selected destinations. Returns the run (possibly
/// an existing queued run it was merged into). Send `Idempotency-Key` to make retries of
/// this request safe.
#[utoipa::path(post, path = "/sources/{id}/runs", tag = "runs",
    params(("id" = Uuid, Path),
        ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen key; repeats return the same run")),
    request_body(content = RunRequest, description = "Optional"),
    responses((status = 202, body = RunAccepted, headers(("Location" = String))),
        (status = 404, body = Problem), (status = 409, body = Problem),
        (status = 422, body = Problem)))]
pub async fn trigger(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, HeaderMap, Json<RunAccepted>), ApiError> {
    let req: RunRequest = optional_body(&body)?;
    let key = idempotency_key(&headers)?;
    let accepted = st
        .scheduler()
        .enqueue_manual(id, &req.destinations, key.as_deref())
        .await?;
    if accepted.disposition != Enqueued::Idempotent {
        st.audit(
            "run.trigger",
            ("source", id),
            serde_json::json!({"run": accepted.run_id, "destinations": req.destinations}),
        )
        .await;
    }
    let run = st
        .store()
        .run(accepted.run_id)
        .await?
        .ok_or_else(ApiError::internal)?;
    Ok((
        StatusCode::ACCEPTED,
        location(format!("/api/v1/runs/{}", run.id)),
        Json(RunAccepted {
            disposition: match accepted.disposition {
                Enqueued::Created => Disposition::Created,
                Enqueued::Coalesced => Disposition::Coalesced,
                Enqueued::Idempotent => Disposition::Idempotent,
            },
            run,
        }),
    ))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PageQuery {
    /// Maximum number of items (1–200, default 50), newest first.
    pub limit: Option<u32>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<String>,
}

fn cursor(c: &Option<String>) -> Result<Option<i64>, ApiError> {
    c.as_deref()
        .map(|c| {
            c.parse::<i64>()
                .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid_cursor", "bad cursor"))
        })
        .transpose()
}

fn limit(l: Option<u32>) -> u32 {
    l.unwrap_or(50).clamp(1, 200)
}

/// Run history of a source with destination results, newest first.
#[utoipa::path(get, path = "/sources/{id}/runs", tag = "runs",
    params(("id" = Uuid, Path), PageQuery),
    responses((status = 200, body = Page<Run>), (status = 404, body = Problem)))]
pub async fn list(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
    Query(q): Query<PageQuery>,
) -> Result<Json<Page<Run>>, ApiError> {
    if !st
        .config()
        .current()
        .file
        .sources
        .iter()
        .any(|s| s.id == id)
    {
        return Err(ApiError::not_found("source"));
    }
    let limit = limit(q.limit);
    let runs = st.store().runs(id, cursor(&q.cursor)?, limit).await?;
    let next = (runs.len() as u32 == limit)
        .then(|| runs.last().map(|r| r.seq))
        .flatten();
    Ok(page(runs, next))
}

/// A run with its destination operations.
#[utoipa::path(get, path = "/runs/{id}", tag = "runs", params(("id" = Uuid, Path)),
    responses((status = 200, body = Run), (status = 404, body = Problem)))]
pub async fn get(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<Run>, ApiError> {
    st.store()
        .run(id)
        .await?
        .map(Json)
        .ok_or_else(|| ApiError::not_found("run"))
}

/// Request cancellation of every unfinished destination of a run. Running backups stop
/// cooperatively and never commit a partial snapshot; read the run for the actual outcome.
#[utoipa::path(post, path = "/runs/{id}/cancel", tag = "runs", params(("id" = Uuid, Path)),
    responses((status = 202, body = Run), (status = 404, body = Problem)))]
pub async fn cancel_run(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<(StatusCode, Json<Run>), ApiError> {
    if st.store().run(id).await?.is_none() {
        return Err(ApiError::not_found("run"));
    }
    st.scheduler().cancel_run(id).await?;
    st.audit("run.cancel", ("run", id), serde_json::json!({}))
        .await;
    let run = st.store().run(id).await?.ok_or_else(ApiError::internal)?;
    Ok((StatusCode::ACCEPTED, Json(run)))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct OperationQuery {
    pub state: Option<OpState>,
    pub kind: Option<OpKind>,
    pub repository_id: Option<Uuid>,
    pub source_id: Option<Uuid>,
    /// Maximum number of items (1–200, default 50), newest first.
    pub limit: Option<u32>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<String>,
}

/// Queue and history of operations, newest first.
#[utoipa::path(get, path = "/operations", tag = "operations", params(OperationQuery),
    responses((status = 200, body = Page<Operation>)))]
pub async fn list_operations(
    State(st): State<AppState>,
    Query(q): Query<OperationQuery>,
) -> Result<Json<Page<Operation>>, ApiError> {
    let limit = limit(q.limit);
    let ops = st
        .store()
        .operations(&OpFilter {
            state: q.state,
            kind: q.kind,
            repository_id: q.repository_id,
            source_id: q.source_id,
            before: cursor(&q.cursor)?,
            limit,
        })
        .await?;
    let next = (ops.len() as u32 == limit)
        .then(|| ops.last().map(|o| o.seq))
        .flatten();
    Ok(page(ops, next))
}

/// An operation with its progress and outcome.
#[utoipa::path(get, path = "/operations/{id}", tag = "operations", params(("id" = Uuid, Path)),
    responses((status = 200, body = Operation), (status = 404, body = Problem)))]
pub async fn get_operation(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<Operation>, ApiError> {
    st.store()
        .operation(id)
        .await?
        .map(Json)
        .ok_or_else(|| ApiError::not_found("operation"))
}

/// Request cancellation. A waiting operation is cancelled at once; a running one moves to
/// `cancel_requested` until it actually stops (it may still finish successfully).
#[utoipa::path(post, path = "/operations/{id}/cancel", tag = "operations",
    params(("id" = Uuid, Path)),
    responses((status = 202, body = Operation), (status = 404, body = Problem)))]
pub async fn cancel_operation(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<(StatusCode, Json<Operation>), ApiError> {
    if st.scheduler().cancel(id).await?.is_none() {
        return Err(ApiError::not_found("operation"));
    }
    st.audit("operation.cancel", ("operation", id), serde_json::json!({}))
        .await;
    let op = st
        .store()
        .operation(id)
        .await?
        .ok_or_else(ApiError::internal)?;
    Ok((StatusCode::ACCEPTED, Json(op)))
}

async fn queue_repository_op(
    st: &AppState,
    id: Uuid,
    kind: OpKind,
    params: OpParams,
) -> Result<(StatusCode, HeaderMap, Json<Operation>), ApiError> {
    let (op_id, created) = st
        .scheduler()
        .enqueue_repository_op(kind, id, params.clone(), None)
        .await?;
    if created {
        st.audit(
            &format!("repository.{}", kind.as_str()),
            ("repository", id),
            serde_json::json!({"operation": op_id, "params": params}),
        )
        .await;
    }
    let op = st
        .store()
        .operation(op_id)
        .await?
        .ok_or_else(ApiError::internal)?;
    Ok((
        StatusCode::ACCEPTED,
        location(format!("/api/v1/operations/{op_id}")),
        Json(op),
    ))
}

/// Create a new repository at the configured location. Never re-initializes: fails with
/// `already_initialized` if a repository exists there. Runs alone on the repository.
#[utoipa::path(post, path = "/repositories/{id}/init", tag = "repositories",
    params(("id" = Uuid, Path)),
    responses((status = 202, body = Operation, headers(("Location" = String))),
        (status = 404, body = Problem)))]
pub async fn init(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<(StatusCode, HeaderMap, Json<Operation>), ApiError> {
    queue_repository_op(&st, id, OpKind::Init, OpParams::default()).await
}

#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckRequest {
    /// Also read and verify all pack data (slow, downloads the whole repository).
    #[serde(default)]
    pub read_data: bool,
}

/// Queue an integrity check. Checks are serialized like maintenance: they wait for running
/// operations on the repository, and new ones wait for the check.
#[utoipa::path(post, path = "/repositories/{id}/checks", tag = "repositories",
    params(("id" = Uuid, Path)), request_body(content = CheckRequest, description = "Optional"),
    responses((status = 202, body = Operation, headers(("Location" = String))),
        (status = 404, body = Problem)))]
pub async fn check(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
    body: Bytes,
) -> Result<(StatusCode, HeaderMap, Json<Operation>), ApiError> {
    let req: CheckRequest = optional_body(&body)?;
    queue_repository_op(
        &st,
        id,
        OpKind::Check,
        OpParams {
            read_data: req.read_data,
            ..Default::default()
        },
    )
    .await
}

/// Server-sent events: `operation` (state changes, full operation), `run` (full run),
/// `progress` (`{operation_id, progress}` about once per second while running) and
/// `resync` (events were missed: refetch). Best effort; REST state is authoritative.
/// Backup progress events can include the source files currently being read.
#[utoipa::path(get, path = "/events", tag = "operations",
    responses((status = 200, content_type = "text/event-stream", description = "Event stream"),
        (status = 503, body = Problem, description = "Too many event streams")))]
pub async fn events(
    State(st): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let permit = st.event_slots().try_acquire_owned().map_err(|_| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "too_many_streams",
            "too many event streams are open",
        )
    })?;
    let mut rx = st.events().subscribe();
    let mut stopping = st.stopping();
    // A reconnecting client that missed anything is told to refetch.
    let missed = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|last| last < st.events().last_seq());
    let stream = async_stream(move |tx| async move {
        let _permit = permit;
        if missed && tx.send(resync()).await.is_err() {
            return;
        }
        loop {
            let ev = tokio::select! {
                r = rx.recv() => r,
                _ = stopping.wait_for(|s| *s) => return,
                _ = tx.closed() => return,
            };
            let out = match ev {
                Ok(e) => SseEvent::default()
                    .id(e.seq.to_string())
                    .event(e.kind)
                    .json_data(&e.data)
                    .unwrap_or_else(|_| resync()),
                Err(RecvError::Lagged(_)) => resync(),
                Err(RecvError::Closed) => return,
            };
            if tx.send(out).await.is_err() {
                return;
            }
        }
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

fn resync() -> SseEvent {
    SseEvent::default().event("resync").data("{}")
}

/// A stream fed by a producer task through a small channel (backpressure: the producer
/// waits when the client is slow; broadcast lag then turns into `resync`).
fn async_stream<F, Fut>(f: F) -> impl Stream<Item = Result<SseEvent, Infallible>>
where
    F: FnOnce(tokio::sync::mpsc::Sender<SseEvent>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    tokio::spawn(f(tx));
    futures_util::StreamExt::map(tokio_stream::wrappers::ReceiverStream::new(rx), Ok)
}
