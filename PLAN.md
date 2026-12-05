# Source-centric backup manager — implementation plan

Status: proposed architecture / implementation specification. Project name intentionally undecided.

## 1. Product goals and boundaries

Build a lightweight, self-hosted, single-node backup manager using Rustic as an embedded Rust library. The REST API is the product boundary; the bundled web UI is a client of that API. Organize the product around protected sources, not backup plans or repositories. Keep common operations obvious and advanced configuration discoverable. A user should immediately see when each repository last backed up a source, the outcome, and how to recover data.

Requirements: multiple destinations per source; configurable safe concurrency; Prometheus pull metrics; global/source/repository health; one administrator password or explicitly insecure mode; a single Rust executable with embedded frontend; Clap CLI/environment support; GHCR multi-architecture images (amd64/arm64); prefer musl if practical; snapshot tree browsing, individual file downloads and restoration.

Non-goals: central controller, remote agents, cluster coordination, multi-user/RBAC, proprietary repository format, independent backup engine, external Restic/Rustic executable, mandatory external database, mandatory cloud services. Linux is the initial supported host. External source providers and snapshot consistency adapters beyond local filesystem paths are later extensions.

## 2. Architecture and dependencies

Use a single Cargo application initially, with internal modules rather than premature microservices. Rust stable (pin toolchain), Axum, Tokio, Clap derive with env feature, Serde, SQLite (SQLx or equivalent, bundled SQLite if practical), tracing, OpenAPI generation (e.g. utoipa), and Prometheus exporter/registry. Pin Rustic dependencies and Cargo.lock; start evaluation with rustic_core 0.13.0 and a compatible rustic_backend release, verify exact dependency/features through a compiling spike. Do not assume all APIs or backends are stable. Prefer Rustls where supported. Svelte + TypeScript + Vite is the proposed frontend; embed compiled static assets into release binary. No Node runtime in deployment. Development mode may run Vite separately with API proxy.

```
Web UI / CLI / automation / Prometheus
                 |
       Axum HTTP API + auth
                 |
        Application services
         /                 \
   SQLite state       Scheduler / supervisor
                             |
                  bounded blocking workers
                             |
                   Rustic adapter (native)
                             |
                    repository backends
```

Domain types must not expose Rustic internal types directly. Adapter handles repository opening, credentials, indexes, progress, snapshots, tree reads, file reads, restores, forget, prune and check. Use dedicated blocking workers or bounded spawn_blocking; never perform long synchronous Rustic calls on async runtime threads. Do not hold database transactions across I/O. Bound engine internal concurrency, open repositories and memory use where supported; measure rather than assume limits. Avoid sharing mutable repository handles across workers unless API explicitly supports it.

Prefer same executable worker subcommand if cancellation or panic containment cannot be made reliable in-process. The worker still links Rustic natively, uses typed internal IPC (versioned JSON or equivalent), never shells out to Rustic. A worker subprocess is an isolation option, not a separate distributed service. Decide after spike. Never release an operation reservation merely because its async waiter was cancelled.

## 3. Domain model and source-centric semantics

- Source: stable UUID, display name, enabled flag, one or more local paths, excludes, backup timezone, optional future consistency strategy, freshness objective.
- Repository: stable UUID, name, backend configuration, secret references, repository identity, maintenance schedule, check schedule, deletion grace period, status. Repositories can be shared by multiple sources. Detect aliases of the same physical repository using Rustic identity and normalized backend location; do not confuse cloned repositories with identical metadata with the same physical location. Reject ambiguous duplicate configuration until resolved.
- Destination: unique source/repository pair, enabled flag, retention policy, optional freshness override and its own backup cron in the source time zone. A destination without a cron runs manually (ADR 0013). Separate credentials belong to repository.
- Run: one logical source execution, manual or scheduled; independent destination operations each with state, timestamps, error category, progress and resulting snapshot ID. Grouping does not imply identical point-in-time contents across repositories.
- Operation: backup, restore, forget, prune, check or other bounded repository activity; durable ID, queue state, attempt, worker identity, heartbeat, deadline, cancellation request, result.
- Snapshot: repository ID + full snapshot ID, source attribution, time, paths and metadata. Repository is authoritative; SQLite is an index/cache, not a second backup format.

