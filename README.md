# backup-manager (working name)

Lightweight, self-hosted, single-node backup manager built on [Rustic](https://rustic.cli.rs)
as an embedded Rust library. Organized around protected **sources**, each backed up to one or
more **repositories** (destinations).

> **Status:** pre-alpha. Milestone M0 (feasibility spike) is done: the embedded Rustic engine
> is verified for local and S3 repositories, concurrency, cancellation, Restic compatibility and
> static musl builds. There is no service, API or UI yet, so this is not usable for real backups.
> See [`docs/status.md`](docs/status.md).

## Documentation

- [`PLAN.md`](PLAN.md) — architecture and implementation plan (decision baseline)
- [`docs/status.md`](docs/status.md) — milestone progress
- [`docs/adr/`](docs/adr/) — architecture decision records
- [`docs/architecture.md`](docs/architecture.md) — what exists in the code today
- [`docs/development.md`](docs/development.md) — building and testing
- [`AGENTS.md`](AGENTS.md) — instructions for coding agents

## Limitations

- Linux only. Local filesystem sources only.
- No API, scheduler or UI yet (M1+). Only a temporary spike CLI exists.
- Restore needs ~1.3 GiB of RAM regardless of data size (see ADR 0002).
