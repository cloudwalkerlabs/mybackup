//! Sources and destinations. Removing configuration never deletes backup data.

use std::path::PathBuf;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

use super::error::{ApiError, Problem};
use super::{
    ApiJson, ApiPath, IfMatch, ItemList, config_headers, double_option, list, relative_to,
};
use crate::config::{ConfigError, ConfigFile};
use crate::domain::{Destination, Retention, Source};
use crate::server::AppState;

/// New source. `id` is generated when omitted.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewSource {
    pub id: Option<Uuid>,
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[schema(value_type = Vec<String>)]
    pub paths: Vec<PathBuf>,
    #[serde(default)]
    pub exclude: Vec<String>,
    /// IANA time zone for backup schedules; defaults to `UTC`.
    pub timezone: Option<String>,
    pub max_backup_age: Option<String>,
    #[serde(default)]
    pub destinations: Vec<Destination>,
}

fn yes() -> bool {
    true
}

/// Partial update. Absent fields are kept; `null` clears optional fields.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SourcePatch {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    #[schema(value_type = Option<Vec<String>>)]
    pub paths: Option<Vec<PathBuf>>,
    pub exclude: Option<Vec<String>>,
    pub timezone: Option<String>,
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<String>, nullable)]
    pub max_backup_age: Option<Option<String>>,
}

#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DestinationPatch {
    pub enabled: Option<bool>,
    pub retention: Option<Retention>,
    /// Send null to switch to manual-only backups.
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<String>, nullable)]
    pub cron: Option<Option<String>>,
    #[serde(default, deserialize_with = "double_option")]
    #[schema(value_type = Option<String>, nullable)]
    pub max_backup_age: Option<Option<String>>,
}

fn find(file: &ConfigFile, id: Uuid) -> Result<usize, ConfigError> {
    file.sources
        .iter()
        .position(|s| s.id == id)
        .ok_or(ConfigError::NotFound("source"))
}

fn location(id: Uuid) -> String {
    format!("/api/v1/sources/{id}")
}

/// List sources.
#[utoipa::path(get, path = "/sources", tag = "sources",
    responses((status = 200, body = ItemList<Source>)))]
pub async fn list_all(State(st): State<AppState>) -> (HeaderMap, Json<ItemList<Source>>) {
    let cur = st.config().current();
    (
        config_headers(&cur.revision, None),
        list(cur.file.sources.clone()),
    )
}

/// Create a source.
#[utoipa::path(post, path = "/sources", tag = "sources", request_body = NewSource,
    responses(
        (status = 201, body = Source, headers(("Location" = String), ("ETag" = String))),
        (status = 409, body = Problem), (status = 412, body = Problem), (status = 422, body = Problem)))]
pub async fn create(
    State(st): State<AppState>,
    if_match: IfMatch,
    ApiJson(body): ApiJson<NewSource>,
) -> Result<(StatusCode, HeaderMap, Json<Source>), ApiError> {
    let source = Source {
        id: body.id.unwrap_or_else(Uuid::new_v4),
        name: body.name,
        enabled: body.enabled,
        paths: body.paths,
        exclude: body.exclude,
        timezone: body.timezone.unwrap_or_else(|| "UTC".into()),
        max_backup_age: body.max_backup_age,
        destinations: body.destinations,
    };
    let prefix = format!("sources[{}]", st.config().current().file.sources.len());
    let s = source.clone();
    let (active, ()) = st
        .config()
        .update(if_match.0.as_deref(), move |f| {
            if f.sources.iter().any(|x| x.id == s.id) || f.repositories.iter().any(|r| r.id == s.id)
            {
                return Err(ConfigError::Conflict {
                    code: "already_exists",
                    message: format!("id {} is already in use", s.id),
                });
            }
            f.sources.push(s);
            Ok(())
        })
        .await
        .map_err(relative_to(prefix))?;
    st.config_changed(
        "source.create",
        ("source", source.id),
        &active.revision,
        serde_json::json!({"name": source.name}),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        config_headers(&active.revision, Some(location(source.id))),
        Json(source),
    ))
}

