//! HTTP API integration tests against a real server on an ephemeral port.

use std::path::Path;

mod common;

use backup_manager::engine::{self, BackendSpec, OpContext, RepoSpec, Secret};
use backup_manager::{config, server};
use common::harness::*;
use reqwest::{Method, StatusCode};
use serde_json::json;

#[tokio::test]
async fn authentication_is_required_and_checked() {
    let mut h = Harness::start().await;
    let (s, v) = h.get("/api/v1/info").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["auth_mode"], "basic");

    let saved = h.auth.take();
    let res = h.req(Method::GET, "/api/v1/info").send().await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert!(
        res.headers()["www-authenticate"]
            .to_str()
            .unwrap()
            .starts_with("Basic")
    );
    assert_eq!(res.headers()["content-type"], "application/problem+json");
    for path in ["/health/live", "/health/ready", "/api/v1/sources", "/nope"] {
        assert_eq!(h.get(path).await.0, StatusCode::UNAUTHORIZED, "{path}");
    }
    h.auth = Some(("root".into(), ADMIN_PW.into()));
    assert_eq!(h.get("/api/v1/info").await.0, StatusCode::UNAUTHORIZED);
    h.auth = saved;
}

#[tokio::test]
async fn repeated_failed_logins_are_rate_limited() {
    let mut h = Harness::start().await;
    h.auth = Some(("admin".into(), "wrong".into()));
    let mut statuses = vec![];
    for _ in 0..12 {
        statuses.push(h.get("/api/v1/info").await.0);
    }
    assert_eq!(statuses[..10], [StatusCode::UNAUTHORIZED; 10]);
    assert_eq!(statuses[10], StatusCode::TOO_MANY_REQUESTS);
    // Even the right password is refused while limited.
    h.auth = Some(("admin".into(), ADMIN_PW.into()));
    let res = h.req(Method::GET, "/api/v1/info").send().await.unwrap();
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(res.headers().contains_key("retry-after"));
}

