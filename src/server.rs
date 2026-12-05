//! HTTP server assembly and lifecycle: instance lock, state, routing, middleware,
//! graceful shutdown and reload.

use std::fs::{self, File};
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{DefaultBodyLimit, MatchedPath, Request};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, oneshot, watch};
use tower_http::set_header::SetResponseHeaderLayer;

use crate::api::error::ApiError;
use crate::auth::{self, Authenticator};
use crate::config::{AuthSetting, ConfigError, ConfigService, Loaded, ReloadOutcome, Settings};
use crate::events::EventBus;
use crate::metrics::Counters;
use crate::recovery::cache::ReadCache;
use crate::scheduler::{EngineExecutor, Executor, Scheduler};
use crate::secret;
use crate::store::{RevisionOrigin, Store, StoreError};
use crate::{api, health, metrics};

/// Request bodies are small JSON documents.
const MAX_BODY_BYTES: usize = 256 * 1024;
/// Concurrent repository connectivity tests.
const REPO_TEST_SLOTS: usize = 2;
/// Concurrent `GET /api/v1/events` streams.
const EVENT_STREAM_SLOTS: usize = 16;
/// How long shutdown waits for cancelled operations to return.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(30);
const INSTANCE_LOCK_FILE: &str = "instance.lock";

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("state directory {path}: {source}")]
    StateDir {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
    #[error("another backup-manager instance is using state directory {0} (instance lock is held)")]
    AlreadyRunning(std::path::PathBuf),
    #[error("admin password file {path}: {status}")]
    AdminPassword {
        path: std::path::PathBuf,
        status: secret::SecretStatus,
    },
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("server failed: {0}")]
    Serve(std::io::Error),
    #[error("cannot listen on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        source: std::io::Error,
    },
}

struct Inner {
    settings: Settings,
    config: Arc<ConfigService>,
    store: Store,
    authenticator: Authenticator,
    repo_test_slots: Arc<Semaphore>,
    event_slots: Arc<Semaphore>,
    events: Arc<EventBus>,
    counters: Arc<Counters>,
    scheduler: Scheduler,
    read_cache: Arc<ReadCache>,
    /// Flips to true when the server begins shutting down (ends event streams).
    stopping: watch::Sender<bool>,
    /// Held for the lifetime of the server; released on drop.
    _instance_lock: File,
}

/// Shared application state handed to every handler.
#[derive(Clone)]
pub struct AppState(Arc<Inner>);

impl AppState {
    pub fn settings(&self) -> &Settings {
        &self.0.settings
    }
    pub fn config(&self) -> &ConfigService {
        &self.0.config
    }
    pub fn store(&self) -> &Store {
        &self.0.store
    }
    pub fn authenticator(&self) -> &Authenticator {
        &self.0.authenticator
    }
    pub fn repo_test_slots(&self) -> Arc<Semaphore> {
        self.0.repo_test_slots.clone()
    }
    pub fn event_slots(&self) -> Arc<Semaphore> {
        self.0.event_slots.clone()
    }
    pub fn events(&self) -> &EventBus {
        &self.0.events
    }
    pub fn counters(&self) -> &Counters {
        &self.0.counters
    }
    pub fn scheduler(&self) -> &Scheduler {
        &self.0.scheduler
    }
    /// Indexed repository handles shared by browsing and downloads.
    pub fn read_cache(&self) -> &ReadCache {
        &self.0.read_cache
    }
    /// Receives `true` once shutdown starts.
    pub fn stopping(&self) -> watch::Receiver<bool> {
        self.0.stopping.subscribe()
    }

    /// Records an audit event. Failures are logged: the action itself already happened.
    pub async fn audit(&self, action: &str, target: (&str, uuid::Uuid), detail: serde_json::Value) {
        let rev = self.config().current().revision.clone();
        if let Err(e) = self
            .store()
            .audit(
                action,
                Some((target.0, target.1.to_string())),
                Some(&rev),
                detail,
            )
            .await
        {
            tracing::error!(error = %e, action, "audit write failed");
        }
    }

    /// Bookkeeping after a successful API configuration change.
    pub async fn config_changed(
        &self,
        action: &str,
        target: (&str, uuid::Uuid),
        revision: &str,
        detail: serde_json::Value,
    ) {
        tracing::info!(action, target = %target.1, revision, "configuration changed");
        if let Err(e) = self
            .store()
            .record_revision(revision, RevisionOrigin::Api)
            .await
        {
            tracing::error!(error = %e, "recording config revision failed");
        }
        self.audit(action, target, detail).await;
    }

