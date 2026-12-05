# ADR 0003 — Worker isolation: in-process blocking workers

Status: Accepted (M0, 2026-12-05; backup cancellation amended 2026-12-05). Revisit if
hangs or non-unwinding failures appear.

## Context

PLAN.md §2 asks whether engine operations run on in-process blocking threads or in a
same-binary worker subprocess, depending on whether cancellation and panic containment can be
made reliable in-process.

## Findings

- **Rustic has no cancellation API.** Progress callbacks cannot abort an operation.
- **Cooperative cancellation works through two hooks the adapter owns:**
  1. `CancellableSource` wraps the backup `ReadSource`: after cancellation it stops yielding
     entries and file readers return errors.
  2. `GuardedBackend` wraps the raw repository backend and applies a cancel policy.
     Default (restore, check, prune, streaming, maintenance): after cancellation every
     read, write and delete fails, so the operation stops at its next backend access.
     Backup: only the **snapshot** write and deletes fail; data packs, trees and index
     files still flush.
  Hook 1 alone would be unsafe: Rustic would commit a *partial* snapshot when the iterator
  ends early. Rustic's archiver finalizes in a fixed order (packs → tree → index →
  snapshot, `rustic_core` 0.14 `archiver.rs`), so refusing only the snapshot write means a
  cancelled backup never commits, while everything it read before the cancel is uploaded
  and indexed. The next backup deduplicates against it: that is how a cancelled backup
  "resumes" (re-read and re-hash locally, upload only the remainder).
  Verified (`cancel_mid_backup_commits_no_snapshot_but_keeps_data`): zero snapshots after
  cancel, full data check passes, the next backup uploads ~53% of a full backup in the test
  fixture (refusing all writes, the earlier design, uploaded nothing usable). Cancelled
  downloads stop after the current chunk.
- Considered and rejected: committing the partial snapshot (tagged) on cancel. It would
  let the next run skip re-reading unchanged files, but a partial snapshot looks like a
  backup: retention could let partial snapshots displace the last complete one, browsing
  shows not-yet-walked files as missing, and health would need a new state. Revisit only
  if re-reading local data (not uploading) proves to be the bottleneck.
- Limits: a cancelled backup still takes as long as finishing in-flight file reads (their
  readers fail on the next read, the file counts as an item error) plus flushing open packs
  and the index. Data uploaded but not yet indexed at a *crash* (not cancel) is orphaned
  until prune; Rustic flushes the index every 5 minutes / 50k entries. A prune between the
  cancelled run and the next one may delete the unreferenced data (after its grace period);
  it is then simply uploaded again.
- **Injected backend write failures** behave the same way: no snapshot, consistent repo.
- **Panics are contained** with `catch_unwind` at the adapter boundary (requires
  `panic = "unwind"`, the default; do not set `panic = "abort"`). A panic inside Rustic's
  worker pool surfaces as `ErrorCategory::Panicked` with a generic message ("readahead worker
  thread panicked"); the original payload is lost. The repository remained usable afterwards.
- **What in-process cannot do:** force-stop an operation blocked inside a backend call
  (for example a hung network request) or enforce a hard deadline. opendal retries with
  backoff and request timeouts bound most cases, but not all.

## Decision

- Run engine operations in-process on a bounded pool of dedicated blocking threads (M2
  scheduler). One repository handle per operation, never shared.
- Cancellation is cooperative through `OpContext::cancel`. Cancelling a backup stops the
  walk, keeps uploaded data for the next run and never commits a snapshot. The scheduler reports the
  actual outcome (succeeded / cancelled / failed), never assumes the operation stopped when
  cancel was requested, and keeps the operation's concurrency permit until the worker
  thread returns (PLAN.md §5).
- After `Panicked`, treat the operation as failed and its repository as needing a check
  before the next destructive maintenance.
- A same-binary worker subprocess stays as the fallback if a hung operation is observed
  in practice or hard deadlines become a requirement (for example the advanced
  overlap profile in ADR 0002). The engine API takes plain data in and out, so moving it
  behind IPC later would not touch domain code.
