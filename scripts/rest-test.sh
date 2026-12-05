#!/usr/bin/env bash
# Disposable Restic REST server (official rest-server image) for integration tests.
# Basic auth is on; the password contains URL-special characters on purpose.
# Usage: scripts/rest-test.sh start|stop|env
set -euo pipefail
ENGINE=${CONTAINER_ENGINE:-$(command -v podman || command -v docker)}
NAME=bm-test-rest
PORT=${BM_REST_PORT:-18000}
IMAGE=${BM_REST_IMAGE:-docker.io/restic/rest-server:0.14.0}
USER_NAME=bmtest
PASSWORD='p@ss:w/rd#1'
case "${1:-}" in
  start)
    "$ENGINE" rm -f "$NAME" >/dev/null 2>&1 || true
    "$ENGINE" run -d --rm --name "$NAME" -p "127.0.0.1:${PORT}:8000" \
      -e BM_USER="$USER_NAME" -e BM_PASSWORD="$PASSWORD" \
      --entrypoint sh "$IMAGE" \
      -c 'htpasswd -B -b -c "$PASSWORD_FILE" "$BM_USER" "$BM_PASSWORD" && exec /entrypoint.sh' \
      >/dev/null
    for _ in $(seq 1 60); do
      curl -sS -o /dev/null "http://127.0.0.1:${PORT}/" 2>/dev/null && break
      sleep 0.5
    done
    echo "REST server on 127.0.0.1:${PORT}. Run: eval \"\$($0 env)\""
    ;;
  stop) "$ENGINE" rm -f "$NAME" >/dev/null ;;
  env)
    echo "export BM_TEST_REST_URL=http://127.0.0.1:${PORT}"
    echo "export BM_TEST_REST_USER=$USER_NAME"
    printf "export BM_TEST_REST_PASSWORD=%q\n" "$PASSWORD"
    ;;
  *) echo "usage: $0 start|stop|env" >&2; exit 2 ;;
esac
