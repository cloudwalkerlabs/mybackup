# ADR 0007 — Recovery API: browsing, downloads and restores

Status: Accepted (M3, 2026-12-05).

## Context

PLAN.md §6 lists the snapshot, tree, file and restore endpoints and §7 describes their
safety requirements; §5 says browsing, downloads and restores may overlap backups "after
validation" (ADR 0002 validated it) and must wait for maintenance. M3 had to fix the path
encoding, how repository handles are reused, how reads interact with exclusive operations,
where restores may write, and what happens when a restore stops part-way.

## Decision

**Endpoints** (`/api/v1`): `GET /repositories/{id}/snapshots` (all snapshots, newest
first, `source_id` filter, cursor = last snapshot id), `GET /sources/{id}/snapshots`
(grouped per destination repository; a repository that cannot be read reports a problem
without hiding the others), `GET …/snapshots/{sid}`, `GET …/tree`, `GET …/file`,
`POST …/restore/preview`, `POST …/restore`. Snapshot lists are always read from the
repository; SQLite does not index snapshots. `managed` marks snapshots whose source tag
belongs to a configured source; external ones are listed, browsable and restorable.

**Snapshot paths.** Clients address entries with `path` (UTF-8) or `token`: URL-safe
base64 (no padding) of the raw path bytes, lossless for names that are not UTF-8. Every
entry returns `path` (display, invalid UTF-8 replaced), `token`, and `utf8: false` when the
display path is not exact. Paths are normalized to absolute; `.`/`..` components, NUL and
paths over 4 KiB are rejected with `400 invalid_snapshot_path`; resolution walks snapshot
trees only. Tree pages are sorted by raw name bytes (cursor = last name, encoded).

**Read handle cache.** Opening a repository derives its key (slow by design) and loading
the index reads every index file, so browsing reuses an indexed handle per repository: at
most 2 handles, dropped after 5 minutes idle, keyed by the repository's configuration.
Before each use the repository's index files are listed (one request) and compared with
the set that was loaded; a backup, forget or prune that changed the index causes a reload.
Shared handles are never cancelled; downloads check their own cancel token between chunks.
Each handle holds the full index plus Rustic's 32 MiB blob cache. Restores do not use the
cache: they open their own cancellable handle like any operation.

**Read leases.** Browsing and downloads are not queued; they take a lease from the
scheduler, held by the thread doing the I/O and released only when it ends. Exclusive
operations (init, check; maintenance in M4) wait until a repository has no leases, and
while one runs *or waits* new reads are refused (`409 repository_busy`, `Retry-After`), so
reads cannot starve it. Limits: 4 concurrent browse requests (fixed), `max_downloads`
concurrent downloads (default 4; `503 too_many_reads` beyond).

**Restores are operations** (kind `restore`) in the persistent queue: `202` with the
operation and `Location`, `Idempotency-Key` supported (new `idempotency_key` column;
migration `0003` rebuilds `operations` to allow the new kind). They are reads and run
beside backups, but wait for exclusive operations like any other; `max_restores` (default
1, ADR 0002: a restore can use ~1.3 GiB) bounds them within `max_operations`. A restore is
never retried automatically and never requeued on shutdown: a stopped restore becomes
`interrupted` with "the target may hold partial output"; after a crash it is marked
`interrupted` at the next start like every running operation.

**Where restores write.** Only below the restore root (`--restore-root`,
`BACKUP_RESTORE_ROOT`, `[server] restore_root`; restores are disabled without one,
`409 restore_disabled`; changing it needs a restart). It must not overlap the state
directory or a local repository; overlapping a source is allowed (restored files would be
backed up). The request names a relative `target` (default
`restore-<UTC time>-<snapshot id prefix>`); `..`, absolute and empty components are
rejected. Every selected snapshot path keeps its full path below the target
(`/data/app/x` → `<target>/data/app/x`), so several selections never collide.
Restoring to the original location is not offered (PLAN.md: advanced, not default).

