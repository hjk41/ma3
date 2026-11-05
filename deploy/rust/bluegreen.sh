#!/usr/bin/env bash
# ma3 Rust blue/green helper for systemd-managed slots. Supervisor-only; this
# script never SSHes anywhere and never runs migrations.
#
# Both slots are systemd template instances `ma3@<port>.service`; each runs
# deploy/rust/run-slot.sh, which reads the release recorded in
# $RUN_DIR/data/bluegreen/slot_<port>_*. This script only rewrites that state,
# restarts the idle unit, health-checks it, and moves Caddy/active state.
#
# Actions:
#   deploy                    needs RELEASE_DIR, RELEASE_ID
#   rollback                  restart the previous release on the idle port
#   status                    print active/previous state and unit status
#   migrate-from-legacy-unit  one-time zero-downtime move off ma3-active.service
#
# Environment:
#   RUN_DIR (required), PORT_A/PORT_B (default 8000/8001; BLUE_GREEN_PORT_A/B
#   are accepted as aliases)
#   HEALTH_TIMEOUT_SEC (90), DRAIN_SEC (10)
#   CADDY_UPSTREAM_FILE, CADDY_RELOAD_CMD
#   RELEASES_DIR (default RUN_DIR), SERVICE_VERSION
#   SMOKE_CMD, PUBLIC_SMOKE_CMD (run with MA3_PORT/MA3_SLOT_PORT set)
#   RELEASE_DIR, RELEASE_ID (deploy)
set -euo pipefail

RUN_DIR="${RUN_DIR:?set RUN_DIR}"
STATE_DIR="$RUN_DIR/data/bluegreen"
PORT_A="${PORT_A:-${BLUE_GREEN_PORT_A:-8000}}"
PORT_B="${PORT_B:-${BLUE_GREEN_PORT_B:-8001}}"
HEALTH_TIMEOUT_SEC="${HEALTH_TIMEOUT_SEC:-90}"
DRAIN_SEC="${DRAIN_SEC:-10}"
CADDY_RELOAD_CMD="${CADDY_RELOAD_CMD:-caddy reload --config /etc/caddy/Caddyfile}"
RELEASES_DIR="${RELEASES_DIR:-$RUN_DIR}"
SERVICE_VERSION="${SERVICE_VERSION:-${MA3_SERVICE_VERSION:-}}"
TARGETS_FILE="$STATE_DIR/prometheus-targets.json"
mkdir -p "$STATE_DIR" "$RUN_DIR/data" "$RUN_DIR/logs"

log() { printf '[%s] %s\n' "$(date -u +%H:%M:%S)" "$*"; }

state_value() {
  local name="$1"
  [[ -s "$STATE_DIR/$name" ]] && cat "$STATE_DIR/$name" || true
}

write_state() {
  printf '%s\n' "$2" > "$STATE_DIR/$1"
}

remove_state() {
  rm -f "$STATE_DIR/$1"
}

clear_release_state() {
  local prefix="$1" name
  for name in port pid release binary asset_dir service_version; do
    remove_state "${prefix}_${name}"
  done
}

active_port() { state_value active_port; }

port_in_use() {
  local port="$1"
  if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    return 0
  fi
  if command -v nc >/dev/null 2>&1; then
    nc -z 127.0.0.1 "$port" >/dev/null 2>&1 && return 0
  fi
  return 1
}

idle_port() {
  local active
  active="$(active_port)"
  if [[ -n "$active" ]]; then
    if [[ "$active" == "$PORT_A" ]]; then
      printf '%s\n' "$PORT_B"
    else
      printf '%s\n' "$PORT_A"
    fi
    return 0
  fi
  # First cutover: prefer PORT_B, but never pick a port that already has a
  # listener. Refuse rather than health-check an unrelated process.
  if ! port_in_use "$PORT_B"; then
    printf '%s\n' "$PORT_B"
    return 0
  fi
  if ! port_in_use "$PORT_A"; then
    printf '%s\n' "$PORT_A"
    return 0
  fi
  echo "no free port among PORT_A=$PORT_A PORT_B=$PORT_B" >&2
  return 1
}

