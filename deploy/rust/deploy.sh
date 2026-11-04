#!/usr/bin/env bash
# Rust-first deployment driver. Never runs the Python application.
# Packages immutable releases/<sha>/{bin/ma3,code/client,code/rust/dist}.
# Usage: ./deploy/rust/deploy.sh <config.env> [deploy|rollback|status]
# Config keys are the existing deploy env names plus:
#   RUST_TARGET (optional cross target), SERVICE_VERSION (semver),
#   PORT_A/PORT_B, CADDY_UPSTREAM_FILE, CADDY_RELOAD_CMD
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"
CONFIG="${1:-${DEPLOY_CONFIG:-}}"; ACTION="${2:-deploy}"
[[ -f "$CONFIG" ]] || { echo "config not found: $CONFIG" >&2; exit 2; }
set -a; source "$CONFIG"; set +a
: "${REMOTE_HOST:?}"; : "${REMOTE_USER:?}"; : "${REMOTE_DIR:?}"
: "${ALLOWED_HOSTS:?}"
PORT_A="${PORT_A:-8000}"; PORT_B="${PORT_B:-8001}"
SERVICE_VERSION="${SERVICE_VERSION:-${MA3_SERVICE_VERSION:-}}"
MA3_ENV_FILE="${MA3_ENV_FILE:-$REMOTE_DIR/ma3-rust.env}"
SSH_KEY="${SSH_KEY:-$HOME/.ssh/id_rsa}"; SSH="ssh -i $SSH_KEY -o ConnectTimeout=15"
guard=0; for h in $ALLOWED_HOSTS; do [[ "$REMOTE_HOST" == "$h" ]] && guard=1; done
[[ "$guard" -eq 1 ]] || { echo "REFUSING host $REMOTE_HOST" >&2; exit 2; }

REMOTE_ENV=""
add_env() {
  local assignment
  assignment="$(printf '%q=%q' "$1" "$2")"
  REMOTE_ENV="${REMOTE_ENV}${assignment} "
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
  local action="$1" cmd
  shift
  cmd="env ${REMOTE_ENV}$(printf '%q ' "$REMOTE_DIR/bin/bluegreen.sh")$(printf '%q' "$action")"
  local arg
  for arg in "$@"; do cmd="${cmd} $(printf '%q' "$arg")"; done
  $SSH "$REMOTE_USER@$REMOTE_HOST" "$cmd"
}

add_common_env
if [[ "$ACTION" == "rollback" || "$ACTION" == "status" ]]; then
  if ! $SSH "$REMOTE_USER@$REMOTE_HOST" "test -x $(printf '%q' "$REMOTE_DIR/bin/bluegreen.sh")"; then
    echo "remote bluegreen helper missing; run a Rust deploy first" >&2
    exit 2
  fi
  add_env ASSET_DIR "${ASSET_DIR:-}"
  run_remote_bluegreen "$ACTION"
  exit $?
fi

fail() { echo "deploy: $*" >&2; exit 1; }