/// Get a source.
#[utoipa::path(get, path = "/sources/{id}", tag = "sources",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Source), (status = 404, body = Problem)))]
pub async fn get(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<(HeaderMap, Json<Source>), ApiError> {
    let cur = st.config().current();
    let i = find(&cur.file, id)?;
    Ok((
        config_headers(&cur.revision, None),
        Json(cur.file.sources[i].clone()),
    ))
}

/// Update a source (destinations are edited through their own endpoints).
#[utoipa::path(patch, path = "/sources/{id}", tag = "sources", request_body = SourcePatch,
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Source), (status = 404, body = Problem),
        (status = 412, body = Problem), (status = 422, body = Problem)))]
pub async fn update(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
    if_match: IfMatch,
    ApiJson(p): ApiJson<SourcePatch>,
) -> Result<(HeaderMap, Json<Source>), ApiError> {
    let prefix = format!("sources[{}]", find(&st.config().current().file, id)?);
    let (active, source) = st
        .config()
        .update(if_match.0.as_deref(), move |f| {
            let i = find(f, id)?;
            let s = &mut f.sources[i];
            if let Some(v) = p.name {
                s.name = v;
            }
            if let Some(v) = p.enabled {
                s.enabled = v;
            }
            if let Some(v) = p.paths {
                s.paths = v;
            }
            if let Some(v) = p.exclude {
                s.exclude = v;
            }
            if let Some(v) = p.timezone {
                s.timezone = v;
            }
            if let Some(v) = p.max_backup_age {
                s.max_backup_age = v;
            }
            Ok(s.clone())
        })
        .await
        .map_err(relative_to(prefix))?;
    st.config_changed(
        "source.update",
        ("source", id),
        &active.revision,
        serde_json::json!({"name": source.name}),
    )
    .await;
    Ok((config_headers(&active.revision, None), Json(source)))
}

/// Remove a source from the configuration. Existing snapshots are kept.
#[utoipa::path(delete, path = "/sources/{id}", tag = "sources",
    params(("id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = Problem), (status = 412, body = Problem)))]
pub async fn delete(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
    if_match: IfMatch,
) -> Result<(StatusCode, HeaderMap), ApiError> {
    let (active, name) = st
        .config()
        .update(if_match.0.as_deref(), move |f| {
            let i = find(f, id)?;
            Ok(f.sources.remove(i).name)
        })
        .await?;
    st.config_changed(
        "source.delete",
        ("source", id),
        &active.revision,
        serde_json::json!({"name": name}),
    )
    .await;
    Ok((
        StatusCode::NO_CONTENT,
        config_headers(&active.revision, None),
    ))
}

/// List a source's destinations.
#[utoipa::path(get, path = "/sources/{id}/destinations", tag = "sources",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ItemList<Destination>), (status = 404, body = Problem)))]
pub async fn list_destinations(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<(HeaderMap, Json<ItemList<Destination>>), ApiError> {
    let cur = st.config().current();
    let i = find(&cur.file, id)?;
    Ok((
        config_headers(&cur.revision, None),
        list(cur.file.sources[i].destinations.clone()),
    ))
}

fn find_destination(f: &ConfigFile, id: Uuid, repo: Uuid) -> Result<(usize, usize), ConfigError> {
    let i = find(f, id)?;
    let j = f.sources[i]
        .destinations
        .iter()
        .position(|d| d.repository_id == repo)
        .ok_or(ConfigError::NotFound("destination"))?;
    Ok((i, j))
}

/// Add a destination (back this source up to another repository).
#[utoipa::path(post, path = "/sources/{id}/destinations", tag = "sources", request_body = Destination,
    params(("id" = Uuid, Path)),
    responses((status = 201, body = Destination), (status = 404, body = Problem),
        (status = 409, body = Problem), (status = 422, body = Problem)))]
pub async fn add_destination(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
    if_match: IfMatch,
    ApiJson(d): ApiJson<Destination>,
) -> Result<(StatusCode, HeaderMap, Json<Destination>), ApiError> {
    let cur = st.config().current();
    let i = find(&cur.file, id)?;
    let prefix = format!(
        "sources[{i}].destinations[{}]",
        cur.file.sources[i].destinations.len()
    );
    let dest = d.clone();
    let (active, ()) = st
        .config()
        .update(if_match.0.as_deref(), move |f| {
            let i = find(f, id)?;
            if f.sources[i]
                .destinations
                .iter()
                .any(|x| x.repository_id == d.repository_id)
            {
                return Err(ConfigError::Conflict {
                    code: "already_exists",
                    message: "this source already has a destination in that repository".into(),
                });
            }
            f.sources[i].destinations.push(d);
            Ok(())
        })
        .await
        .map_err(relative_to(prefix))?;
    st.config_changed(
        "destination.create",
        ("source", id),
        &active.revision,
        serde_json::json!({"repository_id": dest.repository_id}),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        config_headers(
            &active.revision,
            Some(format!(
                "{}/destinations/{}",
                location(id),
                dest.repository_id
            )),
        ),
        Json(dest),
    ))
}

