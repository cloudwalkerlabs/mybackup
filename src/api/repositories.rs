//! Repositories. Removing configuration never deletes backup data; `backend` and
//! `location` are immutable through the API (register a new repository instead).

use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use super::error::{ApiError, Problem};
use super::{
    ApiJson, ApiPath, IfMatch, ItemList, config_headers, double_option, list, relative_to,
};
use crate::config::{ConfigError, ConfigFile};
use crate::domain::{self, BackendKind, Repository, S3Options, SecretRef};
use crate::engine::{self, ErrorCategory, OpContext};
use crate::secret::{self, SecretStatus};
use crate::server::AppState;
use crate::store::{self, RepositoryIdentity};

/// How long a connectivity test may take before the API gives up waiting.
const TEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewRepository {
    /// Generated when omitted.
    pub id: Option<Uuid>,
    pub name: String,
    pub backend: BackendKind,
    pub location: String,
    pub s3: Option<S3Options>,
    pub password: SecretRef,
    pub maintenance_cron: Option<String>,
    pub check_cron: Option<String>,
    /// Scheduled checks also read all pack data.
    #[serde(default)]
    pub check_read_data: bool,
    /// IANA time zone for the schedules; defaults to `UTC`.
    pub timezone: Option<String>,
    /// Defaults to `48h`.
    pub keep_delete: Option<String>,
    /// Other programs write to this repository: prune is refused.
    #[serde(default)]
    pub shared: bool,
}

/// Partial update. Absent fields are kept; `null` clears optional fields.
/// `backend` and `location` cannot be changed.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RepositoryPatch {
    pub name: Option<String>,
    pub password: Option<SecretRef>,
    pub s3_access_key_id: Option<String>,
    pub s3_secret_access_key: Option<SecretRef>,
    pub s3_region: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<String>, nullable)]
    pub maintenance_cron: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<String>, nullable)]
    pub check_cron: Option<Option<String>>,
    pub check_read_data: Option<bool>,
    pub timezone: Option<String>,
    pub keep_delete: Option<String>,
    pub shared: Option<bool>,
}

/// Whether each secret reference currently resolves. Values are never returned.
#[derive(Debug, Serialize, ToSchema)]
pub struct CredentialStatus {
    pub password: SecretStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub s3_secret_access_key: Option<SecretStatus>,
}

