# Configuration and running the service

Decisions behind this page: [ADR 0005](adr/0005-configuration-and-api-foundation.md),
[ADR 0006](adr/0006-scheduling-queue-and-health.md), [ADR 0007](adr/0007-recovery-api.md),
[ADR 0008](adr/0008-retention-and-maintenance.md).

## Starting

```sh
printf '%s\n' 'a-long-admin-password' > /run/secrets/admin_password
backup-manager --state-dir /var/lib/backup-manager \
  --admin-password-file /run/secrets/admin_password      # `serve` is the default command
```

The service listens on `127.0.0.1:8080` by default. HTTP Basic credentials are not
encrypted: put a TLS reverse proxy in front for anything but loopback.

| Option | Environment | TOML | Default |
|---|---|---|---|
| `--config FILE` | `BACKUP_CONFIG` | — | `<state dir>/config.toml` |
| `--state-dir DIR` | `BACKUP_STATE_DIR` | `server.state_dir` | `/var/lib/backup-manager` |
| `--listen ADDR` | `BACKUP_LISTEN` | `server.listen` | `127.0.0.1:8080` |
| `--log-level FILTER` | `BACKUP_LOG_LEVEL` | `server.log_level` | `info` |
| `--admin-password-file FILE` | `BACKUP_ADMIN_PASSWORD_FILE` | `auth.password_file` | required |
| `--insecure` | `BACKUP_INSECURE` | `auth.mode = "insecure"` | off |
| `--config-read-only` | `BACKUP_CONFIG_READ_ONLY` | `server.config_read_only` | off |
| `--public-liveness` | `BACKUP_PUBLIC_LIVENESS` | `server.public_liveness` | off |
| `--restore-root DIR` | `BACKUP_RESTORE_ROOT` | `server.restore_root` | none (restores disabled) |

Precedence: command line > environment > TOML > default.

Other commands:

```sh
backup-manager config validate      # check the file and settings, list every problem
backup-manager config reload        # ask the running service to re-read the file (or SIGHUP)
backup-manager health               # exit 0 when ready; suitable for Docker HEALTHCHECK
backup-manager backup <source> [-r <repository>]... [--wait]   # back up now
backup-manager version
```

`health`, `config reload` and `backup` talk to the service over HTTP (`--url` or the listen
address) using the admin password file. `backup` takes ids or names; `-r` limits the run to
some destinations (to retry only failed ones). With `--wait` it follows the run and exits 0
when every destination succeeded, 2 when only some did, 1 otherwise.

## The configuration file

The TOML file is the source of truth for sources and repositories; the API edits it
atomically. See [`examples/config.toml`](../examples/config.toml). It never contains secret
values, only references:

```toml
password = { file = "/run/secrets/nas_password" }   # or { env = "NAS_PASSWORD" }
```

Repository backends ([ADR 0012](adr/0012-rest-backend.md) for REST):

| `backend` | `location` | Extra block |
|---|---|---|
| `local` | absolute path | — |
| `s3` | `s3://bucket[/prefix]` | `[repositories.s3]` endpoint, region, access key, secret key |
| `rest` | `http(s)://host[:port][/path]` (Restic `rest:` URL without the prefix) | optional `[repositories.rest]` `username` and `password` (HTTP basic auth) |

REST notes: never put credentials in the URL (refused); use `https` outside trusted
networks; the server's certificate must be trusted by the system store (no custom CA yet).
An `--append-only` server refuses deletes, so mark such a repository `shared` and prune on
the server. Wrong HTTP credentials show as a `backend` error (HTTP 401) and are retried.

Through the API (and the web UI) a repository password, S3 secret key or REST password may also be given
as a value, `{"value": "..."}`: the server stores it in a new 0600 file below
`<state dir>/secrets/` and writes only that file's path to the config. Values are never
returned; replacing or removing the reference deletes the file.

Rules enforced by `config validate`, reload and every API write:

- UUIDs unique; names unique (case-insensitive), 1–100 characters.
- Paths absolute without `.`/`..`; a source's paths must not nest; nothing may overlap the
  state directory; a local repository must not lie inside a source it backs up.
- Two repositories may not point at the same normalized location.
- Five-field cron (`min hour dom month dow`); IANA time zones; durations like `30h`, `7d`.
- Every destination's retention keeps at least one snapshot.
- `keep_delete` ≥ 23h (default 48h); `maintenance_overlap` must stay `false`; a `shared`
  repository may not have a `maintenance_cron`.
