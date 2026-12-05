//! Repository maintenance: retention/prune preview and queuing approved maintenance
//! (PLAN.md §6, §11).

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::ApiPath;
use super::error::{ApiError, Problem};
use super::runs::{idempotency_key, optional_body};
use super::snapshots::{OpenError, open_error, read_target};
use crate::domain::{self, Issue};
use crate::engine::{self, OpContext};
use crate::maintenance::{self, RetentionPlan};
use crate::ops::{ForgetParams, Operation, PruneResult, category};
use crate::scheduler::{JobFailure, ReadKind, check_identity};
use crate::secret;
use crate::server::AppState;

#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewRequest {
    /// Also estimate what prune would do (reads the whole index). Default `true`.
    #[serde(default)]
    pub prune: Option<bool>,
}

/// A condition worth reading before approving. `code` is stable.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Notice {
    /// `unmanaged_snapshots`, `no_policy`, `repository_shared`, `prune_estimate_before_forget`,
    /// `maintenance_blocked`.
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MaintenancePreview {
    pub repository_id: Uuid,
    pub generated_at: String,
    /// Configuration revision the plan was computed with.
    pub config_revision: String,
    #[serde(flatten)]
    pub retention: RetentionPlan,
    /// What prune would do on the repository as it is now (before forgetting anything).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prune: Option<PruneResult>,
    pub notices: Vec<Notice>,
    /// Forget/prune would be refused now (see `notices`).
    pub blocked: bool,
}

fn notice(code: &'static str, message: impl Into<String>) -> Notice {
    Notice {
        code,
        message: message.into(),
    }
}

/// Preview maintenance: per source, which snapshots the destination's retention policy keeps
/// (and why) or forgets, plus a prune estimate. Reads only; nothing is changed. Approve by
/// passing `forget` (the snapshot ids) to `POST /repositories/{id}/maintenance`.
#[utoipa::path(post, path = "/repositories/{id}/maintenance/preview", tag = "maintenance",
    params(("id" = Uuid, Path)), request_body(content = PreviewRequest, description = "Optional"),
    responses((status = 200, body = MaintenancePreview), (status = 404, body = Problem),
        (status = 409, body = Problem, description = "A check or maintenance runs or waits"),
        (status = 502, body = Problem)))]
pub async fn preview(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
    body: Bytes,
) -> Result<Json<MaintenancePreview>, ApiError> {
    let req: PreviewRequest = optional_body(&body)?;
    let with_prune = req.prune.unwrap_or(true);
    let cur = st.config().current();
    let target = read_target(&st, id).await?;
    let scopes = maintenance::scopes(&cur.file, id);
    let keep_delete = target.repo.keep_delete.clone();
    let grace = domain::parse_duration(&keep_delete).map_err(|_| ApiError::internal())?;
    let lease = st.scheduler().acquire_read(id, ReadKind::Browse).await?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    let repo = target.repo.clone();
    std::thread::Builder::new()
        .name("maint-preview".into())
        .spawn(move || {
            let _lease = lease;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let spec = secret::repo_spec(&target.repo, None).map_err(|(field, status)| {
                    OpenError::Job(JobFailure::new(
                        category::SECRET_UNAVAILABLE,
                        format!("{field}: {status}"),
                    ))
                })?;
                let open = engine::open(&spec, &OpContext::default())?;
                check_identity(target.known.as_deref(), &target.others, &open.info())
                    .map_err(OpenError::Job)?;
                let plan = maintenance::plan(&open, &scopes, Timestamp::now())?;
                let prune = if with_prune {
                    Some(open.prune_preview(std::time::Duration::from_secs(grace as u64))?)
                } else {
                    None
                };
                Ok::<_, OpenError>((plan, prune))
            }));
            let r = match r {
                Ok(Ok(v)) => Ok(v),
                Ok(Err(e)) => Err(open_error(id, e)),
                Err(_) => Err(ApiError::internal()),
            };
            let _ = tx.send(r);
        })
        .map_err(|_| ApiError::internal())?;
    let (plan, prune) = rx.await.map_err(|_| ApiError::internal())??;

    let mut notices = vec![];
    if plan.sources.iter().all(|s| !s.applied) {
        notices.push(notice(
            "no_policy",
            "no enabled destination uses this repository; nothing will be forgotten",
        ));
    }
    if plan.unmanaged > 0 {
        notices.push(notice(
            "unmanaged_snapshots",
            format!(
                "{} snapshot(s) are not covered by an enabled destination here (other programs, \
                 removed sources or disabled destinations); they are never forgotten",
                plan.unmanaged
            ),
        ));
    }
    if repo.shared {
        notices.push(notice(
            "repository_shared",
            "other programs write to this repository: prune is refused, forget is allowed",
        ));
    }
    if prune.is_some() && !plan.forget.is_empty() {
        notices.push(notice(
            "prune_estimate_before_forget",
            "the prune estimate does not include data freed by forgetting the selected snapshots",
        ));
    }
    let block = st.store().maintenance_blocked(id).await?;
    if let Some(b) = &block {
        notices.push(notice("maintenance_blocked", b.message));
    }
    Ok(Json(MaintenancePreview {
        repository_id: id,
        generated_at: crate::store::now(),
        config_revision: cur.revision.clone(),
        retention: plan,
        prune: prune.map(|s| PruneResult {
            packs_marked: s.packs_to_remove,
            packs_repacked: s.packs_to_repack,
            marked_packs_deleted: s.marked_packs_to_remove,
            marked_packs_recovered: s.marked_packs_to_recover,
            bytes_unreferenced: s.bytes_unreferenced,
            keep_delete,
        }),
        notices,
        blocked: block.is_some(),
    }))
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MaintenanceRequest {
    /// Snapshot ids approved for removal, usually `forget` of a preview. Only these are
    /// removed, and only if the policy still selects them when the forget runs. Omit (or
    /// send an empty list) to skip forget. Scheduled maintenance (`maintenance_cron`)
    /// applies the policy without approval.
    #[serde(default)]
    pub forget: Option<Vec<String>>,
    /// Prune after forgetting. Unused data is marked, and deleted by a later prune once
    /// older than `keep_delete`.
    #[serde(default)]
    pub prune: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct MaintenanceAccepted {
    /// The queued operations: `forget` first, then `prune`.
    pub operations: Vec<Operation>,
}

fn invalid(field: String, message: &str) -> ApiError {
    ApiError {
        errors: vec![Issue {
            field,
            message: message.into(),
        }],
        ..ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
            "the request is invalid",
        )
    }
}