Use reserved stable source UUID tags in snapshots (not names, hostname or paths alone). Optional run UUID tag permits reconciliation after interruption; retention must group by stable source identity and not by changing run tags. Keep source rename/path changes from accidentally merging or dropping retention groups. Existing untagged snapshots must be browsable and can be explicitly associated; never silently prune or retag them. Imported/external snapshots excluded from automatic forget by default. Deleting configuration must not delete backup data. Use DB constraints, foreign keys and migrations. Persist runs, attempts, audit events, config revision and schedules; use UTC instants and IANA timezone for scheduling.

### Multi-destination execution

MVP: direct independent Rustic backup to each repository. Fan out a source run into destination operations subject to global, per-source and per-repository limits. One destination failure does not stop other destinations. Retry only failed targets; retain successful snapshot references. Report success if all enabled targets succeed, partial if some succeed, failed if none do. Cancellation is distinct. A source is fully protected only when every required destination is fresh. A source with no enabled destinations is unprotected, not healthy.

Independent reads of a mutable live filesystem can yield different contents. Do not claim atomic or identical snapshots. Later consider filesystem snapshots/staging or Rustic snapshot copy (validate chunker compatibility, credentials and dependencies first) as optional strategies. For databases and live mail stores, document that filesystem backup alone does not guarantee application consistency; users should supply application-consistent dumps or snapshots. Never execute arbitrary hooks from untrusted HTTP input; hooks deferred.

## 4. Configuration and CLI

Proposed config-as-code: TOML file is authoritative for sources/repositories and policies; UI CRUD writes validated config atomically via a single configuration service with revision/ETag checks, restrictive permissions, fsync/rename, last-known-good config and validation before activation. No secret values returned by API. Optional read-only config mode for Git/Ansible deployments; UI shows editing disabled. SQLite stores operational state. Reload explicitly via API/CLI or SIGHUP; in-flight jobs use captured immutable config revision. Reject removal/change of active repo identity until safe. Avoid two simultaneous daemons using the same state directory via OS-level instance lock. That is not a repository lock.

Illustrative TOML (schema to finalize before implementation):

```toml
[server]
listen = "127.0.0.1:8080"
state_dir = "/var/lib/backup-manager"

[auth]
mode = "basic"
password_file = "/run/secrets/admin_password"

[scheduler]
max_operations = 4
max_backups_per_source = 2
max_backups_per_repository = 2

[[repositories]]
id = "11111111-1111-4111-8111-111111111111"
name = "NAS"
backend = "local"
location = "/repositories/nas"
password_file = "/run/secrets/nas_password"
maintenance_cron = "0 3 * * 0"
keep_delete = "48h"
maintenance_overlap = false

[[repositories]]
id = "22222222-2222-4222-8222-222222222222"
name = "Offsite"
backend = "s3"
location = "s3://example-bucket/backup"
password_file = "/run/secrets/offsite_password"
maintenance_cron = "0 4 * * 0"
keep_delete = "48h"
maintenance_overlap = false

[[sources]]
id = "33333333-3333-4333-8333-333333333333"
name = "Application data"
paths = ["/data/apps"]
exclude = ["**/cache/**"]
cron = "0 2 * * *"
timezone = "Australia/Melbourne"
max_backup_age = "30h"

[[sources.destinations]]
repository_id = "11111111-1111-4111-8111-111111111111"
retention = { daily = 7, weekly = 4, monthly = 6 }

[[sources.destinations]]
repository_id = "22222222-2222-4222-8222-222222222222"
retention = { daily = 14, weekly = 8, monthly = 12 }
```

