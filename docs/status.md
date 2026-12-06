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
| Independent backup schedules | ✅ per-destination cron or manual-only backups, persisted catch-up and queued-run merging | `destination_schedules_only_queue_due_repositories`, ADR 0013 |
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
  (Done in M4.)
- **Rustic cache** is not used yet (each operation reads indexes from the repository);
  measure with large indexes before enabling it.
- **Shutdown** cancels instead of draining (ADR 0006); a hung backend call can still outlive
  the 30 s grace (ADR 0003) and is then reconciled on the next start.
- Counters reset on restart; SSE has no replay (clients refetch after `resync`).

## M3 — recovery API: complete (2026-12-05)

Gate (PLAN.md §14): restore full/selected snapshots with checksums ✅ · large file
streaming has bounded memory ✅ · malicious paths/symlinks cannot escape ✅ · interrupted
restore is reported accurately ✅. Decisions: [ADR 0007](adr/0007-recovery-api.md).

| Item | Result | Evidence |
|---|---|---|
| Snapshot lists (repository, source grouped by repository, detail) | ✅ newest first, cursor paging, external snapshots included (`managed: false`) | `snapshots_are_listed_per_repository_and_per_source` |
| Lazy tree | ✅ immediate children, sorted by raw bytes, paged; lossless tokens for non-UTF-8 names; cached indexed handle revalidated by index listing | `tree_is_lazy_paginated_and_lossless`, `recovery::tests` |
| File download | ✅ regular files only, 256 KiB chunks with backpressure, `Content-Length`, safe `Content-Disposition`, cut short on failure | `files_download_byte_exact_and_only_regular_files` |
| Bounded memory | ✅ 256 MiB file to a slow client: +85 MiB RSS (flat ~70 MiB for 64–384 MiB) | `tests/streaming.rs` |
| Restore preview | ✅ counts, bytes, conflicts, free space, unsafe entries; no writes | `full_and_selected_restores_are_byte_exact` |
| Async restore | ✅ queued `restore` operation, `Idempotency-Key`, `max_restores` (default 1), never retried | `restores_are_limited_run_beside_backups_and_are_never_requeued` |
| Full / selected / non-UTF-8 restores | ✅ byte-exact, modes and symlinks preserved, local and S3 | `full_and_selected_restores_are_byte_exact`, `s3_snapshot_browse_download_and_restore` |
| Safe paths | ✅ traversal/NUL rejected; targets confined to the restore root; symlinks in the target refused; crafted snapshots (symlink/dir name clash, `..`, `a/b` names) refused with nothing written | `restore_requests_cannot_escape_the_restore_root`, `restore_refuses_*`, `overwrite_refuses_symlinks_*` |
| Cancellation / interruption | ✅ cancel → `cancelled`; shutdown → `interrupted` (partial output reported, not requeued); crash → `interrupted` at start | `cancelled_restore_reports_cancelled`, scheduler tests |
| Reads vs exclusive operations | ✅ checks wait for running reads; new reads refused (`409 repository_busy`) while a check runs or waits | `reads_hold_off_exclusive_operations_*`, `reads_are_refused_during_a_check_*` |

### Carried forward / open

- **Not yet done:** HTTP `Range`, restore to the original location (intentionally not
  offered), cleanup of partial restore output (manual).
