#!/usr/bin/env bash
# Fresh-deployment smoke test of a release image (PLAN.md §14, M6 gate).
#
#   scripts/deploy-smoke.sh <image>
#
# Deploys examples/compose.yaml from scratch in a temporary directory, then through the
# public API only: creates and initializes a repository, protects a source, backs it up,
# restores the snapshot and compares checksums; checks the container health check, the
# `health` subcommand, detailed health, /metrics auth, a real Prometheus scrape using
# examples/prometheus.yml and examples/alerts.yml, graceful SIGTERM and restart persistence.
#
# Needs docker (or podman) with compose v2, curl, jq and sha256sum.
# Environment: COMPOSE (default "docker compose"), ENGINE (default "docker"),
# BACKUP_MANAGER_UID/GID (default: the current user; use 0 with rootless podman),
# PROMETHEUS_IMAGE, KEEP=1 to leave the deployment running for inspection.
set -euo pipefail

image=${1:?usage: deploy-smoke.sh <image>}
repo_root=$(cd "$(dirname "$0")/.." && pwd)
ENGINE=${ENGINE:-docker}
read -r -a compose_cmd <<<"${COMPOSE:-docker compose}"
PROMETHEUS_IMAGE=${PROMETHEUS_IMAGE:-docker.io/prom/prometheus:v3.5.0}
export BACKUP_MANAGER_IMAGE=$image
export BACKUP_MANAGER_UID=${BACKUP_MANAGER_UID:-$(id -u)}
export BACKUP_MANAGER_GID=${BACKUP_MANAGER_GID:-$(id -g)}
export BACKUP_MANAGER_PORT=${BACKUP_MANAGER_PORT:-18080}
export PROMETHEUS_IMAGE

work=$(mktemp -d)
project=bm-smoke-$$
compose() { "${compose_cmd[@]}" -p "$project" --project-directory "$work" \
  -f "$work/compose.yaml" -f "$work/compose.smoke.yaml" "$@"; }