health() {
  curl -fsS --connect-timeout 2 --max-time 3 "http://127.0.0.1:$1/readyz" >/dev/null 2>&1
}

wait_ready() {
  local port="$1" deadline=$((SECONDS + HEALTH_TIMEOUT_SEC))
  while (( SECONDS < deadline )); do
    if health "$port"; then return 0; fi
    sleep 1
  done
  health "$port"
}

write_slot_state() {
  local port="$1" release="$2" asset_dir="$3" service_version="$4"
  write_state "slot_${port}_asset_dir" "$asset_dir"
  write_state "slot_${port}_release" "$release"
  write_state "slot_${port}_service_version" "$service_version"
}

apply_release_state() {
  local prefix="$1" port="$2" release="$3" asset_dir="$4" service_version="$5"
  write_state "${prefix}_port" "$port"
  write_state "${prefix}_release" "$release"
  write_state "${prefix}_asset_dir" "$asset_dir"
  write_state "${prefix}_service_version" "$service_version"
  write_state "${prefix}_binary" "$asset_dir/bin/ma3"
  remove_state "${prefix}_pid"
}

backup_upstream() {
  local backup="$1"
  if [[ -n "${CADDY_UPSTREAM_FILE:-}" && -f "$CADDY_UPSTREAM_FILE" ]]; then
    cp "$CADDY_UPSTREAM_FILE" "$backup"
  else
    rm -f "$backup"
  fi
}

reload_caddy() {
  [[ -n "${CADDY_RELOAD_CMD:-}" ]] || return 0
  bash -c "$CADDY_RELOAD_CMD"
}

switch_upstream() {
  local port="$1" backup="${2:-}" tmp
  [[ -n "${CADDY_UPSTREAM_FILE:-}" ]] || return 0
  tmp="$CADDY_UPSTREAM_FILE.tmp.$$"
  if ! printf 'reverse_proxy 127.0.0.1:%s\n' "$port" > "$tmp"; then
    rm -f "$tmp"
    echo "cannot write upstream file: $tmp" >&2
    return 1
  fi
  if ! mv "$tmp" "$CADDY_UPSTREAM_FILE"; then
    rm -f "$tmp"
    echo "cannot replace upstream file: $CADDY_UPSTREAM_FILE" >&2
    return 1
  fi
  if ! reload_caddy; then
    # A reload can fail after the live proxy accepted the new config. Re-apply
    # the restored file so the live route also rolls back.
    if [[ -n "$backup" && -f "$backup" ]]; then
      cp "$backup" "$CADDY_UPSTREAM_FILE"
      reload_caddy || true
    fi
    return 1
  fi
  return 0
}

restore_upstream() {
  local backup="$1" old_port="$2" had_upstream="$3"
  [[ -n "${CADDY_UPSTREAM_FILE:-}" ]] || return 0
  if (( had_upstream )); then
    if [[ -f "$backup" ]]; then
      cp "$backup" "$CADDY_UPSTREAM_FILE"
      reload_caddy || true
      return 0
    fi
  fi
  if [[ -n "$old_port" ]]; then
    switch_upstream "$old_port" "" || true
    return 0
  fi
  rm -f "$CADDY_UPSTREAM_FILE"
  reload_caddy || true
}

run_gate() {
  local label="$1" command="$2" port="$3"
  [[ -n "$command" ]] || return 0
  log "running $label against 127.0.0.1:$port"
  if ! MA3_PORT="$port" MA3_SLOT_PORT="$port" \
       MA3_READYZ_URL="http://127.0.0.1:$port/readyz" bash -c "$command"; then
    echo "$label failed" >&2
    return 1
  fi
  return 0
}

update_prometheus() {
  local port="$1" tmp
  [[ -f "$TARGETS_FILE" ]] || return 0
  tmp="$TARGETS_FILE.tmp.$$"
  if ! cat > "$tmp" <<EOF
[
  {
    "targets": ["127.0.0.1:${port}"],
    "labels": {
      "service": "ma3"
    }
  }
]
EOF
  then
    rm -f "$tmp"
    echo "cannot write $TARGETS_FILE" >&2
    return 1
  fi
  mv -f "$tmp" "$TARGETS_FILE"
}

