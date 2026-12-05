# Configuration and running the service

Decisions behind this page: [ADR 0005](adr/0005-configuration-and-api-foundation.md).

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

Precedence: command line > environment > TOML > default.

Other commands:

```sh
backup-manager config validate      # check the file and settings, list every problem
backup-manager config reload        # ask the running service to re-read the file (or SIGHUP)
backup-manager health               # exit 0 when ready; suitable for Docker HEALTHCHECK
backup-manager version
```

`health` and `config reload` talk to the service over HTTP (`--url` or the listen address)
using the admin password file.

## The configuration file

The TOML file is the source of truth for sources and repositories; the API edits it
atomically. See [`examples/config.toml`](../examples/config.toml). It never contains secret
values, only references:

```toml
password = { file = "/run/secrets/nas_password" }   # or { env = "NAS_PASSWORD" }
```

Rules enforced by `config validate`, reload and every API write:

- UUIDs unique; names unique (case-insensitive), 1–100 characters.
- Paths absolute without `.`/`..`; a source's paths must not nest; nothing may overlap the
  state directory; a local repository must not lie inside a source it backs up.
- Two repositories may not point at the same normalized location.
- Five-field cron (`min hour dom month dow`); IANA time zones; durations like `30h`, `7d`.
- Every destination's retention keeps at least one snapshot.
- `keep_delete` ≥ 23h (default 48h); `maintenance_overlap` must stay `false`.
- Scheduler limits ≥ 1 (zero is not "unlimited").

## State directory

| File | Purpose |
|---|---|
| `state.db` | SQLite: config revisions, audit events, observed repository identities |
| `instance.lock` | prevents two services from sharing the directory |
| `config.last-good.toml` | copy of the last activated configuration |
| `config.toml` | default configuration location |

Created with mode 0700. Back it up together with your secrets; repository data is not in it.

## API

`/api/v1`, described by [`openapi/v1.yaml`](../openapi/v1.yaml) (also served at
`/api/v1/openapi.json`). Writes need `X-Requested-By` and a JSON body:

```sh
curl -u admin:"$PW" -H 'X-Requested-By: cli' -H 'Content-Type: application/json' \
  -d '{"name":"NAS","backend":"local","location":"/repos/nas",
       "password":{"file":"/run/secrets/nas_password"}}' \
  http://127.0.0.1:8080/api/v1/repositories
```

Probes: `/health/live` (process up) and `/health/ready` (config loaded, database answers).
Both require authentication unless `--public-liveness` is set (liveness only).