#[tokio::test]
async fn insecure_mode_and_public_liveness() {
    let mut h = Harness::start_with(|o| {
        o.insecure = true;
        o.admin_password_file = None;
    })
    .await;
    h.auth = None;
    let (s, v) = h.get("/api/v1/info").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["auth_mode"], "insecure");
    // CSRF protection still applies without authentication.
    h.csrf = false;
    assert_eq!(
        h.post("/api/v1/config/reload", json!({})).await.0,
        StatusCode::FORBIDDEN
    );

    let mut h = Harness::start_with(|o| o.public_liveness = true).await;
    h.auth = None;
    assert_eq!(h.get("/health/live").await.0, StatusCode::OK);
    assert_eq!(h.get("/health/ready").await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn csrf_and_content_type_checks() {
    let mut h = Harness::start().await;
    h.csrf = false;
    let (s, v) = h.post("/api/v1/repositories", h.repo_body("nas")).await;
    assert_eq!(
        (s, codes(&v).0.as_str()),
        (StatusCode::FORBIDDEN, "csrf_rejected")
    );
    h.csrf = true;

    let res = h
        .req(Method::POST, "/api/v1/repositories")
        .header("Origin", "http://evil.example")
        .json(&h.repo_body("nas"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    let res = h
        .req(Method::POST, "/api/v1/repositories")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body("name=nas")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let origin = h.base.clone();
    let res = h
        .req(Method::POST, "/api/v1/repositories")
        .header("Origin", origin)
        .json(&h.repo_body("nas"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn security_headers_and_errors() {
    let h = Harness::start().await;
    let res = h.req(Method::GET, "/api/v1/info").send().await.unwrap();
    let hd = res.headers();
    assert_eq!(hd["x-content-type-options"], "nosniff");
    assert_eq!(hd["cache-control"], "no-store");
    assert!(
        hd["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("default-src 'none'")
    );
    assert!(hd.contains_key("etag"));

    let (s, v) = h.get("/api/v1/sources/not-a-uuid").await;
    assert_eq!(
        (s, codes(&v).0.as_str()),
        (StatusCode::BAD_REQUEST, "invalid_path")
    );
    let (s, v) = h
        .get(&format!("/api/v1/sources/{}", uuid::Uuid::new_v4()))
        .await;
    assert_eq!(
        (s, codes(&v).0.as_str()),
        (StatusCode::NOT_FOUND, "not_found")
    );
    assert_eq!(v["type"], "urn:backup-manager:problem:not_found");
    let (s, v) = h
        .post("/api/v1/repositories", json!({"name": "x", "bogus": 1}))
        .await;
    assert_eq!(
        (s, codes(&v).0.as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, "invalid_body")
    );
    let (s, _) = h
        .call(Method::PUT, "/api/v1/sources", Some(json!({})))
        .await;
    assert_eq!(s, StatusCode::METHOD_NOT_ALLOWED);
    let big = "x".repeat(300 * 1024);
    let (s, _) = h.post("/api/v1/sources", json!({"name": big})).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn source_and_repository_crud() {
    let h = Harness::start().await;
    let nas = h.create_repo("nas").await;
    let off = h.create_repo("offsite").await;

    let (s, v) = h
        .post(
            "/api/v1/sources",
            json!({
                "name": "Documents",
                "paths": [h.path("data/docs")],
                "exclude": ["**/.cache/**"],
                "timezone": "Australia/Melbourne",
                "max_backup_age": "30h",
                "destinations": [{"repository_id": nas, "cron": "0 2 * * *", "retention": {"daily": 7}}],
            }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    let src = format!("/api/v1/sources/{id}");

    // Add a second destination, then edit and remove it.
    let (s, v) = h
        .post(
            &format!("{src}/destinations"),
            json!({"repository_id": off, "cron": "0 * * * *", "retention": {"daily": 14, "monthly": 12}}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["cron"], "0 * * * *");
    let (s, v) = h
        .patch(
            &format!("{src}/destinations/{off}"),
            json!({"enabled": false, "max_backup_age": "48h", "cron": null}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["enabled"], false);
    assert!(v.get("cron").is_none());
    let (_, v) = h.get(&format!("{src}/destinations")).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 2);

    // A repository in use cannot be removed from the configuration.
    let (s, v) = h.delete(&format!("/api/v1/repositories/{off}")).await;
    assert_eq!(
        (s, codes(&v).0.as_str()),
        (StatusCode::CONFLICT, "repository_in_use")
    );
    assert_eq!(
        h.delete(&format!("{src}/destinations/{off}")).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        h.delete(&format!("/api/v1/repositories/{off}")).await.0,
        StatusCode::NO_CONTENT
    );

    let (s, v) = h.patch(&src, json!({"name": "Docs"})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["name"], "Docs");
    assert_eq!(v["destinations"][0]["cron"], "0 2 * * *");

    let (_, v) = h.get(&format!("/api/v1/repositories/{nas}")).await;
    assert_eq!(v["credentials"]["password"], "ok");
    assert_eq!(v["used_by"], json!([id]));
    assert_eq!(v["keep_delete"], "48h");

    // The config file is the source of truth and holds no secret values.
    let toml = std::fs::read_to_string(h.path("config.toml")).unwrap();
    assert!(toml.contains("name = \"Docs\""));
    assert!(!toml.contains(REPO_PW));
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(
            &std::fs::metadata(h.path("config.toml"))
                .unwrap()
                .permissions()
        ) & 0o777,
        0o600
    );

    assert_eq!(h.delete(&src).await.0, StatusCode::NO_CONTENT);
    assert_eq!(h.get(&src).await.0, StatusCode::NOT_FOUND);

    let (_, v) = h.get("/api/v1/audit-events?limit=100").await;
    let actions: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        [
            "source.delete",
            "source.update",
            "repository.delete",
            "destination.delete",
            "destination.update",
            "destination.create",
            "source.create",
            "repository.create",
            "repository.create",
        ]
    );
}

#[tokio::test]
async fn validation_errors_point_at_fields() {
    let h = Harness::start().await;
    let nas = h.create_repo("nas").await;
    let (s, v) = h
        .post(
            "/api/v1/sources",
            json!({
                "name": "",
                "paths": ["relative/path", h.path("repos/nas/inner")],
                "timezone": "Nowhere/Special",
                "destinations": [{"repository_id": nas, "cron": "0 0 2 * * *", "retention": {}}],
            }),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        codes(&v),
        (
            "validation_failed".into(),
            vec![
                "name".into(),
                "paths[0]".into(),
                "timezone".into(),
                "destinations[0].repository_id".into(),
                "destinations[0].retention".into(),
                "destinations[0].cron".into(),
            ]
        ),
        "{v:#}"
    );
    let (s, v) = h.post("/api/v1/repositories", h.repo_body("NAS")).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(codes(&v).1, ["name"]);
    let (s, v) = h
        .patch(
            &format!("/api/v1/repositories/{nas}"),
            json!({"keep_delete": "1h"}),
        )
        .await;
    assert_eq!(
        (s, codes(&v).1),
        (StatusCode::UNPROCESSABLE_ENTITY, vec!["keep_delete".into()])
    );
    let (s, _) = h
        .patch(
            &format!("/api/v1/repositories/{nas}"),
            json!({"location": "/elsewhere"}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "location is immutable");
}

#[tokio::test]
async fn revisions_guard_concurrent_and_external_edits() {
    let h = Harness::start().await;
    let res = h.req(Method::GET, "/api/v1/sources").send().await.unwrap();
    let etag = res.headers()["etag"].to_str().unwrap().to_string();
    let res = h
        .req(Method::POST, "/api/v1/repositories")
        .header("If-Match", &etag)
        .json(&h.repo_body("nas"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::CREATED);
    // Same (now stale) revision again.
    let res = h
        .req(Method::POST, "/api/v1/repositories")
        .header("If-Match", &etag)
        .json(&h.repo_body("other"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::PRECONDITION_FAILED);

    // An edit made directly to the file is not clobbered by API writes before a reload.
    let path = h.path("config.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        text.replace("name = \"nas\"", "name = \"nas-edited\""),
    )
    .unwrap();
    let (s, v) = h.post("/api/v1/repositories", h.repo_body("other")).await;
    assert_eq!(
        (s, codes(&v).0.as_str()),
        (StatusCode::CONFLICT, "config_changed_on_disk")
    );
    let (s, v) = h.post("/api/v1/config/reload", json!({})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["changed"], true);
    assert_eq!(v["restart_required"], false);
    let (_, v) = h.get("/api/v1/repositories").await;
    assert_eq!(v["items"][0]["name"], "nas-edited");
    assert_eq!(
        h.post("/api/v1/repositories", h.repo_body("other")).await.0,
        StatusCode::CREATED
    );

    // An invalid file is rejected and the active configuration stays.
    std::fs::write(&path, "[[sources]]\nname = 1\n").unwrap();
    let (s, v) = h.post("/api/v1/config/reload", json!({})).await;
    assert_eq!(
        (s, codes(&v).0.as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, "config_parse_failed")
    );
    let (_, v) = h.get("/api/v1/repositories").await;
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn read_only_mode_refuses_changes() {
    let h = Harness::start_with(|o| o.config_read_only = true).await;
    let (_, v) = h.get("/api/v1/info").await;
    assert_eq!(v["config_read_only"], true);
    let (s, v) = h.post("/api/v1/repositories", h.repo_body("nas")).await;
    assert_eq!(
        (s, codes(&v).0.as_str()),
        (StatusCode::CONFLICT, "config_read_only")
    );
    assert_eq!(
        h.post("/api/v1/config/reload", json!({})).await.0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn state_survives_restart() {
    let mut h = Harness::start().await;
    let nas = h.create_repo("nas").await;
    let (s, v) = h
        .post(
            "/api/v1/sources",
            json!({"name": "Docs", "paths": [h.path("data")],
                   "destinations": [{"repository_id": nas, "retention": {"last": 3}}]}),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (_, before) = h.get("/api/v1/info").await;

    h.restart().await;
    let (_, v) = h.get("/api/v1/sources").await;
    assert_eq!(v["items"][0]["name"], "Docs");
    assert_eq!(v["items"][0]["destinations"][0]["retention"]["last"], 3);
    let (_, after) = h.get("/api/v1/info").await;
    assert_eq!(before["config_revision"], after["config_revision"]);
    let (_, v) = h.get("/api/v1/audit-events").await;
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
    assert!(Path::new(&h.path("state/config.last-good.toml")).exists());
    let db = std::fs::read(h.path("state/state.db")).unwrap();
    assert!(!db.windows(REPO_PW.len()).any(|w| w == REPO_PW.as_bytes()));
}

#[tokio::test]
async fn second_instance_on_same_state_dir_is_refused() {
    let h = Harness::start().await;
    let mut o = h.overrides();
    o.listen = Some("127.0.0.1:0".parse().unwrap());
    let err = server::start(config::load(&o).unwrap())
        .await
        .err()
        .unwrap();
    assert!(err.to_string().contains("instance lock"), "{err}");
}

#[tokio::test]
async fn readiness_and_repository_test() {
    let h = Harness::start().await;
    let (s, v) = h.get("/health/ready").await;
    assert_eq!((s, v["status"].as_str()), (StatusCode::OK, Some("ready")));

    let id = h.create_repo("nas").await;
    let test = format!("/api/v1/repositories/{id}/test");
    let (s, v) = h.post(&test, json!({})).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        (v["ok"].as_bool(), v["error"]["category"].as_str()),
        (Some(false), Some("not_initialized"))
    );

    let spec = RepoSpec {
        backend: BackendSpec::Local {
            path: h.path("repos/nas"),
        },
        password: Secret::new(REPO_PW),
        cache_dir: None,
    };
    let info = tokio::task::spawn_blocking(move || engine::init(&spec, &OpContext::default()))
        .await
        .unwrap()
        .unwrap();
    let (_, v) = h.post(&test, json!({})).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["repository_identity"], info.repository_id.as_str());
    let (_, v) = h.get(&format!("/api/v1/repositories/{id}")).await;
    assert_eq!(
        v["identity"]["repository_identity"],
        info.repository_id.as_str()
    );

    // A second configuration reaching the same repository through a symlink is flagged.
    std::os::unix::fs::symlink(h.path("repos/nas"), h.path("repos/alias")).unwrap();
    let alias = h.create_repo("alias").await;
    let (_, v) = h
        .post(&format!("/api/v1/repositories/{alias}/test"), json!({}))
        .await;
    assert_eq!(v["conflicts_with"], json!([id]), "{v}");

    // Wrong password is reported as a credentials problem without details.
    std::fs::write(h.path("secrets/repo"), "wrong").unwrap();
    let (_, v) = h.post(&test, json!({})).await;
    assert_eq!(v["error"]["category"], "credentials");
    std::fs::remove_file(h.path("secrets/repo")).unwrap();
    let (_, v) = h.post(&test, json!({})).await;
    assert_eq!(v["error"]["category"], "secret_unavailable");
    let (_, v) = h.get(&format!("/api/v1/repositories/{id}")).await;
    assert_eq!(v["credentials"]["password"], "missing");
}

const REST_PW: &str = "rest-http-secret-51c2";

fn managed_secrets(h: &Harness) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(h.path("state/secrets"))
        .map(|d| {
            d.map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[tokio::test]
async fn rest_repository_credentials() {
    let h = Harness::start().await;
    let body = |rest: serde_json::Value| {
        json!({
            "name": "rest",
            "backend": "rest",
            "location": "https://Backup.Example:443/nas/",
            "password": {"file": h.path("secrets/repo")},
            "rest": rest,
        })
    };

    // Shape errors point at fields; credentials in the URL are refused.
    let mut bad = body(json!({"username": "a:b", "password": {"value": REST_PW}}));
    bad["location"] = json!("https://u:p@backup.example/nas");
    let (s, v) = h.post("/api/v1/repositories", bad).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(codes(&v).1, ["location", "rest.username"]);
    assert!(
        managed_secrets(&h).is_empty(),
        "failed create leaves no secret"
    );

    // A secret given as a value is stored as a managed file and never returned.
    let (s, v) = h
        .post(
            "/api/v1/repositories",
            body(json!({"username": "alice", "password": {"value": REST_PW}})),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    let path = format!("/api/v1/repositories/{id}");
    assert_eq!(v["credentials"]["rest_password"], "ok");
    assert_eq!(v["rest"]["username"], "alice");
    assert!(!v.to_string().contains(REST_PW));
    let toml = std::fs::read_to_string(h.path("config.toml")).unwrap();
    assert!(!toml.contains(REST_PW));
    let first = managed_secrets(&h);
    assert_eq!(first.len(), 1);
    assert!(first[0].starts_with(&format!("{id}.rest-password.")));

    // The same server location under another spelling is a duplicate.
    let mut dup = body(serde_json::Value::Null);
    dup["name"] = json!("dup");
    dup["location"] = json!("https://backup.example/nas");
    let (s, v) = h.post("/api/v1/repositories", dup).await;
    assert_eq!(
        (s, codes(&v).1),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            vec!["location".to_string()]
        ),
        "{v}"
    );

    // Replacing the password removes the old managed file.
    let (s, v) = h
        .patch(&path, json!({"rest_password": {"value": "rotated-pw"}}))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let second = managed_secrets(&h);
    assert_eq!(second.len(), 1);
    assert_ne!(second, first);

    // rest_* fields do not apply to other backends, and conflict with removal.
    let local = h.create_repo("nas").await;
    let (s, v) = h
        .patch(
            &format!("/api/v1/repositories/{local}"),
            json!({"rest_username": "x"}),
        )
        .await;
    assert_eq!(
        (s, codes(&v).0.as_str()),
        (StatusCode::CONFLICT, "not_rest")
    );
    let (s, _) = h
        .patch(
            &path,
            json!({"rest_username": "bob", "remove_rest_auth": true}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    // Removing authentication drops the block and its managed secret.
    let (s, v) = h.patch(&path, json!({"remove_rest_auth": true})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(v.get("rest").is_none() && v["credentials"].get("rest_password").is_none());
    assert!(managed_secrets(&h).is_empty());

    // Adding it back needs both fields.
    let (s, _) = h.patch(&path, json!({"rest_username": "alice"})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, v) = h
        .patch(
            &path,
            json!({"rest_username": "alice", "rest_password": {"env": "BM_NOT_SET_REST_PW"}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["credentials"]["rest_password"], "missing");

    // The connectivity test names the unavailable secret instead of trying the server.
    let (_, v) = h.post(&format!("{path}/test"), json!({})).await;
    assert_eq!(v["error"]["category"], "secret_unavailable", "{v}");
}

/// End to end through the API against `scripts/rest-test.sh`: register with credentials,
/// initialize, back up, test.
#[tokio::test]
#[ignore = "needs a REST server (BM_TEST_REST_URL, scripts/rest-test.sh)"]
async fn rest_repository_backup() {
    let base = std::env::var("BM_TEST_REST_URL").expect("BM_TEST_REST_URL not set");
    let h = Harness::start().await;
    let data = h.path("data/docs");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("a.txt"), "hello over REST").unwrap();
    let (s, v) = h
        .post(
            "/api/v1/repositories",
            json!({
                "name": "rest",
                "backend": "rest",
                "location": format!("{base}/api-{}", rand::random::<u64>()),
                "password": {"file": h.path("secrets/repo")},
                "rest": {
                    "username": std::env::var("BM_TEST_REST_USER").unwrap(),
                    "password": {"env": "BM_TEST_REST_PASSWORD"},
                },
            }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    h.init_repository(&id).await;
    let (_, run) = h.back_up("docs", &data, &[&id]).await;
    assert_eq!(run["state"], "succeeded", "{run}");
    let (_, v) = h
        .post(&format!("/api/v1/repositories/{id}/test"), json!({}))
        .await;
    assert_eq!(v["ok"], true, "{v}");
    let (_, v) = h.get(&format!("/api/v1/repositories/{id}/snapshots")).await;
    assert_eq!(v["items"].as_array().map(Vec::len), Some(1), "{v}");
}

#[test]
fn openapi_document_is_current() {
    let generated = backup_manager::api::openapi_yaml();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("openapi/v1.yaml");
    if std::env::var_os("UPDATE_OPENAPI").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &generated).unwrap();
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        committed == generated,
        "openapi/v1.yaml is stale; regenerate with UPDATE_OPENAPI=1 cargo test --test api openapi"
    );
}