Backend location syntax above is application-level, translated by adapter; verify actual Rustic backend configuration during spike. Validate duration and cron grammar; use five-field cron explicitly, timezone/DST behavior documented, reject invalid/duplicate IDs and unsafe paths. Validate retention cannot accidentally remove all snapshots; default preserve at least one successful snapshot per managed destination.

Clap commands: `serve`, `config validate`, `config reload` (API client), `health` (API client, useful for Docker HEALTHCHECK), `backup` (API client), `version` / `--version`; internal worker only if chosen. Default invocation may be serve. Global flags `--config`, `--state-dir`, `--listen`, `--log-level`, `--insecure`, `--admin-password-file`; equivalents with consistent `BACKUP_*` env prefix. Precedence CLI > environment > TOML > defaults for service settings. Use secret files or environment references; avoid password CLI arguments visible in process list. Do not log effective secrets. CLI operations against running service use API, not direct DB writes. Document all flags via --help.

## 5. Concurrency and Rustic safety

Rustic uses deferred deletion, not Restic's lock protocol. Default upstream keep-delete is 23 hours; overlapping backup must complete within that period. Do not use instant deletion or assume lock-free means arbitrary simultaneous destructive operations are safe. Do not run Restic prune against a repository receiving Rustic writes. No automatic unlock operation. The application does not coordinate external processes or hosts.

Default safety profile (recommended): allow concurrent backups, including multiple sources to the same repository, subject to limits. Allow read-only activity concurrently with backups once adapter tests pass. Serialize maintenance per physical repository and drain backups/restores/downloads/checks before forget/prune. Stop admitting conflicting new operations once maintenance is waiting; use fair admission and bounded queues. Independent repositories remain fully parallel. Default limits are proposals: global 4 operations, per-source 2 backups, per-repo 2 backups, bounded read stream limit. Configure limits independently; zero must not mean unlimited accidentally. Initial check is serialized as maintenance; relax only after validation.

| Same physical repository | Backup | Browse/download/restore | Forget/prune/check |
|---|---|---|---|
| Backup | allowed, bounded | allowed after validation | wait by default |
| Browse/download/restore | allowed after validation | allowed, bounded | wait by default |
| Forget/prune/check | wait | wait | serialized |

Optional advanced profile (not MVP): overlap Rustic backup with non-instant prune only after concurrency tests and upstream review. Require explicit acknowledgement of sole maintenance ownership; keep-delete exceeds enforced max backup duration plus shutdown/clock/backend safety margin (e.g. 48h grace vs 24h maximum, validate actual semantics). Account for already marked packs and long-running reads; do not allow live shortening of grace. Prevent forget from removing snapshots being read or restored; conservative gate reads during maintenance. If termination cannot be guaranteed, overlap must remain disabled. Never permit concurrent prunes. Prefer dedicated worker process with verifiable termination if hard deadlines are needed. External writers make local guarantees incomplete: document ownership requirement and disallow unsafe overlap where repository access is not controlled. External read-only Restic restore/check only in coordinated quiescent windows; no external destructive operation during writes.

Scheduling: persistent queue, atomically claim operations; fair across sources and repositories. Persist cron cursors per destination and commit them with queue changes. Coalesce missed ticks into one catch-up per destination and merge due destinations into any queued run for that source. Avoid overlapping logical runs for same source unless explicitly enabled later. A manual run may coalesce with pending run; return existing operation ID. Exponential backoff with jitter for retryable I/O, bounded attempts and deadline; do not retry invalid credentials/config or destructive operations blindly. Queue waiting is not a failure. On SIGTERM stop admission, drain within deadline, terminate supervised workers if supported, persist outcome. On restart reconcile interrupted operations by tagged snapshots, verify worker stopped, mark uncertain results interrupted/unknown rather than invent success. Before retrying check for committed snapshots; no exactly-once promise for external repository writes. Never free permits for still-running worker or stream. Maintenance crash requires reconciliation/check before further destructive operations.

