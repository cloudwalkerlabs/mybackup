# ADR 0008 — Retention and repository maintenance

Status: Accepted (M4, 2026-12-05).

## Context

PLAN.md §5, §6 and §11 ask for scoped retention with a preview, prune independent of
backups, scheduled checks, conservative admission, and a check after a maintenance crash
before further destructive work. They leave open the shape of the operations, how an
approved preview is revalidated, what "explicit ownership" of a repository means, and how
a crashed prune is handled. ADR 0002 established that backups must never overlap a prune.

## Decision

**Two operations.** `forget` (remove snapshot files chosen by retention) and `prune`
(remove unreferenced data) are separate queued operations with their own outcome and audit
entry. `POST /repositories/{id}/maintenance` queues a forget, then a prune. Both are
*exclusive*, like `init` and `check` (ADR 0006): they wait for every running backup,
restore, browse and download on the repository, and while one waits nothing new is
admitted there and new reads get `409 repository_busy`, so maintenance cannot be starved.
Two exclusive operations never run together on one repository, and identity checks
(ADR 0006) keep aliases of one physical repository apart.

**Retention scope.** For each source with an *enabled* destination in the repository (and
the source enabled), the destination's policy is applied to snapshots carrying that
source's tag, grouped by the tag only (`maintenance.rs`). Everything else — snapshots of
other programs, removed sources and disabled destinations — is *unmanaged* and never
forgotten. Beyond the policy, the newest snapshot without unreadable items of every source
is always kept (`last complete snapshot`), so an incomplete latest backup never costs the
last good copy. A policy that would remove all of a source's snapshots is refused (engine).

**Preview and approval.** `POST /repositories/{id}/maintenance/preview` returns, per
source, every snapshot with keep/forget and the policy's reasons, the ids to forget,
unmanaged counts, a prune estimate (on the repository as it is, before forgetting), and
notices. It is a read under a browse lease. The client approves by sending the ids
(`{"forget": [...], "prune": true}`). When the forget runs it recomputes the plan and
removes only ids that are both approved and still selected; selected-but-unapproved and
approved-but-now-kept ids are reported and kept. Scheduled maintenance has no approval:
it applies the policy as it is at run time.

**Prune.** Always `instant_delete = false` with `keep_marked = keep_delete` (≥ 23h, default
48h, ADR 0002): unused and repacked packs are only *marked*; a later prune deletes them
once older than the grace. A prune is never retried automatically and, on shutdown, is
cancelled and reported `interrupted` (not requeued).

**Crash rule.** A prune that started and ended `failed`/`cancelled`/`interrupted` (except
for failures that happen before anything is written: secrets, credentials, identity,
configuration) blocks further forget/prune on that repository until a check succeeds; the
service queues that metadata check itself (`params.reason = "prune_unfinished"`). A latest
check that failed with `integrity` or `panicked` also blocks. Blocked requests get `409
maintenance_blocked`; blocked queued operations fail with category `maintenance_blocked`
without running. The block is part of repository health and the
`repository_maintenance_blocked` metric.

**Ownership.** Setting `maintenance_cron` is the explicit claim that this service owns
maintenance of the repository. A repository marked `shared = true` (other programs write
to it) refuses prune (`409 repository_shared`) and may not have a `maintenance_cron`;
forget of managed snapshots and checks stay allowed, since neither deletes data another
writer could need. Unmanaged snapshots in a non-shared repository are reported by the
preview (`unmanaged_snapshots`) but do not block anything.

**Schedules.** `maintenance_cron` (forget + prune) and `check_cron` (a check; full data
with `check_read_data`) are evaluated in the repository's `timezone` (default UTC) like
source schedules: state in `repository_schedule_state`, advanced in the transaction that
queues the operations, no backfill, missed instants coalesce, and an operation kind already
pending on the repository is not queued twice.

**Health and metrics.** Repository health adds last forget/prune success, the latest
maintenance outcome, next maintenance/check times and `maintenance_blocked`. A failed
maintenance or a block makes a reachable repository `degraded`; it never changes backup
freshness. New gauges: `last_repository_maintenance_success_timestamp_seconds
{repository_id, operation_type}` and `repository_maintenance_blocked{repository_id}`.

## Deferred

- The advanced overlap profile (ADR 0002) stays out of v1.
- Explicit association/retagging of external snapshots (PLAN.md §3) and forgetting them.
- Read-data *subset* checks; `check_read_data` reads everything.
- The prune estimate in a preview does not include data freed by the forget before it.

## Consequences

- Backups of a repository pause while its maintenance runs; other repositories continue.
- After an interrupted prune, maintenance resumes only once the automatic check passed.
- A retention policy never deletes data at once: freed space appears one prune after
  `keep_delete` has passed.

## Evidence

`src/maintenance.rs` (last complete snapshot kept, unmanaged counted, approval
revalidation), `src/scheduler/tests.rs` (maintenance waits for backups and reads and new
work waits for it, destructive operations never overlap, interrupted prune blocks until a
check succeeds, failed check refuses queued maintenance, shared repositories, repository
schedules once per instant across restarts and time zones), `tests/maintenance.rs` (real
engine over HTTP: preview, approved forget preserving other sources and a foreign
snapshot, prune marks but deletes no pack file, metadata and full checks pass, backup and
byte-exact restores afterwards, validation, idempotency, shared repositories).
