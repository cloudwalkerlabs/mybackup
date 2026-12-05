//! End-to-end tests of the `backup-manager` executable.

use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_backup-manager");

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .env_clear()
        .env("BACKUP_STATE_DIR", dir.join("state"))
        .env("BACKUP_ADMIN_PASSWORD_FILE", dir.join("admin"))
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

#[test]
fn config_validate_reports_problems() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/config.toml");
    let dir = tempfile::tempdir().unwrap();
    let o = run(
        dir.path(),
        &["--config", example.to_str().unwrap(), "config", "validate"],
    );
    assert!(o.status.success(), "{}", text(&o));
    assert!(
        text(&o).contains("ok (1 source(s), 3 repositories"),
        "{}",
        text(&o)
    );

    let bad = dir.path().join("bad.toml");
    std::fs::write(
        &bad,
        "[[repositories]]\nid = \"11111111-1111-4111-8111-111111111111\"\nname = \"x\"\n\
         backend = \"local\"\nlocation = \"relative\"\npassword = { file = \"/pw\" }\n\
         keep_delete = \"1h\"\n",
    )
    .unwrap();
    let o = run(
        dir.path(),
        &["--config", bad.to_str().unwrap(), "config", "validate"],
    );
    assert!(!o.status.success());
    let t = text(&o);
    assert!(
        t.contains("repositories[0].location: must be an absolute path"),
        "{t}"
    );
    assert!(
        t.contains("repositories[0].keep_delete: must be at least 23h"),
        "{t}"
    );
}

#[test]
fn help_documents_environment_variables() {
    let dir = tempfile::tempdir().unwrap();
    let t = text(&run(dir.path(), &["--help"]));
    for v in [
        "BACKUP_CONFIG",
        "BACKUP_STATE_DIR",
        "BACKUP_LISTEN",
        "BACKUP_LOG_LEVEL",
        "BACKUP_ADMIN_PASSWORD_FILE",
        "BACKUP_INSECURE",
    ] {
        assert!(t.contains(v), "{v} missing from --help:\n{t}");
    }
    assert!(!t.contains("engine"), "internal tools must stay hidden");
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
    }
}

#[test]
fn serve_health_reload_and_sigterm() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("admin"), "pw\n").unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let listen = format!("127.0.0.1:{port}");
    let mut cmd = Command::new(BIN);
    cmd.env_clear()
        .env("BACKUP_STATE_DIR", dir.path().join("state"))
        .env("BACKUP_ADMIN_PASSWORD_FILE", dir.path().join("admin"))
        .env("BACKUP_LISTEN", &listen)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut server = Server(cmd.spawn().unwrap());

    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let o = run_with_listen(dir.path(), &listen, &["health"]);
        if o.status.success() {
            assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "ready");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "server never became ready: {}",
            text(&o)
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    // No config file yet: reload of the (empty) file is a no-op.
    let o = run_with_listen(dir.path(), &listen, &["config", "reload"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(text(&o).contains("changed: false"), "{}", text(&o));

    // Wrong admin password: health fails.
    std::fs::write(dir.path().join("admin"), "nope\n").unwrap();
    let o = run_with_listen(dir.path(), &listen, &["health"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("401"), "{}", text(&o));

    // SIGTERM drains and exits cleanly.
    let pid = server.0.id().to_string();
    assert!(
        Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    let status = wait(&mut server.0, Duration::from_secs(10));
    let mut log = String::new();
    std::io::Read::read_to_string(server.0.stderr.as_mut().unwrap(), &mut log).unwrap();
    assert!(status.success(), "exit {status:?}\n{log}");
    assert!(log.contains("shutting down"), "{log}");
    assert!(!log.contains("pw\n"), "{log}");
}

fn run_with_listen(dir: &Path, listen: &str, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(args)
        .env_clear()
        .env("BACKUP_STATE_DIR", dir.join("state"))
        .env("BACKUP_ADMIN_PASSWORD_FILE", dir.join("admin"))
        .env("BACKUP_LISTEN", listen)
        .output()
        .unwrap()
}

fn wait(child: &mut Child, timeout: Duration) -> std::process::ExitStatus {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(s) = child.try_wait().unwrap() {
            return s;
        }
        assert!(Instant::now() < deadline, "process did not exit");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn backup_command_queues_and_waits() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("admin"), "pw\n").unwrap();
    std::fs::write(d.join("repo-pw"), "repo-pw\n").unwrap();
    std::fs::create_dir_all(d.join("data/sub")).unwrap();
    std::fs::write(d.join("data/sub/file.txt"), "hello\n").unwrap();
    std::fs::create_dir_all(d.join("state")).unwrap();
    backup_manager::engine::init(
        &backup_manager::engine::RepoSpec {
            backend: backup_manager::engine::BackendSpec::Local {
                path: d.join("repo"),
            },
            password: backup_manager::engine::Secret::new("repo-pw"),
            cache_dir: None,
        },
        &Default::default(),
    )
    .unwrap();
    std::fs::write(
        d.join("state/config.toml"),
        format!(
            "[[repositories]]\nid = \"11111111-1111-4111-8111-111111111111\"\nname = \"nas\"\n\
             backend = \"local\"\nlocation = \"{repo}\"\npassword = {{ file = \"{pw}\" }}\n\n\
             [[sources]]\nid = \"33333333-3333-4333-8333-333333333333\"\nname = \"Apps\"\n\
             paths = [\"{data}\"]\n\n[[sources.destinations]]\n\
             repository_id = \"11111111-1111-4111-8111-111111111111\"\n\
             retention = {{ last = 3 }}\n",
            repo = d.join("repo").display(),
            pw = d.join("repo-pw").display(),
            data = d.join("data").display(),
        ),
    )
    .unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let listen = format!("127.0.0.1:{port}");
    let mut cmd = Command::new(BIN);
    cmd.env_clear()
        .env("BACKUP_STATE_DIR", d.join("state"))
        .env("BACKUP_ADMIN_PASSWORD_FILE", d.join("admin"))
        .env("BACKUP_LISTEN", &listen)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _server = Server(cmd.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(20);
    while !run_with_listen(d, &listen, &["health"]).status.success() {
        assert!(Instant::now() < deadline, "server never became ready");
        std::thread::sleep(Duration::from_millis(100));
    }

    let o = run_with_listen(d, &listen, &["backup", "apps", "--wait"]);
    let t = text(&o);
    assert!(o.status.success(), "{t}");
    assert!(t.contains("state: succeeded"), "{t}");
    assert!(t.contains("nas: succeeded, snapshot "), "{t}");

    let o = run_with_listen(d, &listen, &["backup", "Apps", "-r", "nas"]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(
        text(&o).contains(" created (1 destination(s))"),
        "{}",
        text(&o)
    );

    let o = run_with_listen(d, &listen, &["backup", "nope"]);
    assert!(!o.status.success());
    assert!(
        text(&o).contains("no source named or with id \"nope\""),
        "{}",
        text(&o)
    );
}