CLIENT_SOURCE_DIR="$REPO_DIR/code/client"
DIST_DIR="${MA3_RUST_DIST_DIR:-$REPO_DIR/code/rust/dist}"
if [[ "$DIST_DIR" != /* ]]; then
  DIST_DIR="$REPO_DIR/$DIST_DIR"
fi
[[ -d "$CLIENT_SOURCE_DIR" ]] || fail "client bundle source not found: $CLIENT_SOURCE_DIR"
for rel in \
  agent-onboarding.md connect.md \
  templates/ma3-agent-policy.mdc templates/ma3-client.env.example \
  skills/ma3/SKILL.md scripts/sync_ma3_client.sh scripts/sync_ma3_client.py \
  lib/ma3_sync_core.py
do
  [[ -f "$CLIENT_SOURCE_DIR/$rel" ]] || fail "client bundle source missing: $CLIENT_SOURCE_DIR/$rel"
done
[[ -d "$DIST_DIR" ]] || fail "Rust client artifact dir not found: $DIST_DIR (run deploy/rust/build-artifacts.sh)"
DIST_DIR="$(cd "$DIST_DIR" 2>/dev/null && pwd -P)" || fail "cannot resolve Rust client artifact dir: $DIST_DIR"
client_targets=()
for artifact_dir in "$DIST_DIR"/*/; do
  [[ -d "$artifact_dir" ]] || continue
  target_name="$(basename "${artifact_dir%/}")"
  [[ "$target_name" == .* ]] && continue
  artifact="${artifact_dir%/}/ma3"
  if [[ -f "$artifact" && -s "$artifact" && -x "$artifact" ]]; then
    client_targets+=("$target_name")
  fi
done
[[ ${#client_targets[@]} -gt 0 ]] || fail "no real Rust client artifacts (<target>/ma3) in $DIST_DIR; refusing to publish an empty bootstrap"
printf 'client bundle: %s\n' "$CLIENT_SOURCE_DIR"
printf 'rust client targets: %s\n' "${client_targets[*]}"

# Build the immutable Rust release locally (or use MA3_RUST_BINARY).
if [[ -z "${MA3_RUST_BINARY:-}" ]]; then
  target_args=(); [[ -n "${RUST_TARGET:-}" ]] && target_args=(--target "$RUST_TARGET")
  (cd "$REPO_DIR" && cargo build --release -p ma3 --bin ma3 "${target_args[@]}")
  if [[ -n "${RUST_TARGET:-}" ]]; then MA3_RUST_BINARY="$REPO_DIR/target/$RUST_TARGET/release/ma3"; else MA3_RUST_BINARY="$REPO_DIR/target/release/ma3"; fi
fi
[[ -x "$MA3_RUST_BINARY" ]] || { echo "binary missing: $MA3_RUST_BINARY" >&2; exit 1; }
SHA="$(shasum -a 256 "$MA3_RUST_BINARY" | awk '{print $1}')"
RELEASE_ID="${DEPLOY_GIT_COMMIT:-$(git -C "$REPO_DIR" rev-parse --short HEAD 2>/dev/null || echo "$SHA")}"
RELEASE_DIR="$REMOTE_DIR/releases/$SHA"
$SSH "$REMOTE_USER@$REMOTE_HOST" "mkdir -p '$RELEASE_DIR/bin' '$RELEASE_DIR/code/client' '$RELEASE_DIR/code/rust/dist' '$REMOTE_DIR/bin' '$REMOTE_DIR/data' '$REMOTE_DIR/logs'"
scp -q -i "$SSH_KEY" "$MA3_RUST_BINARY" "$REMOTE_USER@$REMOTE_HOST:$RELEASE_DIR/bin/ma3"
rsync -az -e "ssh -i $SSH_KEY" --delete --copy-links "$CLIENT_SOURCE_DIR/" "$REMOTE_USER@$REMOTE_HOST:$RELEASE_DIR/code/client/"
rsync -az -e "ssh -i $SSH_KEY" --delete --copy-links "$DIST_DIR/" "$REMOTE_USER@$REMOTE_HOST:$RELEASE_DIR/code/rust/dist/"
rsync -az -e "ssh -i $SSH_KEY" "$SCRIPT_DIR/bluegreen.sh" "$SCRIPT_DIR/run-active.sh" \
  "$SCRIPT_DIR/legacy-python-bridge.sh" "$REMOTE_USER@$REMOTE_HOST:$REMOTE_DIR/bin/"
scp -q -i "$SSH_KEY" "$SCRIPT_DIR/ma3-active.service" "$REMOTE_USER@$REMOTE_HOST:$REMOTE_DIR/bin/ma3-active.service"
$SSH "$REMOTE_USER@$REMOTE_HOST" "chmod 0755 '$RELEASE_DIR/bin/ma3' '$REMOTE_DIR/bin/bluegreen.sh' '$REMOTE_DIR/bin/run-active.sh' '$REMOTE_DIR/bin/legacy-python-bridge.sh' && chmod 0644 '$REMOTE_DIR/bin/ma3-active.service' && printf '%s\n' '$RELEASE_ID' > '$RELEASE_DIR/.release'"
add_env BINARY "$RELEASE_DIR/bin/ma3"
add_env RELEASE_ID "$RELEASE_ID"
add_env ASSET_DIR "$RELEASE_DIR"
run_remote_bluegreen deploy
