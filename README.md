# backup-manager (working name)

Lightweight, self-hosted, single-node backup manager built on [Rustic](https://rustic.cli.rs)
as an embedded Rust library. Organized around protected **sources**, each backed up to one or
more **repositories** (destinations).

> **Status:** pre-alpha. M0 (engine feasibility) and M1 (API foundation) are done: the service
> runs, manages sources and repositories through an authenticated REST API backed by a TOML
> file, and tests repository connectivity. It does not run backups yet (M2), so it is not
> usable for real backups. See [`docs/status.md`](docs/status.md).

## Quickstart (development)

```sh
mkdir -p /tmp/bm && echo dev-password > /tmp/bm/admin
cargo run -- --state-dir /tmp/bm/state --admin-password-file /tmp/bm/admin
curl -u admin:dev-password http://127.0.0.1:8080/api/v1/info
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
- No backups, scheduler, restore API or UI yet (M2+).
- API edits rewrite the config file and drop its comments.
- Restore needs ~1.3 GiB of RAM regardless of data size (see ADR 0002).
