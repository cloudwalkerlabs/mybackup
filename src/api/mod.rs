//! `/api/v1` HTTP API: routing, extractors and the OpenAPI document (PLAN.md §6).

pub mod error;
mod health;
mod maintenance;
mod repositories;
mod runs;
mod snapshots;
mod sources;
mod system;

use axum::extract::{FromRequest, FromRequestParts, OptionalFromRequestParts};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi};

use crate::config::ConfigError;
use crate::server::AppState;
use error::{ApiError, etag};

pub const API_VERSION: &str = "v1";

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/info", get(system::info))
        .route("/config/reload", post(system::reload))
        .route("/audit-events", get(system::audit_events))
        .route("/openapi.json", get(system::openapi_json))
        .route("/sources", get(sources::list_all).post(sources::create))
        .route(
            "/sources/{id}",
            get(sources::get)
                .patch(sources::update)
                .delete(sources::delete),
        )
        .route(
            "/sources/{id}/destinations",
            get(sources::list_destinations).post(sources::add_destination),
        )
        .route(
            "/sources/{id}/destinations/{repository_id}",
            get(sources::get_destination)
                .patch(sources::update_destination)
                .delete(sources::remove_destination),
        )
        .route(
            "/repositories",
            get(repositories::list_all).post(repositories::create),
        )
        .route(
            "/repositories/{id}",
            get(repositories::get)
                .patch(repositories::update)
                .delete(repositories::delete),
        )
        .route("/repositories/{id}/test", post(repositories::test))
        .route("/repositories/{id}/init", post(runs::init))
        .route("/repositories/{id}/checks", post(runs::check))
        .route(
            "/repositories/{id}/maintenance/preview",
            post(maintenance::preview),
        )
        .route("/repositories/{id}/maintenance", post(maintenance::queue))
        .route("/repositories/{id}/health", get(health::repository))
        .route("/sources/{id}/runs", get(runs::list).post(runs::trigger))
        .route("/sources/{id}/health", get(health::source))
        .route(
            "/sources/{id}/destinations/{repository_id}/health",
            get(health::destination),
        )
        .route("/runs/{id}", get(runs::get))
        .route("/runs/{id}/cancel", post(runs::cancel_run))
        .route("/operations", get(runs::list_operations))
        .route("/operations/{id}", get(runs::get_operation))
        .route("/operations/{id}/cancel", post(runs::cancel_operation))
        .route("/events", get(runs::events))
        .route("/sources/{id}/snapshots", get(snapshots::list_for_source))
        .route("/repositories/{id}/snapshots", get(snapshots::list))
        .route(
            "/repositories/{id}/snapshots/{snapshot_id}",
            get(snapshots::get),
        )
        .route(
            "/repositories/{id}/snapshots/{snapshot_id}/tree",
            get(snapshots::tree),
        )
        .route(
            "/repositories/{id}/snapshots/{snapshot_id}/file",
            get(snapshots::file),
        )
        .route(
            "/repositories/{id}/snapshots/{snapshot_id}/restore/preview",
            post(snapshots::restore_preview),
        )
        .route(
            "/repositories/{id}/snapshots/{snapshot_id}/restore",
            post(snapshots::restore),
        )
        .route("/health", get(health::global))
}

/// JSON body extractor whose rejections are problem details.
#[derive(FromRequest)]
#[from_request(via(axum::Json), rejection(ApiError))]
pub struct ApiJson<T>(pub T);

/// Path extractor whose rejections are problem details.
#[derive(FromRequestParts)]
#[from_request(via(axum::extract::Path), rejection(ApiError))]
pub struct ApiPath<T>(pub T);

/// Optional `If-Match` precondition holding a configuration revision.
pub struct IfMatch(pub Option<String>);

impl<S: Send + Sync> FromRequestParts<S> for IfMatch {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let Some(v) = parts.headers.get(header::IF_MATCH) else {
            return Ok(Self(None));
        };
        let v = v
            .to_str()
            .map_err(|_| ApiError::new(StatusCode::BAD_REQUEST, "invalid_header", "bad If-Match"))?
            .trim();
        if v == "*" {
            return Ok(Self(None));
        }
        Ok(Self(Some(
            v.trim_start_matches("W/").trim_matches('"').to_string(),
        )))
    }
}

impl<S: Send + Sync> OptionalFromRequestParts<S> for IfMatch {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, s: &S) -> Result<Option<Self>, ApiError> {
        <Self as FromRequestParts<S>>::from_request_parts(parts, s)
            .await
            .map(Some)
    }
}

/// `ETag` (and optionally `Location`) headers for a config-backed response.
pub fn config_headers(revision: &str, location: Option<String>) -> HeaderMap {
    let mut h = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&etag(revision)) {
        h.insert(header::ETAG, v);
    }
    if let Some(loc) = location.and_then(|l| HeaderValue::from_str(&l).ok()) {
        h.insert(header::LOCATION, loc);
    }
    h
}