- Scheduler limits ≥ 1 (zero is not "unlimited"); `retry_attempts` 1–10.
- The restore root must not overlap the state directory or a local repository.

## Backups and scheduling

Choose a backup schedule for each repository in the new source wizard. To change it
later, open the source's **Settings**, select **Edit** beside the repository and choose
its **Schedule**.

In TOML, set `cron = "0 * * * *"` under the destination for an hourly backup. Omit
`cron` or send `"cron": null` in a destination PATCH for manual-only backups.

All backup schedules for a source use its `timezone`. Scheduled runs only include due
destinations. **Back up now** at the source still requests all enabled destinations. Each
destination records its own result in the state database
(`/api/v1/sources/{id}/runs`, `/api/v1/operations`).

- **Limits** (`[scheduler]`): total operations, parallel destinations per source, parallel
  backups per repository. Missed cron times coalesce per destination, and due destinations
  can join a run already queued for their source.
- **Retries**: storage/network errors are retried (`retry_attempts`, `retry_delay`); wrong
  passwords, missing repositories and configuration problems are not.
- **New repositories** must be created explicitly: `POST /api/v1/repositories/{id}/init`.
  Nothing ever re-initializes an existing repository.
- **Checks**: `POST /api/v1/repositories/{id}/checks` (`{"read_data": true}` for a full
  data check) runs alone on its repository; other repositories keep working. A repository's
  `check_cron` schedules them (full data checks with `check_read_data = true`).
- **Stopping** the service cancels running backups; they commit nothing, keep what they
  uploaded, and run again after the restart. Allow ~30 s for shutdown (e.g. compose
  `stop_grace_period: 40s`).
- A repository whose identity changed, or that another configured repository also points
  at (for example through a symlink), is refused until the configuration is fixed.

## Browsing, downloading and restoring

Snapshots are read from the repositories themselves:

```sh
api=http://127.0.0.1:8080/api/v1; auth=(-u admin:"$PW")
curl "${auth[@]}" $api/sources/$SOURCE/snapshots                 # per destination repository
curl "${auth[@]}" $api/repositories/$REPO/snapshots              # all, incl. external ones
curl "${auth[@]}" "$api/repositories/$REPO/snapshots/$SNAP/tree?path=/data/apps"
curl "${auth[@]}" -OJ "$api/repositories/$REPO/snapshots/$SNAP/file?path=/data/apps/app.db"
```

Tree entries carry a `token`; pass it as `token=` instead of `path=` for names that are
not valid UTF-8. Only regular files can be downloaded (symlinks are never followed).

Restores need a restore root (`--restore-root`). They are written into a new directory
below it, keeping each snapshot path's full path, and run as queued operations:

```sh
curl "${auth[@]}" -H 'X-Requested-By: cli' -H 'Content-Type: application/json' \
  -d '{"paths": ["/data/apps/config"], "target": "incident-42"}' \
  $api/repositories/$REPO/snapshots/$SNAP/restore/preview      # counts, conflicts, space
curl "${auth[@]}" -H 'X-Requested-By: cli' -H 'Content-Type: application/json' \
  -d '{"paths": ["/data/apps/config"], "target": "incident-42"}' \
  $api/repositories/$REPO/snapshots/$SNAP/restore              # 202 + operation
# → files in /restore/incident-42/data/apps/config/...
```

- Without `paths` the whole snapshot is restored; without `target` a new directory
  `restore-<time>-<snapshot>` is created.
- `"conflict": "fail"` (default) needs a missing or empty target; `"overwrite"` replaces
  files with the same paths and keeps everything else, but refuses symlinks or entries of
  another type in the way. Nothing is written when a check fails.
- Devices, FIFOs and sockets are skipped. Ownership is restored only when the service
  runs as root. A failed, cancelled or interrupted restore leaves partial output in its
  target (the operation says so); it is never retried automatically.
- While a check runs or waits on a repository, browsing and downloads from it answer
  `409 repository_busy` with `Retry-After`; restores wait in the queue.

## Health and metrics

