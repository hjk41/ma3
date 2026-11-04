#!/usr/bin/env bash
# ma3 Rust blue/green helper. Supervisor-only; this script never SSHes anywhere.
#
# Required for `deploy`:
#   RUN_DIR                 shared runtime root (state, data, logs)
#   BINARY                  absolute path to the immutable ma3 binary
#   RELEASE_ID              commit/SHA or release directory name
# Optional:
#   PORT_A / PORT_B         blue/green loopback ports (default 8000/8001;
#                           first cutover picks a port with no listener)
#   MA3_ENV_FILE            host-owned env file; sourced only if readable
#   CADDY_UPSTREAM_FILE     snippet imported by Caddy, e.g. reverse_proxy 127.0.0.1:PORT
#   CADDY_RELOAD_CMD        command to reload Caddy (default: caddy reload --config /etc/caddy/Caddyfile)
#   HEALTH_TIMEOUT_SEC      default 90
#   DRAIN_SEC               default 10
#   RELEASES_DIR            optional; current/previous symlinks are maintained there
#   SERVICE_VERSION         service semver recorded with each release
#   ASSET_DIR               immutable release cwd for `deploy` (default: dirname BINARY)
#   COVERAGE_CHECK_CMD / MCP_SMOKE_CMD / PUBLIC_SMOKE_CMD
#   ROLLBACK_READINESS_CMD / ROLLBACK_PUBLIC_SMOKE_CMD
#
# State is under $RUN_DIR/data/bluegreen. active_* and previous_* always describe
# the same immutable release (binary, asset cwd, release id, service version, pid).
set -euo pipefail

RUN_DIR="${RUN_DIR:?set RUN_DIR}"
STATE_DIR="$RUN_DIR/data/bluegreen"
PORT_A="${PORT_A:-8000}"
PORT_B="${PORT_B:-8001}"
HEALTH_TIMEOUT_SEC="${HEALTH_TIMEOUT_SEC:-90}"
DRAIN_SEC="${DRAIN_SEC:-10}"
CADDY_RELOAD_CMD="${CADDY_RELOAD_CMD:-caddy reload --config /etc/caddy/Caddyfile}"
SERVICE_VERSION="${SERVICE_VERSION:-${MA3_SERVICE_VERSION:-}}"
ASSET_DIR="${ASSET_DIR:-}"
mkdir -p "$STATE_DIR" "$RUN_DIR/data"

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
  local prefix="$1"
  remove_state "${prefix}_port"
  remove_state "${prefix}_pid"
  remove_state "${prefix}_release"
  remove_state "${prefix}_binary"
  remove_state "${prefix}_asset_dir"
  remove_state "${prefix}_service_version"
}

active_port() { state_value active_port; }

