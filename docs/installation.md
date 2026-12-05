# Installation

backup-manager is one static executable (Linux, x86_64 or aarch64) with the web UI built in.
It needs no other program at runtime: no Restic/Rustic binary, no Node, no database server.
Release builds are published as a container image and as plain binaries. Decisions:
[ADR 0004](adr/0004-libc-and-packaging.md), [ADR 0010](adr/0010-release-and-upgrades.md).

> **Status:** pre-release. Try it next to your existing backups, not instead of them, and
> run a restore test before you rely on it.

What you need in any setup:

- an **admin password** file (HTTP Basic, user `admin`) for the UI, API and metrics;
- a **state directory** (configuration, operational database, stored secrets), writable;
- a **restore directory**: restores are only ever written into new directories below it;
- read access to the data to back up, and a repository location (a local path on another
  disk, S3-compatible storage, or a Restic REST server);
- a **repository password** per repository, **kept somewhere else as well**. Without it the
  backups cannot be read by anyone, including you.

## Container (Docker Compose)

The image `ghcr.io/cloudwalkerlabs/mybackup` is multi-architecture (linux/amd64,
linux/arm64), based on distroless (no shell), runs as uid/gid 65532 and has a health check.
Tags: `<version>` (e.g. `0.1.0`), `<major>.<minor>`, `<major>` (from 1.0) and `latest`
(stable releases only). Pin a version; see [upgrading.md](upgrading.md).

Start from [`examples/compose.yaml`](../examples/compose.yaml):

```sh
mkdir backup-manager && cd backup-manager
curl -fsSLO https://raw.githubusercontent.com/cloudwalkerlabs/mybackup/master/examples/compose.yaml
mkdir -p state restore repositories secrets
openssl rand -base64 24 > secrets/admin_password
openssl rand -base64 32 > secrets/repository_password    # copy it somewhere safe too
sudo chown -R 65532:65532 state restore repositories secrets
chmod 0700 secrets && chmod 0400 secrets/*
$EDITOR compose.yaml     # mount what you want to back up below /sources, read-only
docker compose up -d
docker compose ps        # STATUS shows (healthy) once the service is ready
```

Then open <http://127.0.0.1:8080>, sign in as `admin`, and add a source. When the wizard asks
for a repository, use a local path below `/repositories` (or S3) and the password file
`/run/secrets/repository_password`, or type a password (it is stored 0600 in
`state/secrets/`).

Image defaults (environment): `BACKUP_STATE_DIR=/state`, `BACKUP_RESTORE_ROOT=/restore`,
`BACKUP_LISTEN=0.0.0.0:8080`; every option in [configuration.md](configuration.md) can be
set the same way. The compose example:

- publishes the port on **loopback only**: HTTP Basic is not encrypted, use a TLS reverse
  proxy for remote access ([security.md](security.md));
- mounts sources **read-only**, drops all capabilities, uses a read-only root filesystem;
- passes passwords as compose secrets (files), never as environment values.

**Reading data owned by other users.** The default user (65532) can only back up what it can
read. Either make the data readable for it (group membership via `group_add`, ACLs), or run
as root (`BACKUP_MANAGER_UID=0 BACKUP_MANAGER_GID=0`) and add `cap_add: [DAC_READ_SEARCH]`
for reading, plus `CHOWN`, `FOWNER` and `DAC_OVERRIDE` if restores must restore ownership.

## Binary (systemd)

Download the binary for your architecture and `SHA256SUMS` from the GitHub release, then:

```sh
sha256sum -c --ignore-missing SHA256SUMS
sudo install -m 0755 backup-manager-0.1.0-x86_64-unknown-linux-musl /usr/local/bin/backup-manager
backup-manager version
sudo useradd --system --home-dir /var/lib/backup-manager --shell /usr/sbin/nologin backup-manager
sudo install -d -m 0700 /etc/backup-manager
openssl rand -base64 24 | sudo tee /etc/backup-manager/admin_password >/dev/null
sudo chown -R backup-manager: /etc/backup-manager && sudo chmod 0400 /etc/backup-manager/admin_password
sudo install -d -o backup-manager -m 0750 /srv/restore
sudo install -m 0644 examples/backup-manager.service /etc/systemd/system/
sudo systemctl daemon-reload && sudo systemctl enable --now backup-manager
backup-manager --admin-password-file /etc/backup-manager/admin_password health
```

[`examples/backup-manager.service`](../examples/backup-manager.service) runs it as the
`backup-manager` user with a private, writable state directory (`StateDirectory=`),
read-only access to the rest of the system and SIGHUP for `systemctl reload`. To back up
files the service user cannot read, give it `AmbientCapabilities=CAP_DAC_READ_SEARCH`
(commented out in the unit) rather than running it as root.

## Monitoring

- `backup-manager health` exits 0 when the service is ready (used by the image's health
  check); `GET /health/live` and `/health/ready` for probes (authenticated unless
  `--public-liveness`).
- Detailed protection status: `GET /api/v1/health` (200 healthy, 503 otherwise).
- Prometheus: [`examples/prometheus.yml`](../examples/prometheus.yml) (Basic auth with the
  admin password file) and alert rules [`examples/alerts.yml`](../examples/alerts.yml).

Both are exercised against a fresh deployment of each release image by
[`scripts/deploy-smoke.sh`](../scripts/deploy-smoke.sh).

## Before you rely on it

1. Back up something real, then **restore it** (UI: Browse → Restore) and compare.
2. Store the repository passwords and a copy of `config.toml` outside the machine
   ([recovery.md](recovery.md)).
3. Wire the alerts: a backup that silently stopped is the most common failure.
