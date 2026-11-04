#!/usr/bin/env bash
# Explicit, opt-in bridge back to a preserved pre-Rust release. Plan by default.
# This helper runs on the host only when root invokes it; it never SSHes anywhere
# and never mutates Rust active_/previous_ release state.
#
# Required:
#   RUN_DIR                    shared runtime root
#   LEGACY_RELEASE_DIR         preserved immutable pre-Rust release directory
#   LEGACY_START_CMD           foreground start command (run with cwd=release dir)
# Optional:
#   LEGACY_ENV_FILE            preserved release env file
#   LEGACY_PORT                default PORT_A or 8000
#   LEGACY_HEALTH_URL          default http://127.0.0.1:$LEGACY_PORT/healthz
#   CADDY_UPSTREAM_FILE        required for `start`; same safe config as deploy
#   CADDY_RELOAD_CMD           reload command for that upstream file
#   HEALTH_TIMEOUT_SEC         default 90
#
# `start` also requires LEGACY_PYTHON_CONFIRM=YES. On success it writes
# $RUN_DIR/data/bluegreen/legacy_bridge_active, which makes bluegreen.sh refuse
# automatic deploy/rollback until root intentionally reconciles and removes it.
set -euo pipefail

RUN_DIR="${RUN_DIR:?set RUN_DIR}"
STATE_DIR="$RUN_DIR/data/bluegreen"
LEGACY_RELEASE_DIR="${LEGACY_RELEASE_DIR:?set LEGACY_RELEASE_DIR}"
LEGACY_START_CMD="${LEGACY_START_CMD:?set LEGACY_START_CMD}"
LEGACY_ENV_FILE="${LEGACY_ENV_FILE:-}"
LEGACY_PORT="${LEGACY_PORT:-${PORT_A:-8000}}"
LEGACY_HEALTH_URL="${LEGACY_HEALTH_URL:-http://127.0.0.1:$LEGACY_PORT/healthz}"
HEALTH_TIMEOUT_SEC="${HEALTH_TIMEOUT_SEC:-90}"
CADDY_UPSTREAM_FILE="${CADDY_UPSTREAM_FILE:-}"
CADDY_RELOAD_CMD="${CADDY_RELOAD_CMD:-caddy reload --config /etc/caddy/Caddyfile}"
ACTION="${1:-plan}"
mkdir -p "$STATE_DIR" "$RUN_DIR/logs"

state_value() {
  local name="$1"
  [[ -s "$STATE_DIR/$name" ]] && cat "$STATE_DIR/$name" || true
}

write_bridge_state() {
  printf '%s\n' "python" > "$STATE_DIR/legacy_bridge_active" || return 1
  printf '%s\n' "$LEGACY_RELEASE_DIR" > "$STATE_DIR/legacy_bridge_release_dir" || return 1
  printf '%s\n' "$LEGACY_PORT" > "$STATE_DIR/legacy_bridge_port" || return 1
  printf '%s\n' "$1" > "$STATE_DIR/legacy_bridge_pid" || return 1
  date -u +%Y-%m-%dT%H:%M:%SZ > "$STATE_DIR/legacy_bridge_started_at" || return 1
  return 0
}

clear_bridge_state() {
  rm -f "$STATE_DIR/legacy_bridge_active" \
    "$STATE_DIR/legacy_bridge_release_dir" \
    "$STATE_DIR/legacy_bridge_port" \
    "$STATE_DIR/legacy_bridge_pid" \
    "$STATE_DIR/legacy_bridge_started_at"
}

health() {
  curl -fsS --connect-timeout 2 --max-time 3 "$LEGACY_HEALTH_URL" >/dev/null 2>&1
}

wait_health() {
  local deadline=$((SECONDS + HEALTH_TIMEOUT_SEC))
  while (( SECONDS < deadline )); do
    if health; then return 0; fi
    sleep 1
  done
  return 1
}

switch_upstream() {
  local port="$1" backup="" tmp=""
  backup="$(mktemp "${CADDY_UPSTREAM_FILE}.previous.XXXXXX")" || {
    echo "cannot create upstream backup for $CADDY_UPSTREAM_FILE" >&2
    return 1
  }
  if ! cp "$CADDY_UPSTREAM_FILE" "$backup"; then
    rm -f "$backup"
    echo "cannot back up upstream file: $CADDY_UPSTREAM_FILE" >&2
    return 1
  fi
  tmp="$CADDY_UPSTREAM_FILE.tmp"
  if ! printf 'reverse_proxy 127.0.0.1:%s\n' "$port" > "$tmp"; then
    rm -f "$tmp" "$backup"
    echo "cannot write upstream file: $tmp" >&2
    return 1
  fi
  if ! mv "$tmp" "$CADDY_UPSTREAM_FILE"; then
    rm -f "$tmp" "$backup"
    echo "cannot replace upstream file: $CADDY_UPSTREAM_FILE" >&2
    return 1
  fi
  if [[ -n "${CADDY_RELOAD_CMD:-}" ]]; then
    if ! bash -lc "$CADDY_RELOAD_CMD"; then
      mv "$backup" "$CADDY_UPSTREAM_FILE"
      bash -lc "$CADDY_RELOAD_CMD" || true
      return 1
    fi
  fi
  rm -f "$backup"
  return 0
}