port_in_use() {
  local port="$1"
  if health "$port"; then return 0; fi
  (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null && { exec 3>&-; return 0; }
  return 1
}

idle_port() {
  local active
  active="$(active_port)"
  if [[ -n "$active" ]]; then
    if [[ "$active" == "$PORT_A" ]]; then
      echo "$PORT_B"
    else
      echo "$PORT_A"
    fi
    return 0
  fi
  # First cutover: no active_port is recorded. Prefer PORT_B, but never pick a
  # port that already has a listener (the preserved pre-Rust app may be on either
  # slot). Refuse rather than risk health-checking an unrelated process.
  if ! port_in_use "$PORT_B"; then
    echo "$PORT_B"
    return 0
  fi
  if ! port_in_use "$PORT_A"; then
    echo "$PORT_A"
    return 0
  fi
  echo "no free port among PORT_A=$PORT_A PORT_B=$PORT_B" >&2
  return 1
}
active_pid() {
  state_value active_pid
  return 0
}

health() { curl -fsS --connect-timeout 2 --max-time 3 "http://127.0.0.1:$1/healthz" >/dev/null 2>&1; }

wait_health() {
  local port="$1" deadline=$((SECONDS + HEALTH_TIMEOUT_SEC))
  while (( SECONDS < deadline )); do
    if health "$port"; then return 0; fi
    sleep 1
  done
  return 1
}

source_env_file() {
  if [[ -n "${MA3_ENV_FILE:-}" ]]; then
    if [[ -f "$MA3_ENV_FILE" ]]; then
      # shellcheck disable=SC1090
      set -a
      if ! source "$MA3_ENV_FILE"; then
        set +a
        return 1
      fi
      set +a
    else
      echo "warning: MA3_ENV_FILE not found: $MA3_ENV_FILE" >&2
    fi
  fi
  return 0
}

resolve_path() {
  local path="$1" resolved
  if command -v realpath >/dev/null 2>&1; then
    resolved="$(realpath "$path" 2>/dev/null || true)"
    if [[ -n "$resolved" ]]; then
      printf '%s\n' "$resolved"
      return 0
    fi
  fi
  printf '%s\n' "$path"
}

is_script() {
  local path="$1"
  [[ -f "$path" ]] && [[ "$(head -c 2 "$path" 2>/dev/null || true)" == "#!" ]]
}

pid_matches_binary() {
  local pid="$1" binary="$2" command candidate proc_exe resolved_binary
  [[ -n "$pid" && -n "$binary" ]] || return 1
  kill -0 "$pid" 2>/dev/null || return 1
  resolved_binary="$(resolve_path "$binary")"
  if [[ -r "/proc/$pid/exe" ]]; then
    proc_exe="$(readlink "/proc/$pid/exe" 2>/dev/null || true)"
    if [[ -n "$proc_exe" ]]; then
      proc_exe="$(resolve_path "$proc_exe")"
      [[ "$proc_exe" == "$resolved_binary" ]] && return 0
      # A native binary mismatch is authoritative. Only shebang fixtures may
      # fall through to an exact argv comparison.
      is_script "$binary" || return 1
    fi
  fi
  command="$(ps -p "$pid" -o command= 2>/dev/null || true)"
  [[ -n "$command" ]] || return 1
  command="${command#"${command%%[![:space:]]*}"}"
  for candidate in "$binary" "$resolved_binary"; do
    [[ -n "$candidate" ]] || continue
    [[ "$command" == "$candidate" || "$command" == "$candidate "* ]] && return 0
    if [[ "$candidate" != *[[:space:]]* ]]; then
      case " $command " in
        *" $candidate "*) return 0 ;;
      esac
    fi
  done
  return 1
}

switch_upstream() {
  local port="$1" backup="" tmp=""
  if [[ -n "${CADDY_UPSTREAM_FILE:-}" ]]; then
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
        # A reload can fail after the live proxy accepted the new config.
        # Re-apply the restored file so the live route also rolls back.
        bash -lc "$CADDY_RELOAD_CMD" || true
        return 1
      fi
    fi
    rm -f "$backup"
  fi
  return 0
}

restore_upstream_backup() {
  local backup="$1"
  if [[ -n "$backup" && -n "${CADDY_UPSTREAM_FILE:-}" && -f "$backup" ]]; then
    mv "$backup" "$CADDY_UPSTREAM_FILE"
    if [[ -n "${CADDY_RELOAD_CMD:-}" ]]; then bash -lc "$CADDY_RELOAD_CMD" || true; fi
  fi
  return 0
}

run_optional_gate() {
  local label="$1" command="$2"
  if [[ -n "$command" ]]; then
    if ! bash -lc "$command"; then
      echo "$label failed" >&2
      return 1
    fi
  fi
  return 0
}

refuse_during_legacy_bridge() {
  if [[ -s "$STATE_DIR/legacy_bridge_active" ]]; then
    echo "legacy Python bridge is active; reconcile/stop it and remove $STATE_DIR/legacy_bridge_active before Rust blue/green operations" >&2
    return 1
  fi
  return 0
}