/// Identity observed by the last successful connectivity test.
#[derive(Debug, Serialize, ToSchema)]
pub struct IdentityView {
    /// Rustic/Restic repository id (full hex).
    pub repository_identity: String,
    pub verified_at: String,
    /// Other configured repositories that reported the same identity: either the same
    /// storage reached through another location, or a clone. Must be resolved.
    pub conflicts_with: Vec<Uuid>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct RepositoryView {
    #[serde(flatten)]
    pub repository: Repository,
    pub credentials: CredentialStatus,
    /// Sources with a destination in this repository.
    pub used_by: Vec<Uuid>,
    pub identity: Option<IdentityView>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TestError {
    /// Stable category: `secret_unavailable`, `credentials`, `not_initialized`,
    /// `invalid_config`, `backend`, `timeout`, `internal`.
    pub category: String,
    pub message: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct TestResult {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_identity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format_version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<TestError>,
    /// Other configured repositories with the same identity (see `IdentityView`).
    pub conflicts_with: Vec<Uuid>,
    pub duration_ms: u64,
}

fn find(file: &ConfigFile, id: Uuid) -> Result<usize, ConfigError> {
    file.repositories
        .iter()
        .position(|r| r.id == id)
        .ok_or(ConfigError::NotFound("repository"))
}

fn conflicts(
    ids: &[RepositoryIdentity],
    file: &ConfigFile,
    id: Uuid,
    engine_id: &str,
) -> Vec<Uuid> {
    ids.iter()
        .filter(|x| x.engine_repository_id == engine_id && x.repository_id != id.to_string())
        .filter_map(|x| x.repository_id.parse().ok())
        .filter(|other| file.repositories.iter().any(|r| r.id == *other))
        .collect()
}

fn view(file: &ConfigFile, r: &Repository, ids: &[RepositoryIdentity]) -> RepositoryView {
    let key = domain::location_key(r).ok();
    let identity = ids
        .iter()
        .find(|x| x.repository_id == r.id.to_string() && Some(&x.location_key) == key.as_ref())
        .map(|x| IdentityView {
            repository_identity: x.engine_repository_id.clone(),
            verified_at: x.verified_at.clone(),
            conflicts_with: conflicts(ids, file, r.id, &x.engine_repository_id),
        });
    RepositoryView {
        credentials: CredentialStatus {
            password: secret::status(&r.password),
            s3_secret_access_key: r.s3.as_ref().map(|s| secret::status(&s.secret_access_key)),
        },
        used_by: file
            .sources
            .iter()
            .filter(|s| s.destinations.iter().any(|d| d.repository_id == r.id))
            .map(|s| s.id)
            .collect(),
        identity,
        repository: r.clone(),
    }
}

/// List repositories with credential and identity status.
#[utoipa::path(get, path = "/repositories", tag = "repositories",
    responses((status = 200, body = ItemList<RepositoryView>)))]
pub async fn list_all(
    State(st): State<AppState>,
) -> Result<(HeaderMap, Json<ItemList<RepositoryView>>), ApiError> {
    let cur = st.config().current();
    let ids = st.store().identities().await?;
    let items = cur
        .file
        .repositories
        .iter()
        .map(|r| view(&cur.file, r, &ids))
        .collect();
    Ok((config_headers(&cur.revision, None), list(items)))
}

/// Register a repository (does not create or modify storage).
#[utoipa::path(post, path = "/repositories", tag = "repositories", request_body = NewRepository,
    responses((status = 201, body = RepositoryView), (status = 409, body = Problem),
        (status = 412, body = Problem), (status = 422, body = Problem)))]
pub async fn create(
    State(st): State<AppState>,
    if_match: IfMatch,
    ApiJson(b): ApiJson<NewRepository>,
) -> Result<(StatusCode, HeaderMap, Json<RepositoryView>), ApiError> {
    let repo = Repository {
        id: b.id.unwrap_or_else(Uuid::new_v4),
        name: b.name,
        backend: b.backend,
        location: b.location,
        s3: b.s3,
        password: b.password,
        maintenance_cron: b.maintenance_cron,
        check_cron: b.check_cron,
        keep_delete: b
            .keep_delete
            .unwrap_or_else(|| domain::DEFAULT_KEEP_DELETE.into()),
        maintenance_overlap: false,
        check_read_data: b.check_read_data,
        timezone: b.timezone.unwrap_or_else(|| "UTC".into()),
        shared: b.shared,
    };
    let prefix = format!(
        "repositories[{}]",
        st.config().current().file.repositories.len()
    );
    let r = repo.clone();
    let (active, ()) = st
        .config()
        .update(if_match.0.as_deref(), move |f| {
            if f.repositories.iter().any(|x| x.id == r.id) || f.sources.iter().any(|s| s.id == r.id)
            {
                return Err(ConfigError::Conflict {
                    code: "already_exists",
                    message: format!("id {} is already in use", r.id),
                });
            }
            f.repositories.push(r);
            Ok(())
        })
        .await
        .map_err(relative_to(prefix))?;
    st.config_changed(
        "repository.create",
        ("repository", repo.id),
        &active.revision,
        serde_json::json!({"name": repo.name, "backend": repo.backend}),
    )
    .await;
    let ids = st.store().identities().await?;
    Ok((
        StatusCode::CREATED,
        config_headers(
            &active.revision,
            Some(format!("/api/v1/repositories/{}", repo.id)),
        ),
        Json(view(&active.file, &repo, &ids)),
    ))
}

