//! Probes and detailed health (PLAN.md §8).
//!
//! Probes (`/health/live`, `/health/ready`) never depend on remote repositories. Detailed
//! health is computed from evidence cached in SQLite (operation outcomes, connectivity
//! results); it never contacts a repository.

use std::collections::HashMap;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use jiff::Timestamp;
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::config::ConfigFile;
use crate::domain::{self, Source};
use crate::ops::{OpKind, OpState};
use crate::scheduler::cron::Schedule;
use crate::server::AppState;
use crate::store::{DestinationEvidence, RepositoryEvidence, StoreError};

/// The scheduler loop is considered stalled when it has not ticked for this long.
pub const SCHEDULER_STALL_SECS: i64 = 60;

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

/// Configuration is loaded, the state database answers and the scheduler loop runs.
pub async fn ready(State(st): State<AppState>) -> (StatusCode, Json<Probe>) {
    let db = matches!(
        tokio::time::timeout(Duration::from_secs(2), st.store().ping()).await,
        Ok(Ok(()))
    );
    let config = !st.config().current().revision.is_empty();
    let scheduler = scheduler_ok(&st);
    let ok = db && config && scheduler;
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
                Check {
                    name: "scheduler",
                    ok: scheduler,
                },
            ],
        }),
    )
}

fn scheduler_ok(st: &AppState) -> bool {
    !st.scheduler().is_stopping()
        && st
            .scheduler()
            .last_tick()
            .is_some_and(|t| Timestamp::now().as_second() - t < SCHEDULER_STALL_SECS)
}

// ---- Detailed health ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Source/destination: every required copy is current. Repository: reachable, no
    /// failed check.
    Healthy,
    /// Partly protected (some destinations current), or the latest attempt failed while an
    /// older backup is still current, or the snapshot is incomplete. Repository: last
    /// check failed or a check is recommended.
    Degraded,
    /// No current backup although backups were attempted, or nothing to back up to.
    Unprotected,
    /// Repository: the last access failed.
    Unavailable,
    /// No evidence yet (never backed up / never accessed).
    Unknown,
    /// Disabled by configuration; never reported as healthy.
    Disabled,
}

