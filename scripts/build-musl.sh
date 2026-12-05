#!/usr/bin/env bash
# Static musl release builds for x86_64 and aarch64 via `cross` (podman or docker).
# Output: target/cross/<target>/<target>/release/backup-manager
# One target dir per target: each cross image has its own glibc, and build scripts compiled
# in one image (or on the host) cannot run in another.
set -euo pipefail
export CROSS_CONTAINER_ENGINE=${CROSS_CONTAINER_ENGINE:-$(basename "$(command -v podman || command -v docker)")}
TARGETS=${*:-x86_64-unknown-linux-musl aarch64-unknown-linux-musl}
for t in $TARGETS; do
  export CARGO_TARGET_DIR="target/cross/$t"
  cross build --locked --release --target "$t"
  bin="$CARGO_TARGET_DIR/$t/release/backup-manager"
  file "$bin"
  if readelf -l "$bin" | grep -q 'INTERP'; then
    echo "error: $bin requests a dynamic loader (not static)" >&2; exit 1
  fi
  echo "static ok: $bin ($(du -h "$bin" | cut -f1))"
done
