# ADR 0005 — Configuration schema, state store and API conventions

Status: Accepted (M1, 2026-12-05).

## Context

PLAN.md §4 marks its TOML as illustrative ("schema to finalize before implementation") and
leaves library choices, the CSRF mechanism, probe authentication and several API details
open. M1 had to fix them. This ADR records those choices and the places where the
implementation narrows or extends the plan.

## Decision

**Configuration file.** TOML stays authoritative for sources, repositories and policies;
SQLite holds operational state only. Schema differences from the PLAN.md example:

- Secrets are references written as tables: `password = { file = "/run/secrets/pw" }` or
  `{ env = "VAR" }` (exactly one). The plan's `password_file = "..."` key is not accepted.
  S3 credentials live in a `[repositories.s3]` table (`endpoint`, `region`,
  `access_key_id`, `secret_access_key = { ... }`).
- Unknown keys are rejected everywhere (`deny_unknown_fields`), so typos fail validation.
- Defaults: `timezone = "UTC"`, `keep_delete = "48h"`, `enabled = true`.
- `keep_delete` must be at least **23h** (upstream default); shorter grace makes overlapping
  backups unrestorable (ADR 0002). `maintenance_overlap = true` is rejected.
- Durations use jiff's friendly format (`30h`, `7d`, `1h 30m`; days are 24h). Cron is
  strictly five fields (croner, seconds and years disallowed).
- The config path defaults to `<state dir>/config.toml`; a missing file is an empty config.
  API edits rewrite the whole file (comments are lost; a header says so), atomically: temp
  file 0600, fsync, rename, fsync directory. A copy of every activated revision is kept as
  `<state dir>/config.last-good.toml`.
- Revisions are the first 80 bits of SHA-256 over the file bytes; they are the ETag.
  `If-Match` is optional but honoured. An API write first re-reads the file and refuses with
  `409 config_changed_on_disk` if it was edited directly and not reloaded.
- Reload (API, CLI or SIGHUP) validates before swapping; on failure the active revision
  stays. `[server]`/`[auth]` changes are reported as `restart_required`, not applied live.

**Settings precedence** CLI > `BACKUP_*` env (clap) > TOML > defaults, as planned. Boolean
flags can only be turned *on* by CLI/env; there is no CLI way to force e.g. read-only off.

**State store.** SQLx (SQLite, bundled via `libsqlite3-sys`), WAL, `synchronous = FULL`,
embedded migrations. M1 tables: `config_revisions`, `audit_events`,
`repository_identities`. One process per state directory, enforced with an OS file lock
(`std::fs::File::try_lock`) on `<state dir>/instance.lock`.

**Authentication.** HTTP Basic, user `admin`, password from a file. Only its SHA-256 is kept
in memory; comparison is constant time over user and digest together. Failed attempts are
limited to 10 per client IP and 100 globally per 60 s window, after which requests get
`429` with `Retry-After` without checking credentials. Every route, including
`/health/live` and `/health/ready`, requires authentication by default;
`--public-liveness` exposes only `/health/live`. The `health` CLI therefore reads the admin
password file.

**CSRF** (all auth modes, including insecure): every non-GET/HEAD/OPTIONS request must
carry `X-Requested-By` (any non-empty value); a present `Origin` must match `Host`;
`Sec-Fetch-Site: cross-site|same-site` is refused; form and `text/plain` bodies get `415`.

**API conventions.** Problem details use `type = urn:backup-manager:problem:<code>` plus a
stable `code` and, for validation, `errors[{field, message}]` with field paths relative to
the edited object. Lists are wrapped as `{"items": [...]}` so cursors can be added without
breaking clients. Bodies are capped at 256 KiB. API responses carry `Cache-Control:
no-store`; all responses carry nosniff, `X-Frame-Options: DENY`, `Referrer-Policy:
no-referrer` and a `default-src 'none'` CSP (to be relaxed for the UI in M5).

**OpenAPI** is generated with utoipa from the handlers and checked in as `openapi/v1.yaml`;
a test fails when it is stale. The server also serves `/api/v1/openapi.json`.

**Repositories.** `backend` and `location` are immutable through the API (they are the
storage identity); register a new repository instead, or edit the file and reload.
Removing a repository that a source still uses is refused (`409 repository_in_use`);
removing configuration never touches stored data.

## Additions to PLAN.md §6

- `GET /api/v1/audit-events` (newest first, `limit` ≤ 500): makes the audit trail visible.
- `GET /api/v1/sources/{id}/destinations/{repoId}`: symmetric with PATCH/DELETE.
- `POST /repositories/{id}/test` runs **synchronously** within a 30 s bound on a dedicated
  thread (two concurrent at most). The thread keeps its slot until the engine call returns,
  even if the HTTP request times out. It records the repository identity; another
  configured repository reporting the same identity is listed in `conflicts_with` (an alias
  such as a symlinked path, or a clone). Turning conflicts into hard admission refusals is
  M2 work, when operations exist.

## Deferred

- `POST /repositories/{id}/init`, runs and the `backup` CLI command: need the operation
  queue (M2).
- Storing secret *values* submitted through the API (e.g. by the M5 wizard) in the state
  directory: not implemented; the API accepts references only.
- `/metrics` and detailed health endpoints (M2).

## Consequences

- Configuration written by hand keeps its comments until the first API edit.
- Operators of read-only deployments use `--config-read-only` and `config reload`.
- CLI clients (curl, scripts) must send `X-Requested-By` on writes.

## Evidence

`tests/api.rs` (auth, rate limit, insecure mode, CSRF, headers, CRUD, validation paths,
revisions/external edits, read-only, restart persistence, instance lock, repository test and
alias detection, OpenAPI drift), `tests/cli.rs` (config validate, `--help`, serve → health →
reload → SIGTERM), unit tests in `src/{domain,config,auth,secret,store}.rs`.
