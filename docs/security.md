# Security

backup-manager reads everything it backs up, holds the keys to every repository and can
write restores to disk. Treat access to it like root access to the data it protects.

## Trust boundary

- **One administrator.** HTTP Basic with the fixed user `admin` and one password (from a
  file). There are no accounts or roles: whoever has the password can read all backed-up
  data (browse, download, restore), change sources and repositories, and approve deletion
  of old snapshots.
- **Configuration is privileged.** Repository locations (local paths, S3 endpoints, REST URLs) and the
  restore root are chosen by the administrator; the service will reach any endpoint and read
  any path it is configured with (SSRF and host access are within the admin's power by
  design). Do not hand the UI to people you would not give a shell on the host.
- **Never deletes backups on its own.** Forget/prune only follow retention policies you set
  or approve, keep the newest copy, never touch snapshots of other tools or removed
  sources, delete pack files only after a grace period, and never repair repositories.
  Removing a source or repository from the configuration never deletes backup data.

## Network exposure

- It listens on `127.0.0.1:8080` by default (the container image on its own interface,
  published on host loopback by the compose example).
- **Basic credentials are not encrypted.** For access from other machines put a TLS reverse
  proxy in front. Example (Caddy):

  ```
  backup.example.org {
      reverse_proxy 127.0.0.1:8080
  }
  ```

  Keep the proxy on the same host or a trusted network. The `Host`/`Origin` the browser sends
  must reach the service unchanged (CSRF checks compare them); forwarded identity headers are
  never trusted.
- Failed logins are rate-limited per client address and globally. Behind a proxy every
  client has the proxy's address, so the per-address limit applies to everyone together.
- `--insecure` disables authentication entirely. Use it only when an authenticating proxy is
  the **only** way to reach the service (no published port, firewall in place). The UI and
  the log show a permanent warning.
- `--public-liveness` exposes only `/health/live` without authentication. Metrics, detailed
  health, the API, the UI, downloads and the event stream always need the password.

## Built-in protections

- Constant-time password comparison; the `Authorization` header is never logged.
- CSRF: state-changing requests need a custom header (`X-Requested-By`), JSON bodies and a
  matching `Origin`; form posts are rejected. No CORS.
- UI: strict Content Security Policy without inline scripts or styles, `nosniff`,
  `frame-ancestors 'none'`, file names always escaped; downloads are attachments with a
  safe file name.
- Restores: only into new directories below the restore root; paths with `..`, symlinks in
  the target and crafted snapshot entries are refused before anything is written.
- Audit: configuration changes and destructive operations are recorded (Settings → Audit).

## Secrets

- Admin password, repository passwords, S3 keys and REST passwords are read from files or environment
  variables; they are never returned by the API, written to logs, stored in `state.db` or
  in `config.toml` (only references are).
- Passwords entered in the UI are stored as 0600 files in `<state dir>/secrets/`.
- Prefer files (compose secrets, systemd credentials) over environment variables, which
  other processes of the same user and `docker inspect` can see.
- Prometheus needs the admin password to scrape `/metrics`; give it its own copy readable
  only by Prometheus. Metrics contain source and repository ids, not names or paths.

## Host and container

- The image runs as an unprivileged user (65532) on a distroless base without a shell. The
  compose example adds a read-only root filesystem, `no-new-privileges` and drops all
  capabilities. Mount sources read-only. Do not mount the Docker socket.
- To read files of other users prefer granting `CAP_DAC_READ_SEARCH` (read-only bypass) over
  running as root; ownership is restored on restore only when running as root.
- Keep the state directory and restore root off the paths being backed up (validated for
  local paths), and keep repositories on another disk or machine.

## Dependencies and releases

- CI checks RustSec advisories, licenses and crate sources (`cargo deny`, `deny.toml`) and
  `npm audit` for the UI's runtime dependencies on every change.
- Releases are built on GitHub-hosted runners from the tagged commit, with pinned actions,
  and ship SHA-256 checksums and an SPDX SBOM ([releasing.md](releasing.md)).

## Reporting a vulnerability

Please report security problems privately to the repository owners (GitHub security
advisories on the repository) rather than in a public issue.