start_release() {
  local binary="$1" release="$2" port="$3" asset_dir="$4" service_version="${5:-$2}"
  local log_file="$RUN_DIR/logs/ma3-$port.log"
  [[ -x "$binary" ]] || { echo "binary is not executable: $binary" >&2; return 1; }
  [[ -d "$asset_dir" ]] || { echo "asset directory not found: $asset_dir" >&2; return 1; }
  (
    source_env_file || exit 1
    cd "$asset_dir" || exit 1
    MA3_LISTEN="127.0.0.1:$port" MA3_SERVICE_VERSION="$service_version" \
      nohup "$binary" serve >>"$log_file" 2>&1 &
    echo $!
  )
}

apply_release_state() {
  local prefix="$1" port="$2" pid="$3" release="$4" binary="$5" asset_dir="$6" service_version="$7"
  write_state "${prefix}_port" "$port"
  write_state "${prefix}_pid" "$pid"
  write_state "${prefix}_release" "$release"
  write_state "${prefix}_binary" "$binary"
  write_state "${prefix}_asset_dir" "$asset_dir"
  write_state "${prefix}_service_version" "$service_version"
}

do_deploy() {
  refuse_during_legacy_bridge
  : "${BINARY:?set BINARY}"
  : "${RELEASE_ID:?set RELEASE_ID}"
  [[ -x "$BINARY" ]] || { echo "binary is not executable: $BINARY" >&2; exit 1; }
  mkdir -p "$RUN_DIR/logs"
  local old_port old_pid old_binary old_release old_asset_dir old_service_version
  local new_port new_pid new_asset_dir new_service_version upstream_backup=""
  old_port="$(active_port)"
  old_pid="$(active_pid)"
  old_binary="$(state_value active_binary)"
  old_release="$(state_value active_release)"
  old_asset_dir="$(state_value active_asset_dir)"
  old_service_version="$(state_value active_service_version)"
  if [[ -z "$old_asset_dir" && -n "$old_binary" ]]; then
    old_asset_dir="$(dirname "$old_binary")"
  fi
  if [[ -z "$old_service_version" && -n "$old_release" ]]; then
    old_service_version="$old_release"
  fi
  new_asset_dir="${ASSET_DIR:-$(dirname "$BINARY")}"
  new_asset_dir="$(cd "$new_asset_dir" 2>/dev/null && pwd -P)" || {
    echo "asset directory not found: ${ASSET_DIR:-$(dirname "$BINARY")}" >&2
    exit 1
  }
  new_service_version="${SERVICE_VERSION:-${MA3_SERVICE_VERSION:-$RELEASE_ID}}"
  new_port="$(idle_port)"
  if port_in_use "$new_port"; then
    echo "idle port $new_port is already in use; refusing to start green slot" >&2
    exit 1
  fi
  if [[ -n "${CADDY_UPSTREAM_FILE:-}" ]]; then
    upstream_backup="$STATE_DIR/upstream.before-$$"
    cp "$CADDY_UPSTREAM_FILE" "$upstream_backup"
  fi
  new_pid="$(start_release "$BINARY" "$RELEASE_ID" "$new_port" "$new_asset_dir" "$new_service_version")" || {
    echo "failed to start green slot on $new_port" >&2
    exit 1
  }
  [[ -n "$new_pid" ]] || { echo "failed to record green slot pid" >&2; exit 1; }
  if ! wait_health "$new_port"; then
    echo "green slot $new_port failed health; keeping old slot" >&2
    kill "$new_pid" 2>/dev/null || true
    exit 1
  fi
  if ! kill -0 "$new_pid" 2>/dev/null; then
    echo "green slot $new_port exited before switch; keeping old slot" >&2
    exit 1
  fi
  if ! run_optional_gate "vector coverage" "${COVERAGE_CHECK_CMD:-}" \
     || ! run_optional_gate "MCP smoke" "${MCP_SMOKE_CMD:-}"; then
    echo "readiness gate failed; keeping old slot" >&2
    kill "$new_pid" 2>/dev/null || true
    exit 1
  fi
  if ! switch_upstream "$new_port"; then
    echo "upstream switch failed; keeping old slot" >&2
    kill "$new_pid" 2>/dev/null || true
    rm -f "$upstream_backup"
    exit 1
  fi
  if ! run_optional_gate "public smoke" "${PUBLIC_SMOKE_CMD:-}"; then
    echo "public smoke failed after switch; restoring previous upstream and keeping old slot" >&2
    restore_upstream_backup "$upstream_backup"
    kill "$new_pid" 2>/dev/null || true
    exit 1
  fi
  rm -f "$upstream_backup"
  if [[ -n "$old_binary" ]]; then
    apply_release_state previous "$old_port" "$old_pid" "$old_release" \
      "$old_binary" "$old_asset_dir" "$old_service_version"
  else
    clear_release_state previous
  fi
  apply_release_state active "$new_port" "$new_pid" "$RELEASE_ID" \
    "$BINARY" "$new_asset_dir" "$new_service_version"
  if [[ -n "${RELEASES_DIR:-}" ]]; then
    mkdir -p "$RELEASES_DIR"
    if [[ -n "$old_asset_dir" ]]; then
      ln -sfn "$old_asset_dir" "$RELEASES_DIR/previous"
    else
      rm -f "$RELEASES_DIR/previous"
    fi
    ln -sfn "$new_asset_dir" "$RELEASES_DIR/current"
  fi
  if [[ -n "$old_pid" && -n "$old_binary" ]] && pid_matches_binary "$old_pid" "$old_binary"; then
    sleep "$DRAIN_SEC"
    kill "$old_pid" 2>/dev/null || true
  elif [[ -n "$old_pid" && -n "$old_binary" ]]; then
    echo "warning: active pid $old_pid does not match the recorded binary; not killing it" >&2
  elif [[ -n "$old_pid" ]]; then
    echo "note: no recorded Rust binary; leaving legacy pid $old_pid untouched" >&2
  fi
  echo "deployed $RELEASE_ID on $new_port (previous port ${old_port:-none})"
}

