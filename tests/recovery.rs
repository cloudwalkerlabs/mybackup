//! M3 end-to-end: snapshots, tree browsing, downloads and restores through the HTTP API
//! against real local repositories.

mod common;

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use common::harness::*;
use common::{canonical, make_fixture, sha256_bytes, sha256_file, tree_manifest, without_prefix};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

struct Setup {
    h: Harness,
    repo: String,
    source: String,
    snapshot: String,
    /// Canonical source directory (as recorded in the snapshot).
    data: PathBuf,
}

async fn setup() -> Setup {
    let h = Harness::start_with(with_restore_root).await;
    let repo = h.create_repo("nas").await;
    h.init_repository(&repo).await;
    let data = h.path("data/apps");
    make_fixture(&data, 7);
    let data = canonical(&data);
    let (source, run) = h.back_up("apps", &data, &[&repo]).await;
    assert_eq!(run["state"], "succeeded", "{run}");
    let snapshot = run["destinations"][0]["snapshot_id"]
        .as_str()
        .unwrap()
        .to_string();
    Setup {
        h,
        repo,
        source,
        snapshot,
        data,
    }
}

impl Setup {
    fn snap(&self, rest: &str) -> String {
        format!(
            "/api/v1/repositories/{}/snapshots/{}{rest}",
            self.repo, self.snapshot
        )
    }

    fn data_path(&self, rel: &str) -> String {
        let p = if rel.is_empty() {
            self.data.clone()
        } else {
            self.data.join(rel)
        };
        p.to_str().unwrap().to_string()
    }

    async fn download(&self, query: &[(&str, &str)]) -> reqwest::Response {
        self.h
            .req(Method::GET, &with_query(&self.snap("/file"), query))
            .send()
            .await
            .unwrap()
    }

    async fn restore(&self, body: Value) -> Value {
        let (s, v) = self.h.post(&self.snap("/restore"), body).await;
        assert_eq!(s, StatusCode::ACCEPTED, "{v}");
        assert_eq!(v["kind"], "restore");
        self.h
            .wait_finished(&format!("/api/v1/operations/{}", v["id"].as_str().unwrap()))
            .await
    }

    fn restore_root(&self) -> PathBuf {
        self.h.path("restore")
    }
}

/// `path` with an encoded query string (reqwest's `query` feature is not enabled).
fn with_query<K: AsRef<str>, V: AsRef<str>>(path: &str, pairs: &[(K, V)]) -> String {
    let mut u = reqwest::Url::parse(&format!("http://x{path}")).unwrap();
    {
        let mut q = u.query_pairs_mut();
        for (k, v) in pairs {
            q.append_pair(k.as_ref(), v.as_ref());
        }
    }
    format!("{}?{}", u.path(), u.query().unwrap_or(""))
}