/// Queue approved maintenance: a forget of the approved snapshots (revalidated against the
/// policy when it runs) and/or a prune. Both run alone on the repository: they wait for
/// running backups, restores and reads, and nothing new starts there while they wait.
/// Refused while a check must succeed first (`maintenance_blocked`) and, for prune, on
/// shared repositories (`repository_shared`).
#[utoipa::path(post, path = "/repositories/{id}/maintenance", tag = "maintenance",
    params(("id" = Uuid, Path),
        ("Idempotency-Key" = Option<String>, Header, description = "Client-chosen key; repeats return the same operations")),
    request_body = MaintenanceRequest,
    responses((status = 202, body = MaintenanceAccepted, headers(("Location" = String))),
        (status = 404, body = Problem), (status = 409, body = Problem),
        (status = 422, body = Problem)))]
pub async fn queue(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, HeaderMap, Json<MaintenanceAccepted>), ApiError> {
    let req: MaintenanceRequest = serde_json::from_slice(&body)
        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, "invalid_body", e.to_string()))?;
    let key = idempotency_key(&headers)?;
    if let Some(ids) = &req.forget {
        for (i, s) in ids.iter().enumerate() {
            if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(invalid(
                    format!("forget[{i}]"),
                    "must be a full 64-character snapshot id",
                ));
            }
        }
    }
    let approved = req.forget.clone().filter(|v| !v.is_empty()).map(|mut v| {
        v.iter_mut().for_each(|s| s.make_ascii_lowercase());
        v.sort();
        v.dedup();
        v
    });
    let queued = st
        .scheduler()
        .enqueue_maintenance(
            id,
            approved.map(|a| ForgetParams { approved: Some(a) }),
            req.prune,
            key,
        )
        .await?;
    let mut operations = vec![];
    for (op_id, _) in &queued {
        operations.push(
            st.store()
                .operation(*op_id)
                .await?
                .ok_or_else(ApiError::internal)?,
        );
    }
    if queued.iter().any(|(_, created)| *created) {
        st.audit(
            "repository.maintenance",
            ("repository", id),
            serde_json::json!({
                "operations": queued.iter().map(|(i, _)| i).collect::<Vec<_>>(),
                "forget": req.forget.as_ref().map(Vec::len),
                "prune": req.prune,
            }),
        )
        .await;
    }
    let mut h = HeaderMap::new();
    if let Some(first) = operations.first()
        && let Ok(v) = HeaderValue::from_str(&format!("/api/v1/operations/{}", first.id))
    {
        h.insert(header::LOCATION, v);
    }
    Ok((
        StatusCode::ACCEPTED,
        h,
        Json(MaintenanceAccepted { operations }),
    ))
}
