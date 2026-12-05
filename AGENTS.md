# Agent instructions

Instructions for coding agents (Claude Code, Codex, etc.) working in this repository.
`CLAUDE.md` is a symlink to this file.

## Source of truth

- `PLAN.md` is the decision baseline. Do not silently diverge from it.
- Substantive changes to the plan are recorded as ADRs in `docs/adr/` (see `docs/adr/README.md`).
  If you deviate from PLAN.md, write or update an ADR in the same change and mention it in the commit.
- `docs/status.md` tracks milestone progress (M0–M6) and open items. Update it when a milestone
  item is completed, deferred or found infeasible.

## Working rules

- Implement in milestones (PLAN.md §14). Stay inside the current milestone; avoid broad
  refactors unrelated to it. Report deviations explicitly.
- Do not create empty architectural layers to match the proposed tree (PLAN.md §13). Add a
  module when there is code for it.
- Domain/application code must not expose Rustic types. All Rustic usage lives in `src/engine/`.
- Never run long synchronous Rustic calls on async runtime threads (use bounded blocking workers).
- Never shell out to `restic`/`rustic` binaries from product code. The official Restic binary may
  only be used as a **test-only** tool (via container) for compatibility checks.
- Never log or return secrets (repository passwords, S3 keys, admin password).
- Destructive tests use disposable repositories under temp dirs or throwaway MinIO buckets only.

## Commands

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test                                  # unit + local-backend integration tests
scripts/minio.sh start && cargo test -- --ignored s3   # S3-compatible tests (podman/docker)
scripts/restic-compat.sh                    # cross-compat with official restic (container)
scripts/build-musl.sh                       # x86_64 + aarch64 musl builds via `cross`
```

Tests requiring external services are `#[ignore]` and gated on env vars documented in
`docs/development.md`, so plain `cargo test` works offline after dependencies are fetched.

## Conventions

- Rust toolchain pinned in `rust-toolchain.toml`; dependencies pinned in `Cargo.lock`
  (Rustic crates pinned with `=` versions).
- Errors: `thiserror` in library modules, `anyhow` only at binary/test edges.
- Commits: small, imperative subject, explain *why* in the body when not obvious.
- Docs live in `docs/`; keep `README.md` short (quickstart + limitations).