| Endpoint | Meaning |
|---|---|
| `/health/live` | process is up |
| `/health/ready` | config loaded, database answers, scheduler running |
| `/api/v1/health` | protection of everything; 200 only when fully healthy |
| `/api/v1/sources/{id}/health` | one source and its destinations |
| `/api/v1/sources/{id}/destinations/{repoId}/health` | one destination |
| `/api/v1/repositories/{id}/health` | connectivity and integrity-check evidence |
| `/metrics` | Prometheus text format, prefix `backup_manager_` |

Statuses: `healthy`, `degraded` (partly protected, latest attempt failed, or incomplete
snapshot), `unprotected` (no current backup), `unavailable` (repository unreachable),
`unknown` (no evidence yet), `disabled`. Set `max_backup_age` on sources (or destinations)
so that old backups count as stale. Detailed health answers 503 unless healthy or
disabled; read `status` and `reasons`. All of these require authentication.
Example scrape config and alert rules: [`examples/prometheus.yml`](../examples/prometheus.yml),
[`examples/alerts.yml`](../examples/alerts.yml).

## State directory

| File | Purpose |
|---|---|
| `state.db` | SQLite: runs and operations (queue and history), schedule state, config revisions, audit events, repository identities |
| `instance.lock` | prevents two services from sharing the directory |
| `config.last-good.toml` | copy of the last activated configuration |
| `config.toml` | default configuration location |
| `secrets/` | repository secrets entered as values through the API/UI (0600 files) |
| `backups/` | copies of `state.db` taken before schema upgrades ([upgrading.md](upgrading.md)) |

Created with mode 0700. Back it up together with your secrets; repository data is not in it.
`config.toml` and the secrets are what matters for recovery; without `state.db` the service
starts fresh and loses only history ([recovery.md](recovery.md)).

## Web UI

Open the listen address in a browser and sign in as `admin` with the admin password (the
browser's own prompt; HTTP Basic, so put TLS in front when not on loopback). The UI uses
only the public API; everything it does can be scripted. Restores need `--restore-root`.

## API

`/api/v1`, described by [`openapi/v1.yaml`](../openapi/v1.yaml) (also served at
`/api/v1/openapi.json`). Writes need `X-Requested-By` and a JSON body:

```sh
curl -u admin:"$PW" -H 'X-Requested-By: cli' -H 'Content-Type: application/json' \
  -d '{"name":"NAS","backend":"local","location":"/repos/nas",
       "password":{"file":"/run/secrets/nas_password"}}' \
  http://127.0.0.1:8080/api/v1/repositories
```

Probes require authentication unless `--public-liveness` is set (liveness only).

Live updates: `GET /api/v1/events` is a server-sent event stream (`operation`, `run`,
`progress`, `resync`). It is best effort; after `resync` refetch the resources.

## Retention and maintenance

Each destination's `retention` (`last`, `hourly`, `daily`, `weekly`, `monthly`, `yearly`)
applies to that source's snapshots in that repository only. Snapshots of other programs,
removed sources and disabled destinations are never forgotten, and the newest complete
snapshot of each source is always kept.

```sh
# What would be forgotten, and why everything else is kept (reads only):
curl -u admin:$PW -H 'X-Requested-By: cli' -X POST \
  http://127.0.0.1:8080/api/v1/repositories/$REPO/maintenance/preview
# Approve: forget exactly the previewed ids (rechecked when it runs), then prune.
curl -u admin:$PW -H 'X-Requested-By: cli' -H 'Content-Type: application/json' -X POST \
  -d '{"forget": ["<id>", "..."], "prune": true}' \
  http://127.0.0.1:8080/api/v1/repositories/$REPO/maintenance
```

- **Scheduled**: a repository's `maintenance_cron` (in its `timezone`, default UTC) forgets
  by policy and prunes without approval. Setting it means this service owns the repository.
- **Exclusive**: forget and prune wait for backups, restores and downloads on the
  repository; new ones wait for them. Other repositories are unaffected.
- **Deferred deletion**: prune only marks unused data; a later prune deletes it once it is
  older than `keep_delete` (48h by default). Space is freed one maintenance cycle later.
- **After a failure**: if a prune does not finish (crash, shutdown, cancel, storage error),
  a check is queued and forget/prune are refused (`maintenance_blocked`) until a check
  succeeds. The same applies while the latest check found problems.
- **Shared repositories**: set `shared = true` when other programs (Restic, Rustic,
  another instance) write to it. Prune is then refused; prune such a repository only in a
  window where nothing else writes to it, with the other tool.