update_symlinks() {
  local new_asset_dir="$1" old_asset_dir="$2"
  mkdir -p "$RELEASES_DIR"
  ln -sfn "$new_asset_dir" "$RELEASES_DIR/current"
  if [[ -n "$old_asset_dir" ]]; then
    ln -sfn "$old_asset_dir" "$RELEASES_DIR/previous"
  else
    rm -f "$RELEASES_DIR/previous"
  fi
}

switch_to_release() {
  local new_port="$1" new_release="$2" new_asset_dir="$3" new_service_version="$4"
  local old_port="$5" old_release="$6" old_asset_dir="$7" old_service_version="$8"
  local backup="$STATE_DIR/upstream.before-$$" had_upstream=0

  log "recording release $new_release on slot $new_port"
  write_slot_state "$new_port" "$new_release" "$new_asset_dir" "$new_service_version"

  log "restarting ma3@$new_port"
  if ! systemctl restart "ma3@$new_port"; then
    echo "failed to restart ma3@$new_port" >&2
    return 1
  fi

  log "waiting for /readyz on 127.0.0.1:$new_port (timeout ${HEALTH_TIMEOUT_SEC}s)"
  if ! wait_ready "$new_port"; then
    echo "slot $new_port failed readiness; stopping it and keeping the live slot" >&2
    systemctl stop "ma3@$new_port" || true
    return 1
  fi

  if ! run_gate "smoke" "${SMOKE_CMD:-}" "$new_port"; then
    echo "smoke gate failed; stopping slot $new_port and keeping the live slot" >&2
    systemctl stop "ma3@$new_port" || true
    return 1
  fi

  if [[ -n "${CADDY_UPSTREAM_FILE:-}" && -f "$CADDY_UPSTREAM_FILE" ]]; then
    had_upstream=1
    backup_upstream "$backup"
  else
    rm -f "$backup"
  fi

  log "switching Caddy upstream to 127.0.0.1:$new_port"
  if ! switch_upstream "$new_port" "$backup"; then
    echo "Caddy switch failed; stopping slot $new_port and keeping the live slot" >&2
    systemctl stop "ma3@$new_port" || true
    rm -f "$backup"
    return 1
  fi

  if ! run_gate "public smoke" "${PUBLIC_SMOKE_CMD:-}" "$new_port"; then
    echo "public smoke failed; restoring Caddy and stopping slot $new_port" >&2
    restore_upstream "$backup" "$old_port" "$had_upstream"
    systemctl stop "ma3@$new_port" || true
    rm -f "$backup"
    return 1
  fi
  rm -f "$backup"

  log "recording active/previous state"
  if [[ -n "$old_port" ]]; then
    apply_release_state previous "$old_port" "$old_release" "$old_asset_dir" "$old_service_version"
  else
    clear_release_state previous
  fi
  apply_release_state active "$new_port" "$new_release" "$new_asset_dir" "$new_service_version"
  update_symlinks "$new_asset_dir" "$old_asset_dir"

  log "enabling ma3@$new_port"
  systemctl enable "ma3@$new_port" || log "warning: could not enable ma3@$new_port"

  if [[ -n "$old_port" && "$old_port" != "$new_port" ]]; then
    log "draining old slot for ${DRAIN_SEC}s"
    sleep "$DRAIN_SEC"
    log "disabling ma3@$old_port"
    systemctl disable --now "ma3@$old_port" || log "warning: could not disable ma3@$old_port"
  fi

  update_prometheus "$new_port" || log "warning: could not update $TARGETS_FILE"
  log "deployed $new_release on $new_port (previous ${old_port:-none})"
  return 0
}

refuse_if_legacy_active() {
  if systemctl is-active --quiet ma3-active 2>/dev/null; then
    echo "ma3-active.service is active; run migrate-from-legacy-unit before deploy/rollback" >&2
    return 1
  fi
  return 0
}

