//! Embedded web UI serving and secrets given as values (M5).

mod common;

use std::os::unix::fs::PermissionsExt;

use common::harness::{Harness, codes};
use reqwest::{Method, StatusCode};
use serde_json::json;

const VALUE: &str = "typed-into-the-ui-7c1e";

#[tokio::test]
async fn ui_is_served_behind_auth_with_a_strict_csp() {
    let mut h = Harness::start().await;

    for path in [
        "/",
        "/sources/3f0c5e2a-8d1b-4c55-9a43-1d2f3e4a5b6c",
        "/activity",
    ] {
        let res = h.req(Method::GET, path).send().await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{path}");
        let hd = res.headers();
        assert!(
            hd["content-type"]
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
        assert_eq!(hd["cache-control"], "no-cache");
        let csp = hd["content-security-policy"].to_str().unwrap();
        for d in [
            "script-src 'self'",
            "style-src 'self'",
            "frame-ancestors 'none'",
        ] {
            assert!(csp.contains(d), "{csp}");
        }
        assert!(!csp.contains("unsafe"), "{csp}");
        assert_eq!(hd["x-frame-options"], "DENY");
        assert!(res.text().await.unwrap().contains("<html"));
    }

    let head = h.req(Method::HEAD, "/").send().await.unwrap();
    assert_eq!(head.status(), StatusCode::OK);

    // API, probes and missing files keep their JSON errors; no app shell for them.
    for path in [
        "/api/v1/nope",
        "/api",
        "/health/nope",
        "/assets/missing.js",
        "/x.png",
    ] {
        let (s, v) = h.get(path).await;
        assert_eq!(
            (s, codes(&v).0.as_str()),
            (StatusCode::NOT_FOUND, "not_found"),
            "{path}"
        );
    }
    let (s, _) = h.post("/activity", json!({})).await;
    assert_eq!(s, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(h.get("/metrics").await.0, StatusCode::OK);

    if backup_manager::web::embedded() {
        let html = h
            .req(Method::GET, "/")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let asset = html
            .split('"')
            .find(|s| s.starts_with("/assets/") && s.ends_with(".js"))
            .expect("script asset referenced");
        let res = h.req(Method::GET, asset).send().await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(
            res.headers()["content-type"]
                .to_str()
                .unwrap()
                .contains("javascript")
        );
        assert!(
            res.headers()["cache-control"]
                .to_str()
                .unwrap()
                .contains("immutable")
        );
    }

    // The UI is protected like everything else.
    h.auth = None;
    let res = h.req(Method::GET, "/").send().await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert!(res.headers().contains_key("www-authenticate"));
}

fn managed_secrets(h: &Harness) -> Vec<std::path::PathBuf> {
    match std::fs::read_dir(h.path("state/secrets")) {
        Ok(d) => {
            let mut v: Vec<_> = d.map(|e| e.unwrap().path()).collect();
            v.sort();
            v
        }
        Err(_) => vec![],
    }
}

#[tokio::test]
async fn repository_secrets_given_as_values_are_stored_privately() {
    let h = Harness::start().await;
    let mut body = h.repo_body("nas");
    body["password"] = json!({ "value": format!("{VALUE}\n") });
    let (s, v) = h.post("/api/v1/repositories", body).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!(v["credentials"]["password"], "ok");
    assert!(!v.to_string().contains(VALUE));

    let files = managed_secrets(&h);
    assert_eq!(files.len(), 1);
    let file = &files[0];
    assert_eq!(v["password"]["file"], file.to_str().unwrap());
    assert_eq!(std::fs::read_to_string(file).unwrap(), VALUE);
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(file), 0o600);
    assert_eq!(mode(&h.path("state/secrets")), 0o700);
    let config = std::fs::read_to_string(h.path("config.toml")).unwrap();
    assert!(!config.contains(VALUE));
    assert!(config.contains(file.to_str().unwrap()));

    // The stored password opens the repository.
    h.init_repository(&id).await;
    let (_, t) = h
        .post(&format!("/api/v1/repositories/{id}/test"), json!({}))
        .await;
    assert_eq!(t["ok"], true, "{t}");

    // Replacing the value writes a new file and removes the old one.
    let (s, v) = h
        .patch(
            &format!("/api/v1/repositories/{id}"),
            json!({"password": {"value": "another-value"}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let files2 = managed_secrets(&h);
    assert_eq!(files2.len(), 1);
    assert_ne!(&files2[0], file);
    assert_eq!(v["password"]["file"], files2[0].to_str().unwrap());

    // A failed change leaves the active secret alone and no stray file behind.
    let (s, v) = h
        .patch(
            &format!("/api/v1/repositories/{id}"),
            json!({"password": {"value": "x"}, "timezone": "Mars/Olympus"}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(managed_secrets(&h), files2);

    // Switching to a reference removes the managed file.
    let (s, _) = h
        .patch(
            &format!("/api/v1/repositories/{id}"),
            json!({"password": {"file": h.path("secrets/repo")}}),
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert!(managed_secrets(&h).is_empty());

    // Removing a repository removes its managed secrets.
    let mut body = h.repo_body("offsite");
    body["password"] = json!({ "value": VALUE });
    let (_, v) = h.post("/api/v1/repositories", body).await;
    let id2 = v["id"].as_str().unwrap().to_string();
    assert_eq!(managed_secrets(&h).len(), 1);
    assert_eq!(
        h.delete(&format!("/api/v1/repositories/{id2}")).await.0,
        StatusCode::NO_CONTENT
    );
    assert!(managed_secrets(&h).is_empty());
}

#[tokio::test]
async fn secret_values_are_validated() {
    let h = Harness::start().await;
    let mut body = h.repo_body("nas");
    body["password"] = json!({ "value": VALUE, "file": "/run/secrets/pw" });
    let (s, v) = h.post("/api/v1/repositories", body.clone()).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(codes(&v).1, vec!["password"]);

    body["password"] = json!({ "value": "\n" });
    let (s, v) = h.post("/api/v1/repositories", body.clone()).await;
    assert_eq!(
        (s, codes(&v).1),
        (StatusCode::UNPROCESSABLE_ENTITY, vec!["password".into()])
    );

    // Invalid configuration: nothing is left behind.
    body["password"] = json!({ "value": VALUE });
    body["location"] = json!("relative/path");
    let (s, _) = h.post("/api/v1/repositories", body).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(managed_secrets(&h).is_empty());

    // S3 secret keys can be values too.
    let (s, v) = h
        .post(
            "/api/v1/repositories",
            json!({
                "name": "bucket",
                "backend": "s3",
                "location": "s3://bucket/prefix",
                "s3": {"endpoint": "http://127.0.0.1:9", "access_key_id": "AK",
                       "secret_access_key": {"value": VALUE}},
                "password": {"value": VALUE},
            }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["credentials"]["s3_secret_access_key"], "ok");
    assert_eq!(v["s3"]["region"], "us-east-1");
    assert_eq!(managed_secrets(&h).len(), 2);
}

#[tokio::test]
async fn secret_values_are_refused_in_read_only_mode() {
    let h = Harness::start_with(|o| o.config_read_only = true).await;
    let mut body = h.repo_body("nas");
    body["password"] = json!({ "value": VALUE });
    let (s, v) = h.post("/api/v1/repositories", body).await;
    assert_eq!(
        (s, codes(&v).0.as_str()),
        (StatusCode::CONFLICT, "config_read_only")
    );
    assert!(managed_secrets(&h).is_empty());
}

#[tokio::test]
async fn info_reports_the_restore_root() {
    let h = Harness::start().await;
    let (_, v) = h.get("/api/v1/info").await;
    assert!(v["restore_root"].is_null());
    let h = Harness::start_with(common::harness::with_restore_root).await;
    let (_, v) = h.get("/api/v1/info").await;
    assert!(
        v["restore_root"].as_str().unwrap().ends_with("restore"),
        "{v}"
    );
}