**Conflicts.** `conflict: fail` (default): the target must be missing or empty.
`overwrite`: existing files at the same paths are replaced, unrelated files are kept
(Rustic's `delete` option is never used); refused if a symlink or an entry of another type
is at or above any restore path. Checked in the preview and again when the restore runs,
before anything is written.

**Snapshot validation.** Rustic's `LocalDestination` refuses `..` and absolute components
itself, but it follows symlinks that already exist in the destination, and it accepts trees
with duplicate names; a crafted snapshot holding a symlink `x → /elsewhere` and a
directory `x/` would write through the link. Before writing, every entry of the selection
is checked: node names must be single normal components, names unique per directory.
Failures abort with `unsafe_snapshot` and nothing written. Symlinks are restored as
symlinks, after file contents, and Rustic sets metadata without following them
(no chmod on links, `lutimes`, `fchownat(AT_SYMLINK_NOFOLLOW)`, `l*xattr`). Devices,
FIFOs and sockets are skipped and counted (`special_skipped`). Parent directories created
by us are mode 0700; restored entries get the snapshot's mode and times, xattrs, and
ownership when the service runs as root (otherwise Rustic logs a warning and continues).

**Engine adjustments.** `LocalDestination::new` takes `&str`: a selection whose path is
not UTF-8 is restored through its nearest UTF-8 ancestor with the node stream filtered to
the selection; a file selection is restored through its parent directory. Rustic's restore
reader pool `unwrap()`s pack reads; after a cancellation our guarded backend refuses those
reads, so the resulting panic is reported as `cancelled` when cancellation was requested
(`guarded()`), otherwise still as `panicked`.

**Downloads.** Regular files only (`422 unsupported_node` for directories and symlinks).
A dedicated thread reads 256 KiB chunks into a 4-chunk channel; a slow client blocks the
reader (backpressure). `Content-Length` and `Content-Disposition: attachment` (ASCII
fallback plus `filename*` for UTF-8 names) are sent; a read failure after the headers
closes the connection short of `Content-Length`, so the download cannot look complete.
A client disconnect or service shutdown stops the reader.

**Errors.** `400 invalid_snapshot_id | invalid_snapshot_path | invalid_cursor`,
`404 not_found`, `409 repository_busy | restore_conflict | restore_disabled |
identity_changed | identity_conflict`, `422 unsupported_node | unsafe_snapshot |
validation_failed`, `502 repository_unavailable` (category and its description only;
backend details go to the log), `503 too_many_reads`. Restore operations fail with the
categories `restore_conflict`, `unsafe_snapshot`, `destination`, `not_found`,
`invalid_request`, `cancelled`, `interrupted` or the repository categories of ADR 0006; the
non-repository ones do not count as connectivity failures in repository health.

## Deferred

- HTTP `Range` requests; restore to the original location; per-file restore progress
  (progress shows Rustic's phases and bytes).
- Removing partial restore output is left to the administrator.
- Reads do not record first-seen repository identities (operations and tests do).
- The restore reader pool is still fixed at 20 threads (ADR 0002).

## Consequences

- A check queued while large downloads run waits for them; new downloads are refused
  meanwhile and the client retries after `Retry-After`.
- The first browse request of a repository pays for opening it and loading its index;
  later ones cost one index listing each.

## Evidence

`src/engine/restore.rs` (names, duplicate detection, no-follow directory creation),
`src/engine/tests.rs` (crafted snapshots with a symlink/directory name clash and unsafe
names are refused with nothing written; overwrite refuses symlinks at and above restore
paths and keeps unrelated files; cancellation inside Rustic's reader pool reports
`cancelled`), `src/recovery/mod.rs` (tokens, path and target validation),
`src/scheduler/tests.rs` (reads hold off a check and are refused while it waits;
browse/download limits; restore limit, restores beside backups, idempotency, shutdown →
`interrupted`), `tests/recovery.rs` (real repositories over HTTP: listings and paging,
tree incl. non-UTF-8 names, byte-exact downloads, error codes, full/selected/non-UTF-8
restores compared by checksum and mode, conflicts, escape attempts, `restore_disabled`,
S3), `tests/streaming.rs` (256 MiB download to a slow client: RSS growth ~85 MiB; flat at
~70 MiB for 64–384 MiB files).
