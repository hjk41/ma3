#!/usr/bin/env bash
# ma3 v2 deployment driver.
#
# Usage: ./deploy/rust/deploy.sh <config.env> [deploy|rollback|status|migrate-from-legacy-unit]
#
# The config file is host-owned and provides:
#   REMOTE_HOST, REMOTE_USER, REMOTE_DIR, ALLOWED_HOSTS
#   optional: SSH_KEY, PORT_A/PORT_B (or BLUE_GREEN_PORT_A/B),
#             CADDY_UPSTREAM_FILE, CADDY_RELOAD_CMD, MA3_ENV_FILE,
#             SERVICE_VERSION / MA3_SERVICE_VERSION, HEALTH_TIMEOUT_SEC,
#             DRAIN_SEC, RELEASES_DIR, SMOKE_CMD, PUBLIC_SMOKE_CMD,
#             ARTIFACT_SOURCE (upload|github), GITHUB_REPO, GITHUB_TOKEN_FILE.
#
# Binary source:
#   ARTIFACT_SOURCE=upload (default)  build locally (or MA3_RUST_BINARY), zstd it,
#                                     upload ~7 MB instead of ~35 MB, verify sha256.
#   ARTIFACT_SOURCE=github            the host downloads the `build-<sha12>`
#                                     prerelease asset published by
#                                     .github/workflows/release.yml for the local
#                                     HEAD (must be pushed and green). The host
#                                     reads a read-only token from GITHUB_TOKEN_FILE
#                                     (default $REMOTE_DIR/github-release-token).
#
# A v2 release is an immutable directory containing bin/ma3 and runtime.env
# (`source $MA3_ENV_FILE` + MA3_GIT_COMMIT). Both blue/green slots run as
# systemd template instances ma3@<port>.service. This driver installs the
# template + run-slot.sh, runs `ma3 migrate` before the switch, then calls
# bluegreen.sh deploy with RELEASE_DIR/RELEASE_ID.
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

PORT_A="${PORT_A:-${BLUE_GREEN_PORT_A:-8000}}"
PORT_B="${PORT_B:-${BLUE_GREEN_PORT_B:-8001}}"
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
  add_env SMOKE_CMD "${SMOKE_CMD:-}"
  add_env PUBLIC_SMOKE_CMD "${PUBLIC_SMOKE_CMD:-}"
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

if [[ "$ACTION" == "rollback" || "$ACTION" == "status" || "$ACTION" == "migrate-from-legacy-unit" ]]; then
  if ! ssh_run "test -x $(printf '%q' "$REMOTE_DIR/bin/bluegreen.sh")"; then
    echo "remote bluegreen helper missing; run a v2 deploy first" >&2
    exit 2
  fi
  run_remote_bluegreen "$ACTION"
  exit $?
fi

[[ "$ACTION" == "deploy" ]] || {
  echo "usage: $0 <config.env> [deploy|rollback|status|migrate-from-legacy-unit]" >&2
  exit 2
}

fail() {
  echo "deploy: $*" >&2
  exit 1
}

ARTIFACT_SOURCE="${ARTIFACT_SOURCE:-upload}"
GITHUB_REPO="${GITHUB_REPO:-hjk41/ma3}"
GITHUB_TOKEN_FILE="${GITHUB_TOKEN_FILE:-$REMOTE_DIR/github-release-token}"

ssh_run "mkdir -p $(printf '%q' "$REMOTE_DIR/bin") $(printf '%q' "$REMOTE_DIR/data") $(printf '%q' "$REMOTE_DIR/logs") $(printf '%q' "$REMOTE_DIR/releases")"

