# ADR 0006 — Scheduling, operation queue, health and metrics

Status: Accepted (M2, 2026-12-05).

## Context

PLAN.md §3, §5, §6 and §8 describe runs, the persistent queue, admission limits, retries,
restart recovery, health and metrics, but leave the exact state machine, admission and
scheduling rules, health semantics and some API shapes open. M2 had to fix them.

## Decision

**Queue.** SQLite tables `runs` and `operations` (migration `0002`). A run is one logical
source execution; it fans out into one `backup` operation per destination. Repository
`init` and `check` are standalone operations. Operation states: `queued`, `running`,
`retry_wait`, `cancel_requested`, `succeeded`, `failed`, `cancelled`, `interrupted`. The run
state is derived from its operations: `succeeded` (all), `partial` (some), `failed` (none,
something failed), `cancelled` (all cancelled), `interrupted` (none succeeded, a restart
interrupted one), else `queued`/`running`. A backup that succeeded with unreadable items
stays `succeeded` with `result.item_errors > 0`; the run reports `incomplete: true` and
health treats it as degraded, never healthy.

**Admission** (every loop iteration, wake-up on enqueue/finish, 5 s poll otherwise), FIFO
by creation order, under the limits of the *active* configuration (so `[scheduler]` changes
apply on reload):

- global `max_operations`, `max_backups_per_repository`, `max_backups_per_source`;
- one logical run per source at a time: a second run of the same source waits even if the
  limits would allow it;
- `init` and `check` are **exclusive** on their repository (ADR 0002 serializes checks like
  maintenance). They wait for everything running there, and while one waits nothing new is
  admitted on that repository, so it cannot be starved. Other repositories are unaffected.
- A worker's slot is freed only when its thread returned (ADR 0003).
- An operation whose source, destination or repository was removed or disabled is
  cancelled with category `config_removed` instead of running.

**Manual runs** coalesce with a run of the same source that has not started (missing
destinations are added to it); `Idempotency-Key` returns the same run for repeated requests
(unique per source). `destinations` selects targets, which is how only failed destinations
are retried by hand. Disabled sources are refused (`409 source_disabled`).

**Scheduling.** Five-field cron evaluated in the source's IANA time zone with croner's
Vixie-cron/OCPS DST rules: a fixed-time job inside a spring-forward gap runs once right
after the gap, and once in a fall-back overlap. `schedule_state` stores the last handled
instant per source; it is advanced in the same transaction that inserts the run, and
`(source_id, scheduled_for)` is unique, so a restart never repeats a tick. A new or changed
schedule starts counting from now (no backfill). Missed instants (downtime, a run still
queued) coalesce into one catch-up run; a disabled source therefore gets one catch-up run
when re-enabled. croner implements its time trait for jiff 1.x only, so `jiff1` is a
separate dependency used by the cron module alone.

**Retries.** Only retryable failures (engine category `backend`: I/O, network) are retried,
up to `retry_attempts` attempts in total (default 3), waiting `retry_delay` (default 1m)
doubled per attempt, ±20 % jitter, capped at 1 h. Credentials, missing repository,
configuration, identity and integrity failures are not retried; `init` is never retried.
Before a backup retry the repository is searched for a snapshot carrying the run tag: if
an earlier attempt committed (for example the response was lost) that snapshot is the
result and nothing is backed up twice.

**Cancellation and shutdown.** Cancelling a waiting operation is immediate; a running one
becomes `cancel_requested` and the API reports the actual outcome when the worker returns
(it may still succeed). On SIGTERM the service stops admission and **cancels** running
operations at once, then waits up to 30 s for their threads. PLAN.md §5 says "drain within
deadline"; waiting for multi-hour backups is pointless inside a container stop timeout, and
a cancelled backup commits nothing but keeps its uploaded data (ADR 0003), so it resumes
cheaply. Operations cancelled for shutdown go back to `queued` and run after the restart.
Workers that did not return in time stay `running` in the database.

**Restart recovery.** At start, operations still `running`/`cancel_requested` are marked
`interrupted` (never success). For interrupted backups a background thread looks for a
snapshot with the run tag; if found the operation becomes `succeeded` with
`reconciled: true`. Interrupted init/check stay interrupted.

