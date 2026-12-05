# ADR 0002 — Concurrency and maintenance safety profile

Status: Accepted (M0, 2026-12-05). Confirms the PLAN.md §5 default profile.

## Context

Rustic is lock-free and relies on deferred deletion (`keep_marked`, default 23h). PLAN.md §5
proposes allowing concurrent backups and reads, but serializing maintenance per repository
and draining backups/reads before forget/prune. M0 must verify this against the pinned
version and document the supported mode.

## Experiments (rustic_core 0.14.0)

All in `tests/concurrency.rs` and `src/engine/tests.rs`; overlap is made deterministic with a
gated `ReadSource` that pauses a backup after it has loaded the index.

| Scenario | Result |
|---|---|
| 4 sources back up concurrently into one repo, 3 rounds (local and S3) | All succeed; each snapshot restores byte-exact; full data check passes. Stable over 5 runs. |
| Browse / file read / restore of an existing snapshot while backups write | All succeed; full check passes. |
| prune (marks packs) **then** backup, sequential | Safe: new backup does not reference marked packs. |
| Backup overlaps two prunes, `keep_marked = 0` | **Permanent data loss.** Backup reports success; its snapshot is unrestorable; check fails; later prunes fail ("tree not found in index"). |
| Backup overlaps two prunes, within `keep_marked` | No data loss, but the new snapshot is **unrestorable and check fails** until two further prunes, each spaced by more than `keep_marked`, move the packs Delete → MarkRecover → Recover. |

The last row matters: with the default 23h grace, a backup that overlapped a prune is
unrestorable for roughly 46h or more, and integrity checks report errors in that window.
Deferred deletion prevents loss; it does not keep the overlapping snapshot usable.

## Decision

- **Default profile (MVP):** as PLAN.md §5. Concurrent backups (bounded) and concurrent
  reads with backups are supported. Forget/prune/check are serialized per physical
  repository and wait for all backups, restores, downloads and checks to drain; new
  conflicting operations are not admitted while maintenance waits.
- **Never** use `instant_delete` and never allow `keep_marked` below a validated minimum;
  the adapter hard-codes `instant_delete = false`. Zero grace is test-only.
- **Advanced overlap profile stays out of v1.** If ever offered it must also account for
  the recovery delay above (the overlapping snapshot is not restorable until recovered)
  and must not report such snapshots as healthy until a check passes.
- **Health:** a failed check right after maintenance can mean "marked packs pending
  recovery" if anything wrote concurrently; with the default profile this cannot happen
  from this process. External writers to a managed repository break the guarantee
  (PLAN.md §5/§11): automatic maintenance must be disabled for shared repositories.
- **Restore memory:** Rustic restores with a fixed pool of 20 reader threads
  (`MAX_READER_THREADS_NUM`, not configurable). Peak RSS was ~1.2–1.4 GiB for both 1 GiB
  and 4 GiB restores on 8 CPUs, so it is bounded but large. Default to one concurrent
  restore per process (configurable) and document the memory requirement; consider an
  upstream change to make the pool size configurable.

## Measurements (x86_64, 8 CPUs, release build, local repository)

| Operation | Data | Peak RSS |
|---|---|---|
| Open repository + index (baseline) | — | ~140 MiB (similar for all commands) |
| Backup | 1 GiB / 4 GiB random | ~250 MiB / ~330 MiB |
| Stream file (`read_file`, 64 KiB–8 MiB chunks) | 1 GiB / 4 GiB | no growth over baseline |
| Restore | 1 GiB / 4 GiB | ~1.4 GiB / ~1.2 GiB |
