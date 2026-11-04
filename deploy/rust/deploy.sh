#!/usr/bin/env bash
# ma3 v2 deployment driver.
#
# Usage: ./deploy/rust/deploy.sh <config.env> [deploy|rollback|status]
#
# The config file is host-owned and provides:
#   REMOTE_HOST, REMOTE_USER, REMOTE_DIR, ALLOWED_HOSTS
#   optional: SSH_KEY, PORT_A/PORT_B, CADDY_UPSTREAM_FILE, CADDY_RELOAD_CMD,
#             MA3_ENV_FILE, SERVICE_VERSION / MA3_SERVICE_VERSION,
#             HEALTH_TIMEOUT_SEC, DRAIN_SEC, RELEASES_DIR and *SMOKE_CMD gates.
#
# A v2 release contains only the immutable binary (static web assets are
# embedded in it). `ma3 migrate` runs remotely with the env file before the
# blue/green switch; a failed migration aborts the deploy.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"
CONFIG="${1:-${DEPLOY_CONFIG:-}}"
ACTION="${2:-deploy}"
[[ -n "$CONFIG" && -f "$CONFIG" ]] || {
  echo "config not found: ${CONFIG:-<empty>}" >&2
  exit 2
}
# shellcheck disable=SC1090
set -a; source "$CONFIG"; set +a

: "${REMOTE_HOST:?}"
: "${REMOTE_USER:?}"
: "${REMOTE_DIR:?}"
: "${ALLOWED_HOSTS:?}"

PORT_A="${PORT_A:-8000}"
PORT_B="${PORT_B:-8001}"
SERVICE_VERSION="${SERVICE_VERSION:-${MA3_SERVICE_VERSION:-}}"
MA3_ENV_FILE="${MA3_ENV_FILE:-$REMOTE_DIR/ma3-v2.env}"
SSH_KEY="${SSH_KEY:-$HOME/.ssh/id_rsa}"

guard=0
# ALLOWED_HOSTS is intentionally word-split.
# shellcheck disable=SC2086
for host in $ALLOWED_HOSTS; do
  [[ "$REMOTE_HOST" == "$host" ]] && guard=1