## 6. API contract (v1)

Use `/api/v1`, JSON, UUIDs/full snapshot IDs, UTC timestamps, cursor pagination for large lists, consistent errors (RFC 9457 problem details), schema validation and stable machine-readable codes. Mutating async operations return 202 + operation/run ID and Location; support idempotency key on manual runs/restores. OpenAPI is versioned and CI-tested; generated TS client or types consumed by UI. No frontend-specific bypass of service layer.

| Method and path | Purpose |
|---|---|
| GET/POST /sources | List/create sources |
| GET/PATCH/DELETE /sources/{id} | Read/update/remove config (no data deletion) |
| GET/POST /sources/{id}/destinations | List/add destinations |
| PATCH/DELETE /sources/{id}/destinations/{repoId} | Edit/remove mapping |
| POST /sources/{id}/runs | Trigger all or selected destinations |
| GET /sources/{id}/runs | History with destination results |
| GET/POST /repositories | List/register repository |
| GET/PATCH/DELETE /repositories/{id} | Config lifecycle |
| POST /repositories/{id}/test | Bounded connectivity/credential test |
| POST /repositories/{id}/init | Explicit creation, never implicit destructive reinit |
| POST /repositories/{id}/checks | Queue check (metadata/full data options) |
| POST /repositories/{id}/maintenance/preview | Structured retention/prune preview, no writes |
| POST /repositories/{id}/maintenance | Queue approved maintenance; revalidate preview/current state |
| GET /operations, GET /operations/{id} | Queue/history/progress |
| POST /operations/{id}/cancel | Request cancellation, report actual outcome |
| GET /events | Authenticated SSE, progress + status; reconnect with cursor or refetch |
| GET /sources/{id}/snapshots | Snapshot list grouped/filterable by repository |
| GET /repositories/{id}/snapshots | All snapshots including external |
| GET /repositories/{id}/snapshots/{snapshotId} | Metadata |
| GET /repositories/{id}/snapshots/{snapshotId}/tree?path=... | Paginated immediate children |
| GET /repositories/{id}/snapshots/{snapshotId}/file?path=... | Stream regular file download |
| POST /repositories/{id}/snapshots/{snapshotId}/restore/preview | Destination validation, conflicts and estimated size |
| POST /repositories/{id}/snapshots/{snapshotId}/restore | Queue restore with explicit paths/options |
| POST /config/reload | Validate/apply config revision |

Paths in table relative to /api/v1. Use GET /api/v1/info for version/capabilities and config read-only mode. Support per-repository snapshot identity; never assume same snapshot ID across destinations. Example run response: `{ "id": "uuid", "state": "queued", "destinations": [{"repository_id":"uuid","state":"queued"}] }`. States: queued, running, retry_wait, succeeded, partial (parent run only), failed, cancel_requested, cancelled, interrupted, unknown. Persist progress at throttled cadence, SSE best-effort with authoritative REST state. Limit API body size, event connections and downloads; do not leak raw backend credentials/errors.

## 7. Snapshot browsing, downloads, restoration

Use Rustic native snapshot/tree/VFS APIs, not FUSE or temporary full restore. Spike `Repository::read_file_at`, VFS OpenFile, snapshot traversal and `prepare_restore`/`restore`. Tree endpoint returns name, type, path token, size, mtime, mode (when available), child indicator; paginate and sort deterministically. Support non-UTF-8 filenames via opaque lossless path tokens; display safe escaped name. Do not follow symlinks for file download. Validate path resolves within selected snapshot, not host filesystem; reject traversal/NUL/absolute path injection. Directory browsing should be lazy; cache bounded by memory and invalidate on repository changes. No giant recursive tree response.

Download regular files with bounded chunked reads, stream backpressure, Content-Disposition attachment (safe filename), content length if known, optional HTTP Range in a later phase, disconnect cleanup and bounded stream concurrency. Do not load whole file into RAM or temporary disk. If streaming fails after headers, terminate stream and log failed download; never claim success. Keep repository read reservation until stream/worker actually ends.

