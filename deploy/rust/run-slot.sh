#!/usr/bin/env bash
# Start the immutable release recorded for one blue/green systemd slot.
# Invoked by ma3@.service as `run-slot.sh <port>`; it never guesses a release.
set -euo pipefail

PORT="${1:-}"
[[ -n "$PORT" ]] || { echo "usage: $0 <port>" >&2; exit 2; }
RUN_DIR="${RUN_DIR:?set RUN_DIR}"
STATE_DIR="$RUN_DIR/data/bluegreen"
LOG_FILE="$RUN_DIR/logs/ma3-$PORT.log"

state_value() {
  local name="$1"
  [[ -s "$STATE_DIR/$name" ]] && cat "$STATE_DIR/$name" || true
}

asset_dir="$(state_value "slot_${PORT}_asset_dir")"
release="$(state_value "slot_${PORT}_release")"
service_version="$(state_value "slot_${PORT}_service_version")"

[[ -n "$asset_dir" ]] || {
  echo "no slot_${PORT}_asset_dir recorded under $STATE_DIR" >&2
  exit 1
}
[[ -d "$asset_dir" ]] || {
  echo "release directory not found: $asset_dir" >&2
  exit 1
}
[[ -x "$asset_dir/bin/ma3" ]] || {
  echo "release binary is not executable: $asset_dir/bin/ma3" >&2
  exit 1
}
[[ -f "$asset_dir/runtime.env" ]] || {
  echo "release runtime.env not found: $asset_dir/runtime.env" >&2
  exit 1
}

# shellcheck disable=SC1090
set -a
source "$asset_dir/runtime.env"
set +a

[[ -n "$service_version" ]] || service_version="${MA3_SERVICE_VERSION:-${release:-unknown}}"
export MA3_LISTEN="127.0.0.1:$PORT"
export MA3_SERVICE_VERSION="$service_version"

mkdir -p "$RUN_DIR/logs"
cd "$asset_dir"
exec "$asset_dir/bin/ma3" serve >>"$LOG_FILE" 2>&1
