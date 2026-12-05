//! M4 end-to-end: retention preview, approved forget, prune with deferred deletion, checks,
//! and backup/restore afterwards, through the HTTP API against a real local repository.

mod common;

use std::path::{Path, PathBuf};

use backup_manager::engine::{self, BackendSpec, BackupRequest, OpContext, RepoSpec, Secret};
use common::harness::*;
use common::{canonical, make_fixture, tree_manifest};
use reqwest::StatusCode;
use serde_json::{Value, json};

struct Setup {
    h: Harness,
    repo: String,
}

async fn setup() -> Setup {
    let h = Harness::start_with(with_restore_root).await;
    let repo = h.create_repo("nas").await;
    h.init_repository(&repo).await;
    Setup { h, repo }
}

impl Setup {
    async fn source(&self, name: &str, data: &Path, retention: Value) -> String {
        let (s, v) = self
            .h
            .post(
                "/api/v1/sources",
                json!({"name": name, "paths": [data], "destinations": [
                    {"repository_id": self.repo, "retention": retention}]}),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        v["id"].as_str().unwrap().to_string()
    }

    /// Changes a file under `data`, backs the source up and returns the snapshot id.
    async fn run(&self, source: &str, data: &Path, round: u32) -> String {
        std::fs::write(data.join("changing.txt"), format!("{source} round {round}")).unwrap();
        let (s, v) = self
            .h
            .post(&format!("/api/v1/sources/{source}/runs"), json!({}))
            .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{v}");
        let run = self
            .h
            .wait_finished(&format!(
                "/api/v1/runs/{}",
                v["run"]["id"].as_str().unwrap()
            ))
            .await;
        assert_eq!(run["state"], "succeeded", "{run}");
        run["destinations"][0]["snapshot_id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn api(&self, rest: &str) -> String {
        format!("/api/v1/repositories/{}{rest}", self.repo)
    }

    async fn op(&self, v: &Value) -> Value {
        self.h
            .wait_finished(&format!("/api/v1/operations/{}", v["id"].as_str().unwrap()))
            .await
    }

    async fn snapshot_ids(&self) -> Vec<String> {
        let (s, v) = self.h.get(&self.api("/snapshots")).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let mut ids: Vec<String> = v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["id"].as_str().unwrap().to_string())
            .collect();
        ids.sort();
        ids
    }

    fn spec(&self) -> RepoSpec {
        RepoSpec {
            backend: BackendSpec::Local {
                path: self.h.path("repos/nas"),
            },
            password: Secret::new(REPO_PW),
            cache_dir: None,
        }
    }

    fn pack_files(&self) -> usize {
        fn count(p: &Path) -> usize {
            std::fs::read_dir(p)
                .map(|rd| {
                    rd.flatten()
                        .map(|e| {
                            if e.path().is_dir() {
                                count(&e.path())
                            } else {
                                1
                            }
                        })
                        .sum()
                })
                .unwrap_or(0)
        }
        count(&self.h.path("repos/nas/data"))
    }

    async fn check(&self, read_data: bool) -> Value {
        let (s, v) = self
            .h
            .post(&self.api("/checks"), json!({"read_data": read_data}))
            .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{v}");
        self.op(&v).await
    }

    async fn restore(&self, snapshot: &str, target: &str) -> PathBuf {
        let (s, v) = self
            .h
            .post(
                &self.api(&format!("/snapshots/{snapshot}/restore")),
                json!({"target": target}),
            )
            .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{v}");
        let op = self.op(&v).await;
        assert_eq!(op["state"], "succeeded", "{op}");
        self.h.path("restore").join(target)
    }
}

fn ids(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect()
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

#[tokio::test]
async fn approved_retention_and_prune_keep_other_sources_and_unmanaged_snapshots() {
    let t = setup().await;
    let (da, db) = (t.h.path("data/a"), t.h.path("data/b"));
    make_fixture(&da, 1);
    make_fixture(&db, 2);
    let (da, db) = (canonical(&da), canonical(&db));
    let a = t.source("a", &da, json!({"last": 1})).await;
    let b = t.source("b", &db, json!({"last": 2})).await;
    let mut sa = vec![];
    let mut sb = vec![];
    for round in 0..3 {
        sa.push(t.run(&a, &da, round).await);
        sb.push(t.run(&b, &db, round).await);
    }
    // A snapshot of a source this service does not know (another program, a removed
    // source): never forgotten.
    let foreign_data = t.h.path("data/foreign");
    make_fixture(&foreign_data, 3);
    let foreign = {
        let spec = t.spec();
        let data = foreign_data.clone();
        tokio::task::spawn_blocking(move || {
            engine::open(&spec, &OpContext::default())
                .unwrap()
                .backup(&BackupRequest {
                    source_id: "00000000-0000-4000-8000-0000000000ff".into(),
                    run_id: None,
                    paths: vec![data],
                    excludes: vec![],
                    hostname: Some("elsewhere".into()),
                })
                .unwrap()
                .snapshot_id
        })
        .await
        .unwrap()
    };

    // Preview: per-source decisions, unmanaged counted, nothing changed.
    let (s, p) = t.h.post(&t.api("/maintenance/preview"), json!({})).await;
    assert_eq!(s, StatusCode::OK, "{p}");
    let approved = sorted(ids(&p["forget"]));
    assert_eq!(
        approved,
        sorted(vec![sa[0].clone(), sa[1].clone(), sb[0].clone()]),
        "{p:#}"
    );
    assert_eq!(p["kept"], 3);
    assert_eq!(p["unmanaged"], 1);
    assert_eq!(p["blocked"], false);
    let pa = &p["sources"][0];
    assert_eq!(pa["source_id"], a.as_str());
    assert_eq!(
        pa["snapshots"][0]["snapshot_id"],
        sa[2].as_str(),
        "newest first"
    );
    assert_eq!(pa["snapshots"][0]["keep"], true);
    assert!(
        pa["snapshots"][0]["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r.as_str().unwrap().contains("last")),
        "{pa}"
    );
    let notices: Vec<&str> = p["notices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["code"].as_str().unwrap())
        .collect();
    assert!(notices.contains(&"unmanaged_snapshots"), "{notices:?}");
    assert!(p["prune"]["keep_delete"] == "48h", "{p}");
    assert_eq!(t.snapshot_ids().await.len(), 7, "a preview writes nothing");

    // A new backup after the preview: the policy now also selects sa[2], but it was not
    // approved, so it stays.
    sa.push(t.run(&a, &da, 3).await);
    let packs_before = t.pack_files();
    let (s, v) =
        t.h.post(
            &t.api("/maintenance"),
            json!({"forget": approved, "prune": true}),
        )
        .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    let ops = v["operations"].as_array().unwrap();
    assert_eq!(ops[0]["kind"], "forget");
    assert_eq!(ops[1]["kind"], "prune");
    let forget = t.op(&ops[0]).await;
    assert_eq!(forget["state"], "succeeded", "{forget}");
    let r = &forget["result"]["forget"];
    assert_eq!(sorted(ids(&r["removed"])), approved);
    assert_eq!(ids(&r["not_approved"]), vec![sa[2].clone()]);
    assert_eq!(r["unmanaged"], 1);
    let prune = t.op(&ops[1]).await;
    assert_eq!(prune["state"], "succeeded", "{prune}");
    let pr = &prune["result"]["prune"];
    assert!(
        pr["packs_marked"].as_u64().unwrap() + pr["packs_repacked"].as_u64().unwrap() > 0,
        "forgotten data became unreferenced: {pr}"
    );
    assert_eq!(pr["marked_packs_deleted"], 0, "deletion is deferred");
    assert!(pr["bytes_unused"].as_u64().unwrap() > 0, "{pr}");
    assert!(
        t.pack_files() >= packs_before,
        "no pack file deleted within keep_delete ({} → {})",
        packs_before,
        t.pack_files()
    );

    let left = t.snapshot_ids().await;
    assert_eq!(
        left,
        sorted(vec![
            sa[2].clone(),
            sa[3].clone(),
            sb[1].clone(),
            sb[2].clone(),
            foreign.clone()
        ])
    );

    // Integrity after prune, then backup and restore still work.
    for full in [false, true] {
        let c = t.check(full).await;
        assert_eq!(c["state"], "succeeded", "{c}");
    }
    let next = t.run(&a, &da, 4).await;
    let got = t.restore(&next, "after-prune").await;
    assert_eq!(
        tree_manifest(&got.join(da.strip_prefix("/").unwrap())),
        tree_manifest(&da)
    );
    let got = t.restore(&sb[2], "b-kept").await;
    assert_eq!(
        tree_manifest(&got.join(db.strip_prefix("/").unwrap())),
        tree_manifest(&db)
    );
    let got = t.restore(&foreign, "foreign").await;
    let fd = canonical(&foreign_data);
    assert_eq!(
        tree_manifest(&got.join(fd.strip_prefix("/").unwrap())),
        tree_manifest(&fd)
    );

    let (_, h) = t.h.get(&t.api("/health")).await;
    assert_eq!(h["status"], "healthy", "{h}");
    assert!(h["last_prune_success_at"].is_string(), "{h}");
    assert!(h["last_forget_success_at"].is_string(), "{h}");
    assert_eq!(h["maintenance_blocked"], false);
    let metrics =
        t.h.req(reqwest::Method::GET, "/metrics")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
    assert!(
        metrics.contains(&format!(
            "backup_manager_last_repository_maintenance_success_timestamp_seconds{{repository_id=\"{}\",operation_type=\"prune\"}}",
            t.repo
        )),
        "{metrics}"
    );
}

#[tokio::test]
async fn maintenance_requests_are_validated_and_shared_repositories_refuse_prune() {
    let t = setup().await;
    let data = t.h.path("data/a");
    make_fixture(&data, 1);
    let a = t.source("a", &canonical(&data), json!({"last": 1})).await;
    t.run(&a, &canonical(&data), 0).await;

    let (s, v) =
        t.h.post(&t.api("/maintenance"), json!({"forget": ["abc"]}))
            .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(
        codes(&v),
        ("validation_failed".into(), vec!["forget[0]".into()])
    );
    let (s, v) = t.h.post(&t.api("/maintenance"), json!({})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(v["code"], "nothing_requested");
    let (s, _) =
        t.h.post(
            "/api/v1/repositories/00000000-0000-4000-8000-000000000000/maintenance/preview",
            json!({}),
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // Idempotency: a repeated request returns the same operations.
    let send = || async {
        let res =
            t.h.req(reqwest::Method::POST, &t.api("/maintenance"))
                .header("Idempotency-Key", "weekly-1")
                .json(&json!({"prune": true}))
                .send()
                .await
                .unwrap();
        assert_eq!(res.status(), StatusCode::ACCEPTED);
        res.json::<Value>().await.unwrap()["operations"][0]["id"].clone()
    };
    let first = send().await;
    assert_eq!(send().await, first);
    t.op(&json!({"id": first})).await;

    // Shared repositories: no scheduled maintenance, no prune; forget stays possible.
    let (s, v) =
        t.h.patch(
            &t.api(""),
            json!({"shared": true, "maintenance_cron": "0 3 * * 0"}),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert_eq!(codes(&v).1, vec!["maintenance_cron".to_string()]);
    let (s, v) = t.h.patch(&t.api(""), json!({"shared": true})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) =
        t.h.post(&t.api("/maintenance"), json!({"prune": true}))
            .await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["code"], "repository_shared");
    let (s, p) =
        t.h.post(&t.api("/maintenance/preview"), json!({"prune": false}))
            .await;
    assert_eq!(s, StatusCode::OK, "{p}");
    assert!(p.get("prune").is_none());
    assert!(
        p["notices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n["code"] == "repository_shared")
    );
}
