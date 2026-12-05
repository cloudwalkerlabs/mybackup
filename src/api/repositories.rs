//! Repositories. Removing configuration never deletes backup data; `backend` and
//! `location` are immutable through the API (register a new repository instead).

use std::path::PathBuf;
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
use crate::domain::{self, BackendKind, Repository, RestOptions, S3Options, SecretRef};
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
    pub s3: Option<NewS3Options>,
    /// HTTP basic authentication for backend `rest`; omit for a server without it.
    pub rest: Option<NewRestOptions>,
    pub password: SecretInput,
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

/// S3 options of a new repository; the secret key may be given as a value.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewS3Options {
    /// Endpoint URL, e.g. `https://s3.eu-central-1.amazonaws.com`.
    pub endpoint: String,
    /// Defaults to `us-east-1`.
    pub region: Option<String>,
    pub access_key_id: String,
    pub secret_access_key: SecretInput,
}

/// REST server authentication of a new repository; the password may be given as a value.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewRestOptions {
    pub username: String,
    /// HTTP password (not the repository password).
    pub password: SecretInput,
}

/// A secret: a reference (`file` or `env`), or a `value` that the server stores in a
/// 0600 file under `<state dir>/secrets/` and references by path. Set exactly one.
/// Values are never returned or logged.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretInput {
    #[schema(value_type = Option<String>)]
    pub file: Option<PathBuf>,
    pub env: Option<String>,
    #[schema(format = Password)]
    pub value: Option<String>,
}