Restore full snapshot or selection to an administrator-approved local destination. Default to a new directory under configured restore root; original-location restore is advanced and explicit, not default. Preview overwrite/conflicts, disk space estimate and permissions; confirm overwrite, no automatic deletion of unrelated files. Validate containment with symlink-safe filesystem handling; prevent escape through existing symlinks or malicious archive entries; test special files, hardlinks and symlinks. Reject unsafe paths and special nodes by default if cannot handle securely. Run as least-privileged user; document metadata/ownership limitations. Restore is durable async job with progress, cancellation semantics and clear partial output on failure. Do not imply rollback/atomicity. Include integration tests of byte integrity and metadata.

## 8. Health and metrics

Endpoints outside API versioning: `/health/live`, `/health/ready`, `/metrics`; detailed `/api/v1/health`, `/api/v1/sources/{id}/health`, `/api/v1/repositories/{id}/health`, optionally `/api/v1/sources/{id}/destinations/{repoId}/health`. Liveness indicates process responding, readiness indicates config/DB/scheduler operational; neither depends on all remote repos being reachable. Return 200/503 for probes. Detailed health returns JSON and status code 200 healthy, 503 degraded/unprotected/unavailable, 404 unknown ID; disabled resources reported explicitly (200 disabled, never healthy). API clients must read status and reasons. Use cached health computed from last success and scheduled probes, with observed_at, age and staleness; no remote network operations on every scrape. Explicit connectivity tests are queued/bounded. Distinguish connectivity from integrity and freshness from mere successful process exit.

Source statuses: healthy (all required destinations current), degraded (some stale/failed), unprotected (none current or configured), unknown (no evidence), disabled. Repository status based on recent connectivity, check evidence, maintenance failures and age; never imply checked integrity from a successful upload. Expose last successful backup, last attempted backup, last error category, next due, freshness objective, snapshot count if available, last integrity check and check type. Partial file-read errors must not count as fully healthy backup. Global protection aggregate separate from daemon readiness.

Prometheus pull exposition (stable prefix `backup_manager_`, conventional units):

| Metric suffix | Type / labels |
|---|---|
| backup_runs_total | counter: source_id, repository_id, result |
| last_backup_success_timestamp_seconds | gauge: source_id, repository_id |
| last_backup_attempt_timestamp_seconds | gauge: source_id, repository_id |
| backup_age_seconds | gauge: source_id, repository_id |
| backup_freshness_limit_seconds | gauge: source_id, repository_id |
| destination_healthy | gauge 0/1: source_id, repository_id |
| source_healthy | gauge 0/1: source_id |
| repository_reachable | gauge 0/1: repository_id (omit unknown) |
| last_repository_check_success_timestamp_seconds | gauge: repository_id, check_type |
| operations_running / operations_queued | gauges: operation_type |
| operation_duration_seconds | histogram: operation_type, result |
| backup_bytes_processed_total | counter: source_id, repository_id |
| scheduler_last_tick_timestamp_seconds | gauge |

Use bounded labels, never file paths, snapshot IDs, error messages, URLs or run IDs. Omit unknown timestamps rather than fabricate zero; expose destination health for never-backed-up resources. Define bytes processed vs uploaded accurately; don't conflate logical and physical size. Counters may reset on restart, gauges rehydrate from DB. Scrape must be fast even during heavy backups. Include sample Prometheus scrape and alert rules for stale/never-successful destinations, failed checks, queue stalls and exporter down. No push gateway or centralized product component needed.

## 9. Authentication and security

HTTP Basic with fixed username `admin`, one administrative password. Require password in default mode; no default credentials, no account management. Prefer password hash or secret file and constant-time verification; if password hashing per request is expensive, bound auth work and benchmark. Rate-limit failed attempts; no logging Authorization headers. TLS via reverse proxy documented; Basic credentials are not encrypted on HTTP. Default loopback bind; Docker example binds container interface explicitly and publishes loopback on host. `--insecure` is explicit opt-in disabling auth, emits prominent startup/UI warning, suitable only for trusted isolated network or external auth. Do not silently trust forwarded identity headers. Optional external auth proxy works in insecure mode only if direct access blocked.