done
[[ "$guard" -eq 1 ]] || {
  echo "REFUSING host $REMOTE_HOST (not in ALLOWED_HOSTS)" >&2
  exit 2
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

ssh_run() {
  ssh -i "$SSH_KEY" -o ConnectTimeout=15 "$REMOTE_USER@$REMOTE_HOST" "$@"
}

scp_put() {
  scp -q -i "$SSH_KEY" "$1" "$REMOTE_USER@$REMOTE_HOST:$2"
}

REMOTE_ENV=""
add_env() {
  REMOTE_ENV="${REMOTE_ENV}$(printf '%q=%q' "$1" "$2") "
}

add_common_env() {
  add_env RUN_DIR "$REMOTE_DIR"
  add_env PORT_A "$PORT_A"
  add_env PORT_B "$PORT_B"
  add_env MA3_ENV_FILE "$MA3_ENV_FILE"
  add_env CADDY_UPSTREAM_FILE "${CADDY_UPSTREAM_FILE:-}"
  add_env CADDY_RELOAD_CMD "${CADDY_RELOAD_CMD:-}"
  add_env SERVICE_VERSION "$SERVICE_VERSION"
  add_env MA3_SERVICE_VERSION "${MA3_SERVICE_VERSION:-}"
  add_env HEALTH_TIMEOUT_SEC "${HEALTH_TIMEOUT_SEC:-}"
  add_env DRAIN_SEC "${DRAIN_SEC:-}"
  add_env RELEASES_DIR "${RELEASES_DIR:-}"
  add_env COVERAGE_CHECK_CMD "${COVERAGE_CHECK_CMD:-}"
  add_env MCP_SMOKE_CMD "${MCP_SMOKE_CMD:-}"
  add_env PUBLIC_SMOKE_CMD "${PUBLIC_SMOKE_CMD:-}"
  add_env ROLLBACK_READINESS_CMD "${ROLLBACK_READINESS_CMD:-}"
  add_env ROLLBACK_PUBLIC_SMOKE_CMD "${ROLLBACK_PUBLIC_SMOKE_CMD:-}"
}

run_remote_bluegreen() {
  local action="$1" cmd arg
  shift
  cmd="env ${REMOTE_ENV}$(printf '%q ' "$REMOTE_DIR/bin/bluegreen.sh")$(printf '%q' "$action")"
  for arg in "$@"; do
    cmd="${cmd} $(printf '%q' "$arg")"
  done
  ssh_run "$cmd"
}

add_common_env

if [[ "$ACTION" == "rollback" || "$ACTION" == "status" ]]; then
  if ! ssh_run "test -x $(printf '%q' "$REMOTE_DIR/bin/bluegreen.sh")"; then
    echo "remote bluegreen helper missing; run a v2 deploy first" >&2
    exit 2
  fi
  add_env ASSET_DIR "${ASSET_DIR:-}"
  run_remote_bluegreen "$ACTION"
  exit $?
fi

[[ "$ACTION" == "deploy" ]] || {
  echo "usage: $0 <config.env> [deploy|rollback|status]" >&2
  exit 2
}

fail() {
  echo "deploy: $*" >&2
  exit 1
}

# Build (or accept) a Linux x86_64 binary. There is no client bundle.
if [[ -z "${MA3_RUST_BINARY:-}" ]]; then
  echo "building the linux x86_64 binary with deploy/rust/build-linux.sh"
  "$SCRIPT_DIR/build-linux.sh"
  MA3_RUST_BINARY="$REPO_DIR/.tools/linux-build/target-v2/release/ma3"
fi

[[ -x "$MA3_RUST_BINARY" ]] || fail "binary missing or not executable: $MA3_RUST_BINARY"
if ! file "$MA3_RUST_BINARY" | grep -q 'ELF 64-bit.*x86-64'; then
  file "$MA3_RUST_BINARY" >&2 || true
  fail "MA3_RUST_BINARY must be a Linux x86_64 ELF binary"
fi

SHA="$(sha256_of "$MA3_RUST_BINARY")"
RELEASE_ID="${DEPLOY_GIT_COMMIT:-$SHA}"
RELEASE_DIR="$REMOTE_DIR/releases/$SHA"

echo "release: $RELEASE_ID ($SHA)"
echo "binary:  $MA3_RUST_BINARY"

ssh_run "mkdir -p $(printf '%q' "$RELEASE_DIR/bin") $(printf '%q' "$REMOTE_DIR/bin") $(printf '%q' "$REMOTE_DIR/data") $(printf '%q' "$REMOTE_DIR/logs")"
scp_put "$MA3_RUST_BINARY" "$RELEASE_DIR/bin/ma3"

rsync -az -e "ssh -i $SSH_KEY" \
  "$SCRIPT_DIR/bluegreen.sh" "$SCRIPT_DIR/run-active.sh" \
  "$REMOTE_USER@$REMOTE_HOST:$REMOTE_DIR/bin/"
scp_put "$SCRIPT_DIR/ma3-active.service" "$REMOTE_DIR/bin/ma3-active.service"

ssh_run "chmod 0755 $(printf '%q' "$RELEASE_DIR/bin/ma3") $(printf '%q' "$REMOTE_DIR/bin/bluegreen.sh") $(printf '%q' "$REMOTE_DIR/bin/run-active.sh") && chmod 0644 $(printf '%q' "$REMOTE_DIR/bin/ma3-active.service") && printf '%s\n' $(printf '%q' "$RELEASE_ID") > $(printf '%q' "$RELEASE_DIR/.release")"

# Migrate before touching the live slot. Any failure aborts the deploy.
MIGRATE_CMD="set -a; . $(printf '%q' "$MA3_ENV_FILE"); set +a; $(printf '%q' "$RELEASE_DIR/bin/ma3") migrate"
echo "running ma3 migrate on $REMOTE_HOST (env: $MA3_ENV_FILE)"
if ! ssh_run "bash -lc $(printf '%q' "$MIGRATE_CMD")"; then
  fail "remote ma3 migrate failed; live release was not switched"
fi

add_env BINARY "$RELEASE_DIR/bin/ma3"
add_env RELEASE_ID "$RELEASE_ID"
add_env ASSET_DIR "$RELEASE_DIR"
run_remote_bluegreen deploy