/// Get a repository.
#[utoipa::path(get, path = "/repositories/{id}", tag = "repositories",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = RepositoryView), (status = 404, body = Problem)))]
pub async fn get(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<(HeaderMap, Json<RepositoryView>), ApiError> {
    let cur = st.config().current();
    let i = find(&cur.file, id)?;
    let ids = st.store().identities().await?;
    Ok((
        config_headers(&cur.revision, None),
        Json(view(&cur.file, &cur.file.repositories[i], &ids)),
    ))
}

/// Update a repository's name, credential references, schedules, deletion grace or
/// sharing.
#[utoipa::path(patch, path = "/repositories/{id}", tag = "repositories",
    request_body = RepositoryPatch, params(("id" = Uuid, Path)),
    responses((status = 200, body = RepositoryView), (status = 404, body = Problem),
        (status = 412, body = Problem), (status = 422, body = Problem)))]
pub async fn update(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
    if_match: IfMatch,
    ApiJson(p): ApiJson<RepositoryPatch>,
) -> Result<(HeaderMap, Json<RepositoryView>), ApiError> {
    let prefix = format!("repositories[{}]", find(&st.config().current().file, id)?);
    let (active, repo) = st
        .config()
        .update(if_match.0.as_deref(), move |f| {
            let i = find(f, id)?;
            let r = &mut f.repositories[i];
            if let Some(v) = p.name {
                r.name = v;
            }
            if let Some(v) = p.password {
                r.password = v;
            }
            if p.s3_access_key_id.is_some()
                || p.s3_secret_access_key.is_some()
                || p.s3_region.is_some()
            {
                let Some(s3) = r.s3.as_mut() else {
                    return Err(ConfigError::Conflict {
                        code: "not_s3",
                        message: "s3_* fields only apply to S3 repositories".into(),
                    });
                };
                if let Some(v) = p.s3_access_key_id {
                    s3.access_key_id = v;
                }
                if let Some(v) = p.s3_secret_access_key {
                    s3.secret_access_key = v;
                }
                if let Some(v) = p.s3_region {
                    s3.region = v;
                }
            }
            if let Some(v) = p.maintenance_cron {
                r.maintenance_cron = v;
            }
            if let Some(v) = p.check_cron {
                r.check_cron = v;
            }
            if let Some(v) = p.check_read_data {
                r.check_read_data = v;
            }
            if let Some(v) = p.timezone {
                r.timezone = v;
            }
            if let Some(v) = p.keep_delete {
                r.keep_delete = v;
            }
            if let Some(v) = p.shared {
                r.shared = v;
            }
            Ok(r.clone())
        })
        .await
        .map_err(relative_to(prefix))?;
    st.config_changed(
        "repository.update",
        ("repository", id),
        &active.revision,
        serde_json::json!({"name": repo.name}),
    )
    .await;
    let ids = st.store().identities().await?;
    Ok((
        config_headers(&active.revision, None),
        Json(view(&active.file, &repo, &ids)),
    ))
}

/// Remove a repository from the configuration. Its stored backups are not touched.
/// Refused while any source still has a destination in it.
#[utoipa::path(delete, path = "/repositories/{id}", tag = "repositories",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = Problem), (status = 409, body = Problem)))]
pub async fn delete(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
    if_match: IfMatch,
) -> Result<(StatusCode, HeaderMap), ApiError> {
    let (active, name) = st
        .config()
        .update(if_match.0.as_deref(), move |f| {
            let i = find(f, id)?;
            let users: Vec<String> = f
                .sources
                .iter()
                .filter(|s| s.destinations.iter().any(|d| d.repository_id == id))
                .map(|s| s.name.clone())
                .collect();
            if !users.is_empty() {
                return Err(ConfigError::Conflict {
                    code: "repository_in_use",
                    message: format!(
                        "remove the destinations of these sources first: {}",
                        users.join(", ")
                    ),
                });
            }
            Ok(f.repositories.remove(i).name)
        })
        .await?;
    st.store().delete_identity(&id.to_string()).await?;
    st.config_changed(
        "repository.delete",
        ("repository", id),
        &active.revision,
        serde_json::json!({"name": name}),
    )
    .await;
    Ok((
        StatusCode::NO_CONTENT,
        config_headers(&active.revision, None),
    ))
}

/// Bounded, read-only connectivity and credential test: opens the repository and reports
/// its identity. Never creates or modifies anything.
#[utoipa::path(post, path = "/repositories/{id}/test", tag = "repositories",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = TestResult, description = "Test ran; see `ok`"),
        (status = 404, body = Problem)))]