impl std::fmt::Debug for SecretInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretInput")
            .field("file", &self.file)
            .field("env", &self.env)
            .field("value", &self.value.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Directory (under the state directory) holding secrets given as values.
pub const MANAGED_SECRETS_DIR: &str = "secrets";

/// Resolves a [`SecretInput`] to a reference, storing a given value as
/// `<state dir>/secrets/<repository id>.<name>.<nonce>` (a fresh file, so a failed change
/// never clobbers the active secret). Returns the reference and the file
/// written, if any (to remove when the configuration change fails).
fn store_secret(
    st: &AppState,
    input: SecretInput,
    repo: Uuid,
    name: &str,
    field: &str,
) -> Result<(SecretRef, Option<PathBuf>), ApiError> {
    let invalid = |message: &str| {
        ApiError::from(ConfigError::Invalid(vec![domain::Issue {
            field: field.into(),
            message: message.into(),
        }]))
    };
    let Some(value) = input.value else {
        return Ok((
            SecretRef {
                file: input.file,
                env: input.env,
            },
            None,
        ));
    };
    if input.file.is_some() || input.env.is_some() {
        return Err(invalid("set exactly one of \"file\", \"env\" or \"value\""));
    }
    let value = value.trim_end_matches(['\n', '\r']);
    if value.is_empty() {
        return Err(invalid("must not be empty"));
    }
    if st.config().read_only() {
        return Err(ConfigError::ReadOnly.into());
    }
    let dir = st.settings().state_dir.join(MANAGED_SECRETS_DIR);
    let path = dir.join(format!("{repo}.{name}.{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir)
        .and_then(|()| {
            std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        })
        .map_err(|e| {
            tracing::error!(error = %e, "cannot create the managed secrets directory");
            ApiError::internal()
        })?;
    crate::config::write_atomic(&path, value.as_bytes()).map_err(|e| {
        tracing::error!(error = %e, "cannot store a secret");
        ApiError::internal()
    })?;
    Ok((SecretRef::file(&path), Some(path)))
}

/// Removes managed secret files (best effort) that are no longer referenced.
fn remove_managed(st: &AppState, refs: &[&SecretRef]) {
    let dir = st.settings().state_dir.join(MANAGED_SECRETS_DIR);
    for r in refs {
        if let Some(f) = &r.file
            && f.parent() == Some(dir.as_path())
        {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// Partial update. Absent fields are kept; `null` clears optional fields.
/// `backend` and `location` cannot be changed.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RepositoryPatch {
    pub name: Option<String>,
    pub password: Option<SecretInput>,
    pub s3_access_key_id: Option<String>,
    pub s3_secret_access_key: Option<SecretInput>,
    pub s3_region: Option<String>,
    /// REST server user. Adding authentication to a REST repository registered without it
    /// needs both `rest_username` and `rest_password`.
    pub rest_username: Option<String>,
    pub rest_password: Option<SecretInput>,
    /// Remove REST authentication (for a server running without it).
    #[serde(default)]
    pub remove_rest_auth: bool,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rest_password: Option<SecretStatus>,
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
            rest_password: r.rest.as_ref().map(|s| secret::status(&s.password)),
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
    let id = b.id.unwrap_or_else(Uuid::new_v4);
    let mut written = vec![];
    let result = create_inner(&st, if_match, id, b, &mut written).await;
    if result.is_err() {
        for f in &written {
            let _ = std::fs::remove_file(f);
        }
    }
    result
}

async fn create_inner(
    st: &AppState,
    if_match: IfMatch,
    id: Uuid,
    b: NewRepository,
    written: &mut Vec<PathBuf>,
) -> Result<(StatusCode, HeaderMap, Json<RepositoryView>), ApiError> {
    let (password, f) = store_secret(st, b.password, id, "password", "password")?;
    written.extend(f);
    let s3 = match b.s3 {
        Some(o) => {
            let (secret_access_key, f) = store_secret(
                st,
                o.secret_access_key,
                id,
                "s3-secret-access-key",
                "s3.secret_access_key",
            )?;
            written.extend(f);
            Some(S3Options {
                endpoint: o.endpoint,
                region: o.region.unwrap_or_else(|| "us-east-1".into()),
                access_key_id: o.access_key_id,
                secret_access_key,
            })
        }
        None => None,
    };
    let rest = match b.rest {
        Some(o) => {
            let (password, f) = store_secret(st, o.password, id, "rest-password", "rest.password")?;
            written.extend(f);
            Some(RestOptions {
                username: o.username,
                password,
            })
        }
        None => None,
    };
    let repo = Repository {
        id,
        name: b.name,
        backend: b.backend,
        location: b.location,
        s3,
        rest,
        password,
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
    ApiJson(mut p): ApiJson<RepositoryPatch>,
) -> Result<(HeaderMap, Json<RepositoryView>), ApiError> {
    let prefix = format!("repositories[{}]", find(&st.config().current().file, id)?);
    let mut written = vec![];
    let password = match p.password.take() {
        Some(v) => {
            let (r, f) = store_secret(&st, v, id, "password", "password")?;
            written.extend(f);
            Some(r)
        }
        None => None,
    };
    let mut more_secrets = || -> Result<_, ApiError> {
        let mut store = |v: Option<SecretInput>,
                         name: &str,
                         field: &str|
         -> Result<Option<SecretRef>, ApiError> {
            match v {
                Some(v) => {
                    let (r, f) = store_secret(&st, v, id, name, field)?;
                    written.extend(f);
                    Ok(Some(r))
                }
                None => Ok(None),
            }
        };
        let s3 = store(
            p.s3_secret_access_key.take(),
            "s3-secret-access-key",
            "s3_secret_access_key",
        )?;
        let rest = store(p.rest_password.take(), "rest-password", "rest_password")?;
        Ok((s3, rest))
    };
    let (s3_secret, rest_password) = match more_secrets() {
        Ok(v) => v,
        Err(e) => {
            for f in &written {
                let _ = std::fs::remove_file(f);
            }
            return Err(e);
        }
    };
    let result = st
        .config()
        .update(if_match.0.as_deref(), move |f| {
            let i = find(f, id)?;
            let r = &mut f.repositories[i];
            let mut replaced = vec![];
            if let Some(v) = p.name {
                r.name = v;
            }
            if let Some(v) = password {
                replaced.push(std::mem::replace(&mut r.password, v));
            }
            if p.s3_access_key_id.is_some() || s3_secret.is_some() || p.s3_region.is_some() {
                let Some(s3) = r.s3.as_mut() else {
                    return Err(ConfigError::Conflict {
                        code: "not_s3",
                        message: "s3_* fields only apply to S3 repositories".into(),
                    });
                };
                if let Some(v) = p.s3_access_key_id {
                    s3.access_key_id = v;
                }
                if let Some(v) = s3_secret {
                    replaced.push(std::mem::replace(&mut s3.secret_access_key, v));
                }
                if let Some(v) = p.s3_region {
                    s3.region = v;
                }
            }
            if p.rest_username.is_some() || rest_password.is_some() {
                if p.remove_rest_auth {
                    return Err(ConfigError::Invalid(vec![domain::Issue {
                        field: "remove_rest_auth".into(),
                        message: "cannot be combined with rest_username or rest_password".into(),
                    }]));
                }
                if r.backend != BackendKind::Rest {
                    return Err(ConfigError::Conflict {
                        code: "not_rest",
                        message: "rest_* fields only apply to REST repositories".into(),
                    });
                }
                match (r.rest.as_mut(), p.rest_username, rest_password) {
                    (Some(rest), username, password) => {
                        if let Some(v) = username {
                            rest.username = v;
                        }
                        if let Some(v) = password {
                            replaced.push(std::mem::replace(&mut rest.password, v));
                        }
                    }
                    // Adding authentication to a repository registered without it.
                    (None, Some(username), Some(password)) => {
                        r.rest = Some(RestOptions { username, password });
                    }
                    (None, _, _) => {
                        return Err(ConfigError::Invalid(vec![domain::Issue {
                            field: "rest".into(),
                            message: "set both rest_username and rest_password to add \
                                      authentication"
                                .into(),
                        }]));
                    }
                }
            }
            if p.remove_rest_auth
                && let Some(rest) = r.rest.take()
            {
                replaced.push(rest.password);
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
            Ok((r.clone(), replaced))
        })
        .await
        .map_err(relative_to(prefix));
    let (active, (repo, replaced)) = match result {
        Ok(v) => v,
        Err(e) => {
            for f in &written {
                let _ = std::fs::remove_file(f);
            }
            return Err(e);
        }
    };
    remove_managed(&st, &replaced.iter().collect::<Vec<_>>());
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
    let (active, removed) = st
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
            Ok(f.repositories.remove(i))
        })
        .await?;
    let mut refs = vec![&removed.password];
    refs.extend(removed.s3.as_ref().map(|s| &s.secret_access_key));
    refs.extend(removed.rest.as_ref().map(|s| &s.password));
    remove_managed(&st, &refs);
    let name = removed.name;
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
