//! M2 end-to-end: runs fanned out to real local repositories through the HTTP API.

mod common;

use std::time::Duration;

use backup_manager::engine::{self, OpContext};
use common::harness::*;
use common::{local_spec, make_fixture};
use reqwest::StatusCode;
use serde_json::{Value, json};

const UNFINISHED: [&str; 4] = ["queued", "running", "retry_wait", "cancel_requested"];

/// Polls a run or operation until it reaches a terminal state.
async fn wait_done(h: &Harness, path: &str) -> Value {
    for _ in 0..1200 {
        let (s, v) = h.get(path).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        if !UNFINISHED.contains(&v["state"].as_str().unwrap_or("")) {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{path} did not finish");
}

async fn init_repo(h: &Harness, id: &str) {
    let (s, v) = h
        .post(&format!("/api/v1/repositories/{id}/init"), json!({}))
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    let op = wait_done(
        h,
        &format!("/api/v1/operations/{}", v["id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(op["state"], "succeeded", "{op}");
    assert_eq!(op["kind"], "init");
}

async fn create_source(h: &Harness, name: &str, repos: &[&str]) -> String {
    let data = h.path(&format!("data/{name}"));
    make_fixture(&data, 7);
    let dests: Vec<Value> = repos
        .iter()
        .map(|r| json!({"repository_id": r, "retention": {"last": 3}}))
        .collect();
    let (s, v) = h
        .post(
            "/api/v1/sources",
            json!({"name": name, "paths": [data], "exclude": ["cache"], "destinations": dests}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    v["id"].as_str().unwrap().to_string()
}

async fn trigger(h: &Harness, source: &str, body: Value) -> Value {
    let (s, v) = h
        .post(&format!("/api/v1/sources/{source}/runs"), body)
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    v
}

fn dest<'a>(run: &'a Value, repo: &str) -> &'a Value {
    run["destinations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["repository_id"] == repo)
        .unwrap()
}

fn snapshots(h: &Harness, name: &str) -> Vec<engine::SnapshotInfo> {
    let mut spec = local_spec(&h.path(&format!("repos/{name}")));
    spec.password = engine::Secret::new(REPO_PW);
    // The engine is blocking; run it on a plain thread, not a runtime worker.
    std::thread::spawn(move || {
        engine::open(&spec, &OpContext::default())
            .unwrap()
            .snapshots()
            .unwrap()
    })
    .join()
    .unwrap()
}

#[tokio::test]
async fn one_destination_fails_the_other_succeeds_and_only_the_failed_one_is_retried() {
    let h = Harness::start().await;
    let a = h.create_repo("a").await;
    let b = h.create_repo("b").await;
    init_repo(&h, &a).await; // b is left uninitialized: its backup fails
    let s = create_source(&h, "apps", &[&a, &b]).await;

    let accepted = trigger(&h, &s, json!({})).await;
    assert_eq!(accepted["disposition"], "created");
    let run_id = accepted["run"]["id"].as_str().unwrap().to_string();
    let run = wait_done(&h, &format!("/api/v1/runs/{run_id}")).await;
    assert_eq!(run["state"], "partial", "{run}");
    assert_eq!(run["trigger"], "manual");
    let da = dest(&run, &a);
    assert_eq!(da["state"], "succeeded");
    assert_eq!(da["snapshot_id"].as_str().unwrap().len(), 64);
    assert_eq!(da["result"]["item_errors"], 0);
    assert!(da["result"]["bytes_processed"].as_u64().unwrap() > 12 << 20);
    let db = dest(&run, &b);
    assert_eq!(db["state"], "failed");
    assert_eq!(db["error"]["category"], "not_initialized");
    assert_eq!(db["attempt"], 1, "not retried: not a transient failure");

    // Partial protection is visible and not green.
    let (code, health) = h.get(&format!("/api/v1/sources/{s}/health")).await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(health["status"], "degraded", "{health}");
    let (code, dh) = h
        .get(&format!("/api/v1/sources/{s}/destinations/{b}/health"))
        .await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(dh["status"], "unprotected");
    let (_, rh) = h.get(&format!("/api/v1/repositories/{b}/health")).await;
    assert_eq!(rh["status"], "unavailable");
    assert_eq!(rh["reachable"], false);

    // Fix B and retry only B.
    init_repo(&h, &b).await;
    let retry = trigger(&h, &s, json!({"destinations": [b]})).await;
    let retry_id = retry["run"]["id"].as_str().unwrap().to_string();
    assert_eq!(retry["run"]["destinations"].as_array().unwrap().len(), 1);
    let retry = wait_done(&h, &format!("/api/v1/runs/{retry_id}")).await;
    assert_eq!(retry["state"], "succeeded", "{retry}");

    let (code, health) = h.get(&format!("/api/v1/sources/{s}/health")).await;
    assert_eq!(code, StatusCode::OK, "{health}");
    assert_eq!(health["status"], "healthy");
    let (code, global) = h.get("/api/v1/health").await;
    assert_eq!(code, StatusCode::OK, "{global}");

    // A was backed up exactly once (by the first run), B once (by the retry); both
    // snapshots carry the source and run tags.
    let sa = snapshots(&h, "a");
    let sb = snapshots(&h, "b");
    assert_eq!(sa.len(), 1);
    assert_eq!(sb.len(), 1);
    assert_eq!(sa[0].source_id.as_deref(), Some(s.as_str()));
    assert_eq!(sa[0].run_id.as_deref(), Some(run_id.as_str()));
    assert_eq!(sb[0].run_id.as_deref(), Some(retry_id.as_str()));
    assert_eq!(da["snapshot_id"].as_str(), Some(sa[0].id.as_str()));

    // History lists both runs, newest first.
    let (_, runs) = h.get(&format!("/api/v1/sources/{s}/runs")).await;
    let ids: Vec<&str> = runs["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [retry_id.as_str(), run_id.as_str()]);

    // Metrics reflect the outcome with bounded labels.
    let res = h
        .req(reqwest::Method::GET, "/metrics")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let text = res.text().await.unwrap();
    for line in [
        format!(
            "backup_manager_backup_runs_total{{source_id=\"{s}\",repository_id=\"{b}\",result=\"failed\"}} 1"
        ),
        format!("backup_manager_destination_healthy{{source_id=\"{s}\",repository_id=\"{a}\"}} 1"),
        format!("backup_manager_source_healthy{{source_id=\"{s}\"}} 1"),
        format!("backup_manager_repository_reachable{{repository_id=\"{b}\"}} 1"),
        "backup_manager_operations_running{operation_type=\"backup\"} 0".to_string(),
    ] {
        assert!(text.contains(&line), "missing {line:?} in\n{text}");
    }
    assert!(text.contains("backup_manager_scheduler_last_tick_timestamp_seconds "));
    assert!(
        !text.contains(&h.path("data").display().to_string()),
        "paths leak into metrics"
    );
}

#[tokio::test]
async fn concurrent_sources_share_a_repository_then_check_it() {
    let h = Harness::start().await;
    let r = h.create_repo("shared").await;
    init_repo(&h, &r).await;
    let s1 = create_source(&h, "one", &[&r]).await;
    let s2 = create_source(&h, "two", &[&r]).await;
    let r1 = trigger(&h, &s1, json!({})).await["run"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let r2 = trigger(&h, &s2, json!({})).await["run"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    for id in [&r1, &r2] {
        let run = wait_done(&h, &format!("/api/v1/runs/{id}")).await;
        assert_eq!(run["state"], "succeeded", "{run}");
    }
    let snaps = snapshots(&h, "shared");
    assert_eq!(snaps.len(), 2);
    let mut tagged: Vec<_> = snaps.iter().filter_map(|s| s.source_id.clone()).collect();
    tagged.sort();
    let mut want = vec![s1.clone(), s2.clone()];
    want.sort();
    assert_eq!(tagged, want);

    let (s, op) = h
        .post(&format!("/api/v1/repositories/{r}/checks"), json!({}))
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{op}");
    let op = wait_done(
        &h,
        &format!("/api/v1/operations/{}", op["id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(op["state"], "succeeded", "{op}");
    assert_eq!(op["result"]["check_depth"], "metadata");
    let (code, rh) = h.get(&format!("/api/v1/repositories/{r}/health")).await;
    assert_eq!(code, StatusCode::OK, "{rh}");
    assert_eq!(rh["last_check_ok"], true);
    assert_eq!(rh["last_check_type"], "metadata");
}

#[tokio::test]
async fn aliased_repository_is_refused() {
    let h = Harness::start().await;
    let a = h.create_repo("a").await;
    init_repo(&h, &a).await;
    // Another configuration reaching the same repository through a symlink.
    std::os::unix::fs::symlink(h.path("repos/a"), h.path("repos/alias")).unwrap();
    let mut body = h.repo_body("alias");
    body["location"] = json!(h.path("repos/alias"));
    let (s, v) = h.post("/api/v1/repositories", body).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let alias = v["id"].as_str().unwrap().to_string();
    let src = create_source(&h, "apps", &[&alias]).await;

    let run = trigger(&h, &src, json!({})).await;
    let run = wait_done(
        &h,
        &format!("/api/v1/runs/{}", run["run"]["id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(run["state"], "failed", "{run}");
    assert_eq!(dest(&run, &alias)["error"]["category"], "identity_conflict");
    assert!(snapshots(&h, "a").is_empty(), "nothing was written");
}

#[tokio::test]
async fn run_requests_are_validated() {
    let h = Harness::start().await;
    let a = h.create_repo("a").await;
    let b = h.create_repo("b").await;
    let s = create_source(&h, "apps", &[&a]).await;
    let (code, v) = h
        .post(
            &format!("/api/v1/sources/{s}/runs"),
            json!({"destinations": [b]}),
        )
        .await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        codes(&v),
        ("validation_failed".into(), vec!["destinations[0]".into()])
    );
    let (code, _) = h
        .post(
            &format!("/api/v1/sources/{}/runs", uuid::Uuid::new_v4()),
            json!({}),
        )
        .await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    let (code, _) = h
        .patch(&format!("/api/v1/sources/{s}"), json!({"enabled": false}))
        .await;
    assert_eq!(code, StatusCode::OK);
    let (code, v) = h
        .post(&format!("/api/v1/sources/{s}/runs"), json!({}))
        .await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert_eq!(v["code"], "source_disabled");
    let (code, v) = h.get(&format!("/api/v1/sources/{s}/health")).await;
    assert_eq!(code, StatusCode::OK, "disabled is reported with 200");
    assert_eq!(v["status"], "disabled");

    // Idempotency keys return the same run.
    h.patch(&format!("/api/v1/sources/{s}"), json!({"enabled": true}))
        .await;
    let send = || {
        h.req(reqwest::Method::POST, &format!("/api/v1/sources/{s}/runs"))
            .header("Idempotency-Key", "nightly-2026-12-05")
            .send()
    };
    let first: Value = send().await.unwrap().json().await.unwrap();
    let again: Value = send().await.unwrap().json().await.unwrap();
    assert_eq!(again["disposition"], "idempotent");
    assert_eq!(first["run"]["id"], again["run"]["id"]);
}

#[tokio::test]
async fn restart_during_a_run_neither_duplicates_nor_claims_false_success() {
    let mut h = Harness::start().await;
    let a = h.create_repo("a").await;
    init_repo(&h, &a).await;
    let s = create_source(&h, "apps", &[&a]).await;
    let run = trigger(&h, &s, json!({})).await["run"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // Stop while the backup is (most likely) running: it is cancelled and requeued, or it
    // finished first. Either way the restarted service ends with exactly one snapshot.
    h.restart().await;
    let done = wait_done(&h, &format!("/api/v1/runs/{run}")).await;
    assert_eq!(done["state"], "succeeded", "{done}");
    let snaps = snapshots(&h, "a");
    assert_eq!(snaps.len(), 1, "{snaps:?}");
    assert_eq!(snaps[0].run_id.as_deref(), Some(run.as_str()));
    assert_eq!(
        dest(&done, &a)["snapshot_id"].as_str(),
        Some(snaps[0].id.as_str())
    );
}

#[tokio::test]
async fn events_stream_reports_progress_and_completion() {
    use futures_util::StreamExt;
    let h = Harness::start().await;
    let a = h.create_repo("a").await;
    init_repo(&h, &a).await;
    let s = create_source(&h, "apps", &[&a]).await;
    let res = h
        .req(reqwest::Method::GET, "/api/v1/events")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    let mut body = res.bytes_stream();
    let run = trigger(&h, &s, json!({})).await["run"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let mut text = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    while !(text.contains("event: run")
        && text.contains("\"state\":\"succeeded\"")
        && text.contains(&run))
    {
        let chunk = tokio::time::timeout_at(deadline, body.next())
            .await
            .expect("events before deadline")
            .expect("stream open")
            .unwrap();
        text.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(text.contains("event: operation"), "{text}");
    assert!(text.contains("id: "), "{text}");
}

#[tokio::test]
#[ignore = "needs S3-compatible endpoint (BM_TEST_S3_ENDPOINT)"]
async fn s3_run_to_local_and_s3_destinations() {
    let endpoint = std::env::var("BM_TEST_S3_ENDPOINT").expect("BM_TEST_S3_ENDPOINT not set");
    let bucket = std::env::var("BM_TEST_S3_BUCKET").unwrap_or_else(|_| "bm-test".into());
    let access = std::env::var("BM_TEST_S3_ACCESS_KEY").unwrap_or_else(|_| "minioadmin".into());
    if std::env::var_os("BM_TEST_S3_SECRET_KEY").is_none() {
        // The service resolves the secret reference from its own environment.
        // SAFETY: set before the server starts; no other thread reads the environment yet.
        unsafe { std::env::set_var("BM_TEST_S3_SECRET_KEY", "minioadmin") };
    }
    let h = Harness::start().await;
    let local = h.create_repo("local").await;
    let (s, v) = h
        .post(
            "/api/v1/repositories",
            json!({
                "name": "offsite",
                "backend": "s3",
                "location": format!("s3://{bucket}/runs-{}", uuid::Uuid::new_v4()),
                "s3": {"endpoint": endpoint, "access_key_id": access,
                       "secret_access_key": {"env": "BM_TEST_S3_SECRET_KEY"}},
                "password": {"file": h.path("secrets/repo")},
            }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let s3 = v["id"].as_str().unwrap().to_string();
    init_repo(&h, &local).await;
    init_repo(&h, &s3).await;
    let src = create_source(&h, "apps", &[&local, &s3]).await;
    let run = trigger(&h, &src, json!({})).await;
    let run = wait_done(
        &h,
        &format!("/api/v1/runs/{}", run["run"]["id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(run["state"], "succeeded", "{run}");
    let (code, health) = h.get(&format!("/api/v1/sources/{src}/health")).await;
    assert_eq!(code, StatusCode::OK, "{health}");
}
