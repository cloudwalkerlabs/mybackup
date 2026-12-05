//! A real server on an ephemeral port with a temporary state directory.

use std::path::PathBuf;

use backup_manager::config::{self, Overrides};
use backup_manager::server::{self, Running};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;

pub const ADMIN_PW: &str = "correct horse battery staple";
pub const REPO_PW: &str = "repo-secret-value-9f3a";

pub struct Harness {
    pub dir: TempDir,
    pub running: Option<Running>,
    pub base: String,
    pub http: reqwest::Client,
    pub auth: Option<(String, String)>,
    pub csrf: bool,
    pub tweak: fn(&mut Overrides),
}

impl Harness {
    pub async fn start() -> Self {
        Self::start_with(|_| {}).await
    }

    pub async fn start_with(tweak: fn(&mut Overrides)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("secrets")).unwrap();
        std::fs::write(dir.path().join("secrets/admin"), format!("{ADMIN_PW}\n")).unwrap();
        std::fs::write(dir.path().join("secrets/repo"), REPO_PW).unwrap();
        let mut h = Self {
            dir,
            running: None,
            base: String::new(),
            http: reqwest::Client::new(),
            auth: Some(("admin".into(), ADMIN_PW.into())),
            csrf: true,
            tweak,
        };
        h.boot().await;
        h
    }

    pub fn overrides(&self) -> Overrides {
        let mut o = Overrides {
            config: Some(self.path("config.toml")),
            state_dir: Some(self.path("state")),
            listen: Some("127.0.0.1:0".parse().unwrap()),
            admin_password_file: Some(self.path("secrets/admin")),
            ..Default::default()
        };
        (self.tweak)(&mut o);
        o
    }

    pub async fn boot(&mut self) {
        let loaded = config::load(&self.overrides()).expect("config loads");
        let running = server::start(loaded).await.expect("server starts");
        self.base = format!("http://{}", running.addr);
        self.running = Some(running);
    }

    pub async fn restart(&mut self) {
        self.running.take().unwrap().shutdown().await.unwrap();
        self.boot().await;
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    pub fn req(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        let mut r = self
            .http
            .request(method.clone(), format!("{}{path}", self.base));
        if let Some((u, p)) = &self.auth {
            r = r.basic_auth(u, Some(p));
        }
        if self.csrf && method != Method::GET {
            r = r.header("X-Requested-By", "test");
        }
        r
    }

    pub async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut r = self.req(method, path);
        if let Some(b) = body {
            r = r.json(&b);
        }
        let res = r.send().await.unwrap();
        let status = res.status();
        let text = res.text().await.unwrap();
        assert!(!text.contains(REPO_PW), "secret leaked in response: {text}");
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    pub async fn get(&self, path: &str) -> (StatusCode, Value) {
        self.call(Method::GET, path, None).await
    }
    pub async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, path, Some(body)).await
    }
    pub async fn patch(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::PATCH, path, Some(body)).await
    }
    pub async fn delete(&self, path: &str) -> (StatusCode, Value) {
        self.call(Method::DELETE, path, None).await
    }

    pub fn repo_body(&self, name: &str) -> Value {
        json!({
            "name": name,
            "backend": "local",
            "location": self.path(&format!("repos/{name}")),
            "password": {"file": self.path("secrets/repo")},
        })
    }

    pub async fn create_repo(&self, name: &str) -> String {
        let (s, v) = self
            .post("/api/v1/repositories", self.repo_body(name))
            .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        v["id"].as_str().unwrap().to_string()
    }
}

pub fn codes(v: &Value) -> (String, Vec<String>) {
    (
        v["code"].as_str().unwrap_or_default().to_string(),
        v["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|e| e["field"].as_str().unwrap().to_string())
            .collect(),
    )
}

const UNFINISHED_STATES: [&str; 4] = ["queued", "running", "retry_wait", "cancel_requested"];

impl Harness {
    /// Polls a run or operation until it reaches a terminal state.
    pub async fn wait_finished(&self, path: &str) -> Value {
        for _ in 0..1200 {
            let (s, v) = self.get(path).await;
            assert_eq!(s, StatusCode::OK, "{v}");
            if !UNFINISHED_STATES.contains(&v["state"].as_str().unwrap_or("")) {
                return v;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("{path} did not finish");
    }

    /// Initializes a configured repository through the API.
    pub async fn init_repository(&self, id: &str) {
        let (s, v) = self
            .post(&format!("/api/v1/repositories/{id}/init"), json!({}))
            .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{v}");
        let op = self
            .wait_finished(&format!("/api/v1/operations/{}", v["id"].as_str().unwrap()))
            .await;
        assert_eq!(op["state"], "succeeded", "{op}");
    }

    /// Creates a source over `data` backing up to `repos`, runs it and returns
    /// (source id, run).
    pub async fn back_up(
        &self,
        name: &str,
        data: &std::path::Path,
        repos: &[&str],
    ) -> (String, Value) {
        let dests: Vec<Value> = repos
            .iter()
            .map(|r| json!({"repository_id": r, "retention": {"last": 3}}))
            .collect();
        let (s, v) = self
            .post(
                "/api/v1/sources",
                json!({"name": name, "paths": [data], "exclude": ["cache"], "destinations": dests}),
            )
            .await;
        assert_eq!(s, StatusCode::CREATED, "{v}");
        let source = v["id"].as_str().unwrap().to_string();
        let (s, v) = self
            .post(&format!("/api/v1/sources/{source}/runs"), json!({}))
            .await;
        assert_eq!(s, StatusCode::ACCEPTED, "{v}");
        let run = self
            .wait_finished(&format!(
                "/api/v1/runs/{}",
                v["run"]["id"].as_str().unwrap()
            ))
            .await;
        (source, run)
    }
}

/// Harness option: restores go below `<tempdir>/restore`.
pub fn with_restore_root(o: &mut Overrides) {
    let root = o
        .state_dir
        .as_ref()
        .unwrap()
        .parent()
        .unwrap()
        .join("restore");
    std::fs::create_dir_all(&root).unwrap();
    o.restore_root = Some(root);
}