Protect API, UI, SSE, downloads, metrics and detailed health by same auth by default. Prometheus supports Basic credentials; optionally expose separate explicitly configured unauthenticated monitoring listener for coarse probes/metrics only, never administrative routes (later if needed). Minimal unauthenticated liveness may be opt-in. Use same-origin UI, no permissive CORS, CSRF protection for browser mutations (strict Origin/Host checks and required custom header/token, reject form content types), no secrets in query strings/localStorage. No credentials in config read response. Avoid XSS via escaped filenames, CSP, nosniff, attachment downloads. Backend URLs and restore paths are privileged configuration; consider SSRF and host access, document administrator trust boundary. Do not mount Docker socket; read-only source mounts and restricted restore/state mounts. Audit destructive operations and config changes, redact secrets and sensitive paths from public metrics. Treat repository credentials as high-value; state backups and secret recovery documented.

## 10. Web frontend

Primary navigation: Sources (default), Activity, Repositories, Settings. Source card: name and one compact row per repository with backup outcome, last success, scanned size when available, and next backup; buttons Back up now and Browse backups. Source page tabs: Overview for paths and repository backup status, History for recent runs, Settings for source and destination configuration; no separate mandatory plan creation. New source wizard: select paths, select/create one or more repositories, choose a schedule and retention policy for each repository, review and save. Repository page: storage/backend status, associated sources, maintenance/check history and advanced config. Show credential status not secret values. Snapshot browser: repository selector, date/snapshot selector, breadcrumbs, lazy tree, file download and restore selection. Restore wizard: destination, conflict policy, preview, confirm, progress and result. Activity page shows actionable human-language failures, queue reasons, retry and cancel; raw diagnostic details on demand. Responsive keyboard-accessible UI, useful empty states, no decorative dashboards or duplicate abstractions. Frontend uses only documented API; build after API contract and core integration tests. Mock API for UI development; end-to-end test actual API.

## 11. Storage backend and maintenance policy

Start local filesystem and S3-compatible storage (native supported backend verified in spike); evaluate REST/SFTP via native backend support and feature cost, not mandatory MVP. No external rclone dependency in base image. Explicitly register/open existing repositories or initialize new ones. Verify credentials and identity without mutation. Never store plaintext repository secrets in SQLite/logs; use secret references. Avoid backing up state/repository into itself; validate known local overlap and document external mount caveats.

Retention per source/destination; prune per repository independent of backups. Preview exact snapshot IDs grouped by stable source tag, apply only approved scope; revalidate on execution. No auto-forget unowned snapshots. Preserve last known good copy and reject empty policy without explicit administrative action (MVP disallow delete-all). Forget and prune separate operations with audited outcomes; no instant delete. Scheduled metadata checks and optional full/subset data checks as supported; report what was checked. Maintenance failures don't erase last backup success but surface degraded maintenance. Never automatically repair corrupt repositories or delete unknown data. Document recovery using independent Restic in offline/coordinated window, export config and keep credentials offline. A repository shared with externally managed writers must have automatic maintenance disabled unless explicitly safe ownership is established.

## 12. Packaging and deployment

One release binary embeds frontend and links Rustic; no external engine or Node at runtime. Prefer `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl`; do early CI spike with actual Rustic backend features, SQLite, TLS, DNS, CA roots, timezone and filesystem metadata. Verify static linkage (file/readelf/ldd as appropriate), run integration smoke tests on both architectures. If musl requires fragile workarounds or loses functionality, use GNU targets with documented rationale and Debian slim/distroless-compatible runtime. No need to support both libc variants indefinitely. A minimal image still needs CA certificates, timezone data if needed, and writable state/cache dirs. Run non-root by default; user can opt into elevated backup privileges where necessary. Set graceful termination and use binary health subcommand (no curl dependency).

