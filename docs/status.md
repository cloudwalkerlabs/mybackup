# Milestone status

Tracks progress against `PLAN.md` §14. Update when items complete, are deferred, or prove infeasible.

## M0 — feasibility spike: complete (2026-12-05)

Gate (PLAN.md §14): checksums match ✅ · no unsupported feature silently assumed ✅ ·
ADRs for worker isolation, backend features and libc ✅ ([0001](adr/0001-rustic-version-and-backends.md),
[0002](adr/0002-concurrency-and-maintenance-safety.md), [0003](adr/0003-worker-isolation.md),
[0004](adr/0004-libc-and-packaging.md)).

| Item | Result | Evidence |
|---|---|---|
| Pinned native adapter compiles | ✅ rustic_core 0.14.0, rustic_backend 0.8.0 (opendal) | `Cargo.toml`, ADR 0001 |
| Local + S3 init/open, backup, list, file read, restore | ✅ byte-exact, incl. non-UTF-8 names, symlinks, modes, excludes | `tests/engine.rs` (`local_roundtrip`, `s3_roundtrip`) |
| Typed errors, progress | ✅ `ErrorCategory`; polled progress incl. uploaded bytes and item errors | `tests/engine.rs`, `src/engine/tests.rs` |
| Retention / prune preview | ✅ per-source-tag retention, prune summary, delete-all rejected | `retention_is_scoped_…` |
| Concurrency backup/backup, backup/read | ✅ supported | `tests/concurrency.rs`, ADR 0002 |
| Backup/prune with short grace (disposable repo) | ✅ characterized: zero grace loses data; within grace the overlapping snapshot is unrestorable until 2 more prunes | `src/engine/tests.rs`, ADR 0002 |
| Cancellation, panic isolation; threads vs workers | ✅ cooperative cancel commits no snapshot but keeps uploaded data for resume; panics contained; in-process chosen | ADR 0003 |
| Memory and stream backpressure | ✅ streaming flat at baseline for 4 GiB; backup ≤ ~330 MiB; restore ~1.3 GiB (fixed 20 threads) | ADR 0002 |
| musl x86_64 + container smoke | ✅ static-pie; distroless nonroot selftest, S3 and TLS | ADR 0004 |
| musl aarch64 | ✅ static; native selftest + distroless container smoke on `ubuntu-24.04-arm` | CI run 47468031041, ADR 0004 |
| Restic compatibility, both directions | ✅ Restic 0.20.0 | `scripts/restic-compat.sh` |

### Carried forward / open

- **Restore memory** (~1.3 GiB, hard-coded 20 reader threads): default to one concurrent
  restore; consider an upstream patch making the pool size configurable.
- **Partial snapshots** (`item_errors > 0`) must count as degraded in M2 health.
- **No hard cancellation** of an operation stuck inside a backend call (ADR 0003).
- **Not yet measured:** memory/CPU with large indexes (many snapshots, large repos),
  network timeouts and interrupted uploads against S3, disk-full on restore.
- **Binary size** ~31 MB from all opendal services; optional slimming later (ADR 0001).
- **Spike CLI** replaced in M1; its commands live on as the hidden `engine` subcommand.

## M1 — API foundation: complete (2026-12-05)

Gate (PLAN.md §14): API usable without frontend ✅ · restart persistence ✅ · config
validation ✅ · secrets redacted ✅ · authentication/CSRF tests ✅. Decisions:
[ADR 0005](adr/0005-configuration-and-api-foundation.md).

| Item | Result | Evidence |
|---|---|---|
| Clap CLI + `BACKUP_*` env, precedence CLI > env > TOML > defaults | ✅ `serve` (default), `config validate`, `config reload`, `health`, `version` | `src/cli.rs`, `tests/cli.rs`, `config::tests` |
| Config file: schema, validation, atomic 0600 writes, revisions/ETag, reload, read-only mode, last-known-good | ✅ | `src/config.rs`, `src/domain.rs`, `tests/api.rs` |
| Secret references (file/env), never returned or stored | ✅ API, config file and DB checked for the secret value | `state_survives_restart`, `Harness::call` |
| SQLite state + migrations, instance lock | ✅ SQLx/SQLite WAL; config revisions, audit events, repository identities | `src/store.rs`, `migrations/` |
| Domain model, source/destination/repository CRUD | ✅ incl. field-level validation errors, in-use protection | `source_and_repository_crud`, `validation_errors_point_at_fields` |
| Basic / insecure auth, failed-login limiting, CSRF, security headers | ✅ | `src/auth.rs`, `tests/api.rs` |
| OpenAPI | ✅ generated, checked in, drift test | `openapi/v1.yaml`, `openapi_document_is_current` |
| Liveness / readiness | ✅ `/health/live`, `/health/ready`; authenticated unless `--public-liveness` | `readiness_and_repository_test`, `tests/cli.rs` |
| Repository connectivity test + alias detection | ✅ bounded, read-only; identity conflicts reported | `readiness_and_repository_test` |
| Integration harness | ✅ real server on ephemeral port; real binary for CLI | `tests/api.rs`, `tests/cli.rs` |

