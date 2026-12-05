# Architecture

The design baseline is [`PLAN.md`](../PLAN.md); decisions taken since are in [`adr/`](adr/).
This page describes what exists in the code today.

## Modules

| Path | Role |
|---|---|
| `src/engine/` | Rustic adapter: the only code that touches `rustic_core`/`rustic_backend`. Blocking API. |
| `src/engine/control.rs` | Cancellation token, progress state, `GuardedBackend`, `CancellableSource`. |
| `src/engine/location.rs` | `RepoSpec`/`BackendSpec` (local, S3) and `Secret`, translated to backend options. |
| `src/engine/error.rs` | `EngineError` with stable `ErrorCategory`. |
| `src/engine/restore.rs` | Validated restore into a local directory: safe names, no duplicates, no symlinks in the way. |
| `src/recovery/` | Snapshot path tokens, restore target rules, shared cache of indexed repository handles. |
| `src/domain.rs` | Sources, repositories, destinations, retention; validation rules. Also the TOML/API schema. |
| `src/config.rs` | Config file, settings precedence, atomic writes, `ConfigService` (single writer, revisions, reload). |
| `src/secret.rs` | Resolves secret references (file/env) and builds engine `RepoSpec`s. |
| `src/store/` | SQLite state (SQLx) and migrations in `migrations/`; `runs.rs`: queue, history, evidence; `maintenance.rs`: repository schedules, maintenance block. |
| `src/maintenance.rs` | Retention planning per repository (scopes, last complete snapshot, approval revalidation). |
| `src/ops.rs` | Runs and operations: kinds, states, run aggregation, failure categories. |
| `src/scheduler/` | Source and repository cron ticks, admission under limits (maintenance gate), worker threads, retries, cancel, recovery, shutdown. `exec.rs` is its only engine caller. |
| `src/events.rs` | In-process broadcast bus behind `GET /api/v1/events` (SSE). |
| `src/metrics.rs` | `/metrics` exposition and in-memory counters. |
| `src/auth.rs` | Basic auth, failed-login limiter, CSRF checks. |
| `src/api/` | `/api/v1` handlers, problem details, OpenAPI (`openapi/v1.yaml`). |
| `src/health.rs` | Probes and detailed health computed from cached evidence. |
| `src/server.rs` | State assembly, instance lock, middleware, serve/shutdown/SIGHUP. |
| `src/web.rs`, `build.rs` | Embedded web UI (`frontend/dist`) served as the router fallback, with its own CSP. |
| `frontend/` | Svelte 5 + TypeScript UI, a client of `/api/v1` only (ADR 0009). |
| `src/cli.rs`, `src/main.rs` | Command line (binary only). |
| `src/engine_tools.rs` | Hidden `engine` subcommand: M0 spike tools for smoke/compat tests. |

## Service

```
request → access log → security headers → body limit (256 KiB) → auth → CSRF → handler
```

- Configuration: `ConfigService` holds the active revision as an `Arc`; handlers read it
  without locks. Writes take a mutex, re-check the file on disk, apply the change to a copy,
  validate everything, write atomically, then swap. Audit events and revisions go to SQLite
  afterwards (a failed audit write is logged, not returned: the change already happened).
- Engine calls from handlers (repository test, browsing, downloads) run on dedicated
  threads bounded by a semaphore or a scheduler read lease that moves into the thread.
  Browsing and downloads share cached indexed handles (`recovery::cache`), revalidated by
  listing the repository's index files; exclusive operations wait for read leases and new
  reads are refused while one waits (ADR 0007).

## Scheduler

```
cron tick / POST runs ─► runs + operations (SQLite, queued)
                              │  admission pass (FIFO; limits; exclusive init/check/forget/prune;
                              ▼  one run per source)
                     claim (BEGIN IMMEDIATE) ─► dedicated thread ─► Executor ─► engine
                              │                        │ progress polled 1 s, persisted 5 s
                              ▼                        ▼
                     outcome: succeeded / retry_wait / failed / cancelled ─► run state,
                     events, counters, repository evidence; slot freed after thread returns
```

- The database is the queue; the in-memory table only lists live worker threads.
- Startup: `running` rows become `interrupted`, then a thread looks for committed
  snapshots by run tag (reconciliation). Shutdown: stop admission, cancel workers, wait
  30 s, requeue cancelled ones (restores become `interrupted` instead: they may have left
  partial output).
- Health and metrics read cached evidence only (operation outcomes, connectivity results);
  they never open a repository.

## Engine contract

- Every call blocks and may run for hours. Run it on a dedicated blocking thread, never on
  an async runtime worker (the S3 backend runs its own Tokio runtime internally).
- One repository handle per operation: `engine::open(spec, ctx)` → operation → drop.
  `OpenRepo::backup` and `OpenRepo::indexed` consume the handle.
- `OpContext` carries a `CancelToken`, a pollable `ProgressHandle` (phase, total, done,
  uploaded bytes, item errors) and, for tests only, write-fault injection.
- Backend layering: `Repository` → Rustic cache/decrypt layers → `GuardedBackend` → raw
  local/opendal backend. `GuardedBackend` enforces cancellation and counts uploaded bytes.
  After cancel it refuses all access, except during backup, where only the snapshot write
  and deletes are refused so already-read data is kept for the next run (ADR 0003).
- Snapshots carry reserved tags `bm-source:<source id>` and optionally `bm-run:<run id>`.
  Parent selection and retention use the source tag only.
- Ids are full 64-char hex. Paths inside snapshots are validated (no `..`, no NUL) and
  resolved by walking snapshot trees, never the host filesystem. Downloads only serve
  regular files; symlinks are not followed.
- `IndexedRepo` read methods take `&self` and may be shared between threads; a shared
  handle uses a never-cancelled context, so `stream_file` takes its own cancel token.
  `restore_into` validates the whole selection and the target before writing (ADR 0007).

See ADR 0002 for which operations may run concurrently and ADR 0003 for cancellation and
panic semantics.