/// Get one destination.
#[utoipa::path(get, path = "/sources/{id}/destinations/{repository_id}", tag = "sources",
    params(("id" = Uuid, Path), ("repository_id" = Uuid, Path)),
    responses((status = 200, body = Destination), (status = 404, body = Problem)))]
pub async fn get_destination(
    State(st): State<AppState>,
    ApiPath((id, repo)): ApiPath<(Uuid, Uuid)>,
) -> Result<(HeaderMap, Json<Destination>), ApiError> {
    let cur = st.config().current();
    let (i, j) = find_destination(&cur.file, id, repo)?;
    Ok((
        config_headers(&cur.revision, None),
        Json(cur.file.sources[i].destinations[j].clone()),
    ))
}

/// Update a destination's backup schedule, retention, freshness or enabled flag.
#[utoipa::path(patch, path = "/sources/{id}/destinations/{repository_id}", tag = "sources",
    request_body = DestinationPatch,
    params(("id" = Uuid, Path), ("repository_id" = Uuid, Path)),
    responses((status = 200, body = Destination), (status = 404, body = Problem),
        (status = 422, body = Problem)))]
pub async fn update_destination(
    State(st): State<AppState>,
    ApiPath((id, repo)): ApiPath<(Uuid, Uuid)>,
    if_match: IfMatch,
    ApiJson(p): ApiJson<DestinationPatch>,
) -> Result<(HeaderMap, Json<Destination>), ApiError> {
    let (i, j) = find_destination(&st.config().current().file, id, repo)?;
    let (active, dest) = st
        .config()
        .update(if_match.0.as_deref(), move |f| {
            let (i, j) = find_destination(f, id, repo)?;
            let d = &mut f.sources[i].destinations[j];
            if let Some(v) = p.enabled {
                d.enabled = v;
            }
            if let Some(v) = p.retention {
                d.retention = v;
            }
            if let Some(v) = p.cron {
                d.cron = v;
            }
            if let Some(v) = p.max_backup_age {
                d.max_backup_age = v;
            }
            Ok(d.clone())
        })
        .await
        .map_err(relative_to(format!("sources[{i}].destinations[{j}]")))?;
    st.config_changed(
        "destination.update",
        ("source", id),
        &active.revision,
        serde_json::json!({"repository_id": repo}),
    )
    .await;
    Ok((config_headers(&active.revision, None), Json(dest)))
}

/// Remove a destination. Snapshots already in the repository are kept.
#[utoipa::path(delete, path = "/sources/{id}/destinations/{repository_id}", tag = "sources",
    params(("id" = Uuid, Path), ("repository_id" = Uuid, Path)),
    responses((status = 204), (status = 404, body = Problem)))]
pub async fn remove_destination(
    State(st): State<AppState>,
    ApiPath((id, repo)): ApiPath<(Uuid, Uuid)>,
    if_match: IfMatch,
) -> Result<(StatusCode, HeaderMap), ApiError> {
    let (active, ()) = st
        .config()
        .update(if_match.0.as_deref(), move |f| {
            let (i, j) = find_destination(f, id, repo)?;
            f.sources[i].destinations.remove(j);
            Ok(())
        })
        .await?;
    st.config_changed(
        "destination.delete",
        ("source", id),
        &active.revision,
        serde_json::json!({"repository_id": repo}),
    )
    .await;
    Ok((
        StatusCode::NO_CONTENT,
        config_headers(&active.revision, None),
    ))
}