### Carried forward / open

- **Deferred to M2:** repository `init` endpoint, runs, `backup` CLI command, `/metrics`,
  detailed health, turning identity conflicts into admission refusals.
- **Secret values via API** (for the M5 wizard) are not accepted; references only.
- Spike CLI moved under the hidden `engine` subcommand (used by Restic compat and smoke tests).

## M2 — backup scheduling and protection: complete (2026-12-05)

Gate (PLAN.md §14): one source to two repos, one fails while the other succeeds ✅ · retry
only the failed target ✅ · concurrent same-repo backups within configured limits ✅ ·
independent repos progress during maintenance (a check holds its repository) ✅ · restart
does not duplicate scheduled ticks ✅ or report false success ✅. Decisions:
[ADR 0006](adr/0006-scheduling-queue-and-health.md).

| Item | Result | Evidence |
|---|---|---|
| Persistent queue: runs, operations, states, history | ✅ SQLite, FIFO admission, atomic claims | `migrations/0002_*`, `src/store/runs.rs` |
| Fan-out, partial runs, retry only failed targets | ✅ automatic (retryable errors, backoff + jitter, bounded) and manual (`destinations`) | `one_destination_fails_…` (unit + `tests/runs.rs`), `retryable_failures_…`, `retries_are_bounded` |
| Concurrency limits | ✅ global / per source / per repository; one run per source; exclusive init/check reserve their repository (no starvation) | `concurrent_backups_…`, `per_source_and_global_limits`, `a_waiting_check_is_not_starved_…`, `independent_repositories_progress_during_a_check` |
| Manual and scheduled runs | ✅ cron in IANA time zone (DST tested), missed ticks coalesce, manual runs coalesce, `Idempotency-Key` | `scheduler::cron::tests`, `scheduled_ticks_are_not_duplicated_across_restarts`, `run_requests_are_validated` |
| Cancellation | ✅ waiting: immediate; running: cooperative, actual outcome reported | `cancellation_reports_the_actual_outcome` |
| Restart recovery, graceful shutdown | ✅ running → interrupted, reconciled by run tag; SIGTERM cancels and requeues | `restart_marks_running_…`, `shutdown_cancels_running_work_and_requeues_it`, `restart_during_a_run_…` |
| Repository init endpoint, identity conflicts refused | ✅ `POST /repositories/{id}/init`; `identity_changed` / `identity_conflict` | `aliased_repository_is_refused` |
| Progress events | ✅ SSE `GET /api/v1/events` (operation, run, progress, resync) | `events_stream_reports_progress_and_completion` |
| Source / destination / repository / global health | ✅ cached evidence, 200/503/404, incomplete snapshots never healthy | `health::tests`, `tests/runs.rs` |
| Prometheus metrics | ✅ `/metrics`, PLAN.md §8 metric set, bounded labels; example scrape config and alerts | `tests/runs.rs`, `examples/prometheus.yml`, `examples/alerts.yml` |
| `backup` CLI command | ✅ `backup <source> [-r repo]... [--wait]` | `tests/cli.rs` |
| Local + S3 | ✅ run to a local and an S3 destination | `s3_run_to_local_and_s3_destinations` (CI S3 job) |

### Carried forward / open

- **Checks** are manual (`POST /repositories/{id}/checks`); scheduling them, forget and
  prune with conservative admission are M4. Admission already treats them as exclusive.
- **Rustic cache** is not used yet (each operation reads indexes from the repository);
  measure with large indexes before enabling it.
- **Shutdown** cancels instead of draining (ADR 0006); a hung backend call can still outlive
  the 30 s grace (ADR 0003) and is then reconciled on the next start.
- Counters reset on restart; SSE has no replay (clients refetch after `resync`).

## M3–M6

Not started.
