//! Command line (PLAN.md §4). Settings precedence: CLI > `BACKUP_*` environment > TOML >
//! defaults. Commands that act on a running service go through its HTTP API.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use backup_manager::auth::{CSRF_HEADER, USERNAME};
use backup_manager::config::{self, AuthSetting, ConfigError, Overrides, Settings};
use backup_manager::{secret, server};
use clap::{Args, Parser, Subcommand};

use crate::engine_tools::{self, EngineArgs};

#[derive(Parser)]
#[command(
    name = "backup-manager",
    version,
    about = "Source-centric backup manager built on Rustic",
    long_about = "Source-centric backup manager built on Rustic.\n\n\
        Without a command, runs `serve`. Every option can also be set through the \
        BACKUP_* environment variable shown in brackets; command-line options win over \
        the environment, which wins over the configuration file."
)]
struct Cli {
    #[command(flatten)]
    global: GlobalArgs,
    #[command(subcommand)]
    cmd: Option<Command>,
}

#[derive(Args)]
struct GlobalArgs {
    /// Configuration file [default: <state dir>/config.toml]
    #[arg(long, env = "BACKUP_CONFIG", global = true, value_name = "FILE")]
    config: Option<PathBuf>,
    /// State directory for the database and runtime files [default: /var/lib/backup-manager]
    #[arg(long, env = "BACKUP_STATE_DIR", global = true, value_name = "DIR")]
    state_dir: Option<PathBuf>,
    /// Listen address [default: 127.0.0.1:8080]
    #[arg(long, env = "BACKUP_LISTEN", global = true, value_name = "ADDR")]
    listen: Option<SocketAddr>,
    /// Log filter, e.g. `info` or `debug,sqlx=warn` [default: info]
    #[arg(long, env = "BACKUP_LOG_LEVEL", global = true, value_name = "FILTER")]
    log_level: Option<String>,
    /// File containing the admin password (user `admin`)
    #[arg(
        long,
        env = "BACKUP_ADMIN_PASSWORD_FILE",
        global = true,
        value_name = "FILE"
    )]
    admin_password_file: Option<PathBuf>,
    /// Disable authentication. Only for isolated networks or behind an authenticating proxy
    #[arg(long, env = "BACKUP_INSECURE", global = true)]
    insecure: bool,
    /// Refuse configuration changes through the API (config managed by Git/Ansible/...)
    #[arg(long, env = "BACKUP_CONFIG_READ_ONLY", global = true)]
    config_read_only: bool,
    /// Serve /health/live without authentication
    #[arg(long, env = "BACKUP_PUBLIC_LIVENESS", global = true)]
    public_liveness: bool,
    /// Directory restores are written into (restores are disabled without one)
    #[arg(long, env = "BACKUP_RESTORE_ROOT", global = true, value_name = "DIR")]
    restore_root: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the service (default)
    Serve,
    /// Configuration file tools
    Config {
        #[command(subcommand)]
        cmd: ConfigCmd,
    },
    /// Query the running service's readiness; exit status 0 when ready (for HEALTHCHECK)
    Health {
        /// Service base URL [default: derived from the listen address]
        #[arg(long, env = "BACKUP_URL")]
        url: Option<String>,
    },
    /// Back up a source now through the running service
    #[command(long_about = "Back up a source now through the running service.\n\n\
        Queues a run for all enabled destinations of the source, or only the given ones \
        (e.g. to retry a failed destination). With --wait, follows the run and exits with \
        0 when every destination succeeded, 2 when only some did, 1 otherwise.")]
    Backup {
        /// Source id or name
        source: String,
        /// Only these destinations (repository id or name); repeatable
        #[arg(long = "repository", short = 'r', value_name = "REPOSITORY")]
        repositories: Vec<String>,
        /// Wait for the run to finish and report each destination
        #[arg(long)]
        wait: bool,
        /// Service base URL [default: derived from the listen address]
        #[arg(long, env = "BACKUP_URL")]
        url: Option<String>,
    },
    /// Print the version
    Version,
    /// Low-level repository tools for testing (unstable)
    #[command(hide = true)]
    Engine(EngineArgs),
}

#[derive(Subcommand)]
enum ConfigCmd {
    /// Check the configuration file and settings without starting the service
    Validate,
    /// Ask the running service to reload its configuration file
    Reload {
        /// Service base URL [default: derived from the listen address]
        #[arg(long, env = "BACKUP_URL")]
        url: Option<String>,
    },
}

impl GlobalArgs {
    fn overrides(&self) -> Overrides {
        Overrides {
            config: self.config.clone(),
            state_dir: self.state_dir.clone(),
            listen: self.listen,
            log_level: self.log_level.clone(),
            insecure: self.insecure,
            admin_password_file: self.admin_password_file.clone(),
            config_read_only: self.config_read_only,
            public_liveness: self.public_liveness,
            restore_root: self.restore_root.clone(),
        }
    }
}