/// Makes validation issue paths relative to the object being edited, e.g.
/// `sources[3].paths[0]` → `paths[0]` when `prefix` is `sources[3]`.
pub fn relative_to(prefix: String) -> impl FnOnce(ConfigError) -> ApiError {
    move |e| {
        let mut e = e;
        if let ConfigError::Invalid(issues) = &mut e {
            let dotted = format!("{prefix}.");
            for i in issues.iter_mut() {
                if let Some(rest) = i.field.strip_prefix(&dotted) {
                    i.field = rest.to_string();
                }
            }
        }
        ApiError::from(e)
    }
}

/// A list response envelope (room for pagination cursors later).
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct ItemList<T: utoipa::ToSchema> {
    pub items: Vec<T>,
}

pub fn list<T: utoipa::ToSchema>(items: Vec<T>) -> Json<ItemList<T>> {
    Json(ItemList { items })
}

/// A page of a long list, newest first.
#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct Page<T: utoipa::ToSchema> {
    pub items: Vec<T>,
    /// Pass as `cursor` to get the next (older) page; absent on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

pub fn page<T: utoipa::ToSchema>(items: Vec<T>, next: Option<i64>) -> Json<Page<T>> {
    Json(Page {
        items,
        next_cursor: next.map(|n| n.to_string()),
    })
}

/// Deserializes a present-but-null field as `Some(None)` (clear), absent as `None` (keep).
pub fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    serde::Deserialize::deserialize(d).map(Some)
}

struct BasicAuth;

impl Modify for BasicAuth {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "basic",
            SecurityScheme::Http(HttpBuilder::new().scheme(HttpAuthScheme::Basic).build()),
        );
        unique_operation_ids(openapi);
    }
}

/// Operation ids default to handler names, which repeat across modules (`get`, `list`).
/// Repeated ones are qualified with the operation's tag so generated clients stay valid.
fn unique_operation_ids(openapi: &mut utoipa::openapi::OpenApi) {
    use utoipa::openapi::path::{Operation, PathItem};
    fn ops(item: &mut PathItem) -> impl Iterator<Item = &mut Operation> {
        [
            item.get.as_mut(),
            item.put.as_mut(),
            item.post.as_mut(),
            item.delete.as_mut(),
            item.patch.as_mut(),
        ]
        .into_iter()
        .flatten()
    }
    let mut seen = std::collections::HashMap::<String, usize>::new();
    for op in openapi.paths.paths.values_mut().flat_map(ops) {
        if let Some(id) = &op.operation_id {
            *seen.entry(id.clone()).or_default() += 1;
        }
    }
    for op in openapi.paths.paths.values_mut().flat_map(ops) {
        if let (Some(id), Some(tag)) = (&op.operation_id, op.tags.as_ref().and_then(|t| t.first()))
            && seen[id] > 1
        {
            op.operation_id = Some(format!("{tag}_{id}"));
        }
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "backup-manager API",
        version = "1",
        description = "Source-centric backup manager. All endpoints require HTTP Basic \
            authentication as user `admin` unless the server runs in insecure mode. \
            State-changing requests must send `X-Requested-By` (any value) and JSON bodies. \
            Errors are RFC 9457 problem details with a stable `code`."
    ),
    servers((url = "/api/v1")),
    security(("basic" = [])),
    modifiers(&BasicAuth),
    paths(
        system::info,
        system::reload,
        system::audit_events,
        sources::list_all,
        sources::create,
        sources::get,
        sources::update,
        sources::delete,
        sources::list_destinations,
        sources::add_destination,
        sources::get_destination,
        sources::update_destination,
        sources::remove_destination,
        repositories::list_all,
        repositories::create,
        repositories::get,
        repositories::update,
        repositories::delete,
        repositories::test,
        runs::init,
        runs::check,
        maintenance::preview,
        maintenance::queue,
        runs::trigger,
        runs::list,
        runs::get,
        runs::cancel_run,
        runs::list_operations,
        runs::get_operation,
        runs::cancel_operation,
        runs::events,
        snapshots::list_for_source,
        snapshots::list,
        snapshots::get,
        snapshots::tree,
        snapshots::file,
        snapshots::restore_preview,
        snapshots::restore,
        health::global,
        health::source,
        health::destination,
        health::repository,
    ),
    tags(
        (name = "sources", description = "Protected sources and their destinations"),
        (name = "repositories", description = "Backup repositories (storage)"),
        (name = "runs", description = "Backup runs: one source fanned out to its destinations"),
        (name = "operations", description = "Queued, running and finished operations; events"),
        (name = "snapshots", description = "Snapshots: browse, download files, restore"),
        (name = "maintenance", description = "Retention (forget) and prune: preview and approve"),
        (name = "health", description = "Protection and repository health"),
        (name = "system", description = "Server information and configuration"),
    )
)]
pub struct ApiDoc;

/// The OpenAPI document as YAML (checked in at `openapi/v1.yaml`).
pub fn openapi_yaml() -> String {
    ApiDoc::openapi().to_yaml().expect("OpenAPI serializes")
}