step() { printf '\n== %s\n' "$*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
cleanup() {
  local rc=$?
  if [[ $rc -ne 0 ]]; then
    compose ps -a || true
    compose logs --no-color --tail 80 || true
  fi
  if [[ ${KEEP:-0} == 1 ]]; then
    echo "kept: $work (project $project)"
  else
    compose down -v --remove-orphans >/dev/null 2>&1 || true
    # Files written by the container may belong to another uid (rootless podman).
    "$ENGINE" run --rm -v "$work:/w" --entrypoint /bin/rm docker.io/library/busybox:1.37 \
      -rf /w/state /w/restore /w/repositories >/dev/null 2>&1 || true
    rm -rf "$work"
  fi
  exit $rc
}
trap cleanup EXIT

step "fresh deployment of $image in $work"
cp "$repo_root/examples/compose.yaml" "$work/compose.yaml"
mkdir -p "$work"/{state,restore,repositories,secrets,prometheus}
mkdir -p "$work/sources/data/docs/nested" "$work/sources/data/empty-dir"
admin_pw=$(head -c 18 /dev/urandom | base64)
printf '%s\n' "$admin_pw" >"$work/secrets/admin_password"
head -c 24 /dev/urandom | base64 >"$work/secrets/repository_password"
# Prometheus runs as another user and must read the admin password too.
chmod 0644 "$work"/secrets/*
head -c 3000000 /dev/urandom >"$work/sources/data/docs/big.bin"
echo "hello from the smoke test" >"$work/sources/data/docs/hello.txt"
printf 'caf\xc3\xa9\n' >"$work/sources/data/docs/nested/café.txt"
ln -s docs/hello.txt "$work/sources/data/link"

sed -e 's|127.0.0.1:8080|backup-manager:8080|' -e 's|scrape_interval: 60s|scrape_interval: 5s|' \
  -e 's|/etc/prometheus/secrets/backup_manager_admin|/run/secrets/admin_password|' \
  "$repo_root/examples/prometheus.yml" >"$work/prometheus/prometheus.yml"
cp "$repo_root/examples/alerts.yml" "$work/prometheus/alerts.yml"
chmod -R a+rX "$work/prometheus" "$work/sources"
chmod 0640 "$work/sources/data/docs/hello.txt"   # restored modes are compared below

cat >"$work/compose.smoke.yaml" <<'EOF'
services:
  backup-manager:
    volumes: !override
      - ./sources/data:/sources/data:ro
      - ./state:/state
      - ./restore:/restore
      - ./repositories:/repositories
  prometheus:
    image: ${PROMETHEUS_IMAGE}
    depends_on: [backup-manager]
    secrets: [admin_password]
    volumes:
      - ./prometheus:/etc/prometheus:ro
    command: ["--config.file=/etc/prometheus/prometheus.yml"]
EOF

compose up -d --wait --wait-timeout 120 backup-manager
base=http://127.0.0.1:$BACKUP_MANAGER_PORT
echo "container health: $(compose ps --format '{{.Health}}' backup-manager)"

api() {
  local method=$1 path=$2
  shift 2
  curl -fsS -u "admin:$admin_pw" -X "$method" -H 'X-Requested-By: deploy-smoke' \
    -H 'Content-Type: application/json' "$base$path" "$@"
}
wait_done() { # path -> final JSON
  local v state
  for _ in $(seq 1 600); do
    v=$(api GET "$1")
    state=$(jq -r .state <<<"$v")
    case $state in queued | waiting | running | cancelling) sleep 0.5 ;; *) echo "$v"; return ;; esac
  done
  fail "$1 did not finish"
}

step "authentication"
code=$(curl -s -o /dev/null -w '%{http_code}' "$base/api/v1/info")
[[ $code == 401 ]] || fail "unauthenticated API returned $code"
code=$(curl -s -o /dev/null -w '%{http_code}' "$base/metrics")
[[ $code == 401 ]] || fail "unauthenticated /metrics returned $code"
api GET /api/v1/info | jq -c '{version, auth_mode, restore_root}'

step "create and initialize a repository"
repo=$(api POST /api/v1/repositories -d '{"name":"Local","backend":"local",
  "location":"/repositories/local","password":{"file":"/run/secrets/repository_password"}}' |
  jq -r .id)
op=$(api POST "/api/v1/repositories/$repo/init" -d '{}' | jq -r .id)
[[ $(wait_done "/api/v1/operations/$op" | jq -r .state) == succeeded ]] || fail "init failed"

step "protect a source and back it up"
src=$(api POST /api/v1/sources -d "{\"name\":\"Data\",\"paths\":[\"/sources/data\"],
  \"cron\":\"0 3 * * *\",\"destinations\":[{\"repository_id\":\"$repo\",\"retention\":{\"daily\":7}}]}" |
  jq -r .id)
run=$(api POST "/api/v1/sources/$src/runs" -d '{}' | jq -r .run.id)
result=$(wait_done "/api/v1/runs/$run")
jq -c '{state, destinations: [.destinations[] | {state, snapshot_id}]}' <<<"$result"
[[ $(jq -r .state <<<"$result") == succeeded ]] || fail "backup run did not succeed"
snapshot=$(jq -r '.destinations[0].snapshot_id' <<<"$result")

step "restore and compare checksums"
api POST "/api/v1/repositories/$repo/snapshots/$snapshot/restore/preview" \
  -d '{"target":"smoke"}' | jq -c '{can_restore, files, bytes}'
op=$(api POST "/api/v1/repositories/$repo/snapshots/$snapshot/restore" -d '{"target":"smoke"}' |
  jq -r .id)
[[ $(wait_done "/api/v1/operations/$op" | jq -r .state) == succeeded ]] || fail "restore failed"
manifest() { (cd "$1" && find . -type f -exec sha256sum {} + | sort -k2; find . -type l -printf '%p -> %l\n' | sort); }
diff <(manifest "$work/sources/data") <(manifest "$work/restore/smoke/sources/data") ||
  fail "restored files differ"
modes() { (cd "$1" && find . -printf '%p %m %y\n' | sort); }
diff <(modes "$work/sources/data") <(modes "$work/restore/smoke/sources/data") ||
  fail "modes or file types differ"
echo "restored files match ($(manifest "$work/sources/data" | wc -l) entries)"

step "single-file download"
api GET "/api/v1/repositories/$repo/snapshots/$snapshot/file?path=/sources/data/docs/big.bin" \
  -o "$work/download.bin"
cmp "$work/download.bin" "$work/sources/data/docs/big.bin" || fail "download differs"
echo "download matches"

step "health"
compose exec -T backup-manager backup-manager health
# 200 when healthy, 503 otherwise (a never-checked repository may degrade the global status).
health=$(curl -sS -u "admin:$admin_pw" "$base/api/v1/health")
jq -c '{status, sources: [.sources[] | .status], repositories: [.repositories[] | .status]}' <<<"$health"
[[ $(jq -r '.sources[0].status' <<<"$health") == healthy ]] || fail "source not healthy"

step "Prometheus scrape (examples/prometheus.yml, examples/alerts.yml)"
metrics=$(api GET /metrics)
grep -q '^backup_manager_last_backup_success_timestamp_seconds{' <<<"$metrics" ||
  fail "backup success metric missing"
compose up -d prometheus
prom() { compose exec -T prometheus wget -qO- "http://127.0.0.1:9090/api/v1/$1"; }
for _ in $(seq 1 60); do
  up=$(prom 'query?query=up%7Bjob%3D%22backup-manager%22%7D' 2>/dev/null |
    jq -r '.data.result[0].value[1] // empty' || true)
  [[ $up == 1 ]] && break
  sleep 1
done
[[ ${up:-} == 1 ]] || fail "Prometheus could not scrape backup-manager"
prom 'query?query=backup_manager_destination_healthy' | jq -c '[.data.result[] | .value[1]]'
rules=$(prom rules | jq '[.data.groups[].rules[]] | length')
[[ $rules -gt 0 ]] || fail "alert rules not loaded"
echo "Prometheus: target up, $rules alert rules loaded"

step "graceful stop and restart"
compose stop backup-manager
cid=$(compose ps -a -q backup-manager)
exit_code=$("$ENGINE" inspect -f '{{.State.ExitCode}}' "$cid")
[[ $exit_code == 0 ]] || fail "SIGTERM exit code $exit_code"
compose up -d --wait --wait-timeout 120 backup-manager
count=$(api GET "/api/v1/sources/$src/snapshots" | jq '[.repositories[].snapshots[]] | length')
[[ $count -ge 1 ]] || fail "snapshot not listed after restart"
[[ $(api GET "/api/v1/runs/$run" | jq -r .state) == succeeded ]] || fail "run state lost"
echo "state survived the restart ($count snapshot(s))"

step "PASS: fresh deployment backs up, restores, reports health and is scraped"
