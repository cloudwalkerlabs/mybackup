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
| `src/main.rs` | Temporary M0 spike CLI. |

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

See ADR 0002 for which operations may run concurrently and ADR 0003 for cancellation and
panic semantics.
