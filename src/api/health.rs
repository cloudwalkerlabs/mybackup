//! Detailed health (PLAN.md §8). Status code 200 when healthy (or disabled), 503 when
//! degraded, unprotected, unavailable or unknown, 404 for unknown ids. Clients must read
//! `status` and `reasons`, not only the code.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use uuid::Uuid;

use super::ApiPath;
use super::error::{ApiError, Problem};
use crate::health::{self, DestinationHealth, Health, RepositoryHealth, SourceHealth};
use crate::server::AppState;

/// Global protection status with every source and repository.
#[utoipa::path(get, path = "/health", tag = "health",
    responses((status = 200, body = Health), (status = 503, body = Health)))]
pub async fn global(State(st): State<AppState>) -> Result<(StatusCode, Json<Health>), ApiError> {
    let h = health::compute(&st).await?;
    Ok((h.status.http(), Json(h)))
}

/// Health of one source and its destinations.
#[utoipa::path(get, path = "/sources/{id}/health", tag = "health", params(("id" = Uuid, Path)),
    responses((status = 200, body = SourceHealth), (status = 503, body = SourceHealth),
        (status = 404, body = Problem)))]
pub async fn source(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<(StatusCode, Json<SourceHealth>), ApiError> {
    let h = health::compute(&st).await?;
    let s = h
        .sources
        .into_iter()
        .find(|s| s.source_id == id)
        .ok_or_else(|| ApiError::not_found("source"))?;
    Ok((s.status.http(), Json(s)))
}

/// Health of one destination (source → repository).
#[utoipa::path(get, path = "/sources/{id}/destinations/{repository_id}/health", tag = "health",
    params(("id" = Uuid, Path), ("repository_id" = Uuid, Path)),
    responses((status = 200, body = DestinationHealth), (status = 503, body = DestinationHealth),
        (status = 404, body = Problem)))]
pub async fn destination(
    State(st): State<AppState>,
    ApiPath((id, repo)): ApiPath<(Uuid, Uuid)>,
) -> Result<(StatusCode, Json<DestinationHealth>), ApiError> {
    let h = health::compute(&st).await?;
    let d = h
        .sources
        .into_iter()
        .find(|s| s.source_id == id)
        .ok_or_else(|| ApiError::not_found("source"))?
        .destinations
        .into_iter()
        .find(|d| d.repository_id == repo)
        .ok_or_else(|| ApiError::not_found("destination"))?;
    Ok((d.status.http(), Json(d)))
}

/// Health of one repository: connectivity and integrity-check evidence.
#[utoipa::path(get, path = "/repositories/{id}/health", tag = "health", params(("id" = Uuid, Path)),
    responses((status = 200, body = RepositoryHealth), (status = 503, body = RepositoryHealth),
        (status = 404, body = Problem)))]
pub async fn repository(
    State(st): State<AppState>,
    ApiPath(id): ApiPath<Uuid>,
) -> Result<(StatusCode, Json<RepositoryHealth>), ApiError> {
    let h = health::compute(&st).await?;
    let r = h
        .repositories
        .into_iter()
        .find(|r| r.repository_id == id)
        .ok_or_else(|| ApiError::not_found("repository"))?;
    Ok((r.status.http(), Json(r)))
}
