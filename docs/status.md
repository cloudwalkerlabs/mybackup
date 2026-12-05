# Milestone status

Tracks progress against `PLAN.md` §14. Update when items complete, are deferred, or prove infeasible.

## M0 — feasibility spike: complete except aarch64 runtime smoke (runs in CI)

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
| Cancellation, panic isolation; threads vs workers | ✅ cooperative cancel commits nothing; panics contained; in-process chosen | ADR 0003 |
| Memory and stream backpressure | ✅ streaming flat at baseline for 4 GiB; backup ≤ ~330 MiB; restore ~1.3 GiB (fixed 20 threads) | ADR 0002 |
| musl x86_64 + container smoke | ✅ static-pie; distroless nonroot selftest, S3 and TLS | ADR 0004 |
| musl aarch64 | ✅ builds static; ⏳ runtime smoke in CI (`musl arm64` job) | ADR 0004 |
| Restic compatibility, both directions | ✅ Restic 0.20.0 | `scripts/restic-compat.sh` |

### Carried forward / open

- **aarch64 runtime smoke**: first CI run on `ubuntu-24.04-arm` closes it.
- **Restore memory** (~1.3 GiB, hard-coded 20 reader threads): default to one concurrent
  restore; consider an upstream patch making the pool size configurable.
- **Partial snapshots** (`item_errors > 0`) must count as degraded in M2 health.
- **No hard cancellation** of an operation stuck inside a backend call (ADR 0003).
- **Not yet measured:** memory/CPU with large indexes (many snapshots, large repos),
  network timeouts and interrupted uploads against S3, disk-full on restore.
- **Binary size** ~31 MB from all opendal services; optional slimming later (ADR 0001).
- **Spike CLI** (`src/main.rs`) is temporary and is replaced in M1.

## M1 — API foundation

Not started. Next: Clap/config/secret resolution, SQLite state + migrations, domain model,
source/repository CRUD, Basic/insecure auth, OpenAPI, liveness/readiness.

## M2–M6

Not started.
