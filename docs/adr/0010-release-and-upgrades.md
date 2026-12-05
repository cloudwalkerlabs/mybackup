# ADR 0010 — Release pipeline, image and upgrades

Status: Accepted (M6, 2026-12-05).

## Context

PLAN.md §12 and §14 (M6) ask for an embedded single binary, a compose example, GHCR
multi-arch images and release automation with checksums, SBOM and provenance where
practical, metrics/alert examples, and recovery/security/upgrade documentation including DB
migration compatibility ("backup DB before incompatible migration"). The M6 gate: fresh
amd64/arm64 deployments back up and restore, no external engine executable, health probe and
Prometheus scrape work, all critical tests pass.

## Decision

- **Versioning:** SemVer from `Cargo.toml`; a tag `v<version>` releases. A version with a
  suffix is a pre-release: GitHub pre-release, no `latest` tag. `MAJOR` tags only from 1.0.
- **Build per architecture on native runners** (`ubuntu-24.04`, `ubuntu-24.04-arm`), as in
  CI since M0. The image only packages the prebuilt static binary
  (`dist/<arch>/backup-manager`); each architecture is pushed by digest and a manifest list
  is assembled afterwards. No QEMU anywhere.
- **Image:** distroless static, uid/gid 65532, `/state` (volume) and `/restore` pre-created
  and owned by that user, `BACKUP_STATE_DIR`/`BACKUP_RESTORE_ROOT`/`BACKUP_LISTEN` defaults,
  `HEALTHCHECK` with the binary's `health` subcommand, `serve` as default command.
- **Gate as a script:** `scripts/deploy-smoke.sh` deploys `examples/compose.yaml` fresh and
  proves backup, restore (checksums), download, health, metrics auth, a real Prometheus scrape
  with the example config and alert rules, graceful SIGTERM and restart persistence. It runs
  on both architectures in CI for every change, before anything is published, and again
  against the published image before the GitHub release is created.
- **Artifacts:** raw static binaries (`backup-manager-<version>-<target>`), `SHA256SUMS`,
  SPDX SBOM (Syft over `Cargo.lock` and `package-lock.json`). Build provenance attestations
  for binaries and image when the repository is public (attestations for private
  repositories need GitHub Enterprise Cloud). No cosign signing yet.
- **Dependency policy in CI:** `cargo deny` (advisories, licenses, bans, sources) and
  `npm audit --omit=dev`. This is the PLAN's "cargo audit/deny".
- **State DB upgrades:** before applying migrations to an existing database the service
  writes a `VACUUM INTO` copy to `<state>/backups/state-schema<old>-<time>.db`; a database
  with migrations unknown to the binary (written by a newer release) is refused untouched
  with instructions. Every migration is therefore treated as potentially incompatible; the
  copy is cheap (the database holds no file data). `version` prints the state schema.
- **Config compatibility:** newer releases accept older `config.toml` files; options are not
  removed or reinterpreted within a major version (before 1.0: within a minor version).
- **Deployment examples:** compose (loopback port, read-only sources, compose secrets,
  read-only root filesystem, all capabilities dropped) and a hardened systemd unit.

## Consequences

- A release cannot be published unless both architectures pass a full backup/restore in a
  fresh container deployment; the published image is re-verified after the push.
- Rolling back across a schema change means restoring the copy and losing history recorded
  since; repositories are unaffected (documented in `docs/upgrading.md`).
- `backups/` grows by one small file per schema upgrade; users delete old copies.
- The release pipeline itself is only fully exercised by a real tag; pull requests that touch
  it run a dry run up to the smoke tests. The first release should be a pre-release.
- Images for private repositories are private GHCR packages; pulling needs a token.

## Evidence

- `store::tests::upgrade_keeps_a_copy_of_the_previous_schema`,
  `store::tests::database_from_a_newer_release_is_refused_untouched`.
- `scripts/deploy-smoke.sh` in CI jobs `musl amd64` / `musl arm64` and in the release dry run.
- `.github/workflows/release.yml`.
