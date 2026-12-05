//! Liveness and readiness probes (PLAN.md §8). Neither depends on remote repositories.

use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Serialize;

use crate::server::AppState;

#[derive(Debug, Serialize)]
pub struct Probe {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<Check>,
}

#[derive(Debug, Serialize)]
pub struct Check {
    pub name: &'static str,
    pub ok: bool,
}

/// The process is up and serving requests.
pub async fn live() -> Json<Probe> {
    Json(Probe {
        status: "ok",
        checks: vec![],
    })
}

/// Configuration is loaded and the state database answers. (The scheduler joins in M2.)
pub async fn ready(State(st): State<AppState>) -> (StatusCode, Json<Probe>) {
    let db = matches!(
        tokio::time::timeout(Duration::from_secs(2), st.store().ping()).await,
        Ok(Ok(()))
    );
    let config = !st.config().current().revision.is_empty();
    let ok = db && config;
    (
        if ok {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Json(Probe {
            status: if ok { "ready" } else { "unavailable" },
            checks: vec![
                Check {
                    name: "config",
                    ok: config,
                },
                Check {
                    name: "database",
                    ok: db,
                },
            ],
        }),
    )
}
