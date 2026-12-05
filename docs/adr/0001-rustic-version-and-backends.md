# ADR 0001 — Rustic version, backend features and adapter boundary

Status: Accepted (M0, 2026-12-05); backend set extended by [0012](0012-rest-backend.md)

## Context

PLAN.md §2 asks M0 to pin Rustic, verify the exact crates and features through a compiling
spike, and not assume APIs are stable. The plan named `rustic_core` 0.13.0 as the starting
point; 0.14.0 and `rustic_backend` 0.8.0 were released on 2026-11-17.

## Decision

- Pin `rustic_core = "=0.14.0"` and `rustic_backend = "=0.8.0"` (latest at M0) with
  `default-features = false, features = ["opendal"]`. `Cargo.lock` is committed.
  Upgrades are deliberate: bump both, re-run the full M0 suite (`cargo test`, S3 tests,
  `scripts/restic-compat.sh`, musl builds).
- Backends: local filesystem (always built in) and S3-compatible via `opendal:s3`.
  The `rest` and `rclone` features are off: rclone needs an external executable (a
  non-goal), REST is not MVP. Revisit REST/SFTP after MVP.
- All Rustic usage stays in `src/engine/`. Public engine types are our own (`RepoSpec`,
  `SnapshotInfo`, `DirEntry`, `EngineError`, …); timestamps use `jiff::Timestamp`.

## Findings that shape the adapter

1. **Ids.** Rustic `Id`'s `Display` prints only 8 hex chars. The adapter always emits
   full 64-char ids (`to_hex()`) and rejects short ids on input (PLAN.md §6).
2. **Repository identity needs the password.** `Repository::config_id()` is the storage id
   of the `config` file (all zeros), not the repository id; the real id lives inside the
   encrypted config. `engine::probe` only answers "is a repository here?". Alias detection
   (PLAN.md §3) must open the repository with credentials.
3. **Error classification is limited.** `RusticError::kind` is private in 0.14; only
   `is_incorrect_password()` and `is_code()` are public. The adapter classifies
   `Credentials`, `NotInitialized`/`AlreadyInitialized` (by pre-checking config existence),
   `NotFound`/`UnsupportedNode` (by its own tree walk), `Cancelled` (by its own token),
   `Panicked`, and everything else as `Backend` (retryable). Error messages can contain
   backend URLs, request ids and repository paths, never secrets: use them for the
   authenticated API and logs only, never metrics labels.
4. **Partial reads still commit.** Rustic's archiver counts unreadable source items in
   `summary.error_count` and still saves the snapshot. The adapter surfaces this as
   `BackupOutcome::item_errors`; M2 must treat `item_errors > 0` as not fully healthy.
5. **Parent selection.** Rustic's default parent grouping (host + paths) does not match
   source-centric semantics. The adapter picks the latest snapshot carrying the source tag
   and passes it explicitly, with grouping disabled. The run tag does not affect parents
   or retention grouping.
6. **Retention.** `KeepOptions::apply` works on any snapshot list, so retention is computed
   per source tag by the adapter; untagged and other-source snapshots are never considered.
   A policy that would remove every snapshot of a source is rejected.
7. **Lossless names.** `Node::name()` returns the raw `OsStr` (Rustic stores an escaped
   form). Non-UTF-8 names round-trip through browse, read and restore.
8. **opendal runtime.** The opendal backend drives its own Tokio runtime and blocking
   operator; engine calls must run on dedicated blocking threads, never on async runtime
   workers (already required by PLAN.md §2).
9. **Feature cost.** `rustic_backend`'s `opendal` feature enables ~25 opendal services
   (B2, Azure, GCS, SFTP, WebDAV, …) and both `ring` and `aws-lc-rs`. Release binary is
   ~31 MB (x86_64 musl, debuginfo stripped). Acceptable for M0; a later size pass could
   depend on `opendal` directly with only `services-s3` and implement `WriteBackend`
   ourselves.
10. **Cache.** The adapter runs with `no_cache` unless a cache dir is given; M1 should
    place the Rustic cache under the state directory.

## Evidence

- `tests/engine.rs`: local and S3 round trip (`s3_*` with `scripts/s3-test.sh`), lifecycle
  errors, partial-read reporting, scoped retention + prune + full check.
- `scripts/restic-compat.sh`: Restic 0.20.0 ⇄ embedded Rustic, both directions, byte-exact.
- S3 tests run against VersityGW v1.11.0 because MinIO no longer publishes public images.