GitHub Actions: PR formatting/clippy/tests, frontend lint/typecheck/tests/build, cargo audit/deny, integration tests local + S3-compatible service, cross-arch smoke. Release on version tags: build binaries, checksums, SBOM, release artifacts; build OCI images for linux/amd64 and linux/arm64 with Buildx/native runners where practical, publish multi-arch manifest to `ghcr.io/<owner>/<repo>:<version>` plus appropriate major/minor/latest tags for stable releases; no latest for prerelease. Use GITHUB_TOKEN least permissions, pinned actions, provenance/signing if practical. Verify both manifest platforms and pull/run smoke. Document installation, upgrade/rollback and DB migration compatibility (backup DB before incompatible migration). Example compose with read-only `/sources`, writable `/state` and `/restore`, secret files, repository mount and loopback port mapping. No actual registry/repo chosen yet.

## 13. Proposed repository structure

```
PLAN.md
README.md
Cargo.toml
Cargo.lock
rust-toolchain.toml
src/
  main.rs
  cli.rs
  config.rs
  domain/
  api/
  auth/
  store/
  scheduler/
  engine/              # Rustic adapter only
  health/
  metrics/
  web/                 # embedded assets serving
migrations/
frontend/
  src/
  package.json
  package-lock.json
openapi/
  v1.yaml
examples/
  config.toml
  compose.yaml
  prometheus.yml
  alerts.yml
tests/
  integration/
  fixtures/
docs/
  architecture.md
  concurrency.md
  security.md
  recovery.md
  adr/
Dockerfile
.github/workflows/
  ci.yml
  release.yml
```

Do not create empty architectural layers merely to satisfy tree; split modules when warranted. Keep PLAN.md as decision baseline, record substantive changes in ADRs. README contains quickstart and limitations. Coding agents should implement in milestones, run tests, report deviations and avoid broad refactors unrelated to current milestone.

## 14. Implementation milestones and acceptance gates

### M0 — feasibility spike (blocker for engine commitment)
- Compile native Rustic adapter with pinned versions; local and S3-compatible repository init/open, backup, snapshot listing, file read and restore, typed errors/progress and prune preview.
- Verify concurrency behavior under actual pinned versions: backup/backup, backup/read; test backup/prune with short grace only on disposable repo, document supported mode. Verify cancellation and panic isolation; decide threads vs same-binary workers. Test runtime memory and file stream backpressure.
- Test both musl targets and container smoke; document GNU fallback if necessary. Verify existing Restic repository compatibility and cross-restore with official Restic as test-only tool.
- Gate: checksums match, no unsupported feature silently assumed, written ADRs for worker isolation, backend features and libc. If core fails critical tests, stop and resolve before scheduler implementation.

### M1 — API foundation
- Clap/config/secret resolution, state DB/migrations, domain model, repository/source CRUD, Basic/insecure modes, OpenAPI, liveness/readiness, integration harness.
- Gate: API usable without frontend; restart persistence, config validation, secrets redacted, authentication/CSRF tests pass.

### M2 — backup scheduling and protection
- Persistent queue, fan-out, retries, concurrency limits, progress events, restart recovery, manual/scheduled runs, source/destination health and metrics.
- Gate: one source to two repos, one destination fails while other succeeds; retry only failed target; concurrent same-repo backups within configured limits; independent repos progress during maintenance; restart does not duplicate scheduled ticks or report false success.

### M3 — recovery API
- Snapshots, lazy tree, bounded file download, restore preview and async restore, safe paths, cancellation and metadata tests.
- Gate: restore full/selected snapshots with checksums; large file streaming has bounded memory; malicious paths/symlinks cannot escape; interrupted restore is reported accurately.

