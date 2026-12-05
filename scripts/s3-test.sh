#!/usr/bin/env bash
# Disposable S3-compatible service (VersityGW, POSIX backend) for integration tests.
# MinIO no longer publishes public container images, so we use VersityGW.
# Usage: scripts/s3-test.sh start|stop|env
set -euo pipefail
ENGINE=${CONTAINER_ENGINE:-$(command -v podman || command -v docker)}
NAME=bm-test-s3
PORT=${BM_S3_PORT:-17070}
IMAGE=${BM_S3_IMAGE:-docker.io/versity/versitygw:v1.11.0}
KEY=bmtestaccess
SECRET=bmtestsecret
case "${1:-}" in
  start)
    "$ENGINE" rm -f "$NAME" >/dev/null 2>&1 || true
    "$ENGINE" run -d --rm --name "$NAME" -p "127.0.0.1:${PORT}:7070" \
      -e ROOT_ACCESS_KEY="$KEY" -e ROOT_SECRET_KEY="$SECRET" \
      --entrypoint sh "$IMAGE" -c 'mkdir -p /data/bm-test && exec versitygw posix /data' >/dev/null
    for _ in $(seq 1 60); do
      curl -sS -o /dev/null "http://127.0.0.1:${PORT}/" 2>/dev/null && break
      sleep 0.5
    done
    echo "S3 test service on 127.0.0.1:${PORT} (bucket bm-test). Run: eval \"\$($0 env)\""
    ;;
  stop) "$ENGINE" rm -f "$NAME" >/dev/null ;;
  env)
    echo "export BM_TEST_S3_ENDPOINT=http://127.0.0.1:${PORT}"
    echo "export BM_TEST_S3_BUCKET=bm-test"
    echo "export BM_TEST_S3_ACCESS_KEY=$KEY"
    echo "export BM_TEST_S3_SECRET_KEY=$SECRET"
    ;;
  *) echo "usage: $0 start|stop|env" >&2; exit 2 ;;
esac
