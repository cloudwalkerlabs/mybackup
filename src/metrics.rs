//! Prometheus text exposition for `/metrics` (PLAN.md §8).
//!
//! Counters live in memory and reset on restart; gauges are recomputed from cached health
//! on every scrape (no repository access). Labels are bounded: configured source and
//! repository UUIDs, operation types and results only — never paths, snapshot ids, errors
//! or URLs. Unknown timestamps are omitted rather than reported as zero.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Mutex;

use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use uuid::Uuid;

use crate::health::{self, Health, Status};
use crate::ops::{OpKind, OpState};
use crate::server::AppState;

const PREFIX: &str = "backup_manager_";
/// Operation duration buckets in seconds: 1s … 1 day.
const BUCKETS: [f64; 10] = [
    1.0, 10.0, 60.0, 300.0, 900.0, 1800.0, 3600.0, 10800.0, 43200.0, 86400.0,
];

#[derive(Debug, Default, Clone)]
struct Histogram {
    counts: [u64; BUCKETS.len()],
    sum: f64,
    count: u64,
}

#[derive(Debug, Default)]
struct Inner {
    backup_runs: BTreeMap<(Uuid, Uuid, &'static str), u64>,
    bytes_processed: BTreeMap<(Uuid, Uuid), u64>,
    durations: BTreeMap<(&'static str, &'static str), Histogram>,
}

/// In-memory counters updated by the scheduler.
#[derive(Debug, Default)]
pub struct Counters(Mutex<Inner>);

fn result_label(result: &str) -> &'static str {
    match result {
        "succeeded" => "succeeded",
        "cancelled" => "cancelled",
        "interrupted" => "interrupted",
        _ => "failed",
    }
}

impl Counters {
    /// A backup attempt ended (`failed` also counts attempts that will be retried).
    pub fn backup_finished(&self, source: Uuid, repo: Uuid, result: &str, bytes: Option<u64>) {
        let mut g = self.0.lock().expect("metrics lock");
        *g.backup_runs
            .entry((source, repo, result_label(result)))
            .or_default() += 1;
        if let Some(b) = bytes {
            *g.bytes_processed.entry((source, repo)).or_default() += b;
        }
    }

    pub fn operation_finished(&self, kind: OpKind, result: &str, secs: f64) {
        let mut g = self.0.lock().expect("metrics lock");
        let h = g
            .durations
            .entry((kind.as_str(), result_label(result)))
            .or_default();
        for (i, b) in BUCKETS.iter().enumerate() {
            if secs <= *b {
                h.counts[i] += 1;
            }
        }
        h.sum += secs;
        h.count += 1;
    }
}

struct Out(String);

impl Out {
    fn head(&mut self, name: &str, kind: &str, help: &str) {
        let _ = writeln!(self.0, "# HELP {PREFIX}{name} {help}");
        let _ = writeln!(self.0, "# TYPE {PREFIX}{name} {kind}");
    }
    fn sample(&mut self, name: &str, labels: &[(&str, &str)], value: impl std::fmt::Display) {
        let _ = write!(self.0, "{PREFIX}{name}");
        if !labels.is_empty() {
            self.0.push('{');
            for (i, (k, v)) in labels.iter().enumerate() {
                if i > 0 {
                    self.0.push(',');
                }
                // Label values are UUIDs and fixed identifiers; escape anyway.
                let v = v
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n");
                let _ = write!(self.0, "{k}=\"{v}\"");
            }
            self.0.push('}');
        }
        let _ = writeln!(self.0, " {value}");
    }
}

fn ts(at: &Option<String>) -> Option<i64> {
    at.as_deref()?
        .parse::<Timestamp>()
        .ok()
        .map(|t| t.as_second())
}