fn names(listing: &Value) -> Vec<String> {
    listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn snapshots_are_listed_per_repository_and_per_source() {
    let t = setup().await;
    let (s, v) =
        t.h.get(&format!("/api/v1/repositories/{}/snapshots", t.repo))
            .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    let snap = &items[0];
    assert_eq!(snap["id"], t.snapshot.as_str());
    assert_eq!(snap["source_id"], t.source.as_str());
    assert_eq!(snap["managed"], true);
    assert_eq!(snap["incomplete"], false);
    assert_eq!(snap["paths"][0], t.data_path(""));
    // Rustic counts symlinks as files.
    assert_eq!(snap["summary"]["files"], 6, "{snap}");

    let (s, one) = t.h.get(&t.snap("")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(one["id"], snap["id"]);

    let (s, v) =
        t.h.get(&format!("/api/v1/sources/{}/snapshots", t.source))
            .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["repositories"][0]["repository_id"], t.repo.as_str());
    assert_eq!(v["repositories"][0]["total"], 1);
    assert_eq!(
        v["repositories"][0]["snapshots"][0]["id"],
        t.snapshot.as_str()
    );

    // A second snapshot: newest first, cursor pagination.
    let (_, accepted) =
        t.h.post(&format!("/api/v1/sources/{}/runs", t.source), json!({}))
            .await;
    let run =
        t.h.wait_finished(&format!(
            "/api/v1/runs/{}",
            accepted["run"]["id"].as_str().unwrap()
        ))
        .await;
    let newer = run["destinations"][0]["snapshot_id"].as_str().unwrap();
    let base = format!("/api/v1/repositories/{}/snapshots?limit=1", t.repo);
    let (_, p1) = t.h.get(&base).await;
    assert_eq!(p1["items"][0]["id"], newer);
    let cursor = p1["next_cursor"].as_str().unwrap();
    let (_, p2) = t.h.get(&format!("{base}&cursor={cursor}")).await;
    assert_eq!(p2["items"][0]["id"], t.snapshot.as_str());
    assert!(p2["next_cursor"].is_null());
    let (_, filtered) =
        t.h.get(&format!(
            "/api/v1/repositories/{}/snapshots?source_id={}",
            t.repo,
            uuid::Uuid::new_v4()
        ))
        .await;
    assert_eq!(filtered["items"].as_array().unwrap().len(), 0);

    // Errors.
    let (s, v) =
        t.h.get(&format!("/api/v1/repositories/{}/snapshots/abc", t.repo))
            .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_snapshot_id"))
    );
    let (s, v) =
        t.h.get(&format!(
            "/api/v1/repositories/{}/snapshots/{}",
            t.repo,
            "0".repeat(64)
        ))
        .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found")),
        "{v}"
    );
    let (s, _) =
        t.h.get(&format!(
            "/api/v1/repositories/{}/snapshots",
            uuid::Uuid::new_v4()
        ))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn tree_is_lazy_paginated_and_lossless() {
    let t = setup().await;
    let (s, root) = t.h.get(&t.snap("/tree")).await;
    assert_eq!(s, StatusCode::OK, "{root}");
    assert_eq!(root["directory"]["path"], "/");
    let (s, dir) =
        t.h.call(
            Method::GET,
            &format!("{}?path={}", t.snap("/tree"), t.data_path("")),
            None,
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{dir}");
    assert_eq!(
        names(&dir),
        [
            "dir",
            "empty.txt",
            "hello.txt",
            "link-to-hello",
            "non-utf8-\u{fffd}\u{fffd}.txt"
        ]
    );
    let e = |name: &str| {
        dir["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(e("dir")["type"], "dir");
    assert_eq!(e("dir")["has_children"], true);
    assert_eq!(e("hello.txt")["type"], "file");
    assert_eq!(e("hello.txt")["size"], 12);
    assert_eq!(e("hello.txt")["mode"], 0o640);
    let dir_mode = std::fs::metadata(t.data.join("dir")).unwrap();
    assert_eq!(
        e("dir")["mode"],
        std::os::unix::fs::PermissionsExt::mode(&dir_mode.permissions()) & 0o7777,
        "permission bits only, not Go's type flags"
    );
    assert_eq!(e("link-to-hello")["type"], "symlink");
    assert_eq!(e("link-to-hello")["link_target"], "hello.txt");
    let odd = e("non-utf8-\u{fffd}\u{fffd}.txt");
    assert_eq!(odd["utf8"], false);
    assert_eq!(e("hello.txt")["path"], t.data_path("hello.txt"));
    assert!(
        e("hello.txt").get("utf8").is_none(),
        "exact paths omit `utf8`"
    );

    // Pages of two, following the cursor, give the same entries.
    let mut all = vec![];
    let mut cursor: Option<String> = None;
    loop {
        let mut q = vec![("path", t.data_path("")), ("limit", "2".into())];
        if let Some(c) = &cursor {
            q.push(("cursor", c.clone()));
        }
        let page: Value =
            t.h.req(Method::GET, &with_query(&t.snap("/tree"), &q))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
        all.extend(names(&page));
        match page["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_string()),
            None => break,
        }
    }
    assert_eq!(all, names(&dir));

    // A subdirectory through its token.
    let token = e("dir")["token"].as_str().unwrap().to_string();
    let (s, sub) = t.h.get(&format!("{}?token={token}", t.snap("/tree"))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(names(&sub), ["small.bin", "sub"]);

    // Not a directory, missing, malicious.
    let file_token = e("hello.txt")["token"].as_str().unwrap().to_string();
    let (s, v) =
        t.h.get(&format!("{}?token={file_token}", t.snap("/tree")))
            .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, Some("unsupported_node"))
    );
    let (s, _) = t.h.get(&format!("{}?path=/nope", t.snap("/tree"))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    for bad in ["/../etc", "..", "/a/./b"] {
        let res =
            t.h.req(Method::GET, &with_query(&t.snap("/tree"), &[("path", bad)]))
                .send()
                .await
                .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{bad}");
        let v: Value = res.json().await.unwrap();
        assert_eq!(v["code"], "invalid_snapshot_path");
    }
    let (s, _) = t.h.get(&format!("{}?token=!!", t.snap("/tree"))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let (s, _) =
        t.h.get(&format!("{}?token=Lw&path=/", t.snap("/tree")))
            .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn files_download_byte_exact_and_only_regular_files() {
    let t = setup().await;
    let res = t.download(&[("path", &t.data_path("hello.txt"))]).await;
    assert_eq!(res.status(), StatusCode::OK);
    let h = res.headers();
    assert_eq!(h["content-type"], "application/octet-stream");
    assert_eq!(h["content-length"], "12");
    assert_eq!(
        h["content-disposition"],
        "attachment; filename=\"hello.txt\"; filename*=UTF-8''hello.txt"
    );
    assert_eq!(h["x-content-type-options"], "nosniff");
    assert_eq!(res.bytes().await.unwrap().as_ref(), b"hello world\n");

    let res = t
        .download(&[("path", &t.data_path("dir/sub/big.bin"))])
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = res.bytes().await.unwrap();
    assert_eq!(body.len(), 12 << 20);
    assert_eq!(
        sha256_bytes(&body),
        sha256_file(&t.data.join("dir/sub/big.bin"))
    );

    // A name that is not UTF-8, through its token: an ASCII fallback name only.
    let raw = t.data.join(OsStr::from_bytes(b"non-utf8-\xff\xfe.txt"));
    let token = backup_manager::recovery::encode_token(&raw);
    let res = t.download(&[("token", &token)]).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()["content-disposition"],
        "attachment; filename=\"non-utf8-__.txt\""
    );
    assert_eq!(res.bytes().await.unwrap().as_ref(), b"weird name\n");

    // Empty file.
    let res = t.download(&[("path", &t.data_path("empty.txt"))]).await;
    assert_eq!(res.headers()["content-length"], "0");
    assert!(res.bytes().await.unwrap().is_empty());

    for (path, status, code) in [
        ("dir", StatusCode::UNPROCESSABLE_ENTITY, "unsupported_node"),
        (
            "link-to-hello",
            StatusCode::UNPROCESSABLE_ENTITY,
            "unsupported_node",
        ),
        ("missing.txt", StatusCode::NOT_FOUND, "not_found"),
    ] {
        let res = t.download(&[("path", &t.data_path(path))]).await;
        assert_eq!(res.status(), status, "{path}");
        let v: Value = res.json().await.unwrap();
        assert_eq!(v["code"], code, "{path}");
    }
    let res = t.download(&[("path", "/../../etc/passwd")]).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    let res = t.download(&[("path", "/x\0y")]).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn full_and_selected_restores_are_byte_exact() {
    let t = setup().await;
    let expected = without_prefix(&tree_manifest(&t.data), b"cache");

    // Preview: nothing written, counts and a usable target.
    let (s, p) =
        t.h.post(&t.snap("/restore/preview"), json!({"target": "full"}))
            .await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert_eq!(p["can_restore"], true, "{p}");
    assert_eq!(p["files"], 5);
    assert_eq!(p["symlinks"], 1);
    assert_eq!(p["target_exists"], false);
    assert!(p["bytes"].as_u64().unwrap() > 12 << 20);
    assert!(p["free_bytes"].as_u64().unwrap() > 0);
    assert_eq!(p["target_relative"], "full");
    assert!(!t.restore_root().join("full").exists());

    // Full snapshot: every snapshot path keeps its full path below the target.
    let op = t.restore(json!({"target": "full"})).await;
    assert_eq!(op["state"], "succeeded", "{op}");
    assert_eq!(
        op["params"]["restore"]["target"],
        t.restore_root().join("full").to_str().unwrap()
    );
    assert_eq!(op["result"]["restore"]["files_restored"], 5, "{op}");
    let restored = t
        .restore_root()
        .join("full")
        .join(t.data.strip_prefix("/").unwrap());
    assert_eq!(
        tree_manifest(&restored),
        expected,
        "modes, symlinks, content"
    );

    // Selected paths, one of them not UTF-8 (by token), into a nested new target.
    let odd = t.data.join(OsStr::from_bytes(b"non-utf8-\xff\xfe.txt"));
    let op = t
        .restore(json!({
            "target": "incident/sel",
            "paths": [t.data_path("dir/small.bin")],
            "tokens": [backup_manager::recovery::encode_token(&odd)],
        }))
        .await;
    assert_eq!(op["state"], "succeeded", "{op}");
    let sel = t.restore_root().join("incident/sel");
    let under = |p: &Path| sel.join(p.strip_prefix("/").unwrap());
    assert_eq!(
        sha256_file(&under(&t.data.join("dir/small.bin"))),
        sha256_file(&t.data.join("dir/small.bin"))
    );
    assert_eq!(std::fs::read(under(&odd)).unwrap(), b"weird name\n");
    assert!(
        !under(&t.data.join("hello.txt")).exists(),
        "only the selection"
    );

    // The same target again: refused before writing (conflict policy `fail`).
    let (_, p) =
        t.h.post(
            &t.snap("/restore/preview"),
            json!({"target": "incident/sel"}),
        )
        .await;
    assert_eq!(p["can_restore"], false);
    assert_eq!(p["target_nonempty"], true);
    let op = t.restore(json!({"target": "incident/sel"})).await;
    assert_eq!(op["state"], "failed");
    assert_eq!(op["error"]["category"], "restore_conflict", "{op}");
    // Overwriting is explicit and keeps unrelated files.
    std::fs::write(sel.join("unrelated"), b"keep").unwrap();
    let op = t
        .restore(json!({"target": "incident/sel", "conflict": "overwrite"}))
        .await;
    assert_eq!(op["state"], "succeeded", "{op}");
    assert_eq!(std::fs::read(sel.join("unrelated")).unwrap(), b"keep");
    assert_eq!(tree_manifest(&under(&t.data)), expected);

    // Idempotency-Key: a repeated request returns the same operation.
    let send = || {
        t.h.req(Method::POST, &t.snap("/restore"))
            .header("Idempotency-Key", "restore-1")
            .json(&json!({"target": "idem"}))
            .send()
    };
    let a: Value = send().await.unwrap().json().await.unwrap();
    let b: Value = send().await.unwrap().json().await.unwrap();
    assert_eq!(a["id"], b["id"]);

    // Default target: a fresh directory named after the time and snapshot.
    let op = t
        .restore(json!({"paths": [t.data_path("hello.txt")]}))
        .await;
    assert_eq!(op["state"], "succeeded", "{op}");
    let target = op["params"]["restore"]["target"].as_str().unwrap();
    assert!(
        target.starts_with(t.restore_root().join("restore-").to_str().unwrap())
            && target.ends_with(&t.snapshot[..8]),
        "{target}"
    );
}

#[tokio::test]
async fn restore_requests_cannot_escape_the_restore_root() {
    let t = setup().await;
    let outside = t.h.path("outside");
    std::fs::create_dir_all(&outside).unwrap();
    for (body, field) in [
        (json!({"target": "../outside"}), "target"),
        (json!({"target": outside}), "target"),
        (json!({"target": "a/../../outside"}), "target"),
        (json!({"target": ""}), "target"),
        (json!({"paths": ["/../etc"]}), "paths[0]"),
        (json!({"tokens": ["%%"]}), "tokens[0]"),
        (json!({"paths": ["/a", "/a/b"]}), "paths"),
    ] {
        for ep in ["/restore", "/restore/preview"] {
            let (s, v) = t.h.post(&t.snap(ep), body.clone()).await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body} {v}");
            assert_eq!(
                codes(&v),
                ("validation_failed".into(), vec![field.to_string()])
            );
        }
    }
    let (s, v) =
        t.h.post(&t.snap("/restore"), json!({"target": "x", "unknown": 1}))
            .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");

    // A symlink inside the restore root pointing outside is not followed.
    std::os::unix::fs::symlink(&outside, t.restore_root().join("trap")).unwrap();
    let (s, v) =
        t.h.post(&t.snap("/restore/preview"), json!({"target": "trap/inner"}))
            .await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::CONFLICT, Some("restore_conflict")),
        "{v}"
    );
    let op = t.restore(json!({"target": "trap/inner"})).await;
    assert_eq!(op["state"], "failed", "{op}");
    assert_eq!(op["error"]["category"], "restore_conflict", "{op}");
    let op = t
        .restore(json!({"target": "trap", "conflict": "overwrite"}))
        .await;
    assert_eq!(op["state"], "failed", "{op}");
    assert_eq!(
        std::fs::read_dir(&outside).unwrap().count(),
        0,
        "nothing escaped"
    );

    // Missing snapshot / path: the operation fails without writing.
    let missing = format!(
        "/api/v1/repositories/{}/snapshots/{}/restore",
        t.repo,
        "0".repeat(64)
    );
    let (_, v) = t.h.post(&missing, json!({"target": "m"})).await;
    let op =
        t.h.wait_finished(&format!("/api/v1/operations/{}", v["id"].as_str().unwrap()))
            .await;
    assert_eq!(op["error"]["category"], "not_found", "{op}");
    assert!(!t.restore_root().join("m").exists());
}

#[tokio::test]
async fn restores_are_disabled_without_a_restore_root() {
    let h = Harness::start().await;
    let repo = h.create_repo("nas").await;
    let path = format!(
        "/api/v1/repositories/{repo}/snapshots/{}/restore",
        "a".repeat(64)
    );
    let (s, v) = h.post(&path, json!({})).await;
    assert_eq!(
        (s, v["code"].as_str()),
        (StatusCode::CONFLICT, Some("restore_disabled"))
    );
    let (s, _) = h.post(&format!("{path}/preview"), json!({})).await;
    assert_eq!(s, StatusCode::CONFLICT);
}

#[tokio::test]
async fn reads_are_refused_during_a_check_and_resume_after_it() {
    let t = setup().await;
    // Warm the cache, then queue a full-data check; a check is exclusive and new reads are
    // refused (not queued behind it) until it finished.
    let (s, _) = t.h.get(&t.snap("/tree")).await;
    assert_eq!(s, StatusCode::OK);
    let (_, check) =
        t.h.post(
            &format!("/api/v1/repositories/{}/checks", t.repo),
            json!({"read_data": true}),
        )
        .await;
    loop {
        let res = t.h.req(Method::GET, &t.snap("/tree")).send().await.unwrap();
        if res.status() == StatusCode::CONFLICT {
            assert!(res.headers().contains_key("retry-after"));
            let v: Value = res.json().await.unwrap();
            assert_eq!(v["code"], "repository_busy");
        }
        let (_, op) =
            t.h.get(&format!(
                "/api/v1/operations/{}",
                check["id"].as_str().unwrap()
            ))
            .await;
        if op["state"] == "succeeded" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // The operation is recorded as finished just before its worker slot is released, so a
    // read can still be refused (with `retry-after`) for a moment: retry as a client would.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let (s, _) = t.h.get(&t.snap("/tree")).await;
        if s == StatusCode::OK {
            break;
        }
        assert_eq!(s, StatusCode::CONFLICT, "reads resume after the check");
        assert!(
            std::time::Instant::now() < deadline,
            "reads resume after the check"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
#[ignore = "needs S3-compatible endpoint (BM_TEST_S3_ENDPOINT)"]
async fn s3_snapshot_browse_download_and_restore() {
    let endpoint = std::env::var("BM_TEST_S3_ENDPOINT").expect("BM_TEST_S3_ENDPOINT not set");
    let bucket = std::env::var("BM_TEST_S3_BUCKET").unwrap_or_else(|_| "bm-test".into());
    let access = std::env::var("BM_TEST_S3_ACCESS_KEY").unwrap_or_else(|_| "minioadmin".into());
    if std::env::var_os("BM_TEST_S3_SECRET_KEY").is_none() {
        // SAFETY: set before the server starts; no other thread reads the environment yet.
        unsafe { std::env::set_var("BM_TEST_S3_SECRET_KEY", "minioadmin") };
    }
    let h = Harness::start_with(with_restore_root).await;
    let (s, v) = h
        .post(
            "/api/v1/repositories",
            json!({
                "name": "offsite",
                "backend": "s3",
                "location": format!("s3://{bucket}/recovery-{}", uuid::Uuid::new_v4()),
                "s3": {"endpoint": endpoint, "access_key_id": access,
                       "secret_access_key": {"env": "BM_TEST_S3_SECRET_KEY"}},
                "password": {"file": h.path("secrets/repo")},
            }),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let repo = v["id"].as_str().unwrap().to_string();
    h.init_repository(&repo).await;
    let data = h.path("data/apps");
    make_fixture(&data, 9);
    let data = canonical(&data);
    let (_, run) = h.back_up("apps", &data, &[&repo]).await;
    assert_eq!(run["state"], "succeeded", "{run}");
    let snap = run["destinations"][0]["snapshot_id"].as_str().unwrap();
    let base = format!("/api/v1/repositories/{repo}/snapshots/{snap}");

    let (s, tree) = h
        .get(&with_query(
            &format!("{base}/tree"),
            &[("path", data.to_str().unwrap())],
        ))
        .await;
    assert_eq!(s, StatusCode::OK, "{tree}");
    assert_eq!(names(&tree).len(), 5);
    let big = data.join("dir/sub/big.bin");
    let body = h
        .req(
            Method::GET,
            &with_query(&format!("{base}/file"), &[("path", big.to_str().unwrap())]),
        )
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(sha256_bytes(&body), sha256_file(&big));

    let (s, v) = h
        .post(&format!("{base}/restore"), json!({"target": "s3"}))
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    let op = h
        .wait_finished(&format!("/api/v1/operations/{}", v["id"].as_str().unwrap()))
        .await;
    assert_eq!(op["state"], "succeeded", "{op}");
    let restored = h.path("restore/s3").join(data.strip_prefix("/").unwrap());
    assert_eq!(
        tree_manifest(&restored),
        without_prefix(&tree_manifest(&data), b"cache")
    );
}
