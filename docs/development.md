# Development

## Prerequisites

- Rust via rustup; the toolchain is pinned in `rust-toolchain.toml` and installs on first use.
- Podman or Docker for the S3 test service, Restic compatibility and musl builds.
- `cross` (`cargo install cross`) for musl cross-builds.

## Build and test

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked                # unit tests + local-backend integration tests (~30 s)
```

Dependencies are built with `opt-level = 2` even in dev builds: Rustic's crypto, chunking and
compression are too slow unoptimized (a test went from 58 s to 3 s).

### S3-compatible tests

Tests named `s3_*` are `#[ignore]` and need an S3 endpoint. `scripts/s3-test.sh` runs a
throwaway VersityGW container (MinIO no longer publishes public images):

```sh
scripts/s3-test.sh start
eval "$(scripts/s3-test.sh env)"   # BM_TEST_S3_ENDPOINT, _BUCKET, _ACCESS_KEY, _SECRET_KEY
cargo test --locked -- --ignored s3
scripts/s3-test.sh stop
```

Each test uses a random prefix in the `bm-test` bucket. Variables: `BM_TEST_S3_ENDPOINT`
(required), `BM_TEST_S3_BUCKET`, `BM_TEST_S3_REGION`, `BM_TEST_S3_ACCESS_KEY`,
`BM_TEST_S3_SECRET_KEY`.

### REST server tests

Tests named `rest_*` are `#[ignore]` and need a Restic REST server. `scripts/rest-test.sh`
runs a throwaway official `rest-server` container with basic auth (its password contains
URL-special characters on purpose):

```sh
scripts/rest-test.sh start
eval "$(scripts/rest-test.sh env)"   # BM_TEST_REST_URL, _USER, _PASSWORD
cargo test --locked -- --ignored rest_
scripts/restic-compat.sh target/release/backup-manager   # adds the REST directions
scripts/rest-test.sh stop
```

Each test uses a random repository path on the server.

### Restic compatibility

```sh
cargo build --release --locked
scripts/restic-compat.sh target/release/backup-manager
```

Runs official Restic (test-only, in a container) against repositories written by us, and
vice versa, comparing file checksums.

### musl builds

```sh
scripts/build-musl.sh                        # both targets
scripts/build-musl.sh x86_64-unknown-linux-musl
```

Binaries land in `target/cross/<target>/<target>/release/`. To build the image, copy
binaries to `dist/<amd64|arm64>/backup-manager` and run
`podman build --format docker --platform linux/amd64 -t backup-manager:dev .`.
`scripts/deploy-smoke.sh <image>` deploys it fresh with `examples/compose.yaml` and checks
backup, restore, health and a Prometheus scrape ([releasing.md](releasing.md)).

### Dependency audit

```sh
cargo deny check                                  # advisories, licenses, bans, sources (deny.toml)
(cd frontend && npm audit --omit=dev --audit-level=high)
```

### Web UI

Svelte 5 + TypeScript + Vite in `frontend/` (ADR 0009). Node 24+ is needed to build it,
never at runtime. `cargo build` embeds `frontend/dist` if it exists and serves a placeholder
page otherwise; `BACKUP_MANAGER_REQUIRE_UI=1` makes a missing UI a build error.

```sh
cd frontend
npm ci
npm run build          # then rebuild the Rust binary to embed it
npm run dev            # Vite on :5173, proxying /api, /health, /metrics to BM_BACKEND
                       # (default http://127.0.0.1:8080; run the backend as below)
npm run lint && npm run check && npm test   # ESLint + Prettier, svelte-check, Vitest
npm run gen:api        # regenerate src/lib/api-types.ts after changing the API
```

There is no mock API: develop against a real backend. Browser tests (Playwright) start the
real binary with fresh state in a temporary directory and drive Chromium:

```sh
npm run build && (cd .. && cargo build)
npx playwright install chromium   # or BM_E2E_CHROMIUM=/usr/bin/chromium to use a system one
npx playwright test               # BM_E2E_BINARY overrides ../target/debug/backup-manager
```

They check every user flow, accessibility (axe), keyboard use, a phone viewport and fail on
CSP violations or browser errors.

### OpenAPI

`openapi/v1.yaml` is generated from the handlers; `cargo test` fails when it is stale.

```sh
UPDATE_OPENAPI=1 cargo test --test api openapi
(cd frontend && npm run gen:api)     # UI types; CI checks they match
```

## Running locally

```sh
mkdir -p /tmp/bm && echo dev-password > /tmp/bm/admin
cargo run -- --state-dir /tmp/bm/state --admin-password-file /tmp/bm/admin
curl -u admin:dev-password http://127.0.0.1:8080/api/v1/info
```

See [configuration.md](configuration.md) for options and the config file.

## Engine tools (hidden `engine` subcommand)

The M0 spike commands remain available for smoke tests and Restic compatibility; they are
not a product interface.

```sh
export BACKUP_REPOSITORY=/path/to/repo BACKUP_PASSWORD_FILE=/path/to/pw
backup-manager engine init
backup-manager engine backup --source-id <id> [--exclude <glob>] <paths>...
backup-manager engine snapshots | ls <snap> <path> | cat <snap> <path> | restore <snap> <path> <dest>
backup-manager engine check [--read-data]
backup-manager engine selftest                # self-contained round trip
```

S3: `BACKUP_REPOSITORY=s3://<bucket>/<prefix>` plus `BACKUP_S3_ENDPOINT`,
`BACKUP_S3_ACCESS_KEY_ID`, `BACKUP_S3_SECRET_ACCESS_KEY_FILE`, optional `BACKUP_S3_REGION`.
REST: `BACKUP_REPOSITORY=rest:http(s)://<host>[:port]/<path>`, optionally
`BACKUP_REST_USERNAME` with `BACKUP_REST_PASSWORD_FILE`.
`BACKUP_SPIKE_REPORT_RSS=1` prints peak RSS on exit.
