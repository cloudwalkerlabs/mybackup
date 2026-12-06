# Releasing

Decisions: [ADR 0010](adr/0010-release-and-upgrades.md). Pipeline:
[`.github/workflows/release.yml`](../.github/workflows/release.yml).

## Cut a release

1. On `master`, with CI green: set `version` in `Cargo.toml` (and run `cargo check` to
   update `Cargo.lock`). Pre-releases use a suffix: `0.2.0-rc.1`.
2. Update `docs/status.md` and anything user-visible in the docs (upgrade notes for schema or
   configuration changes). Commit: `Release 0.2.0`.
3. Tag and push: `git tag -a v0.2.0 -m v0.2.0 && git push origin v0.2.0`.

The tag must equal `v` + the `Cargo.toml` version, or the workflow stops.

## What the workflow does

| Job | Runs on | Does |
|---|---|---|
| meta | | version from `Cargo.toml`, checks the tag, pre-release if it has a suffix |
| frontend | | API type drift, lint, type check, unit tests, production build |
| build (amd64, arm64) | native runner per architecture | static musl binary with the UI; no `INTERP`; `version` matches; engine self-test; image built; **fresh deployment smoke test** (`scripts/deploy-smoke.sh`); image pushed by digest |
| multi-arch image | | manifest list with both digests and the tags; both platforms verified; provenance attestation (public repositories) |
| verify (amd64, arm64) | native runner per architecture | pulls the published tag, checks the platform, runs the deployment smoke test again |
| GitHub release | | binaries, `SHA256SUMS`, SPDX SBOM, provenance (public repositories), generated notes |

Nothing is published before both architectures pass the smoke test, and the GitHub release
is created only after the published image passed it again. Image tags: the git tag
(`v<version>`), version, `MAJOR.MINOR`, `MAJOR` (from 1.0), `latest` only for stable versions.
Pushes to `master` run the same build, smoke test, and multi-arch publish steps with the
`:master` tag (skipping `verify` and the GitHub release).

Pull requests that change the pipeline (`release.yml`, `Dockerfile`, `deploy-smoke.sh`,
`examples/compose.yaml`) run it as a dry run: everything up to the smoke tests, no push.

## The deployment smoke test

`scripts/deploy-smoke.sh <image>` deploys `examples/compose.yaml` into an empty directory
and, through the public API only: creates and initializes a repository, adds a source,
backs it up, restores the snapshot and compares checksums (contents, symlinks, modes),
downloads a file, checks `backup-manager health` and the container health check, detailed
health, that `/metrics` needs the password, lets a real Prometheus scrape the service with
`examples/prometheus.yml` and load `examples/alerts.yml`, stops it with SIGTERM (exit 0) and
checks that state survives the restart. It also runs in CI for every change (`musl` jobs).

Locally with rootless podman (needs a compose provider for `podman compose`):

```sh
scripts/build-musl.sh x86_64-unknown-linux-musl   # after building frontend/dist
mkdir -p dist/amd64 && cp target/cross/x86_64-unknown-linux-musl/x86_64-unknown-linux-musl/release/backup-manager dist/amd64/
podman build --format docker --platform linux/amd64 -t localhost/backup-manager:dev .
ENGINE=podman COMPOSE="podman compose" BACKUP_MANAGER_UID=0 BACKUP_MANAGER_GID=0 \
  scripts/deploy-smoke.sh localhost/backup-manager:dev
```

## Not automated

- "Production-ready" is not implied by a green pipeline (PLAN.md §14): check
  [status.md](status.md) for open items before calling a release stable.
- Image signing (cosign) is not done; provenance attestations need a public repository or
  GitHub Enterprise Cloud.