start_legacy() {
  (
    if [[ -n "$LEGACY_ENV_FILE" ]]; then
      [[ -f "$LEGACY_ENV_FILE" ]] || { echo "LEGACY_ENV_FILE not found: $LEGACY_ENV_FILE" >&2; exit 1; }
      # shellcheck disable=SC1090
      set -a
      if ! source "$LEGACY_ENV_FILE"; then
        set +a
        exit 1
      fi
      set +a
    fi
    cd "$LEGACY_RELEASE_DIR" || exit 1
    MA3_LISTEN="127.0.0.1:$LEGACY_PORT" PORT="$LEGACY_PORT" RUN_DIR="$RUN_DIR" \
      nohup bash -c "$LEGACY_START_CMD" >>"$RUN_DIR/logs/legacy-python-$LEGACY_PORT.log" 2>&1 &
    echo $!
  )
}

case "$ACTION" in
  plan)
    [[ -d "$LEGACY_RELEASE_DIR" ]] || { echo "LEGACY_RELEASE_DIR not found: $LEGACY_RELEASE_DIR" >&2; exit 1; }
    if [[ -s "$STATE_DIR/legacy_bridge_active" ]]; then
      echo "warning: a legacy bridge is already recorded" >&2
    fi
    [[ -n "$CADDY_UPSTREAM_FILE" ]] || echo "warning: CADDY_UPSTREAM_FILE is empty; start will refuse" >&2
    printf 'legacy_release_dir=%s\nlegacy_port=%s\nlegacy_health_url=%s\nlegacy_env_file=%s\ncaddy_upstream_file=%s\ncaddy_reload_cmd=%s\nstart_cmd=%s\n' \
      "$LEGACY_RELEASE_DIR" "$LEGACY_PORT" "$LEGACY_HEALTH_URL" "$LEGACY_ENV_FILE" \
      "$CADDY_UPSTREAM_FILE" "$CADDY_RELOAD_CMD" "$LEGACY_START_CMD"
    echo "plan only: set LEGACY_PYTHON_CONFIRM=YES and run '$0 start' to execute"
    ;;
  start)
    [[ "${LEGACY_PYTHON_CONFIRM:-}" == "YES" ]] || {
      echo "refusing to start the legacy bridge without LEGACY_PYTHON_CONFIRM=YES" >&2
      exit 2
    }
    [[ -d "$LEGACY_RELEASE_DIR" ]] || { echo "LEGACY_RELEASE_DIR not found: $LEGACY_RELEASE_DIR" >&2; exit 1; }
    [[ -n "$CADDY_UPSTREAM_FILE" && -f "$CADDY_UPSTREAM_FILE" ]] || {
      echo "CADDY_UPSTREAM_FILE is required for legacy bridge start" >&2
      exit 1
    }
    [[ ! -s "$STATE_DIR/legacy_bridge_active" ]] || {
      echo "a legacy bridge is already recorded; reconcile and remove $STATE_DIR/legacy_bridge_active first" >&2
      exit 1
    }
    pid="$(start_legacy)" || { echo "legacy start command failed" >&2; exit 1; }
    [[ -n "$pid" ]] || { echo "legacy start command produced no pid" >&2; exit 1; }
    if ! wait_health; then
      kill "$pid" 2>/dev/null || true
      echo "legacy release failed health at $LEGACY_HEALTH_URL; upstream untouched" >&2
      exit 1
    fi
    if ! write_bridge_state "$pid"; then
      clear_bridge_state
      kill "$pid" 2>/dev/null || true
      echo "failed to record legacy bridge state; process stopped" >&2
      exit 1
    fi
    if ! switch_upstream "$LEGACY_PORT"; then
      clear_bridge_state
      kill "$pid" 2>/dev/null || true
      echo "legacy upstream switch failed; restored previous upstream" >&2
      exit 1
    fi
    echo "legacy bridge active: release=$LEGACY_RELEASE_DIR port=$LEGACY_PORT pid=$pid"
    echo "Rust bluegreen state was not modified; Rust deploy/rollback is blocked until $STATE_DIR/legacy_bridge_active is intentionally removed."
    ;;
  status)
    if [[ -s "$STATE_DIR/legacy_bridge_active" ]]; then
      printf 'legacy_bridge_active=yes\nlegacy_bridge_release_dir=%s\nlegacy_bridge_port=%s\nlegacy_bridge_pid=%s\nlegacy_bridge_started_at=%s\n' \
        "$(state_value legacy_bridge_release_dir)" "$(state_value legacy_bridge_port)" \
        "$(state_value legacy_bridge_pid)" "$(state_value legacy_bridge_started_at)"
    else
      echo "legacy_bridge_active=no"
    fi
    ;;
  *)
    echo "usage: $0 plan|start|status" >&2
    exit 2
    ;;
esac