    pub async fn reload(&self, origin: RevisionOrigin) -> Result<ReloadOutcome, ConfigError> {
        match self.config().reload().await {
            Ok(out) => {
                tracing::info!(
                    revision = %out.revision,
                    changed = out.changed,
                    restart_required = out.restart_required,
                    "configuration reloaded"
                );
                if out.changed {
                    let _ = self.store().record_revision(&out.revision, origin).await;
                }
                let _ = self
                    .store()
                    .audit(
                        "config.reload",
                        None,
                        Some(&out.revision),
                        serde_json::json!({"changed": out.changed}),
                    )
                    .await;
                Ok(out)
            }
            Err(e) => {
                tracing::warn!(error = %e, "configuration reload rejected; keeping active revision");
                if let ConfigError::Invalid(issues) = &e {
                    for i in issues {
                        tracing::warn!(field = %i.field, "{}", i.message);
                    }
                }
                Err(e)
            }
        }
    }
}

fn prepare_state_dir(dir: &Path) -> Result<File, ServerError> {
    let err = |source| ServerError::StateDir {
        path: dir.to_owned(),
        source,
    };
    if !dir.exists() {
        fs::create_dir_all(dir).map_err(err)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(err)?;
    }
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(INSTANCE_LOCK_FILE))
        .map_err(err)?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(fs::TryLockError::WouldBlock) => Err(ServerError::AlreadyRunning(dir.to_owned())),
        Err(fs::TryLockError::Error(e)) => Err(err(e)),
    }
}

/// Builds the state: takes the instance lock, opens the database, loads the admin password.
/// The scheduler is created but not started.
pub async fn build_state(
    loaded: Loaded,
    executor: Arc<dyn Executor>,
) -> Result<AppState, ServerError> {
    let settings = loaded.settings.clone();
    let lock = prepare_state_dir(&settings.state_dir)?;
    let authenticator = match &settings.auth {
        AuthSetting::Insecure => Authenticator::Insecure,
        AuthSetting::Basic { password_file } => {
            let pw = secret::read_secret_file(password_file).map_err(|status| {
                ServerError::AdminPassword {
                    path: password_file.clone(),
                    status,
                }
            })?;
            Authenticator::basic(pw.expose())
        }
    };
    let store = Store::open(&settings.state_dir).await?;
    let config = Arc::new(ConfigService::new(&loaded));
    store
        .record_revision(&loaded.revision, RevisionOrigin::Startup)
        .await?;
    config.save_last_good()?;
    let events = Arc::new(EventBus::default());
    let counters = Arc::new(Counters::default());
    let scheduler = Scheduler::new(
        store.clone(),
        config.clone(),
        events.clone(),
        counters.clone(),
        executor,
    );
    Ok(AppState(Arc::new(Inner {
        settings,
        config,
        store,
        authenticator,
        repo_test_slots: Arc::new(Semaphore::new(REPO_TEST_SLOTS)),
        event_slots: Arc::new(Semaphore::new(EVENT_STREAM_SLOTS)),
        events,
        counters,
        scheduler,
        read_cache: Arc::new(ReadCache::default()),
        stopping: watch::channel(false).0,
        _instance_lock: lock,
    })))
}

pub fn router(state: AppState) -> Router {
    let api = api::router()
        .layer(SetResponseHeaderLayer::overriding(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
        .fallback(|| async { ApiError::not_found("endpoint") });
    Router::new()
        .nest("/api/v1", api)
        .route("/health/live", get(health::live))
        .route("/health/ready", get(health::ready))
        .route("/metrics", get(metrics::handler))
        .fallback(|| async { ApiError::not_found("endpoint") })
        .method_not_allowed_fallback(|| async {
            ApiError::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "method not allowed for this endpoint",
            )
        })
        .layer(middleware::from_fn(auth::csrf))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth::require_auth,
        ))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn(security_headers))
        .layer(middleware::from_fn(access_log))
        .with_state(state)
}

async fn security_headers(req: Request, next: Next) -> Response {
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    for (k, v) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "no-referrer"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; frame-ancestors 'none'; base-uri 'none'",
        ),
    ] {
        h.entry(k).or_insert(HeaderValue::from_static(v));
    }
    res
}

