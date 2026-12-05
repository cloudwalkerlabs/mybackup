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
- Destructive tests use disposable repositories under temp dirs or throwaway S3 test-service prefixes only (`scripts/s3-test.sh`).

## Commands

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test                                  # unit + local-backend integration tests
scripts/s3-test.sh start && eval "$(scripts/s3-test.sh env)" && cargo test -- --ignored s3
scripts/restic-compat.sh target/release/backup-manager   # official restic, container, test-only
scripts/build-musl.sh                       # x86_64 + aarch64 musl builds via `cross`
cd frontend && npm ci && npm run lint && npm run check && npm test && npm run build
cd frontend && npx playwright test          # browser E2E against ../target/debug/backup-manager
```

Tests requiring external services are `#[ignore]` and gated on env vars documented in
`docs/development.md`, so plain `cargo test` works offline after dependencies are fetched.
CI (`.github/workflows/ci.yml`) runs all of the above plus native amd64/arm64 musl smoke tests.
The UI (`frontend/`) only talks to the public API; regenerate its types with
`npm run gen:api` after API changes (ADR 0009).

## Findings that bite (details in ADRs)

- Rustic `Id` `Display` is 8 chars: always use `to_hex()` (ADR 0001).
- Rustic commits a snapshot even when source files were unreadable (`item_errors`), and
  would commit a *partial* one if the source iterator ended early: backup cancellation
  stops the walk, lets packs/index flush (resume via dedup) and relies on `GuardedBackend`
  refusing the snapshot write (ADR 0003).
- Never overlap backups with prune; never use zero `keep_marked` outside tests (ADR 0002).
- Keep `panic = "unwind"`; panic containment depends on it (ADR 0003).

## Conventions

- Rust toolchain pinned in `rust-toolchain.toml`; dependencies pinned in `Cargo.lock`
  (Rustic crates pinned with `=` versions).
- Errors: `thiserror` in library modules, `anyhow` only at binary/test edges.
- Commits: small, imperative subject, explain *why* in the body when not obvious.
- Docs live in `docs/`; keep `README.md` short (quickstart + limitations).