do_rollback() {
  refuse_during_legacy_bridge
  [[ -s "$STATE_DIR/previous_binary" ]] || { echo "no previous release recorded" >&2; exit 1; }
  local prev_binary prev_release prev_port prev_asset_dir prev_service_version
  local cur_port cur_pid cur_binary cur_release cur_asset_dir cur_service_version
  local new_port new_pid upstream_backup=""
  prev_binary="$(state_value previous_binary)"
  prev_release="$(state_value previous_release)"
  prev_port="$(state_value previous_port)"
  prev_asset_dir="$(state_value previous_asset_dir)"
  prev_service_version="$(state_value previous_service_version)"
  cur_port="$(active_port)"
  cur_pid="$(active_pid)"
  cur_binary="$(state_value active_binary)"
  cur_release="$(state_value active_release)"
  cur_asset_dir="$(state_value active_asset_dir)"
  cur_service_version="$(state_value active_service_version)"
  if [[ -z "$prev_asset_dir" && -n "$prev_binary" ]]; then
    prev_asset_dir="$(dirname "$prev_binary")"
  fi
  if [[ -z "$cur_asset_dir" && -n "$cur_binary" ]]; then
    cur_asset_dir="$(dirname "$cur_binary")"
  fi
  if [[ -z "$prev_service_version" && -n "$prev_release" ]]; then
    prev_service_version="$prev_release"
  fi
  if [[ -z "$cur_service_version" && -n "$cur_release" ]]; then
    cur_service_version="$cur_release"
  fi
  [[ -n "$cur_binary" ]] || {
    echo "active release has no recorded binary; refusing non-reversible rollback (use the legacy bridge only when intentional)" >&2
    exit 1
  }
  [[ -d "$prev_asset_dir" ]] || {
    echo "previous asset directory not found: ${prev_asset_dir:-<empty>}" >&2
    exit 1
  }
  new_port="$(idle_port)"
  if port_in_use "$new_port"; then
    echo "idle port $new_port is already in use; refusing to start rollback target" >&2
    exit 1
  fi
  if [[ -n "${CADDY_UPSTREAM_FILE:-}" ]]; then
    upstream_backup="$STATE_DIR/upstream.before-$$"
    cp "$CADDY_UPSTREAM_FILE" "$upstream_backup"
  fi
  new_pid="$(start_release "$prev_binary" "$prev_release" "$new_port" "$prev_asset_dir" "$prev_service_version")" || {
    echo "failed to start rollback target on $new_port" >&2
    exit 1
  }
  [[ -n "$new_pid" ]] || { echo "failed to record rollback target pid" >&2; exit 1; }
  if ! wait_health "$new_port"; then
    kill "$new_pid" 2>/dev/null || true
    echo "rollback target failed health; current slot untouched" >&2
    exit 1
  fi
  if ! kill -0 "$new_pid" 2>/dev/null; then
    echo "rollback target exited before switch; current slot untouched" >&2
    exit 1
  fi
  if ! run_optional_gate "rollback readiness" "${ROLLBACK_READINESS_CMD:-}" \
     || ! switch_upstream "$new_port"; then
    kill "$new_pid" 2>/dev/null || true
    rm -f "$upstream_backup"
    echo "rollback switch failed; restoring previous upstream" >&2
    exit 1
  fi
  if ! run_optional_gate "rollback public smoke" "${ROLLBACK_PUBLIC_SMOKE_CMD:-}"; then
    restore_upstream_backup "$upstream_backup"
    kill "$new_pid" 2>/dev/null || true
    echo "rollback public smoke failed; restored previous upstream" >&2
    exit 1
  fi
  rm -f "$upstream_backup"
  # Snapshot the release we are leaving before overwriting active_*.
  apply_release_state previous "$cur_port" "$cur_pid" "$cur_release" \
    "$cur_binary" "$cur_asset_dir" "$cur_service_version"
  apply_release_state active "$new_port" "$new_pid" "$prev_release" \
    "$prev_binary" "$prev_asset_dir" "$prev_service_version"
  if [[ -n "${RELEASES_DIR:-}" ]]; then
    mkdir -p "$RELEASES_DIR"
    ln -sfn "$prev_asset_dir" "$RELEASES_DIR/current"
    ln -sfn "$cur_asset_dir" "$RELEASES_DIR/previous"
  fi
  if [[ -n "$cur_pid" ]] && pid_matches_binary "$cur_pid" "$cur_binary"; then
    sleep "$DRAIN_SEC"
    kill "$cur_pid" 2>/dev/null || true
  elif [[ -n "$cur_pid" ]]; then
    echo "warning: current pid $cur_pid does not match the recorded binary; not killing it" >&2
  fi
  echo "rolled back to $prev_release on $new_port"
}

