# backup-manager (working name)

Lightweight, self-hosted, single-node backup manager built on [Rustic](https://rustic.cli.rs)
as an embedded Rust library. Organized around protected **sources**, each backed up to one or
more **repositories** (destinations).

> **Status:** pre-alpha. M0–M5 are done: a web UI and an authenticated REST API manage
> sources and repositories (backed by a TOML file); the service backs them up on a schedule
> or on demand to several repositories in parallel, retries failed destinations, reports
> health and Prometheus metrics, lets you browse snapshots, download files and restore into
> a restore directory, and applies retention and prunes repositories (previewed or
> scheduled). There is no release packaging yet (M6), so it is not ready for real backups.
> See [`docs/status.md`](docs/status.md).

## Quickstart (development)

```sh
(cd frontend && npm ci && npm run build)        # optional: embeds the web UI
mkdir -p /tmp/bm/restore && echo dev-password > /tmp/bm/admin
cargo run -- --state-dir /tmp/bm/state --admin-password-file /tmp/bm/admin \
  --restore-root /tmp/bm/restore
# open http://127.0.0.1:8080 (user admin, password dev-password)
curl -u admin:dev-password http://127.0.0.1:8080/api/v1/info
cargo run -- --state-dir /tmp/bm/state --admin-password-file /tmp/bm/admin backup <source> --wait
```

Options, config file and API usage: [`docs/configuration.md`](docs/configuration.md).

## Documentation

- [`PLAN.md`](PLAN.md) — architecture and implementation plan (decision baseline)
- [`docs/status.md`](docs/status.md) — milestone progress
- [`docs/adr/`](docs/adr/) — architecture decision records
- [`docs/architecture.md`](docs/architecture.md) — what exists in the code today
- [`docs/configuration.md`](docs/configuration.md) — options, config file, API basics
- [`openapi/v1.yaml`](openapi/v1.yaml) — API reference
- [`docs/development.md`](docs/development.md) — building and testing
- [`AGENTS.md`](AGENTS.md) — instructions for coding agents

## Limitations

- Linux only. Local filesystem sources only.
- Restores go into a new directory below the restore root only (no in-place restore);
  downloads have no HTTP `Range` support. The UI signs in with the browser's HTTP Basic
  prompt (no logout short of closing the browser).
- Shutdown cancels running backups; they resume (deduplicated) after the restart.
- API edits rewrite the config file and drop its comments.
- Restore needs ~1.3 GiB of RAM regardless of data size (see ADR 0002).
- Prune never deletes at once: freed space appears one prune after `keep_delete` (48h).