**Repository identity** (deferred from ADR 0005). Every operation opens the repository and
compares its identity with the one recorded for that repository and location; a different
identity fails with `identity_changed` (the storage was replaced). An identity already
recorded for another configured repository (an alias such as a symlink, or a clone) fails
with `identity_conflict`. Both are checked before anything is written. The first identity
seen is recorded.

**Health** is computed from cached evidence on each request; no repository is contacted.

- Destination: `disabled`; `unknown` (no attempt yet); `unprotected` (never succeeded, or
  the latest success is older than `max_backup_age`); `degraded` (current but the latest
  attempt failed, or the snapshot is incomplete); `healthy`. Without a `max_backup_age`
  objective there is no staleness check.
- Source: `disabled`; `unprotected` with no enabled destination; `healthy` when every
  enabled destination is; `unknown` when all are unknown; `degraded` when at least one is
  current; else `unprotected`.
- Repository: `unknown` (never accessed), `unavailable` (latest access failed),
  `degraded` (latest check failed, or an engine panic since the last successful check),
  else `healthy`. `never_checked` is reported as a reason: an upload is not an integrity
  check. Access evidence comes from operations and connectivity tests. A failing check
  of an opened repository is classified `integrity`.
- Global: aggregate of enabled sources, degraded if any repository is unavailable or
  degraded or the scheduler loop stalled (> 60 s). HTTP 200 for healthy/disabled, 503
  otherwise, 404 for unknown ids. Readiness now also requires a live scheduler loop.

**Metrics.** `/metrics` (authenticated like everything else) is rendered by hand in the
Prometheus text format: the metric set of PLAN.md §8 needs no registry crate. Counters
(`backup_runs_total`, `backup_bytes_processed_total`, `operation_duration_seconds`) are in
memory and reset on restart; `backup_runs_total` counts attempts, including failed attempts
that are retried later. Gauges are derived from health on every scrape. Labels are only
configured UUIDs, operation types, results and check types; unknown timestamps are omitted.

**Events.** `GET /api/v1/events` is SSE (`operation`, `run`, `progress`, `resync`), fed by
an in-process broadcast bus; 16 concurrent streams. Event ids restart with the process.
A reconnect with an older `Last-Event-ID`, or a subscriber that lagged, gets `resync` and
must refetch; there is no replay.

## Additions to PLAN.md §6

- `GET /runs/{id}`, `POST /runs/{id}/cancel` (runs need an address for `Location`).
- `POST /repositories/{id}/checks` exists from M2 (manual; scheduled checks are M4).
- `GET /sources/{id}/destinations/{repoId}/health` implemented.
- Long lists (`/sources/{id}/runs`, `/operations`) return `{items, next_cursor}`; pass
  `cursor` for the next page.
- `POST /sources/{id}/runs` returns `{disposition: created|coalesced|idempotent, run}`.
- Operation errors carry `category` (stable), `message` (human) and `detail` (engine
  diagnostics for the authenticated administrator; Rustic does not echo secrets).
- CLI `backup <source> [-r <repository>]... [--wait]`; exit 2 for a partial run.

## Deferred

- Rustic metadata cache directory (operations run without cache, as in M0's tests).
- Persisting counters across restarts; event replay.
- A hung backend call still cannot be force-stopped (ADR 0003).

## Consequences

- At most one run per source runs at a time; a source whose backups take longer than
  its cron interval coalesces ticks rather than piling up runs.
- Scheduled runs start within about 5 s of their instant.

## Evidence

`src/scheduler/tests.rs` (fake executor: partial + retry only the failed destination,
bounded retries with backoff, per-repository/per-source/global limits, independent
repositories progress during a check, waiting check not starved, one run per source and
coalescing/idempotency, cancellation outcome, restart → interrupted + reconciliation,
scheduled ticks not duplicated across restarts, shutdown requeue, removed configuration),
`src/scheduler/cron.rs` (coalescing, DST), `src/health.rs`, `src/ops.rs` (aggregation),
`tests/runs.rs` (real engine over HTTP: partial then retry, health and metrics, shared
repository + check, alias refused, validation/idempotency, restart during a run, SSE).