/// Renders the exposition text.
pub fn render(
    c: &Counters,
    h: &Health,
    unfinished: &[(OpKind, OpState, i64)],
    last_tick: Option<i64>,
) -> String {
    let mut o = Out(String::with_capacity(4096));
    let g = c.0.lock().expect("metrics lock");

    o.head(
        "backup_runs_total",
        "counter",
        "Finished backup attempts per destination.",
    );
    for ((s, r, res), n) in &g.backup_runs {
        o.sample(
            "backup_runs_total",
            &[
                ("source_id", &s.to_string()),
                ("repository_id", &r.to_string()),
                ("result", res),
            ],
            n,
        );
    }
    o.head(
        "backup_bytes_processed_total",
        "counter",
        "Logical bytes read from sources by successful backups (before deduplication).",
    );
    for ((s, r), n) in &g.bytes_processed {
        o.sample(
            "backup_bytes_processed_total",
            &[
                ("source_id", &s.to_string()),
                ("repository_id", &r.to_string()),
            ],
            n,
        );
    }

    let dests: Vec<_> = h
        .sources
        .iter()
        .flat_map(|s| s.destinations.iter())
        .filter(|d| d.status != Status::Disabled)
        .collect();
    type DestGauge = fn(&health::DestinationHealth) -> Option<i64>;
    let gauges: [(&str, &str, DestGauge); 4] = [
        (
            "last_backup_success_timestamp_seconds",
            "Time of the latest successful backup.",
            |d| ts(&d.last_success_at),
        ),
        (
            "last_backup_attempt_timestamp_seconds",
            "Time the latest backup attempt finished.",
            |d| ts(&d.last_attempt_at),
        ),
        (
            "backup_age_seconds",
            "Seconds since the latest successful backup.",
            |d| d.age_seconds,
        ),
        (
            "backup_freshness_limit_seconds",
            "Configured freshness objective (max_backup_age).",
            |d| d.max_backup_age_seconds,
        ),
    ];
    for (name, help, f) in gauges {
        o.head(name, "gauge", help);
        for d in &dests {
            if let Some(v) = f(d) {
                o.sample(
                    name,
                    &[
                        ("source_id", &d.source_id.to_string()),
                        ("repository_id", &d.repository_id.to_string()),
                    ],
                    v,
                );
            }
        }
    }
    o.head(
        "destination_healthy",
        "gauge",
        "1 if the destination holds a current, complete backup and the latest attempt succeeded.",
    );
    for d in &dests {
        o.sample(
            "destination_healthy",
            &[
                ("source_id", &d.source_id.to_string()),
                ("repository_id", &d.repository_id.to_string()),
            ],
            u8::from(d.status == Status::Healthy),
        );
    }
    o.head(
        "source_healthy",
        "gauge",
        "1 if every enabled destination of the source is healthy.",
    );
    for s in h.sources.iter().filter(|s| s.status != Status::Disabled) {
        o.sample(
            "source_healthy",
            &[("source_id", &s.source_id.to_string())],
            u8::from(s.status == Status::Healthy),
        );
    }
    o.head(
        "repository_reachable",
        "gauge",
        "1 if the latest repository access succeeded (omitted while unknown).",
    );
    for r in &h.repositories {
        if let Some(ok) = r.reachable {
            o.sample(
                "repository_reachable",
                &[("repository_id", &r.repository_id.to_string())],
                u8::from(ok),
            );
        }
    }
    o.head(
        "last_repository_check_success_timestamp_seconds",
        "gauge",
        "Time of the latest successful integrity check by type (full_data implies metadata).",
    );
    for r in &h.repositories {
        for (kind, at) in [
            ("metadata", &r.last_check_success_at),
            ("full_data", &r.last_full_check_success_at),
        ] {
            if let Some(v) = ts(at) {
                o.sample(
                    "last_repository_check_success_timestamp_seconds",
                    &[
                        ("repository_id", &r.repository_id.to_string()),
                        ("check_type", kind),
                    ],
                    v,
                );
            }
        }
    }
    o.head(
        "last_repository_maintenance_success_timestamp_seconds",
        "gauge",
        "Time of the latest successful forget or prune.",
    );
    for r in &h.repositories {
        for (kind, at) in [
            ("forget", &r.last_forget_success_at),
            ("prune", &r.last_prune_success_at),
        ] {
            if let Some(v) = ts(at) {
                o.sample(
                    "last_repository_maintenance_success_timestamp_seconds",
                    &[
                        ("repository_id", &r.repository_id.to_string()),
                        ("operation_type", kind),
                    ],
                    v,
                );
            }
        }
    }
    o.head(
        "repository_maintenance_blocked",
        "gauge",
        "1 if forget/prune are refused until an integrity check succeeds.",
    );
    for r in &h.repositories {
        o.sample(
            "repository_maintenance_blocked",
            &[("repository_id", &r.repository_id.to_string())],
            u8::from(r.maintenance_blocked),
        );
    }
    for (name, help, states) in [
        (
            "operations_running",
            "Operations running now.",
            &[OpState::Running, OpState::CancelRequested][..],
        ),
        (
            "operations_queued",
            "Operations waiting for admission or a retry.",
            &[OpState::Queued, OpState::RetryWait][..],
        ),
    ] {
        o.head(name, "gauge", help);
        for k in OpKind::ALL {
            let n: i64 = unfinished
                .iter()
                .filter(|(kind, s, _)| *kind == k && states.contains(s))
                .map(|(_, _, n)| n)
                .sum();
            o.sample(name, &[("operation_type", k.as_str())], n);
        }
    }
    o.head(
        "operation_duration_seconds",
        "histogram",
        "Duration of finished operation attempts.",
    );
    for ((kind, res), hist) in &g.durations {
        for (i, b) in BUCKETS.iter().enumerate() {
            o.sample(
                "operation_duration_seconds_bucket",
                &[
                    ("operation_type", kind),
                    ("result", res),
                    ("le", &b.to_string()),
                ],
                hist.counts[i],
            );
        }
        o.sample(
            "operation_duration_seconds_bucket",
            &[("operation_type", kind), ("result", res), ("le", "+Inf")],
            hist.count,
        );
        o.sample(
            "operation_duration_seconds_sum",
            &[("operation_type", kind), ("result", res)],
            hist.sum,
        );
        o.sample(
            "operation_duration_seconds_count",
            &[("operation_type", kind), ("result", res)],
            hist.count,
        );
    }
    o.head(
        "scheduler_last_tick_timestamp_seconds",
        "gauge",
        "Time of the latest scheduler loop iteration.",
    );
    if let Some(t) = last_tick {
        o.sample("scheduler_last_tick_timestamp_seconds", &[], t);
    }
    o.0
}

/// `GET /metrics`.
pub async fn handler(State(st): State<AppState>) -> Response {
    let built = async {
        let h = health::compute(&st).await?;
        let unfinished = st.store().unfinished_counts().await?;
        Ok::<_, crate::store::StoreError>(render(
            st.counters(),
            &h,
            &unfinished,
            st.scheduler().last_tick(),
        ))
    };
    match built.await {
        Ok(text) => {
            let mut res = (StatusCode::OK, text).into_response();
            res.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
            );
            res
        }
        Err(e) => {
            tracing::error!(error = %e, "metrics unavailable");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}