do_deploy() {
  refuse_if_legacy_active
  : "${RELEASE_DIR:?set RELEASE_DIR}"
  : "${RELEASE_ID:?set RELEASE_ID}"
  local new_asset_dir old_port old_release old_asset_dir old_service_version
  local new_port new_service_version
  [[ -d "$RELEASE_DIR" ]] || {
    echo "release directory not found: $RELEASE_DIR" >&2
    exit 1
  }
  [[ -x "$RELEASE_DIR/bin/ma3" ]] || {
    echo "release binary is not executable: $RELEASE_DIR/bin/ma3" >&2
    exit 1
  }
  new_asset_dir="$(cd "$RELEASE_DIR" && pwd -P)"
  old_port="$(active_port)"
  old_release="$(state_value active_release)"
  old_asset_dir="$(state_value active_asset_dir)"
  old_service_version="$(state_value active_service_version)"
  new_port="$(idle_port)"
  if [[ -n "$old_port" && "$new_port" == "$old_port" ]]; then
    echo "idle port resolved to the active port $old_port" >&2
    exit 1
  fi
  new_service_version="${SERVICE_VERSION:-${MA3_SERVICE_VERSION:-$RELEASE_ID}}"
  switch_to_release "$new_port" "$RELEASE_ID" "$new_asset_dir" "$new_service_version" \
    "$old_port" "$old_release" "$old_asset_dir" "$old_service_version"
}

do_rollback() {
  refuse_if_legacy_active
  local prev_release prev_asset_dir prev_service_version prev_binary
  local cur_port cur_release cur_asset_dir cur_service_version new_port
  prev_release="$(state_value previous_release)"
  prev_asset_dir="$(state_value previous_asset_dir)"
  prev_service_version="$(state_value previous_service_version)"
  prev_binary="$(state_value previous_binary)"
  [[ -n "$prev_release" ]] || { echo "no previous release recorded" >&2; exit 1; }
  if [[ -z "$prev_asset_dir" && -n "$prev_binary" ]]; then
    prev_asset_dir="$(dirname "$prev_binary")"
  fi
  [[ -n "$prev_asset_dir" && -d "$prev_asset_dir" ]] || {
    echo "previous asset directory not found: ${prev_asset_dir:-<empty>}" >&2
    exit 1
  }
  [[ -n "$prev_service_version" ]] || prev_service_version="$prev_release"
  cur_port="$(active_port)"
  cur_release="$(state_value active_release)"
  cur_asset_dir="$(state_value active_asset_dir)"
  cur_service_version="$(state_value active_service_version)"
  [[ -n "$cur_port" ]] || { echo "no active release recorded" >&2; exit 1; }
  [[ -n "$cur_service_version" ]] || cur_service_version="$cur_release"
  new_port="$(idle_port)"
  switch_to_release "$new_port" "$prev_release" "$prev_asset_dir" "$prev_service_version" \
    "$cur_port" "$cur_release" "$cur_asset_dir" "$cur_service_version"
}

do_status() {
  local port
  printf 'active_port=%s\n' "$(active_port)"
  printf 'active_release=%s\n' "$(state_value active_release)"
  printf 'active_asset_dir=%s\n' "$(state_value active_asset_dir)"
  printf 'active_service_version=%s\n' "$(state_value active_service_version)"
  printf 'previous_port=%s\n' "$(state_value previous_port)"
  printf 'previous_release=%s\n' "$(state_value previous_release)"
  printf 'previous_asset_dir=%s\n' "$(state_value previous_asset_dir)"
  printf 'previous_service_version=%s\n' "$(state_value previous_service_version)"
  for port in "$PORT_A" "$PORT_B"; do
    printf 'ma3@%s=%s\n' "$port" "$(systemctl is-active "ma3@$port" 2>/dev/null || true)"
  done
}

