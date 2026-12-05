# ADR 0003 — Worker isolation: in-process blocking workers

Status: Accepted (M0, 2026-12-05). Revisit if hangs or non-unwinding failures appear.

## Context

PLAN.md §2 asks whether engine operations run on in-process blocking threads or in a
same-binary worker subprocess, depending on whether cancellation and panic containment can be
made reliable in-process.

## Findings

- **Rustic has no cancellation API.** Progress callbacks cannot abort an operation.
- **Cooperative cancellation works through two hooks the adapter owns:**
  1. `CancellableSource` wraps the backup `ReadSource`: after cancellation it stops yielding
     entries and file readers return errors.
  2. `GuardedBackend` wraps the raw repository backend: after cancellation every write,
     delete and read fails.
  Hook 1 alone would be unsafe: Rustic would commit a *partial* snapshot when the iterator
  ends early. Hook 2 makes the final index and snapshot writes fail, so a cancelled backup
  never commits. Restore, check, prune and file streaming stop at their next backend read.
  Verified: cancel mid-backup leaves zero snapshots and a repository that passes a full
  data check and accepts the next backup; cancelled downloads stop after the current chunk.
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
- Cancellation is cooperative through `OpContext::cancel`. The scheduler reports the
  actual outcome (succeeded / cancelled / failed), never assumes the operation stopped when
  cancel was requested, and keeps the operation's concurrency permit until the worker
  thread returns (PLAN.md §5).
- After `Panicked`, treat the operation as failed and its repository as needing a check
  before the next destructive maintenance.
- A same-binary worker subprocess stays as the fallback if a hung operation is observed
  in practice or hard deadlines become a requirement (for example the advanced
  overlap profile in ADR 0002). The engine API takes plain data in and out, so moving it
  behind IPC later would not touch domain code.
