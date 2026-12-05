# Upgrading and rolling back

Decisions: [ADR 0010](adr/0010-release-and-upgrades.md).

## Versions

Releases follow semantic versioning: `MAJOR.MINOR.PATCH`, pre-releases `0.2.0-rc.1`. Before
1.0, a minor release may change the configuration, API or state schema; the release notes
say so. Container tags: exact version, `MAJOR.MINOR`, `MAJOR` (from 1.0) and `latest`
(stable releases only). Pin the exact version or `MAJOR.MINOR` and upgrade deliberately.

`backup-manager version` prints the version and the **state schema** it uses, e.g.
`backup-manager 0.1.0 (state schema 4)`.

## What changes between versions

| Data | Where | Compatibility |
|---|---|---|
| Repositories (your backups) | local path / S3 | Restic repository format; never migrated, readable by any version and by Restic |
| `config.toml` | state dir (or `--config`) | Validated at start; a newer release accepts an older file. An older release may reject options it does not know |
| `state.db` (runs, queue, schedules, audit) | state dir | Migrated forward automatically at start; copied first (below) |
| `secrets/` | state dir | Plain files, unchanged |

## Upgrade

1. Read the release notes (especially for minor releases before 1.0).
2. Let running work finish, or accept that stopping cancels it (backups resume, deduplicated,
   after the restart; a running restore is reported as interrupted and must be started again).
3. Back up the state directory (it is small): `config.toml`, `secrets/`, `state.db`.
   Stop the service first, or use `sqlite3 state.db ".backup state-copy.db"` for the database.
4. Replace the binary or change the image tag, and start it:

   ```sh
   docker compose pull && docker compose up -d       # after editing the image tag
   # or: install the new binary, then systemctl restart backup-manager
   backup-manager health
   ```

When the new version brings state schema migrations, it first writes a consistent copy of
the database to `<state dir>/backups/state-schema<old>-<UTC time>.db` and logs
`upgrading the state database schema`. Delete old copies when you no longer need them.

## Roll back

A release refuses a state database written by a newer one:

```
the state database has schema version 5, written by a newer backup-manager (this version
supports up to 4); run the newer version, or restore the copy in backups/ ...
```

If the schema did not change (`version` prints the same number), just install the previous
version. Otherwise:

1. Stop the service.
2. Move `state.db` (and `state.db-wal`, `state.db-shm` if present) aside and copy the newest
   `backups/state-schema<N>-*.db` to `state.db`, where `<N>` is the schema of the version you
   go back to.
3. If you changed settings that the old version does not know, restore your previous
   `config.toml` too (`backup-manager config validate` tells you).
4. Start the previous version.

You lose the run history and audit events recorded since the upgrade; backups made since then
are still in the repositories and are listed again (snapshots are read from the repository).
If you have no copy, an empty state directory with your `config.toml` and `secrets/` also
works ([recovery.md](recovery.md#lost-state-database)).

## Upgrading the embedded engine

Rustic is compiled in and pinned exactly (ADR 0001). Release notes mention engine upgrades;
each one re-runs the engine tests and the Restic cross-compatibility check
(`scripts/restic-compat.sh`) before release.