- **Restore memory** still ~1.3 GiB per restore (Rustic's fixed 20 reader threads);
  `max_restores` defaults to 1.
- Each cached browse handle holds a full index; measure with large repositories (open since
  M0) before raising the cache size (2).
- Ownership is only restored when the service runs as root.

## M4 — retention and repository maintenance: complete (2026-12-05)

Gate (PLAN.md §14): preserve other sources/unowned snapshots ✅ · no simultaneous
destructive operations ✅ · backup and restore still work after prune/check ✅ ·
maintenance cannot starve ✅. Optional overlap stays out of v1 (ADR 0002). Decisions:
[ADR 0008](adr/0008-retention-and-maintenance.md).

| Item | Result | Evidence |
|---|---|---|
| Scoped retention | ✅ per enabled destination, by source tag only; unmanaged (external, removed source, disabled destination) never forgotten; newest complete snapshot always kept | `maintenance::tests`, `approved_retention_and_prune_keep_other_sources_and_unmanaged_snapshots` |
| Preview | ✅ `POST /repositories/{id}/maintenance/preview`: per-snapshot keep/forget with reasons, unmanaged count, prune estimate, notices; no writes | same |
| Approved maintenance | ✅ `POST /repositories/{id}/maintenance` queues `forget` then `prune`; approved ids revalidated at run time; `Idempotency-Key`; audited | same, `maintenance_requests_are_validated_…` |
| Deferred deletion | ✅ prune only marks (`keep_delete` ≥ 23h); no pack file deleted by the first prune; metadata and full checks pass after | `tests/maintenance.rs` |
| Maintenance scheduler | ✅ `maintenance_cron` (forget + prune) and `check_cron` (`check_read_data`) per repository, in its `timezone`; no duplicates across restarts; coalescing | `repository_schedules_queue_maintenance_and_checks_once` |
| Conservative admission | ✅ forget/prune exclusive: wait for backups, restores and reads; nothing new admitted while waiting | `maintenance_waits_for_running_work_…`, `destructive_operations_never_overlap` |
| Crash recovery | ✅ unfinished prune (crash, shutdown, cancel, storage error) blocks forget/prune until a check succeeds; that check is queued automatically; failed integrity check blocks too | `interrupted_prune_blocks_…`, `failed_check_refuses_queued_maintenance` |
| External repository boundary | ✅ `shared = true` refuses prune and `maintenance_cron`; foreign snapshots reported, preserved and restorable | `tests/maintenance.rs`, `domain::tests` |
| Health and metrics | ✅ maintenance outcome, next due times, `maintenance_blocked`; `last_repository_maintenance_success_timestamp_seconds`, `repository_maintenance_blocked`; alert examples | `health::tests`, `tests/maintenance.rs`, `examples/alerts.yml` |

### Carried forward / open

- **Not yet done:** associating/retagging external snapshots, read-data subset checks, the
  prune estimate does not include data the preceding forget frees.
- **Not measured:** prune duration and memory on large repositories (open since M0).
- Backups of a repository wait while its maintenance runs (by design, ADR 0002).

## M5 — frontend: complete (2026-12-05)

Gate (PLAN.md §14): all user requirements achievable without CLI ✅ · UI uses the public API
only ✅ · per-repository backup outcomes and schedules ✅ · keyboard/mobile usability and browser E2E
tested ✅. Decisions: [ADR 0009](adr/0009-web-frontend.md), [ADR 0011](adr/0011-ui-wording-and-source-page.md), [ADR 0013](adr/0013-destination-backup-schedules.md), [ADR 0014](adr/0014-destination-backup-actions.md).

| Item | Result | Evidence |
|---|---|---|
| Embedded single binary | ✅ `build.rs` embeds `frontend/dist`; placeholder without a built UI; `BACKUP_MANAGER_REQUIRE_UI=1` in CI | `tests/web.rs`, CI musl smoke |
| Served securely | ✅ same auth as the API (browser Basic prompt), strict CSP without inline code, JSON 404s kept for API paths | `ui_is_served_behind_auth_with_a_strict_csp`, e2e CSP check |
| Sources (default page) | ✅ compact repository rows with latest outcome, last success, scanned size, next backup, live progress and a per-repository Back up now action | `repositories show independent schedules and outcomes…` |
| Source detail | ✅ Overview with schedules, results and manual backup per repository, History with recent runs and failed-copy retries, Settings with source and repository controls | same |
| New source wizard | ✅ folders → repositories (create inline, incl. password entry) → a schedule and retention policy for each repository → review → save and first backup | `wizard: back up a folder…` |
| Secrets without a shell | ✅ `{"value": …}` stored 0600 under `<state>/secrets/`, never returned | `repository_secrets_given_as_values_are_stored_privately` |
| Activity | ✅ human-language titles and failures, wait reasons, live progress (SSE), cancel, retry, raw details on demand, filters | `activity lists operations…` |
| Repositories | ✅ status, credentials status (no values), identity, used by, test, set up (init), check, cleanup preview and approval, history, settings | `repository cleanup preview…` |
| Snapshot browser | ✅ repository and snapshot pickers, breadcrumbs (lossless for non-UTF-8), lazy paged tree, downloads, selection for restore, browser history | `browse a snapshot…` |
| Restore wizard | ✅ target below the restore root, conflict policy, preview, confirm, progress, result, refusal when files exist | same |
| Settings | ✅ version, auth and read-only modes, restore root, scheduler, config reload, audit trail, monitoring links | `settings: server info…` |
| Insecure / read-only modes | ✅ read-only banner, editing hidden or disabled; insecure mode shown in Settings only (ADR 0011) | `App.svelte` |
| Accessibility | ✅ axe (WCAG 2.1 A/AA) on every page, skip link, focus moves to new pages and wizard steps, native dialogs, text with every status colour | e2e |
| Mobile | ✅ phone viewport: no horizontal overflow, tables collapse to labelled rows | `e2e/mobile.spec.ts` |
| CI | ✅ API types drift, ESLint + Prettier, svelte-check, Vitest, build, Playwright (Chromium) against the real binary | `.github/workflows/ci.yml` |

### Carried forward / open

- **Deviation:** no mock API; development and tests use the real backend (ADR 0009).
- **Not done:** host folder picker (paths are typed), restore-in-place (intentionally not
  offered), logout (HTTP Basic). Snapshots from other tools are shown and restorable but
  not attributable to a source (would require retagging in the repository).
- Only Chromium runs in CI; Firefox/WebKit not tested.
- Wait reasons are inferred by the UI from running operations, not reported by the
  scheduler.

## M6 — release: complete, first release not yet tagged (2026-12-05)

Gate (PLAN.md §14): fresh amd64/arm64 deployments back up and restore ✅ · no external
engine executable ✅ · health probe and Prometheus scrape work ✅ · all critical tests
pass ✅ (CI runs 47507182884, 47507182894). Not production-ready: see open items. Decisions:
[ADR 0010](adr/0010-release-and-upgrades.md).

| Item | Result | Evidence |
|---|---|---|
| Embedded single binary | ✅ static musl, UI embedded, no external engine; version 0.1.0 | CI `musl` jobs, `release.yml` |
| Release image | ✅ distroless, uid 65532, `/state` + `/restore` volumes owned by it, `HEALTHCHECK` via `health`, OCI labels; runs with read-only rootfs and no capabilities | `Dockerfile`, local podman run |
| Compose and systemd examples | ✅ loopback port, read-only sources, secrets as files, hardening | `examples/compose.yaml`, `examples/backup-manager.service` |
| Fresh deployment gate | ✅ backup, restore with checksums, download, health, metrics auth, Prometheus scrape with the example config and rules, SIGTERM, restart; amd64 and arm64 | `scripts/deploy-smoke.sh` in CI (`musl`, release dry run `build`) |
| GHCR multi-arch release automation | ✅ written, ⏳ not yet run on a tag: native per-arch builds, push by digest, manifest, tags, platform check, re-verify pulled image, GitHub release with binaries, checksums, SBOM | `.github/workflows/release.yml` |
| Dependency audit | ✅ cargo deny (advisories, licenses, bans, sources), npm audit; sqlx 0.9 for the SQLite fix (RUSTSEC-2026-0459) | `deny.toml`, CI `dependency audit` |
| DB migration compatibility | ✅ copy before schema upgrades, newer schema refused, `version` prints the schema | `store::tests::upgrade_keeps_*`, `database_from_a_newer_release_*` |
| Metrics and alert examples | ✅ (M2/M4), now validated by a real Prometheus in the smoke test | `examples/prometheus.yml`, `examples/alerts.yml` |
| Docs | ✅ installation, upgrading/rollback, recovery (incl. Restic), security, releasing | `docs/` |

### Carried forward / open

- **First release:** tag a pre-release (`v0.1.0-rc.1`) to exercise publishing end to end;
  the pipeline is only dry-run on pull requests.
- Provenance attestations are skipped while the repository is private; no image signing.
- Not measured (open since M0): large repositories/indexes, network faults against real S3,
  disk-full on restore. Restore still needs ~1.3 GiB.
- Project name and license are undecided (PLAN.md §16); the image is published as
  `ghcr.io/cloudwalkerlabs/mybackup`.

## Post-MVP — backends

| Item | Result | Evidence |
|---|---|---|
| Restic REST server backend (PLAN.md §9 "evaluate REST") | ✅ native `rustic_backend` `rest` feature; config, API, UI; basic auth via secret reference; URL credentials redacted from engine errors | [ADR 0012](adr/0012-rest-backend.md), `tests/engine.rs` `rest_*`, `tests/api.rs` `rest_*`, `scripts/restic-compat.sh` (REST directions), CI `REST server integration tests` |
| SFTP | ⏳ not evaluated | — |

### Carried forward / open

- REST: no custom CA / client certificate yet (system trust store only); wrong HTTP
  credentials are a retryable `backend` error, not `credentials` (Rustic 0.14 limitation).