if [[ "$ARTIFACT_SOURCE" == "github" ]]; then
  COMMIT="$(git -C "$REPO_DIR" rev-parse HEAD)"
  git -C "$REPO_DIR" fetch -q origin main
  git -C "$REPO_DIR" merge-base --is-ancestor "$COMMIT" origin/main ||
    fail "HEAD $COMMIT is not on origin/main; push it first"
  TAG="build-${COMMIT:0:12}"
  echo "waiting for GitHub release $TAG (CI + release workflow)"
  for _ in $(seq 1 90); do
    gh release view "$TAG" -R "$GITHUB_REPO" --json assets >/dev/null 2>&1 && break
    sleep 20
  done
  ASSETS="$(gh release view "$TAG" -R "$GITHUB_REPO" --json assets -q '.assets[] | [.name, .apiUrl] | @tsv')" ||
    fail "release $TAG not found; check the ci/release workflows"
  ZST_URL="$(awk -F'\t' '$1=="ma3-linux-x86_64.zst"{print $2}' <<<"$ASSETS")"
  SHA_URL="$(awk -F'\t' '$1=="ma3.sha256"{print $2}' <<<"$ASSETS")"
  [[ -n "$ZST_URL" && -n "$SHA_URL" ]] || fail "release $TAG is missing assets"
  SHA="$(gh api -H 'Accept: application/octet-stream' "${SHA_URL#https://api.github.com/}" | tr -d '[:space:]')"
  [[ "$SHA" =~ ^[0-9a-f]{64}$ ]] || fail "bad sha256 asset in $TAG"
  RELEASE_ID="${DEPLOY_GIT_COMMIT:-${COMMIT:0:12}}"
  RELEASE_DIR="$REMOTE_DIR/releases/$SHA"
  echo "release: $RELEASE_ID ($SHA) from GitHub $TAG"
  # The host downloads from GitHub itself; the token never leaves the host.
  ssh_run "set -euo pipefail; d=$(printf '%q' "$RELEASE_DIR"); mkdir -p \$d/bin; tmp=\$(mktemp); \
    curl -fsSL --retry 3 -H \"Authorization: Bearer \$(cat $(printf '%q' "$GITHUB_TOKEN_FILE"))\" \
      -H 'Accept: application/octet-stream' $(printf '%q' "$ZST_URL") -o \$tmp; \
    zstd -q -d -f \$tmp -o \$d/bin/ma3.new; rm -f \$tmp; \
    [ \"\$(sha256sum \$d/bin/ma3.new | cut -d' ' -f1)\" = $SHA ] || { echo 'sha256 mismatch' >&2; rm -f \$d/bin/ma3.new; exit 1; }; \
    mv \$d/bin/ma3.new \$d/bin/ma3"
else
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

  # Upload zstd-compressed (~5x smaller) and verify the hash on the host.
  ZST="$(mktemp -t ma3-zst.XXXXXX)"
  zstd -q -19 -T0 -f "$MA3_RUST_BINARY" -o "$ZST"
  echo "upload:  $(wc -c <"$ZST" | tr -d ' ') bytes (zstd)"
  ssh_run "mkdir -p $(printf '%q' "$RELEASE_DIR/bin")"
  scp_put "$ZST" "$RELEASE_DIR/bin/ma3.zst"
  rm -f "$ZST"
  ssh_run "set -e; d=$(printf '%q' "$RELEASE_DIR/bin"); zstd -q -d -f \$d/ma3.zst -o \$d/ma3.new; rm -f \$d/ma3.zst; \
    [ \"\$(sha256sum \$d/ma3.new | cut -d' ' -f1)\" = $SHA ] || { echo 'sha256 mismatch' >&2; rm -f \$d/ma3.new; exit 1; }; \
    mv \$d/ma3.new \$d/ma3"
fi

rsync -az -e "ssh -i $SSH_KEY" \
  "$SCRIPT_DIR/bluegreen.sh" "$SCRIPT_DIR/run-slot.sh" \
  "$REMOTE_USER@$REMOTE_HOST:$REMOTE_DIR/bin/"
scp_put "$SCRIPT_DIR/ma3@.service" "$REMOTE_DIR/bin/ma3@.service"

ssh_run "chmod 0755 $(printf '%q' "$RELEASE_DIR/bin/ma3") $(printf '%q' "$REMOTE_DIR/bin/bluegreen.sh") $(printf '%q' "$REMOTE_DIR/bin/run-slot.sh") && chmod 0644 $(printf '%q' "$REMOTE_DIR/bin/ma3@.service") && install -m 0644 $(printf '%q' "$REMOTE_DIR/bin/ma3@.service") /etc/systemd/system/ma3@.service && systemctl daemon-reload"

# Each release is self-contained: runtime.env sources the host-owned env file
# and records the commit in the immutable release directory.
ssh_run "printf 'source %s\nMA3_GIT_COMMIT=%s\n' $(printf '%q' "$MA3_ENV_FILE") $(printf '%q' "$RELEASE_ID") > $(printf '%q' "$RELEASE_DIR/runtime.env") && chmod 0644 $(printf '%q' "$RELEASE_DIR/runtime.env") && printf '%s\n' $(printf '%q' "$RELEASE_ID") > $(printf '%q' "$RELEASE_DIR/.release")"

# Migrate before touching the live slot. Any failure aborts the deploy.
MIGRATE_CMD="set -a; . $(printf '%q' "$MA3_ENV_FILE"); set +a; $(printf '%q' "$RELEASE_DIR/bin/ma3") migrate"
echo "running ma3 migrate on $REMOTE_HOST (env: $MA3_ENV_FILE)"
if ! ssh_run "bash -lc $(printf '%q' "$MIGRATE_CMD")"; then
  fail "remote ma3 migrate failed; live release was not switched"
fi

add_env RELEASE_DIR "$RELEASE_DIR"
add_env RELEASE_ID "$RELEASE_ID"
run_remote_bluegreen deploy
