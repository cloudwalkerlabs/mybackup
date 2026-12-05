#!/usr/bin/env bash
# Cross-compatibility between this project's embedded Rustic and the official Restic,
# which is used here as a TEST-ONLY tool via a container (never by product code).
#   1. Restic writes a repository -> we list, browse, stream and restore it.
#   2. We write a repository     -> Restic checks (--read-data) and restores it.
#   3. Both directions again over a REST server when BM_TEST_REST_URL is set
#      (scripts/rest-test.sh).
# Usage: scripts/restic-compat.sh [path-to-backup-manager-binary]
set -euo pipefail
ENGINE=${CONTAINER_ENGINE:-$(command -v podman || command -v docker)}
RESTIC_IMAGE=${RESTIC_IMAGE:-docker.io/restic/restic:0.20.0}
BIN=$(realpath "${1:-target/release/backup-manager}")
[ -x "$BIN" ] || { echo "build first: cargo build --release" >&2; exit 2; }

WORK=$(mktemp -d "${TMPDIR:-/tmp}/bm-restic-compat.XXXXXX")
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/src/dir/sub"
printf 'hello\n' > "$WORK/src/hello.txt"
: > "$WORK/src/empty.txt"
head -c 3000000 /dev/urandom > "$WORK/src/dir/sub/big.bin"
head -c 1234 /dev/urandom > "$WORK/src/dir/small.bin"
printf 'odd\n' > "$WORK/src/$(printf 'non-utf8-\xff.txt')"
ln -s hello.txt "$WORK/src/link"
echo "compat-password" > "$WORK/pw"

manifest() { (cd "$1" && find . -type f -print0 | sort -z | xargs -0 sha256sum; \
              find . -type l -printf '%p -> %l\n' | sort); }

# Run Restic as the invoking user so restored files stay removable (rootless podman).
USERNS=()
case "$ENGINE" in *podman) USERNS=(--userns=keep-id) ;; *) USERNS=(--user "$(id -u):$(id -g)") ;; esac
restic() {
  "$ENGINE" run --rm "${USERNS[@]}" -e RESTIC_PASSWORD=compat-password \
    -e XDG_CACHE_HOME=/work/.cache -v "$WORK:/work" "$RESTIC_IMAGE" "$@"
}

export BACKUP_PASSWORD_FILE="$WORK/pw"
echo "== 1. Restic-written repository read by backup-manager"
restic init --repo /work/restic-repo >/dev/null
# Back up from /work/src so snapshot paths match the host path layout below.
restic backup --repo /work/restic-repo /work/src >/dev/null
export BACKUP_REPOSITORY="$WORK/restic-repo"
"$BIN" engine check --read-data
SNAP=$("$BIN" engine snapshots | awk '{print $1}')
"$BIN" engine snapshots | grep -q 'source=-' || { echo "external snapshot should be unattributed"; exit 1; }
"$BIN" engine ls "$SNAP" /work/src
"$BIN" engine cat "$SNAP" /work/src/dir/sub/big.bin | cmp - "$WORK/src/dir/sub/big.bin"
"$BIN" engine restore "$SNAP" /work/src "$WORK/restored-1" >/dev/null
diff <(manifest "$WORK/src") <(manifest "$WORK/restored-1")
echo "ok: restic -> backup-manager"

echo "== 2. backup-manager-written repository read by Restic"
export BACKUP_REPOSITORY="$WORK/bm-repo"
"$BIN" engine init >/dev/null
"$BIN" engine backup --source-id compat "$WORK/src" >/dev/null
restic check --read-data --repo /work/bm-repo
restic snapshots --repo /work/bm-repo
restic restore latest --repo /work/bm-repo --target /work/restored-2 >/dev/null
diff <(manifest "$WORK/src") <(manifest "$WORK/restored-2$WORK/src")
echo "ok: backup-manager -> restic"

# 3. Over the REST protocol (optional): needs scripts/rest-test.sh and its env.
if [ -n "${BM_TEST_REST_URL:-}" ]; then
  echo "== 3. REST server: Restic <-> backup-manager over the same server"
  RUN=$RANDOM$RANDOM
  rest_restic() {
    # Host network so the container reaches the test server on 127.0.0.1.
    "$ENGINE" run --rm "${USERNS[@]}" --network host -e RESTIC_PASSWORD=compat-password \
      -e RESTIC_REST_USERNAME="${BM_TEST_REST_USER:-}" \
      -e RESTIC_REST_PASSWORD="${BM_TEST_REST_PASSWORD:-}" \
      -e XDG_CACHE_HOME=/work/.cache -v "$WORK:/work" "$RESTIC_IMAGE" "$@"
  }
  if [ -n "${BM_TEST_REST_USER:-}" ]; then
    export BACKUP_REST_USERNAME="$BM_TEST_REST_USER"
    printf '%s' "$BM_TEST_REST_PASSWORD" > "$WORK/rest-pw"
    export BACKUP_REST_PASSWORD_FILE="$WORK/rest-pw"
  fi
  export BACKUP_REPOSITORY="rest:$BM_TEST_REST_URL/compat-restic-$RUN"
  rest_restic init --repo "$BACKUP_REPOSITORY" >/dev/null
  rest_restic backup --repo "$BACKUP_REPOSITORY" /work/src >/dev/null
  "$BIN" engine check --read-data
  SNAP=$("$BIN" engine snapshots | awk '{print $1}')
  "$BIN" engine restore "$SNAP" /work/src "$WORK/restored-3" >/dev/null
  diff <(manifest "$WORK/src") <(manifest "$WORK/restored-3")
  echo "ok: restic -> backup-manager (REST)"

  export BACKUP_REPOSITORY="rest:$BM_TEST_REST_URL/compat-bm-$RUN"
  "$BIN" engine init >/dev/null
  "$BIN" engine backup --source-id compat "$WORK/src" >/dev/null
  rest_restic check --read-data --repo "$BACKUP_REPOSITORY"
  rest_restic restore latest --repo "$BACKUP_REPOSITORY" --target /work/restored-4 >/dev/null
  diff <(manifest "$WORK/src") <(manifest "$WORK/restored-4$WORK/src")
  echo "ok: backup-manager -> restic (REST)"
fi
echo "restic compatibility: PASS"