/// One line per request: method, route template, status, latency. Never headers or bodies.
async fn access_log(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_owned())
        .unwrap_or_else(|| "-".into());
    let start = Instant::now();
    let res = next.run(req).await;
    let ms = start.elapsed().as_millis() as u64;
    let status = res.status().as_u16();
    let quiet = route.starts_with("/health/") || route == "/metrics";
    if method == Method::GET && quiet && status < 400 {
        tracing::trace!(%method, route, status, ms, "request");
    } else {
        tracing::info!(%method, route, status, ms, "request");
    }
    res
}

/// A server bound to a socket and serving in the background.
pub struct Running {
    pub addr: SocketAddr,
    pub state: AppState,
    shutdown: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
    scheduler_task: tokio::task::JoinHandle<()>,
}

impl Running {
    /// Stops accepting connections and admitting operations, cancels running operations
    /// (waiting up to [`SHUTDOWN_GRACE`]), finishes in-flight requests and closes the
    /// database.
    pub async fn shutdown(self) -> std::io::Result<()> {
        self.shutdown_with_grace(SHUTDOWN_GRACE).await
    }

    pub async fn shutdown_with_grace(mut self, grace: Duration) -> std::io::Result<()> {
        let _ = self.state.0.stopping.send(true);
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        self.state.scheduler().shutdown(grace).await;
        let _ = self.scheduler_task.await;
        let res = self.task.await.expect("server task panicked");
        self.state.store().close().await;
        res
    }
}

/// Builds state and starts serving on `settings.listen` (port 0 picks a free port).
pub async fn start(loaded: Loaded) -> Result<Running, ServerError> {
    start_with_executor(loaded, Arc::new(EngineExecutor)).await
}

/// Like [`start`] with a custom job executor (tests).
pub async fn start_with_executor(
    loaded: Loaded,
    executor: Arc<dyn Executor>,
) -> Result<Running, ServerError> {
    let state = build_state(loaded, executor).await?;
    let addr = state.settings().listen;
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|source| ServerError::Bind { addr, source })?;
    let addr = listener
        .local_addr()
        .map_err(|source| ServerError::Bind { addr, source })?;
    match &state.settings().auth {
        AuthSetting::Insecure => tracing::warn!(
            "AUTHENTICATION IS DISABLED (--insecure): anyone who can reach {addr} has full \
             control. Use only on an isolated network or behind an authenticating proxy."
        ),
        AuthSetting::Basic { .. } if !addr.ip().is_loopback() => tracing::info!(
            "listening on a non-loopback address; HTTP Basic credentials are not encrypted, \
             put a TLS reverse proxy in front"
        ),
        AuthSetting::Basic { .. } => {}
    }
    let app = router(state.clone());
    let (tx, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async {
            let _ = rx.await;
        })
        .await
    });
    let scheduler_task = state.scheduler().start().await?;
    // Drops repository handles nobody used for a while (they hold whole indexes).
    let cache_state = state.clone();
    tokio::spawn(async move {
        let mut stopping = cache_state.stopping();
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    let s = cache_state.clone();
                    let _ = tokio::task::spawn_blocking(move || s.read_cache().evict_idle()).await;
                }
                _ = async { let _ = stopping.wait_for(|s| *s).await; } => return,
            }
        }
    });
    tracing::info!(%addr, config = %state.config().path().display(), "serving");
    Ok(Running {
        addr,
        state,
        shutdown: Some(tx),
        task,
        scheduler_task,
    })
}

/// Runs until SIGTERM/SIGINT; SIGHUP reloads the configuration.
pub async fn serve(loaded: Loaded) -> Result<(), ServerError> {
    use tokio::signal::unix::{SignalKind, signal};
    let running = start(loaded).await?;
    let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
    let mut int = signal(SignalKind::interrupt()).expect("SIGINT handler");
    let mut hup = signal(SignalKind::hangup()).expect("SIGHUP handler");
    loop {
        tokio::select! {
            _ = term.recv() => break,
            _ = int.recv() => break,
            _ = hup.recv() => {
                let _ = running.state.reload(RevisionOrigin::Reload).await;
            }
        }
    }
    tracing::info!("shutting down");
    running.shutdown().await.map_err(ServerError::Serve)
}
