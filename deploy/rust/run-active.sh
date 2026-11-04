#!/usr/bin/env bash
# Start the release recorded in RUN_DIR/data/bluegreen using its immutable cwd.
# Intended for the optional systemd unit; it never guesses a release or port.
set -euo pipefail
RUN_DIR="${RUN_DIR:?set RUN_DIR}"
STATE_DIR="$RUN_DIR/data/bluegreen"
MA3_ENV_FILE="${MA3_ENV_FILE:-}"

state_value() {
  local name="$1"
  [[ -s "$STATE_DIR/$name" ]] && cat "$STATE_DIR/$name" || true
}

if [[ -s "$STATE_DIR/legacy_bridge_active" ]]; then
  echo "legacy Python bridge is active; refusing to start the recorded Rust release" >&2
  exit 1
fi

binary="$(state_value active_binary)"
asset_dir="$(state_value active_asset_dir)"
port="$(state_value active_port)"
release="$(state_value active_release)"
service_version="$(state_value active_service_version)"

[[ -n "$binary" ]] || { echo "no active_binary recorded under $STATE_DIR" >&2; exit 1; }
[[ -x "$binary" ]] || { echo "active binary is not executable: $binary" >&2; exit 1; }
[[ -n "$asset_dir" ]] || asset_dir="$(dirname "$binary")"
[[ -d "$asset_dir" ]] || { echo "active asset directory not found: $asset_dir" >&2; exit 1; }
[[ -n "$port" ]] || { echo "no active_port recorded under $STATE_DIR" >&2; exit 1; }
[[ -n "$release" ]] || release="unknown"
pid_file="$STATE_DIR/active_pid"
log_dir="$RUN_DIR/logs"
log_file="$log_dir/ma3-$port.log"

if [[ -n "$MA3_ENV_FILE" ]]; then
  if [[ -f "$MA3_ENV_FILE" ]]; then
    # shellcheck disable=SC1090
    set -a
    if ! source "$MA3_ENV_FILE"; then
      set +a
      echo "failed to load MA3_ENV_FILE: $MA3_ENV_FILE" >&2
      exit 1
    fi
    set +a
  else
    echo "warning: MA3_ENV_FILE not found: $MA3_ENV_FILE" >&2
  fi
fi
[[ -n "$service_version" ]] || service_version="${SERVICE_VERSION:-${MA3_SERVICE_VERSION:-$release}}"

mkdir -p "$STATE_DIR" "$log_dir"
printf '%s\n' "$$" > "$pid_file"
export MA3_LISTEN="127.0.0.1:$port"
export MA3_SERVICE_VERSION="$service_version"
cd "$asset_dir"
exec "$binary" serve >>"$log_file" 2>&1
