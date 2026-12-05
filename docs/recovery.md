# Recovery

How to get data back, and how to rebuild backup-manager itself. The short version:

> Your backups are ordinary Restic repositories. With the **repository password** (and, for
> S3, the access keys) anyone can restore them with the official `restic` or `rustic` tools,
> without backup-manager. Keep those credentials outside the machine being backed up.

## What to keep safe, and where

| Item | Needed for | Keep a copy |
|---|---|---|
| Repository passwords | reading any backup | **offline** (password manager, paper); losing it loses the backups |
| S3 access keys | reaching S3 repositories | with the passwords |
| `config.toml` | rebuilding the service as it was | anywhere; it holds no secret values |
| `<state dir>/secrets/` | passwords entered in the UI live here | with the passwords (it *is* secret) |
| `state.db` | run history, audit trail, maintenance safety flags | optional |

`config.toml` refers to secrets by path (`{ file = ... }`) or environment variable. Passwords
typed in the UI are stored as files in `<state dir>/secrets/` and referenced from
`config.toml` by that path. Do not back the state directory up into a repository it
manages as the only copy: you would need the password to read the password.

## Restore files with the web UI

Sources → a source → **Browse backups**: pick the repository and snapshot, then download
single files or select files/directories and **Restore**. Restores always go into a new
directory below the restore root, never over the original data; copy the files back
yourself once you have checked them. Snapshots made by other tools are shown too.

## Restore without backup-manager (Restic)

Use this when backup-manager is gone or broken, or to check independently. Stop
backup-manager first, or make sure no maintenance (prune) runs meanwhile.

```sh
export RESTIC_PASSWORD_FILE=/safe/place/repository_password
# Local repository:
export RESTIC_REPOSITORY=/mnt/backup-disk/repositories/nas
# or S3-compatible:
export RESTIC_REPOSITORY=s3:https://s3.eu-central-1.amazonaws.com/example-bucket/backup
export AWS_ACCESS_KEY_ID=... AWS_SECRET_ACCESS_KEY=...

restic snapshots                                # all snapshots, newest last
restic snapshots --tag bm-source:<source id>    # one source (id from config.toml)
restic ls <snapshot id> /data/apps              # browse
restic restore <snapshot id> --target /restore/incident-1 [--include /data/apps/db]
```

Each snapshot made by backup-manager carries a `bm-source:<source uuid>` tag (stable across
renames) and a `bm-run:<run uuid>` tag. Paths are those of the source as the service saw
them (in a container: `/sources/...`). Do not run `restic forget`/`prune` against a
repository while backup-manager also maintains it; set `shared = true` on repositories that
other tools write to (backup-manager will then never prune them).

Restic compatibility in both directions is tested for every change
(`scripts/restic-compat.sh`, Restic 0.20.0).

## Rebuild the service on a new machine

1. Install the same (or a newer) version ([installation.md](installation.md)).
2. Put `config.toml` and the secret files back where it references them (or a copy of the
   old state directory). Adjust paths if mounts changed: `backup-manager config validate`.
3. Start it. Repositories are opened and their identity verified; snapshots are listed from
   the repositories; schedules start counting from now (missed runs are not replayed).
4. Back up once by hand and check that every source is healthy.

### Lost state database

Starting with `config.toml` but without `state.db` works: a fresh database is created. You
lose the run history and audit trail, health is unknown until the next backup of each
destination, and the "interrupted prune" protection is gone. If a prune was running or had
failed before the loss, **run a check on that repository** (Repositories → Check, or
`POST /api/v1/repositories/{id}/checks`) before any maintenance runs.

### Lost repository password

There is no recovery: the repository is encrypted with it. Start a new repository and back
up again; keep the old one until you are sure you do not need it.

## Repository problems

- **Check failed** or **prune interrupted**: forget/prune for that repository are blocked
  and the UI says why. Backups and restores continue. Run a check; if it keeps failing, see
  "Repair" below.
- **Repair**: backup-manager never repairs repositories automatically. Stop it (or set the
  repository's schedules aside), make a copy of the repository if you can, then use
  `restic check` and the `restic repair` commands
  (<https://restic.readthedocs.io/en/stable/077_troubleshooting.html>) in a quiet window.
  Start backup-manager again and run a check.
- **Repository moved or replaced**: a repository at the configured location with a different
  identity is refused (`identity_changed`) instead of being written to. Point the
  configuration at the right location, or remove and add the repository to accept the new
  one.
