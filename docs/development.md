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

Binaries land in `target/cross/<target>/<target>/release/`. To build the smoke image, copy
binaries to `dist/<amd64|arm64>/backup-manager` and run
`podman build --platform linux/amd64 -t backup-manager:dev .`.

## Spike CLI (M0, temporary)

```sh
export BACKUP_REPOSITORY=/path/to/repo BACKUP_PASSWORD_FILE=/path/to/pw
backup-manager init
backup-manager backup --source-id <id> [--exclude <glob>] <paths>...
backup-manager snapshots | ls <snap> <path> | cat <snap> <path> | restore <snap> <path> <dest>
backup-manager check [--read-data]
backup-manager selftest                       # self-contained round trip
```

S3: `BACKUP_REPOSITORY=s3://<bucket>/<prefix>` plus `BACKUP_S3_ENDPOINT`,
`BACKUP_S3_ACCESS_KEY_ID`, `BACKUP_S3_SECRET_ACCESS_KEY_FILE`, optional `BACKUP_S3_REGION`.
`BACKUP_SPIKE_REPORT_RSS=1` prints peak RSS on exit.