do_status() {
  printf 'active_port=%s\nactive_pid=%s\nactive_release=%s\nactive_binary=%s\nactive_asset_dir=%s\nactive_service_version=%s\nprevious_port=%s\nprevious_pid=%s\nprevious_release=%s\nprevious_binary=%s\nprevious_asset_dir=%s\nprevious_service_version=%s\n' \
    "$(active_port)" "$(active_pid)" "$(state_value active_release)" \
    "$(state_value active_binary)" "$(state_value active_asset_dir)" \
    "$(state_value active_service_version)" "$(state_value previous_port)" \
    "$(state_value previous_pid)" "$(state_value previous_release)" \
    "$(state_value previous_binary)" "$(state_value previous_asset_dir)" \
    "$(state_value previous_service_version)"
}

do_stop() {
  local pid binary
  pid="$(active_pid)"
  binary="$(state_value active_binary)"
  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    if [[ -n "$binary" ]] && pid_matches_binary "$pid" "$binary"; then
      kill "$pid"
      echo "stopped $pid"
    else
      echo "warning: active pid $pid does not match the recorded binary; not stopping it" >&2
      exit 1
    fi
  else
    echo "not running"
  fi
}

case "${1:-}" in
  deploy) do_deploy ;;
  rollback) do_rollback ;;
  status) do_status ;;
  stop) do_stop ;;
  *) echo "usage: $0 deploy|rollback|status|stop" >&2; exit 2 ;;
esac