do_migrate_from_legacy_unit() {
  local legacy_port active_asset_dir active_release active_service_version active_binary
  local new_port backup had_upstream=0
  if ! systemctl is-active --quiet ma3-active 2>/dev/null; then
    log "ma3-active.service is not active; nothing to migrate"
    return 0
  fi
  legacy_port="$(active_port)"
  [[ -n "$legacy_port" ]] || {
    echo "active_port is not recorded under $STATE_DIR" >&2
    exit 1
  }
  active_asset_dir="$(state_value active_asset_dir)"
  active_release="$(state_value active_release)"
  active_service_version="$(state_value active_service_version)"
  if [[ -z "$active_asset_dir" ]]; then
    active_binary="$(state_value active_binary)"
    if [[ -n "$active_binary" ]]; then
      active_asset_dir="$(dirname "$active_binary")"
    fi
  fi
  [[ -n "$active_release" ]] || active_release="$(basename "$active_asset_dir")"
  [[ -n "$active_service_version" ]] || active_service_version="${SERVICE_VERSION:-$active_release}"
  [[ -n "$active_asset_dir" && -d "$active_asset_dir" ]] || {
    echo "active asset directory not found: ${active_asset_dir:-<empty>}" >&2
    exit 1
  }
  new_port="$(idle_port)"
  log "legacy ma3-active.service is active on port $legacy_port"
  log "recording slot state for legacy port $legacy_port"
  write_slot_state "$legacy_port" "$active_release" "$active_asset_dir" "$active_service_version"
  log "recording slot state for idle port $new_port"
  write_slot_state "$new_port" "$active_release" "$active_asset_dir" "$active_service_version"

  log "restarting ma3@$new_port"
  if ! systemctl restart "ma3@$new_port"; then
    echo "failed to restart ma3@$new_port" >&2
    exit 1
  fi
  log "waiting for /readyz on 127.0.0.1:$new_port (timeout ${HEALTH_TIMEOUT_SEC}s)"
  if ! wait_ready "$new_port"; then
    echo "slot $new_port failed readiness; stopping it and keeping ma3-active" >&2
    systemctl stop "ma3@$new_port" || true
    exit 1
  fi

  backup="$STATE_DIR/upstream.before-$$"
  if [[ -n "${CADDY_UPSTREAM_FILE:-}" && -f "$CADDY_UPSTREAM_FILE" ]]; then
    had_upstream=1
    backup_upstream "$backup"
  fi
  log "switching Caddy upstream to 127.0.0.1:$new_port"
  if ! switch_upstream "$new_port" "$backup"; then
    echo "Caddy switch failed; stopping slot $new_port and keeping ma3-active" >&2
    systemctl stop "ma3@$new_port" || true
    rm -f "$backup"
    exit 1
  fi
  rm -f "$backup"

  if (( had_upstream )); then
    log "draining legacy unit for ${DRAIN_SEC}s"
    sleep "$DRAIN_SEC"
  fi
  log "disabling legacy ma3-active.service"
  systemctl disable --now ma3-active

  # Same release, new slot: keep previous_* and the previous symlink untouched
  # so `rollback` still targets the release that preceded the legacy unit.
  log "recording active state on port $new_port (previous release kept: $(state_value previous_release))"
  apply_release_state active "$new_port" "$active_release" "$active_asset_dir" "$active_service_version"
  if [[ -n "$(state_value previous_release)" ]]; then
    write_state previous_port "$legacy_port"
    remove_state previous_pid
  fi
  mkdir -p "$RELEASES_DIR"
  ln -sfn "$active_asset_dir" "$RELEASES_DIR/current"

  log "enabling ma3@$new_port"
  systemctl enable "ma3@$new_port" || log "warning: could not enable ma3@$new_port"
  update_prometheus "$new_port" || log "warning: could not update $TARGETS_FILE"
  log "migrated ma3-active.service to ma3@$new_port"
}

case "${1:-}" in
  deploy) do_deploy ;;
  rollback) do_rollback ;;
  status) do_status ;;
  migrate-from-legacy-unit) do_migrate_from_legacy_unit ;;
  *)
    echo "usage: $0 deploy|rollback|status|migrate-from-legacy-unit" >&2
    exit 2
    ;;
esac