### M4 — retention and repository maintenance
- Scoped retention, preview, maintenance scheduler, check and conservative admission; validate deferred deletion, recovery and external repository boundaries.
- Gate: preserve other sources/unowned snapshots; no simultaneous destructive operations; backup and restore still work after prune/check; maintenance cannot starve. Optional overlap is a separate gated enhancement, not required for v1.

### M5 — frontend
- Source-first dashboard and wizard, per-destination state, activity, repository details, snapshot browser, download/restore flow, health and settings.
- Gate: all user requirements achievable without CLI; UI uses public API; per-repository schedule and backup outcomes understandable; keyboard/mobile usability and browser E2E tested.

### M6 — release
- Embedded single binary, compose, GHCR multi-arch image and release automation, metrics/alert examples, recovery/security/upgrade docs.
- Gate: fresh amd64/arm64 deployments successfully back up and restore; no external engine executable; health probe and Prometheus scrape work; all critical tests pass. Do not mark production-ready merely because CI passes.

## 15. Critical test matrix

Unit: schedule/DST, retention grouping, config precedence, run aggregation, queue fairness, health freshness, auth, path token validation. Integration: local + S3-compatible, multiple repositories, multiple sources in same repository, failed credentials, partial source read, network timeout/interrupted uploads, disk full, crash at snapshot commit and DB commit, restart with queued/running jobs, prune crash, cancellation, SIGTERM, external snapshots, restore permissions/xattrs/hardlinks/symlinks/non-UTF8, empty/huge files, slow client and disconnect, malicious snapshot paths. Use disposable repositories for destructive tests, deterministic fixtures and checksum comparisons; never test against real backups. Check Rustic and independently restore using official Restic in quiescent windows. Run stress/fault injection for concurrency before enabling advanced overlap. Benchmark memory/CPU with large indexes and parallel jobs. Include auth bypass, CSRF, credential leakage, health/metrics label cardinality and API schema tests.

## 16. Decisions and open questions

Fixed by requirements: API-first, source-centric multi-destination, native Rustic, configurable concurrency within Rustic guarantees, single-node, metrics and detailed health, Basic/insecure, single binary/Clap, GHCR amd64/arm64, snapshot browse/download/restore. Musl preferred not mandatory.

Proposed defaults (not explicitly chosen by user): Linux first, Axum/Tokio/SQLite/Svelte, TOML authoritative config with optional read-only mode, direct fan-out, conservative maintenance scheduling, local+S3 initial backends, fixed admin username, reverse-proxy TLS, retention/check capabilities, bounded worker model. Validate in M0; change via ADR rather than silently. Open: exact Rustic feature set and backend compatibility; safe cancellation strategy; libc build; config UI editing details; project name/license; optional copy-based workflow, application consistency hooks and advanced concurrent pruning. No schedule/time estimate promised. No code implemented or tested by this planning document.

## 17. Primary technical references (checked 2026-12-05)

- Rustic FAQ / lock-free prune: https://rustic.cli.rs/docs/FAQ.html
- Maintainer discussion on concurrent operations: https://github.com/rustic-rs/rustic/discussions/1316
- Rustic vs Restic: https://rustic.cli.rs/docs/comparison-restic.html
- Rustic core 0.13.0 repository API: https://docs.rs/rustic_core/0.13.0/rustic_core/struct.Repository.html
- Rustic VFS: https://docs.rs/rustic_core/latest/rustic_core/vfs/index.html
- Prune options: https://docs.rs/rustic_core/latest/rustic_core/commands/prune/struct.PruneOptions.html
- Rustic backend: https://docs.rs/rustic_backend/latest/rustic_backend/
- Core repository/examples: https://github.com/rustic-rs/rustic_core
- Rustic CLI project: https://github.com/rustic-rs/rustic
- Musl build discussion: https://github.com/rustic-rs/rustic/issues/1885

Upstream documentation establishes capabilities and constraints, not proof that this application is safe. All API signatures, backend selections and concurrency behavior must be verified against pinned dependencies in M0.
