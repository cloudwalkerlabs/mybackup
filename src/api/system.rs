//! Server information, configuration reload and audit trail.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, OpenApi, ToSchema};

use super::error::{ApiError, Problem};
use super::{API_VERSION, ApiDoc, ItemList, config_headers, list};
use crate::config::AuthMode;
use crate::server::AppState;
use crate::store::{AuditEvent, RevisionOrigin};

#[derive(Debug, Serialize, ToSchema)]
pub struct Info {
    pub name: String,
    pub version: String,
    pub api_version: String,
    /// `insecure` means no authentication: the UI must show a prominent warning.
    pub auth_mode: AuthMode,
    /// When true, configuration changes through the API are refused.
    pub config_read_only: bool,
    pub config_revision: String,
    /// Directory restores are written below; absent when restores are disabled.
    pub restore_root: Option<String>,
}

/// Version, capabilities and modes.
#[utoipa::path(get, path = "/info", tag = "system", responses((status = 200, body = Info)))]
pub async fn info(State(st): State<AppState>) -> (HeaderMap, Json<Info>) {
    let cur = st.config().current();
    (
        config_headers(&cur.revision, None),
        Json(Info {
            name: env!("CARGO_PKG_NAME").into(),
            version: env!("CARGO_PKG_VERSION").into(),
            api_version: API_VERSION.into(),
            auth_mode: st.settings().auth.mode(),
            config_read_only: st.config().read_only(),
            config_revision: cur.revision.clone(),
            restore_root: st.config().restore_root().map(|p| p.display().to_string()),
        }),
    )
}

#[derive(Debug, Serialize, ToSchema)]
pub struct ReloadResult {
    pub revision: String,
    pub changed: bool,
    /// `[server]`/`[auth]` changes only take effect after a restart.
    pub restart_required: bool,
}

/// Re-read and validate the configuration file; keeps the active configuration on error.
#[utoipa::path(post, path = "/config/reload", tag = "system",
    responses((status = 200, body = ReloadResult), (status = 422, body = Problem)))]
pub async fn reload(
    State(st): State<AppState>,
) -> Result<(HeaderMap, Json<ReloadResult>), ApiError> {
    let out = st.reload(RevisionOrigin::Reload).await?;
    Ok((
        config_headers(&out.revision, None),
        Json(ReloadResult {
            revision: out.revision,
            changed: out.changed,
            restart_required: out.restart_required,
        }),
    ))
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AuditQuery {
    /// Maximum number of events (1–500, default 50), newest first.
    pub limit: Option<u32>,
}

/// Recent configuration changes and administrative actions, newest first.
#[utoipa::path(get, path = "/audit-events", tag = "system", params(AuditQuery),
    responses((status = 200, body = ItemList<AuditEvent>)))]
pub async fn audit_events(
    State(st): State<AppState>,
    Query(q): Query<AuditQuery>,
) -> Result<Json<ItemList<AuditEvent>>, ApiError> {
    let limit = q.limit.unwrap_or(50).clamp(1, 500);
    Ok(list(st.store().audit_events(limit).await?))
}

/// The OpenAPI document (JSON).
pub async fn openapi_json() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}
