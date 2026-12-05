# backup-manager (working name)

Lightweight, self-hosted, single-node backup manager built on [Rustic](https://rustic.cli.rs)
as an embedded Rust library. Organized around protected **sources**, each backed up to one or
more **repositories** (destinations).

> **Status:** pre-alpha. Milestone M0 (feasibility spike) in progress. Nothing here is usable
> for real backups yet. See [`docs/status.md`](docs/status.md).

## Documentation

- [`PLAN.md`](PLAN.md) — architecture and implementation plan (decision baseline)
- [`docs/status.md`](docs/status.md) — milestone progress
- [`docs/adr/`](docs/adr/) — architecture decision records
- [`docs/development.md`](docs/development.md) — building and testing
- [`AGENTS.md`](AGENTS.md) — instructions for coding agents

## Limitations

- Linux only. Local filesystem sources only.
- No API, scheduler or UI yet (M1+).