impl Status {
    /// 200 for healthy and disabled, 503 otherwise (PLAN.md §8).
    pub fn http(self) -> StatusCode {
        match self {
            Self::Healthy | Self::Disabled => StatusCode::OK,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}

/// Why a status is what it is. `code` is stable.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Reason {
    /// e.g. `never_backed_up`, `stale`, `last_backup_failed`, `incomplete_snapshot`,
    /// `no_destinations`, `repository_unreachable`, `check_failed`, `never_checked`.
    pub code: &'static str,
    pub message: String,
}

fn reason(code: &'static str, message: impl Into<String>) -> Reason {
    Reason {
        code,
        message: message.into(),
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct DestinationHealth {
    pub source_id: Uuid,
    pub repository_id: Uuid,
    pub repository_name: String,
    pub status: Status,
    pub reasons: Vec<Reason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_snapshot_id: Option<String>,
    /// Logical size processed by the last successful backup, in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_success_bytes_processed: Option<u64>,
    /// Next scheduled backup for this destination (UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_due_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_attempt_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_attempt_state: Option<OpState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_category: Option<String>,
    /// Seconds since the last successful backup.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_seconds: Option<i64>,
    /// Freshness objective (`max_backup_age`), if configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_backup_age_seconds: Option<i64>,
    /// A backup is queued, running or waiting to retry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<OpState>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SourceHealth {
    pub source_id: Uuid,
    pub name: String,
    pub status: Status,
    pub reasons: Vec<Reason>,
    /// Earliest next scheduled backup among the enabled destinations (UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_due_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_success_at: Option<String>,
    pub destinations: Vec<DestinationHealth>,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct RepositoryHealth {
    pub repository_id: Uuid,
    pub name: String,
    pub status: Status,
    pub reasons: Vec<Reason>,
    /// Result of the latest access (operation or connectivity test); absent if unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reachable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_ok_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error_category: Option<String>,
    /// Latest finished integrity check. A successful upload is not an integrity check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check_ok: Option<bool>,
    /// `metadata` or `full_data`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check_success_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_full_check_success_at: Option<String>,
    /// Next scheduled check (UTC), if `check_cron` is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_check_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_forget_success_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_prune_success_at: Option<String>,
    /// Latest finished forget or prune.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_maintenance: Option<MaintenanceOutcome>,
    /// Next scheduled maintenance (UTC), if `maintenance_cron` is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_maintenance_at: Option<String>,
    /// Forget and prune are refused until an integrity check succeeds.
    pub maintenance_blocked: bool,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct MaintenanceOutcome {
    pub kind: OpKind,
    pub state: OpState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_category: Option<String>,
    pub finished_at: String,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SchedulerHealth {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_tick_at: Option<String>,
    pub running: u64,
    pub queued: u64,
}

/// Global protection status. Separate from daemon readiness (`/health/ready`).
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Health {
    pub status: Status,
    pub reasons: Vec<Reason>,
    pub observed_at: String,
    pub scheduler: SchedulerHealth,
    pub sources: Vec<SourceHealth>,
    pub repositories: Vec<RepositoryHealth>,
}

fn secs(at: &Option<String>) -> Option<i64> {
    at.as_deref()?
        .parse::<Timestamp>()
        .ok()
        .map(|t| t.as_second())
}

fn destination_health(
    file: &ConfigFile,
    source: &Source,
    d: &domain::Destination,
    ev: Option<&DestinationEvidence>,
    now: Timestamp,
) -> DestinationHealth {
    let empty = DestinationEvidence::default();
    let ev = ev.unwrap_or(&empty);
    let max_age = d
        .max_backup_age
        .as_deref()
        .or(source.max_backup_age.as_deref())
        .and_then(|a| domain::parse_duration(a).ok());
    let age = secs(&ev.last_success_at).map(|t| now.as_second() - t);
    let mut reasons = vec![];
    let status = if !source.enabled || !d.enabled {
        reasons.push(reason("disabled", "the source or destination is disabled"));
        Status::Disabled
    } else if ev.last_success_at.is_none() {
        reasons.push(reason("never_backed_up", "no successful backup yet"));
        if ev.last_attempt_at.is_some() {
            reasons.push(reason(
                "last_backup_failed",
                "every backup attempt failed so far",
            ));
            Status::Unprotected
        } else {
            Status::Unknown
        }
    } else {
        let stale = matches!((age, max_age), (Some(a), Some(m)) if a > m);
        let incomplete = ev.last_success_item_errors > 0;
        let last_failed = ev
            .last_attempt_state
            .is_some_and(|s| s != OpState::Succeeded);
        if stale {
            reasons.push(reason(
                "stale",
                "the latest successful backup is older than the freshness objective",
            ));
        }
        if incomplete {
            reasons.push(reason(
                "incomplete_snapshot",
                format!(
                    "the latest snapshot skipped {} unreadable item(s)",
                    ev.last_success_item_errors
                ),
            ));
        }
        if last_failed {
            reasons.push(reason(
                "last_backup_failed",
                "the latest backup attempt did not succeed",
            ));
        }
        if stale {
            Status::Unprotected
        } else if incomplete || last_failed {
            Status::Degraded
        } else {
            Status::Healthy
        }
    };
    if ev.active == Some(OpState::RetryWait) {
        reasons.push(reason("retrying", "a failed backup will be retried"));
    }
    let next_due_at = if source.enabled && d.enabled {
        d.cron
            .as_deref()
            .and_then(|c| Schedule::parse(c, &source.timezone).ok())
            .and_then(|sch| sch.next_after(now))
            .map(crate::store::ts)
    } else {
        None
    };
    DestinationHealth {
        source_id: source.id,
        repository_id: d.repository_id,
        repository_name: file
            .repositories
            .iter()
            .find(|r| r.id == d.repository_id)
            .map(|r| r.name.clone())
            .unwrap_or_default(),
        status,
        reasons,
        last_success_at: ev.last_success_at.clone(),
        last_snapshot_id: ev.last_success_snapshot.clone(),
        last_success_bytes_processed: ev.last_success_bytes_processed,
        next_due_at,
        last_attempt_at: ev.last_attempt_at.clone(),
        last_attempt_state: ev.last_attempt_state,
        last_error_category: ev.last_error_category.clone(),
        age_seconds: age,
        max_backup_age_seconds: max_age,
        active: ev.active,
    }
}

pub fn source_health(
    file: &ConfigFile,
    s: &Source,
    evidence: &HashMap<(Uuid, Uuid), DestinationEvidence>,
    now: Timestamp,
) -> SourceHealth {
    let destinations: Vec<DestinationHealth> = s
        .destinations
        .iter()
        .map(|d| destination_health(file, s, d, evidence.get(&(s.id, d.repository_id)), now))
        .collect();
    let enabled: Vec<&DestinationHealth> = destinations
        .iter()
        .filter(|d| d.status != Status::Disabled)
        .collect();
    let mut reasons = vec![];
    let status = if !s.enabled {
        reasons.push(reason("disabled", "the source is disabled"));
        Status::Disabled
    } else if enabled.is_empty() {
        reasons.push(reason("no_destinations", "no enabled destination"));
        Status::Unprotected
    } else if enabled.iter().all(|d| d.status == Status::Healthy) {
        Status::Healthy
    } else if enabled.iter().all(|d| d.status == Status::Unknown) {
        reasons.push(reason("never_backed_up", "no backup has run yet"));
        Status::Unknown
    } else {
        let current = enabled
            .iter()
            .filter(|d| matches!(d.status, Status::Healthy | Status::Degraded))
            .count();
        reasons.push(reason(
            "partially_protected",
            format!(
                "{current} of {} destination(s) hold a current backup",
                enabled.len()
            ),
        ));
        if current > 0 {
            Status::Degraded
        } else {
            Status::Unprotected
        }
    };
    let next_due_at = destinations
        .iter()
        .filter_map(|d| d.next_due_at.clone())
        .min();
    let last_success_at = destinations
        .iter()
        .filter_map(|d| d.last_success_at.clone())
        .max();
    SourceHealth {
        source_id: s.id,
        name: s.name.clone(),
        status,
        reasons,
        next_due_at,
        last_success_at,
        destinations,
    }
}

pub fn repository_health(
    r: &domain::Repository,
    ev: Option<&RepositoryEvidence>,
    now: Timestamp,
) -> RepositoryHealth {
    let empty = RepositoryEvidence::default();
    let ev = ev.unwrap_or(&empty);
    let reachable = match (&ev.last_ok_at, &ev.last_error_at) {
        (None, None) => None,
        (Some(_), None) => Some(true),
        (None, Some(_)) => Some(false),
        (Some(ok), Some(err)) => Some(ok > err),
    };
    let mut reasons = vec![];
    let status = match reachable {
        None => {
            reasons.push(reason(
                "never_accessed",
                "the repository was not accessed yet",
            ));
            Status::Unknown
        }
        Some(false) => {
            reasons.push(reason(
                "repository_unreachable",
                format!(
                    "the latest access failed ({})",
                    ev.last_error_category.as_deref().unwrap_or("error")
                ),
            ));
            Status::Unavailable
        }
        Some(true) if ev.last_check_ok == Some(false) => {
            reasons.push(reason("check_failed", "the latest integrity check failed"));
            Status::Degraded
        }
        Some(true) if ev.panicked_since_check => {
            reasons.push(reason(
                "check_recommended",
                "an operation failed with an internal error; run a check",
            ));
            Status::Degraded
        }
        Some(true) => Status::Healthy,
    };
    let mut status = status;
    if let Some(b) = &ev.maintenance_blocked {
        reasons.push(reason("maintenance_blocked", b.message));
        if status == Status::Healthy {
            status = Status::Degraded;
        }
    }
    let maintenance_failed = ev
        .last_maintenance
        .as_ref()
        .filter(|(_, state, ..)| *state != OpState::Succeeded);
    if let Some((kind, state, category, _)) = maintenance_failed {
        // Old backups are still there; only maintenance needs attention (PLAN.md §11).
        reasons.push(reason(
            "maintenance_failed",
            format!(
                "the latest {} {} ({})",
                kind.as_str(),
                state.as_str(),
                category.as_deref().unwrap_or("error")
            ),
        ));
        if status == Status::Healthy {
            status = Status::Degraded;
        }
    }
    if ev.last_check_at.is_none() {
        reasons.push(reason("never_checked", "no integrity check has run yet"));
    }
    let next = |cron: &Option<String>| {
        cron.as_deref()
            .and_then(|c| Schedule::parse(c, &r.timezone).ok())
            .and_then(|s| s.next_after(now))
            .map(crate::store::ts)
    };
    RepositoryHealth {
        repository_id: r.id,
        name: r.name.clone(),
        status,
        reasons,
        reachable,
        last_ok_at: ev.last_ok_at.clone(),
        last_error_at: ev.last_error_at.clone(),
        last_error_category: ev.last_error_category.clone(),
        last_check_at: ev.last_check_at.clone(),
        last_check_ok: ev.last_check_ok,
        last_check_type: ev.last_check_depth.clone(),
        last_check_success_at: ev.last_check_success_at.clone(),
        last_full_check_success_at: ev.last_full_check_success_at.clone(),
        next_check_at: next(&r.check_cron),
        last_forget_success_at: ev.last_forget_success_at.clone(),
        last_prune_success_at: ev.last_prune_success_at.clone(),
        last_maintenance: ev
            .last_maintenance
            .as_ref()
            .map(|(kind, state, category, at)| MaintenanceOutcome {
                kind: *kind,
                state: *state,
                error_category: category.clone(),
                finished_at: at.clone(),
            }),
        next_maintenance_at: next(&r.maintenance_cron),
        maintenance_blocked: ev.maintenance_blocked.is_some(),
    }
}

/// Computes everything from cached evidence. Cheap: a few aggregate queries.
pub async fn compute(st: &AppState) -> Result<Health, StoreError> {
    let cur = st.config().current();
    let file = &cur.file;
    let now = Timestamp::now();
    let dest = st.store().destination_evidence().await?;
    let repo = st.store().repository_evidence().await?;
    let counts = st.store().unfinished_counts().await?;
    let sources: Vec<SourceHealth> = file
        .sources
        .iter()
        .map(|s| source_health(file, s, &dest, now))
        .collect();
    let repositories: Vec<RepositoryHealth> = file
        .repositories
        .iter()
        .map(|r| repository_health(r, repo.get(&r.id), now))
        .collect();

    let active: Vec<&SourceHealth> = sources
        .iter()
        .filter(|s| s.status != Status::Disabled)
        .collect();
    let mut reasons = vec![];
    let mut status = if active.is_empty() {
        reasons.push(reason("no_sources", "no enabled source is configured"));
        Status::Unknown
    } else if active.iter().all(|s| s.status == Status::Healthy) {
        Status::Healthy
    } else if active.iter().all(|s| s.status == Status::Unknown) {
        reasons.push(reason("never_backed_up", "no backup has run yet"));
        Status::Unknown
    } else {
        let bad = active
            .iter()
            .filter(|s| s.status != Status::Healthy)
            .count();
        reasons.push(reason(
            "sources_not_healthy",
            format!(
                "{bad} of {} source(s) are not fully protected",
                active.len()
            ),
        ));
        if active
            .iter()
            .any(|s| matches!(s.status, Status::Healthy | Status::Degraded))
        {
            Status::Degraded
        } else {
            Status::Unprotected
        }
    };
    let bad_repos = repositories
        .iter()
        .filter(|r| matches!(r.status, Status::Unavailable | Status::Degraded))
        .count();
    if bad_repos > 0 {
        reasons.push(reason(
            "repositories_not_healthy",
            format!("{bad_repos} repositor(ies) unavailable or need attention"),
        ));
        if status == Status::Healthy {
            status = Status::Degraded;
        }
    }
    let scheduler_ok = scheduler_ok(st);
    if !scheduler_ok {
        reasons.push(reason("scheduler_stalled", "the scheduler is not running"));
        if status == Status::Healthy {
            status = Status::Degraded;
        }
    }
    let count = |f: fn(OpState) -> bool| {
        counts
            .iter()
            .filter(|(_, s, _)| f(*s))
            .map(|(_, _, n)| *n as u64)
            .sum()
    };
    Ok(Health {
        status,
        reasons,
        observed_at: crate::store::ts(now),
        scheduler: SchedulerHealth {
            ok: scheduler_ok,
            last_tick_at: st
                .scheduler()
                .last_tick()
                .and_then(|t| Timestamp::from_second(t).ok())
                .map(crate::store::ts),
            running: count(|s| matches!(s, OpState::Running | OpState::CancelRequested)),
            queued: count(|s| matches!(s, OpState::Queued | OpState::RetryWait)),
        },
        sources,
        repositories,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{BackendKind, Destination, Repository, Retention, SecretRef};

    fn setup() -> (ConfigFile, Uuid, Uuid, Uuid) {
        let repo = |name: &str| Repository {
            id: Uuid::new_v4(),
            name: name.into(),
            backend: BackendKind::Local,
            location: format!("/r/{name}"),
            s3: None,
            rest: None,
            password: SecretRef::file("/pw"),
            maintenance_cron: None,
            check_cron: None,
            keep_delete: "48h".into(),
            maintenance_overlap: false,
            check_read_data: false,
            timezone: "UTC".into(),
            shared: false,
        };
        let (a, b) = (repo("a"), repo("b"));
        let dest = |r: &Repository| Destination {
            repository_id: r.id,
            cron: None,
            enabled: true,
            retention: Retention {
                last: Some(1),
                ..Default::default()
            },
            max_backup_age: None,
        };
        let s = Source {
            id: Uuid::new_v4(),
            name: "s".into(),
            enabled: true,
            paths: vec!["/data".into()],
            exclude: vec![],
            timezone: "UTC".into(),
            max_backup_age: Some("1h".into()),
            destinations: vec![dest(&a), dest(&b)],
        };
        let ids = (s.id, a.id, b.id);
        (
            ConfigFile {
                repositories: vec![a, b],
                sources: vec![s],
                ..Default::default()
            },
            ids.0,
            ids.1,
            ids.2,
        )
    }

    fn ok_at(t: &str) -> DestinationEvidence {
        DestinationEvidence {
            last_success_at: Some(t.into()),
            last_success_snapshot: Some("ab".repeat(32)),
            last_attempt_at: Some(t.into()),
            last_attempt_state: Some(OpState::Succeeded),
            ..Default::default()
        }
    }

    #[test]
    fn source_status_follows_destinations() {
        let (file, s, a, b) = setup();
        let now: Timestamp = "2026-01-01T12:00:00Z".parse().unwrap();
        let h = |ev: &HashMap<(Uuid, Uuid), DestinationEvidence>| {
            source_health(&file, &file.sources[0], ev, now)
        };
        let mut ev = HashMap::new();
        assert_eq!(h(&ev).status, Status::Unknown);

        ev.insert((s, a), ok_at("2026-01-01T11:30:00Z"));
        let one = h(&ev);
        assert_eq!(one.status, Status::Degraded, "one of two current");
        assert_eq!(one.destinations[1].status, Status::Unknown);

        ev.insert(
            (s, b),
            DestinationEvidence {
                last_attempt_at: Some("2026-01-01T11:30:00Z".into()),
                last_attempt_state: Some(OpState::Failed),
                last_error_category: Some("backend".into()),
                ..Default::default()
            },
        );
        assert_eq!(h(&ev).destinations[1].status, Status::Unprotected);
        assert_eq!(h(&ev).status, Status::Degraded);

        ev.insert((s, b), ok_at("2026-01-01T11:45:00Z"));
        assert_eq!(h(&ev).status, Status::Healthy);

        // Incomplete snapshot is not healthy.
        ev.get_mut(&(s, b)).unwrap().last_success_item_errors = 2;
        assert_eq!(h(&ev).destinations[1].status, Status::Degraded);
        assert_eq!(h(&ev).status, Status::Degraded);

        // Everything older than the 1h objective: unprotected.
        ev.insert((s, a), ok_at("2026-01-01T10:00:00Z"));
        ev.insert((s, b), ok_at("2026-01-01T10:00:00Z"));
        let stale = h(&ev);
        assert_eq!(stale.status, Status::Unprotected);
        assert_eq!(stale.destinations[0].age_seconds, Some(7200));
        assert_eq!(stale.destinations[0].reasons[0].code, "stale");
    }

    #[test]
    fn disabled_and_empty_sources() {
        let (mut file, ..) = setup();
        let now = Timestamp::now();
        file.sources[0]
            .destinations
            .iter_mut()
            .for_each(|d| d.enabled = false);
        let h = source_health(&file, &file.sources[0], &HashMap::new(), now);
        assert_eq!(h.status, Status::Unprotected);
        assert_eq!(h.reasons[0].code, "no_destinations");
        file.sources[0].enabled = false;
        let h = source_health(&file, &file.sources[0], &HashMap::new(), now);
        assert_eq!(h.status, Status::Disabled);
        assert_eq!(h.status.http(), StatusCode::OK);
    }

    #[test]
    fn repository_status_from_evidence() {
        let (file, ..) = setup();
        let r = &file.repositories[0];
        let now = Timestamp::now();
        assert_eq!(repository_health(r, None, now).status, Status::Unknown);
        let mut ev = RepositoryEvidence {
            last_ok_at: Some("2026-01-01T10:00:00Z".into()),
            ..Default::default()
        };
        let h = repository_health(r, Some(&ev), now);
        assert_eq!(h.status, Status::Healthy);
        assert_eq!(h.reasons[0].code, "never_checked");
        ev.last_error_at = Some("2026-01-01T11:00:00Z".into());
        ev.last_error_category = Some("credentials".into());
        assert_eq!(
            repository_health(r, Some(&ev), now).status,
            Status::Unavailable
        );
        ev.last_ok_at = Some("2026-01-01T12:00:00Z".into());
        ev.last_check_at = Some("2026-01-01T12:00:00Z".into());
        ev.last_check_ok = Some(false);
        assert_eq!(
            repository_health(r, Some(&ev), now).status,
            Status::Degraded
        );

        // A failed prune or a block degrades a reachable, checked repository.
        ev.last_check_ok = Some(true);
        assert_eq!(repository_health(r, Some(&ev), now).status, Status::Healthy);
        ev.last_maintenance = Some((
            OpKind::Prune,
            OpState::Interrupted,
            Some("interrupted".into()),
            "2026-01-01T13:00:00Z".into(),
        ));
        ev.maintenance_blocked = Some(crate::store::MaintenanceBlock {
            code: "prune_unfinished",
            message: "x",
        });
        let h = repository_health(r, Some(&ev), now);
        assert_eq!(h.status, Status::Degraded);
        assert!(h.maintenance_blocked);
        let codes: Vec<_> = h.reasons.iter().map(|r| r.code).collect();
        assert_eq!(codes, ["maintenance_blocked", "maintenance_failed"]);
    }
}
