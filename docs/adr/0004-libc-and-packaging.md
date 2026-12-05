# ADR 0004 — Static musl binaries and distroless runtime image

Status: Accepted (M0, 2026-12-05). x86_64 verified locally and in CI; aarch64 verified in CI.

## Context

PLAN.md §12 prefers `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` if they
work without fragile workarounds, and asks M0 to verify static linkage, TLS, CA roots and a
container smoke test on both architectures.

## Findings

- Native C dependencies: `aws-lc-sys`, `ring`, `zstd-sys`. No OpenSSL.
- `scripts/build-musl.sh` (cross 0.2.5 + podman) builds both targets without patches or
  extra flags. Each target needs its own `CARGO_TARGET_DIR`: build scripts compiled in one
  cross image (or on the host) link against a different glibc and do not run in another.
- Outputs: x86_64 static-pie, aarch64 static; no `INTERP` segment. ~31 MB / ~28 MB.
- x86_64 musl binary passes `selftest` (init, backup, browse, stream, restore, full check)
  on the host, in Alpine, and in `gcr.io/distroless/static-debian12:nonroot` as non-root.
  From the container it completes an S3 round trip with full data check against the test
  gateway and reaches public AWS S3 over TLS.
- **TLS uses the system CA store.** In a `FROM scratch` image without CA certificates, TLS
  fails ("no … certificates were loaded from the system"). Runtime images must ship CA
  certificates; distroless/static does.
- aarch64: cross-compiles and links statically. Running it was not verified locally
  (no emulator on the build host). CI (`.github/workflows/ci.yml`, job `musl arm64`) builds
  natively on `ubuntu-24.04-arm` and runs the selftest natively and in the container:
  passed in CI run 47468031041. Native musl builds on both runners need only `musl-tools`.

## Decision

- Ship musl static binaries for both architectures; no GNU fallback needed so far.
- Runtime image: `gcr.io/distroless/static-debian12:nonroot` (CA certs, tzdata, `/tmp`,
  non-root user, no shell). Health checks will use the binary's own `health` subcommand
  (M1), not curl.
- Release CI (M6) builds per-arch binaries on native runners and assembles a multi-arch
  manifest; `Dockerfile` already takes `TARGETARCH` and copies `dist/<arch>/backup-manager`.
- Reconsider only if a musl-specific defect appears (for example allocator performance
  under heavy parallel restore); then measure before switching allocators or libc.