pub async fn test(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<Json<TestResult>, ApiError> {
    let cur = st.config().current();
    let repo = cur.file.repositories[find(&cur.file, id)?].clone();
    let started = Instant::now();
    let fail = |category: &str, message: String| TestResult {
        ok: false,
        repository_identity: None,
        format_version: None,
        error: Some(TestError {
            category: category.into(),
            message,
        }),
        conflicts_with: vec![],
        duration_ms: started.elapsed().as_millis() as u64,
    };
    let spec = match secret::repo_spec(&repo, None) {
        Ok(s) => s,
        Err((field, status)) => {
            return Ok(Json(fail(
                "secret_unavailable",
                format!("{field}: {status}"),
            )));
        }
    };
    // Bounded: a fixed number of dedicated threads, never async runtime workers. The permit
    // moves into the thread and is only released when the engine call actually returns.
    let permit = st
        .repo_test_slots()
        .acquire_owned()
        .await
        .map_err(|_| ApiError::internal())?;
    let ctx = OpContext::default();
    let cancel = ctx.cancel.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("repo-test".into())
        .spawn(move || {
            let _permit = permit;
            let _ = tx.send(engine::open(&spec, &ctx).map(|o| o.info()));
        })
        .map_err(|_| ApiError::internal())?;
    let outcome = match tokio::time::timeout(TEST_TIMEOUT, rx).await {
        Err(_) => {
            cancel.cancel();
            let result = fail(
                "timeout",
                format!("no answer within {}s", TEST_TIMEOUT.as_secs()),
            );
            st.audit(
                "repository.test",
                ("repository", id),
                serde_json::json!({"ok": false, "category": "timeout"}),
            )
            .await;
            return Ok(Json(result));
        }
        Ok(Err(_)) => return Err(ApiError::internal()),
        Ok(Ok(o)) => o,
    };
    let result = match outcome {
        Ok(info) => {
            let location_key = domain::location_key(&repo).unwrap_or_default();
            st.store()
                .put_identity(&RepositoryIdentity {
                    repository_id: id.to_string(),
                    location_key,
                    engine_repository_id: info.repository_id.clone(),
                    format_version: info.format_version,
                    verified_at: store::now(),
                })
                .await?;
            let ids = st.store().identities().await?;
            TestResult {
                ok: true,
                conflicts_with: conflicts(
                    &ids,
                    &st.config().current().file,
                    id,
                    &info.repository_id,
                ),
                repository_identity: Some(info.repository_id),
                format_version: Some(info.format_version),
                error: None,
                duration_ms: started.elapsed().as_millis() as u64,
            }
        }
        Err(e) => {
            tracing::warn!(repository = %id, error = %e, "repository test failed");
            let (category, message) = describe(e.category);
            fail(category, message.into())
        }
    };
    // Connectivity evidence for repository health (a panic says nothing about storage).
    let evidence = match &result.error {
        None => Some(None),
        Some(e) if e.category == "internal" => None,
        Some(e) => Some(Some(e.category.clone())),
    };
    if let Some(category) = evidence {
        st.store()
            .record_repository_access(id, category.as_deref())
            .await?;
    }
    st.audit(
        "repository.test",
        ("repository", id),
        serde_json::json!({
            "ok": result.ok,
            "category": result.error.as_ref().map(|e| e.category.clone()),
        }),
    )
    .await;
    Ok(Json(result))
}

/// User-facing description of an engine failure. Raw backend errors go to the log only.
fn describe(c: ErrorCategory) -> (&'static str, &'static str) {
    match c {
        ErrorCategory::Credentials => ("credentials", "the repository password is wrong"),
        ErrorCategory::NotInitialized => (
            "not_initialized",
            "no repository exists at this location yet; initialize it first",
        ),
        ErrorCategory::InvalidConfig => (
            "invalid_config",
            "the storage backend rejected the configuration; see server logs",
        ),
        ErrorCategory::Panicked => ("internal", "internal engine error; see server logs"),
        _ => (
            "backend",
            "the storage backend could not be reached or failed; see server logs",
        ),
    }
}