pub fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    let o = cli.global.overrides();
    match cli.cmd.unwrap_or(Command::Serve) {
        Command::Serve => {
            let loaded = load_or_report(&o)?;
            init_logging(&loaded.settings.log_level)?;
            runtime()?.block_on(server::serve(loaded))?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Config {
            cmd: ConfigCmd::Validate,
        } => {
            let loaded = load_or_report(&o)?;
            println!(
                "{}: ok ({} source(s), {} repositor{}, revision {})",
                loaded.settings.config_path.display(),
                loaded.file.sources.len(),
                loaded.file.repositories.len(),
                if loaded.file.repositories.len() == 1 {
                    "y"
                } else {
                    "ies"
                },
                loaded.revision
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Config {
            cmd: ConfigCmd::Reload { url },
        } => runtime()?.block_on(reload(&o, url)),
        Command::Health { url } => runtime()?.block_on(health(&o, url)),
        Command::Backup {
            source,
            repositories,
            wait,
            url,
        } => runtime()?.block_on(backup(&o, url, &source, &repositories, wait)),
        Command::Version => {
            println!(
                "backup-manager {} (state schema {})",
                env!("CARGO_PKG_VERSION"),
                backup_manager::store::schema_version()
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Engine(args) => {
            engine_tools::run(&args)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting async runtime")
}

fn init_logging(filter: &str) -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_new(filter)
        .with_context(|| format!("invalid log level {filter:?}"))?;
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stderr()))
        .init();
    Ok(())
}

/// Loads and validates configuration, printing each validation problem.
fn load_or_report(o: &Overrides) -> Result<config::Loaded> {
    match config::load(o) {
        Ok(l) => Ok(l),
        Err(ConfigError::Invalid(issues)) => {
            eprintln!(
                "{}: invalid configuration",
                config::config_path(o).display()
            );
            for i in &issues {
                eprintln!("  {}: {}", i.field, i.message);
            }
            bail!("{} problem(s) found", issues.len())
        }
        Err(e) => Err(e.into()),
    }
}

/// Settings for API client commands. Tolerates an invalid source/repository section so
/// `health` keeps working while the file is being edited.
fn client_settings(o: &Overrides) -> Result<Settings> {
    let path = config::config_path(o);
    let file = config::read_file(&path).map(|(f, _)| f).unwrap_or_default();
    Ok(config::resolve(o, &file, path)?)
}

struct Client {
    http: reqwest::Client,
    base: String,
    password: Option<secret::Secret>,
}

impl Client {
    fn new(o: &Overrides, url: Option<String>) -> Result<Self> {
        let s = client_settings(o)?;
        let base = url.unwrap_or_else(|| {
            let mut addr = s.listen;
            if addr.ip().is_unspecified() {
                addr.set_ip(if addr.is_ipv4() {
                    [127, 0, 0, 1].into()
                } else {
                    std::net::Ipv6Addr::LOCALHOST.into()
                });
            }
            format!("http://{addr}")
        });
        let password = match &s.auth {
            AuthSetting::Insecure => None,
            AuthSetting::Basic { password_file } => Some(
                secret::read_secret_file(password_file)
                    .map_err(|e| anyhow::anyhow!("{}: {e}", password_file.display()))?,
            ),
        };
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()?,
            base: base.trim_end_matches('/').to_string(),
            password,
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let req = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header(CSRF_HEADER, "backup-manager-cli");
        match &self.password {
            Some(p) => req.basic_auth(USERNAME, Some(p.expose())),
            None => req,
        }
    }
}

async fn health(o: &Overrides, url: Option<String>) -> Result<ExitCode> {
    let c = Client::new(o, url)?;
    let res = c
        .request(reqwest::Method::GET, "/health/ready")
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() => {
            println!("ready");
            Ok(ExitCode::SUCCESS)
        }
        Ok(r) => {
            let status = r.status();
            eprintln!(
                "not ready: HTTP {status} {}",
                r.text().await.unwrap_or_default()
            );
            Ok(ExitCode::FAILURE)
        }
        Err(e) => {
            eprintln!("not ready: {e}");
            Ok(ExitCode::FAILURE)
        }
    }
}

async fn reload(o: &Overrides, url: Option<String>) -> Result<ExitCode> {
    let c = Client::new(o, url)?;
    let r = c
        .request(reqwest::Method::POST, "/api/v1/config/reload")
        .send()
        .await
        .context("contacting the service")?;
    let status = r.status();
    let body: serde_json::Value = r.json().await.unwrap_or_default();
    if status.is_success() {
        println!(
            "reloaded: revision {} (changed: {}, restart required: {})",
            body["revision"].as_str().unwrap_or("?"),
            body["changed"],
            body["restart_required"]
        );
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!(
        "reload rejected ({status}): {}",
        body["detail"].as_str().unwrap_or("")
    );
    for e in body["errors"].as_array().into_iter().flatten() {
        eprintln!(
            "  {}: {}",
            e["field"].as_str().unwrap_or("?"),
            e["message"].as_str().unwrap_or("?")
        );
    }
    Ok(ExitCode::FAILURE)
}

/// Resolves an id-or-name against `GET <path>` items (`id`, `name`).
async fn resolve(c: &Client, path: &str, what: &str, key: &str) -> Result<String> {
    let r = c
        .request(reqwest::Method::GET, path)
        .send()
        .await
        .context("contacting the service")?;
    if !r.status().is_success() {
        bail!("listing {what}s failed: HTTP {}", r.status());
    }
    let body: serde_json::Value = r.json().await?;
    let items = body["items"].as_array().cloned().unwrap_or_default();
    let found: Vec<&serde_json::Value> = items
        .iter()
        .filter(|i| {
            i["id"].as_str() == Some(key)
                || i["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(key))
        })
        .collect();
    match found.as_slice() {
        [one] => Ok(one["id"].as_str().unwrap_or_default().to_string()),
        [] => bail!("no {what} named or with id {key:?}"),
        _ => bail!("{what} {key:?} is ambiguous"),
    }
}

fn problem(body: &serde_json::Value) -> String {
    let mut s = body["detail"].as_str().unwrap_or("").to_string();
    for e in body["errors"].as_array().into_iter().flatten() {
        s.push_str(&format!(
            "\n  {}: {}",
            e["field"].as_str().unwrap_or("?"),
            e["message"].as_str().unwrap_or("?")
        ));
    }
    s
}

async fn backup(
    o: &Overrides,
    url: Option<String>,
    source: &str,
    repositories: &[String],
    wait: bool,
) -> Result<ExitCode> {
    let c = Client::new(o, url)?;
    let source_id = resolve(&c, "/api/v1/sources", "source", source).await?;
    let mut destinations = vec![];
    for r in repositories {
        destinations.push(resolve(&c, "/api/v1/repositories", "repository", r).await?);
    }
    let r = c
        .request(
            reqwest::Method::POST,
            &format!("/api/v1/sources/{source_id}/runs"),
        )
        .json(&serde_json::json!({ "destinations": destinations }))
        .send()
        .await
        .context("contacting the service")?;
    let status = r.status();
    let body: serde_json::Value = r.json().await.unwrap_or_default();
    if !status.is_success() {
        bail!("run rejected ({status}): {}", problem(&body));
    }
    let run_id = body["run"]["id"].as_str().unwrap_or_default().to_string();
    println!(
        "run {run_id} {} ({} destination(s))",
        body["disposition"].as_str().unwrap_or("queued"),
        body["run"]["destinations"].as_array().map_or(0, Vec::len)
    );
    if !wait {
        return Ok(ExitCode::SUCCESS);
    }
    let names: std::collections::HashMap<String, String> = {
        let r = c
            .request(reqwest::Method::GET, "/api/v1/repositories")
            .send()
            .await?;
        let v: serde_json::Value = r.json().await.unwrap_or_default();
        v["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| {
                Some((
                    i["id"].as_str()?.to_string(),
                    i["name"].as_str()?.to_string(),
                ))
            })
            .collect()
    };
    let mut last = String::new();
    loop {
        let r = c
            .request(reqwest::Method::GET, &format!("/api/v1/runs/{run_id}"))
            .send()
            .await
            .context("contacting the service")?;
        let run: serde_json::Value = r.json().await?;
        let state = run["state"].as_str().unwrap_or("unknown").to_string();
        if state != last {
            println!("state: {state}");
            last = state.clone();
        }
        if !matches!(state.as_str(), "queued" | "running") {
            for d in run["destinations"].as_array().into_iter().flatten() {
                let repo = d["repository_id"].as_str().unwrap_or("?");
                let name = names.get(repo).map_or(repo, String::as_str);
                let outcome = match d["state"].as_str() {
                    Some("succeeded") => format!(
                        "succeeded, snapshot {}{}",
                        d["snapshot_id"].as_str().unwrap_or("?"),
                        match d["result"]["item_errors"].as_u64() {
                            Some(n) if n > 0 => format!(" (INCOMPLETE: {n} unreadable item(s))"),
                            _ => String::new(),
                        }
                    ),
                    Some(s) => format!(
                        "{s}: {}",
                        d["error"]["message"].as_str().unwrap_or("no details")
                    ),
                    None => "unknown".into(),
                };
                println!("  {name}: {outcome}");
            }
            return Ok(match state.as_str() {
                "succeeded" => ExitCode::SUCCESS,
                "partial" => ExitCode::from(2),
                _ => ExitCode::FAILURE,
            });
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
