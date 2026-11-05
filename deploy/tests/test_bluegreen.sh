#!/usr/bin/env bash
# Local regression test for deploy/rust/bluegreen.sh and run-slot.sh.
# No SSH, no production: systemctl/caddy are shell stubs and slots are tiny
# python HTTP servers that answer /readyz.
set -euo pipefail

REPO_DIR="$(cd "$(dirname "$0")/../.." && pwd)"
BLUEGREEN="$REPO_DIR/deploy/rust/bluegreen.sh"
RUN_SLOT="$REPO_DIR/deploy/rust/run-slot.sh"
TEST_ROOT="$(cd "$(mktemp -d "${TMPDIR:-/tmp}/ma3-bluegreen-test.XXXXXX")" && pwd -P)"
FAKE_BIN="$TEST_ROOT/bin"
SERVERS="$TEST_ROOT/servers"
mkdir -p "$FAKE_BIN" "$SERVERS"
export TEST_ROOT FAKE_BIN SERVERS

cleanup() {
  local pidfile
  for pidfile in "$SERVERS"/*.pid; do
    [[ -e "$pidfile" ]] || continue
    kill "$(cat "$pidfile")" 2>/dev/null || true
  done
  rm -rf "$TEST_ROOT"
}
trap cleanup EXIT

# ---------------------------------------------------------------------------
# Stubs
# ---------------------------------------------------------------------------

cat > "$FAKE_BIN/systemctl" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
LOG="${SYSTEMCTL_LOG:?}"
printf '%s\n' "$*" >> "$LOG"
SERVERS="${SERVERS:?}"

pid_file_for() { printf '%s/%s.pid' "$SERVERS" "$1"; }

is_running() {
  local port="$1" pf pid
  pf="$(pid_file_for "$port")"
  [[ -s "$pf" ]] || return 1
  pid="$(cat "$pf")"
  kill -0 "$pid" 2>/dev/null
}

stop_server() {
  local port="$1" pf pid i
  pf="$(pid_file_for "$port")"
  [[ -s "$pf" ]] || return 0
  pid="$(cat "$pf")"
  kill "$pid" 2>/dev/null || true
  for ((i = 0; i < 50; i++)); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.1
  done
  kill -9 "$pid" 2>/dev/null || true
  rm -f "$pf"
}

start_server() {
  local port="$1" docroot
  docroot="$SERVERS/$port"
  mkdir -p "$docroot"
  printf 'ok\n' > "$docroot/readyz"
  printf 'ok\n' > "$docroot/healthz"
  if [[ -f "${FAKE_FAIL_PORT_FILE:-/nonexistent}" ]] \
     && [[ "$(cat "$FAKE_FAIL_PORT_FILE")" == "$port" ]]; then
    return 0
  fi
  is_running "$port" && return 0
  python3 -m http.server "$port" --bind 127.0.0.1 --directory "$docroot" \
    >"$SERVERS/$port.log" 2>&1 &
  printf '%s\n' "$!" > "$(pid_file_for "$port")"
}

unit_port() {
  local unit="$1"
  [[ "$unit" == ma3@* ]] || return 1
  printf '%s' "${unit#ma3@}"
}

cmd="${1:-}"
shift || true
case "$cmd" in
  restart | start)
    unit="${1:-}"
    port="$(unit_port "$unit")" || { echo "fake systemctl: bad unit $unit" >&2; exit 1; }
    stop_server "$port"
    start_server "$port"
    ;;
  stop)
    unit="${1:-}"
    port="$(unit_port "$unit")" || { echo "fake systemctl: bad unit $unit" >&2; exit 1; }
    stop_server "$port"
    ;;
  enable)
    unit="${1:-}"
    unit_port "$unit" >/dev/null || { echo "fake systemctl: bad unit $unit" >&2; exit 1; }
    ;;
  disable)
    args="$*"
    unit="${args##* }"
    if [[ "$unit" == "ma3-active" ]]; then
      rm -f "${LEGACY_ACTIVE_FILE:-/nonexistent}"
      if [[ -f "${LEGACY_PORT_FILE:-/nonexistent}" ]]; then
        stop_server "$(cat "$LEGACY_PORT_FILE")"
      fi
    else
      port="$(unit_port "$unit")" || { echo "fake systemctl: bad unit $unit" >&2; exit 1; }
      stop_server "$port"
    fi
    ;;
  is-active)
    quiet=0
    if [[ "${1:-}" == "--quiet" ]]; then quiet=1; shift; fi
    unit="${1:-}"
    if [[ "$unit" == "ma3-active" ]]; then
      if [[ -f "${LEGACY_ACTIVE_FILE:-/nonexistent}" ]]; then
        (( quiet )) || echo active
        exit 0
      fi
      (( quiet )) || echo inactive
      exit 3
    fi
    port="$(unit_port "$unit")" || { (( quiet )) || echo unknown; exit 4; }
    if is_running "$port"; then
      (( quiet )) || echo active
      exit 0
    fi
    (( quiet )) || echo inactive
    exit 3
    ;;
  daemon-reload)
    ;;
  *)
    echo "fake systemctl: unsupported: $cmd $*" >&2
    exit 1
    ;;
esac
STUB
chmod 0755 "$FAKE_BIN/systemctl"

cat > "$FAKE_BIN/caddy" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "${CADDY_LOG:?}"
exit 0
STUB
chmod 0755 "$FAKE_BIN/caddy"

export PATH="$FAKE_BIN:$PATH"

# ---------------------------------------------------------------------------
# Test helpers
# ---------------------------------------------------------------------------

PASS=0
FAIL=0
OUTPUT=""
STATUS=0

ok() { PASS=$((PASS + 1)); printf 'ok - %s\n' "$1"; }
not_ok() { FAIL=$((FAIL + 1)); printf 'not ok - %s\n' "$1"; }

assert_eq() {
  local expected="$1" actual="$2" label="$3"
  if [[ "$expected" == "$actual" ]]; then
    ok "$label"
  else
    not_ok "$label (expected [$expected], got [$actual])"
  fi
}

assert_ne() {
  local unexpected="$1" actual="$2" label="$3"
  if [[ "$unexpected" != "$actual" ]]; then
    ok "$label"
  else
    not_ok "$label (unexpected [$actual])"
  fi
}

assert_contains() {
  local haystack="$1" needle="$2" label="$3"
  if [[ "$haystack" == *"$needle"* ]]; then
    ok "$label"
  else
    not_ok "$label (missing [$needle])"
  fi
}

assert_not_contains() {
  local haystack="$1" needle="$2" label="$3"
  if [[ "$haystack" != *"$needle"* ]]; then
    ok "$label"
  else
    not_ok "$label (unexpected [$needle])"
  fi
}

assert_file_contains() {
  local file="$1" needle="$2" label="$3"
  if [[ -f "$file" ]] && grep -Fq -- "$needle" "$file"; then
    ok "$label"
  else
    not_ok "$label (missing [$needle] in $file)"
  fi
}

assert_file_not_contains() {
  local file="$1" needle="$2" label="$3"
  if [[ ! -f "$file" ]] || ! grep -Fq -- "$needle" "$file"; then
    ok "$label"
  else
    not_ok "$label (unexpected [$needle] in $file)"
  fi
}

assert_file_exists() {
  local file="$1" label="$2"
  if [[ -f "$file" ]]; then ok "$label"; else not_ok "$label (missing $file)"; fi
}

assert_not_exists() {
  local file="$1" label="$2"
  if [[ ! -e "$file" && ! -L "$file" ]]; then ok "$label"; else not_ok "$label (exists $file)"; fi
}

assert_symlink_to() {
  local target="$1" link="$2" label="$3" actual
  if [[ -L "$link" ]]; then
    actual="$(readlink "$link")"
    if [[ "$actual" == "$target" ]]; then
      ok "$label"
    else
      not_ok "$label (link -> $actual)"
    fi
  else
    not_ok "$label (not a symlink)"
  fi
}

assert_order() {
  local first="$1" second="$2" file="$3" label="$4"
  local first_line second_line
  first_line="$(grep -nF -- "$first" "$file" | head -n1 | cut -d: -f1 || true)"
  second_line="$(grep -nF -- "$second" "$file" | head -n1 | cut -d: -f1 || true)"
  if [[ -n "$first_line" && -n "$second_line" && "$first_line" -lt "$second_line" ]]; then
    ok "$label"
  else
    not_ok "$label (first=$first_line second=$second_line)"
  fi
}

assert_ready() {
  local port="$1" label="$2"
  if curl -fsS --connect-timeout 1 --max-time 2 "http://127.0.0.1:$port/readyz" >/dev/null 2>&1; then
    ok "$label"
  else
    not_ok "$label"
  fi
}

assert_not_ready() {
  local port="$1" label="$2"
  if ! curl -fsS --connect-timeout 1 --max-time 2 "http://127.0.0.1:$port/readyz" >/dev/null 2>&1; then
    ok "$label"
  else
    not_ok "$label"
  fi
}

assert_status() {
  local expected="$1" label="$2"
  if [[ "$STATUS" -eq "$expected" ]]; then
    ok "$label"
  else
    not_ok "$label (expected exit $expected, got $STATUS: $OUTPUT)"
  fi
}

free_port() {
  python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
}

run_bluegreen() {
  set +e
  OUTPUT="$(bash "$BLUEGREEN" "$@" 2>&1)"
  STATUS=$?
  set -e
}

reset_sandbox() {
  local name="$1"
  RUN_DIR="$TEST_ROOT/run-$name"
  rm -rf "$RUN_DIR"
  mkdir -p "$RUN_DIR/data/bluegreen" "$RUN_DIR/logs" "$RUN_DIR/releases"
  STATE_DIR="$RUN_DIR/data/bluegreen"
  PORT_A="$(free_port)"
  PORT_B="$(free_port)"
  while [[ "$PORT_B" == "$PORT_A" ]]; do PORT_B="$(free_port)"; done
  UPSTREAM="$TEST_ROOT/upstream-$name.caddy"
  printf 'reverse_proxy 127.0.0.1:9999\n' > "$UPSTREAM"
  CADDYFILE="$TEST_ROOT/Caddyfile-$name"
  : > "$CADDYFILE"
  SYSTEMCTL_LOG="$TEST_ROOT/systemctl-$name.log"
  CADDY_LOG="$TEST_ROOT/caddy-$name.log"
  : > "$SYSTEMCTL_LOG"
  : > "$CADDY_LOG"
  FAKE_FAIL_PORT_FILE="$TEST_ROOT/fail-port-$name"
  rm -f "$FAKE_FAIL_PORT_FILE"
  LEGACY_ACTIVE_FILE="$TEST_ROOT/legacy-active-$name"
  LEGACY_PORT_FILE="$TEST_ROOT/legacy-port-$name"
  rm -f "$LEGACY_ACTIVE_FILE" "$LEGACY_PORT_FILE"
  export RUN_DIR STATE_DIR PORT_A PORT_B UPSTREAM CADDYFILE
  export SYSTEMCTL_LOG CADDY_LOG FAKE_FAIL_PORT_FILE LEGACY_ACTIVE_FILE LEGACY_PORT_FILE
  export CADDY_UPSTREAM_FILE="$UPSTREAM"
  export CADDY_RELOAD_CMD="caddy reload --config $CADDYFILE"
  export HEALTH_TIMEOUT_SEC=3
  export DRAIN_SEC=0
  export RELEASES_DIR="$RUN_DIR"
  export SERVICE_VERSION=""
  unset SMOKE_CMD PUBLIC_SMOKE_CMD RELEASE_DIR RELEASE_ID
}

make_release() {
  local name="$1" version="$2" dir
  dir="$TEST_ROOT/releases/$name"
  mkdir -p "$dir/bin"
  cat > "$dir/bin/ma3" <<EOF
#!/usr/bin/env bash
echo "stub ma3 $name \$*"
EOF
  chmod 0755 "$dir/bin/ma3"
  cat > "$dir/runtime.env" <<EOF
MA3_TEST_RELEASE=$name
MA3_SERVICE_VERSION=$version
EOF
  printf '%s\n' "$dir"
}

deploy_ok() {
  local dir="$1" id="$2" version="$3"
  export RELEASE_DIR="$dir" RELEASE_ID="$id" SERVICE_VERSION="$version"
  run_bluegreen deploy
  if [[ "$STATUS" -ne 0 ]]; then
    printf 'setup deploy %s failed:\n%s\n' "$id" "$OUTPUT" >&2
    exit 1
  fi
}

start_legacy_server() {
  local port="$1" docroot i
  docroot="$SERVERS/legacy-$port"
  mkdir -p "$docroot"
  printf 'ok\n' > "$docroot/readyz"
  python3 -m http.server "$port" --bind 127.0.0.1 --directory "$docroot" \
    >"$SERVERS/legacy-$port.log" 2>&1 &
  printf '%s\n' "$!" > "$SERVERS/$port.pid"
  printf '%s\n' "$port" > "$LEGACY_PORT_FILE"
  for ((i = 0; i < 50; i++)); do
    if curl -fsS --connect-timeout 1 --max-time 1 \
      "http://127.0.0.1:$port/readyz" >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.1
  done
  return 1
}

seed_active() {
  local port="$1" dir="$2" id="$3" version="$4"
  printf '%s\n' "$port" > "$STATE_DIR/active_port"
  printf '%s\n' "$id" > "$STATE_DIR/active_release"
  printf '%s\n' "$dir" > "$STATE_DIR/active_asset_dir"
  printf '%s\n' "$version" > "$STATE_DIR/active_service_version"
  printf '%s\n' "$dir/bin/ma3" > "$STATE_DIR/active_binary"
}

# ---------------------------------------------------------------------------
# Scenarios
# ---------------------------------------------------------------------------

test_deploy_success() {
  local r1 r2 p1 p2
  reset_sandbox deploy
  r1="$(make_release r1 1.0.0)"
  r2="$(make_release r2 2.0.0)"
  printf '[]\n' > "$STATE_DIR/prometheus-targets.json"

  deploy_ok "$r1" r1 1.0.0
  p1="$(cat "$STATE_DIR/active_port")"
  assert_eq "$r1" "$(cat "$STATE_DIR/active_asset_dir")" "first deploy records asset dir"
  assert_eq "r1" "$(cat "$STATE_DIR/active_release")" "first deploy records release"
  assert_eq "1.0.0" "$(cat "$STATE_DIR/active_service_version")" "first deploy records version"
  assert_eq "$r1" "$(cat "$STATE_DIR/slot_${p1}_asset_dir")" "slot asset dir written"
  assert_eq "r1" "$(cat "$STATE_DIR/slot_${p1}_release")" "slot release written"
  assert_eq "1.0.0" "$(cat "$STATE_DIR/slot_${p1}_service_version")" "slot version written"
  assert_file_contains "$UPSTREAM" "reverse_proxy 127.0.0.1:$p1" "upstream points at first slot"
  assert_symlink_to "$r1" "$RUN_DIR/current" "current symlink points at r1"
  assert_not_exists "$RUN_DIR/previous" "previous symlink absent after first deploy"
  assert_file_contains "$SYSTEMCTL_LOG" "restart ma3@$p1" "idle unit restarted"
  assert_file_contains "$SYSTEMCTL_LOG" "enable ma3@$p1" "new unit enabled"
  assert_file_contains "$STATE_DIR/prometheus-targets.json" "127.0.0.1:$p1" "prometheus target updated"
  assert_ready "$p1" "first slot answers /readyz"

  deploy_ok "$r2" r2 2.0.0
  p2="$(cat "$STATE_DIR/active_port")"
  assert_ne "$p1" "$p2" "second deploy uses the other port"
  assert_eq "$p1" "$(cat "$STATE_DIR/previous_port")" "previous port is the old slot"
  assert_eq "r1" "$(cat "$STATE_DIR/previous_release")" "previous release is r1"
  assert_eq "r2" "$(cat "$STATE_DIR/active_release")" "active release is r2"
  assert_eq "$r2" "$(cat "$STATE_DIR/active_asset_dir")" "active asset dir is r2"
  assert_eq "2.0.0" "$(cat "$STATE_DIR/active_service_version")" "active version is 2.0.0"
  assert_symlink_to "$r2" "$RUN_DIR/current" "current symlink points at r2"
  assert_symlink_to "$r1" "$RUN_DIR/previous" "previous symlink points at r1"
  assert_file_contains "$UPSTREAM" "reverse_proxy 127.0.0.1:$p2" "upstream switched to second slot"
  assert_file_contains "$SYSTEMCTL_LOG" "enable ma3@$p2" "second unit enabled"
  assert_file_contains "$SYSTEMCTL_LOG" "disable --now ma3@$p1" "old unit disabled"
  assert_order "enable ma3@$p2" "disable --now ma3@$p1" "$SYSTEMCTL_LOG" \
    "enable happens before old-slot disable"
  assert_ready "$p2" "second slot answers /readyz"
  assert_not_ready "$p1" "first slot stopped after drain"
  assert_file_contains "$STATE_DIR/prometheus-targets.json" "127.0.0.1:$p2" \
    "prometheus target follows the active slot"
}

test_readyz_failure() {
  local r1 r2 p1 p2
  reset_sandbox readyz
  r1="$(make_release r1 1.0.0)"
  r2="$(make_release r2 2.0.0)"
  deploy_ok "$r1" r1 1.0.0
  p1="$(cat "$STATE_DIR/active_port")"
  p2="$PORT_A"
  [[ "$p1" == "$PORT_A" ]] && p2="$PORT_B"

  printf '%s\n' "$p2" > "$FAKE_FAIL_PORT_FILE"
  export RELEASE_DIR="$r2" RELEASE_ID=r2 SERVICE_VERSION=2.0.0
  run_bluegreen deploy
  assert_ne "0" "$STATUS" "readyz failure exits non-zero"
  assert_eq "$p1" "$(cat "$STATE_DIR/active_port")" "live port untouched"
  assert_eq "r1" "$(cat "$STATE_DIR/active_release")" "live release untouched"
  assert_file_contains "$UPSTREAM" "reverse_proxy 127.0.0.1:$p1" "Caddy still points at live slot"
  assert_ready "$p1" "live slot still ready"
  assert_not_ready "$p2" "failed slot is stopped"
  assert_file_contains "$SYSTEMCTL_LOG" "stop ma3@$p2" "failed slot stopped"
  assert_file_not_contains "$SYSTEMCTL_LOG" "disable --now ma3@$p1" "live unit not disabled"
}

test_public_smoke_failure() {
  local r1 r2 p1 p2 reloads
  reset_sandbox public
  r1="$(make_release r1 1.0.0)"
  r2="$(make_release r2 2.0.0)"
  deploy_ok "$r1" r1 1.0.0
  p1="$(cat "$STATE_DIR/active_port")"
  p2="$PORT_A"
  [[ "$p1" == "$PORT_A" ]] && p2="$PORT_B"

  export RELEASE_DIR="$r2" RELEASE_ID=r2 SERVICE_VERSION=2.0.0
  export PUBLIC_SMOKE_CMD="false"
  run_bluegreen deploy
  assert_ne "0" "$STATUS" "public smoke failure exits non-zero"
  assert_eq "$p1" "$(cat "$STATE_DIR/active_port")" "live port untouched"
  assert_eq "r1" "$(cat "$STATE_DIR/active_release")" "live release untouched"
  assert_file_contains "$UPSTREAM" "reverse_proxy 127.0.0.1:$p1" "Caddy switched back to live slot"
  assert_ready "$p1" "live slot still ready"
  assert_not_ready "$p2" "failed slot is stopped"
  assert_file_contains "$SYSTEMCTL_LOG" "stop ma3@$p2" "failed slot stopped"
  assert_file_not_contains "$SYSTEMCTL_LOG" "enable ma3@$p2" "failed slot never enabled"
  reloads="$(grep -c . "$CADDY_LOG" || true)"
  if [[ "$reloads" -ge 2 ]]; then
    ok "Caddy reloaded on switch and on rollback"
  else
    not_ok "Caddy reloaded on switch and on rollback (reloads=$reloads)"
  fi
  unset PUBLIC_SMOKE_CMD
}

test_status_and_rollback() {
  local r1 r2 p1 p2
  reset_sandbox rollback
  r1="$(make_release r1 1.0.0)"
  r2="$(make_release r2 2.0.0)"
  deploy_ok "$r1" r1 1.0.0
  deploy_ok "$r2" r2 2.0.0
  p1="$(cat "$STATE_DIR/previous_port")"
  p2="$(cat "$STATE_DIR/active_port")"

  run_bluegreen status
  assert_status 0 "status exits 0"
  assert_contains "$OUTPUT" "active_port=$p2" "status prints active port"
  assert_contains "$OUTPUT" "active_release=r2" "status prints active release"
  assert_contains "$OUTPUT" "previous_port=$p1" "status prints previous port"
  assert_contains "$OUTPUT" "previous_release=r1" "status prints previous release"
  assert_contains "$OUTPUT" "ma3@$p2=active" "status marks active unit active"
  assert_contains "$OUTPUT" "ma3@$p1=inactive" "status marks old unit inactive"

  run_bluegreen rollback
  assert_status 0 "rollback exits 0"
  assert_eq "$p1" "$(cat "$STATE_DIR/active_port")" "rollback activates previous port"
  assert_eq "r1" "$(cat "$STATE_DIR/active_release")" "rollback activates previous release"
  assert_eq "$p2" "$(cat "$STATE_DIR/previous_port")" "rollback records old active port"
  assert_eq "r2" "$(cat "$STATE_DIR/previous_release")" "rollback records old active release"
  assert_file_contains "$UPSTREAM" "reverse_proxy 127.0.0.1:$p1" "Caddy switched to rollback slot"
  assert_symlink_to "$r1" "$RUN_DIR/current" "current symlink follows rollback"
  assert_symlink_to "$r2" "$RUN_DIR/previous" "previous symlink follows rollback"
  assert_ready "$p1" "rollback slot answers /readyz"
  assert_not_ready "$p2" "old active slot stopped"
  assert_file_contains "$SYSTEMCTL_LOG" "enable ma3@$p1" "rollback unit enabled"
  assert_file_contains "$SYSTEMCTL_LOG" "disable --now ma3@$p2" "old active unit disabled"
}

test_migrate_from_legacy_unit() {
  local r0 r1 legacy_port new_port
  reset_sandbox legacy
  r1="$(make_release r1 1.0.0)"
  legacy_port="$PORT_A"
  new_port="$PORT_B"
  seed_active "$legacy_port" "$r1" r1 1.0.0
  r0="$(make_release r0 0.9.0)"
  printf '%s\n' r0 > "$STATE_DIR/previous_release"
  printf '%s\n' "$r0" > "$STATE_DIR/previous_asset_dir"
  ln -sfn "$r0" "$RUN_DIR/previous"
  start_legacy_server "$legacy_port"
  : > "$LEGACY_ACTIVE_FILE"

  run_bluegreen migrate-from-legacy-unit
  assert_eq "r0" "$(cat "$STATE_DIR/previous_release")" "migration keeps the earlier rollback target"
  assert_eq "$r0" "$(cat "$STATE_DIR/previous_asset_dir")" "migration keeps previous asset dir"
  assert_symlink_to "$r0" "$RUN_DIR/previous" "previous symlink untouched by migration"
  assert_status 0 "migration exits 0"
  assert_eq "$new_port" "$(cat "$STATE_DIR/active_port")" "migration moves active port to idle slot"
  assert_eq "r1" "$(cat "$STATE_DIR/active_release")" "migration keeps the release"
  assert_eq "$r1" "$(cat "$STATE_DIR/slot_${legacy_port}_asset_dir")" "legacy port slot state recorded"
  assert_eq "$r1" "$(cat "$STATE_DIR/slot_${new_port}_asset_dir")" "idle port slot state recorded"
  assert_eq "r1" "$(cat "$STATE_DIR/slot_${new_port}_release")" "idle port slot release recorded"
  assert_file_contains "$UPSTREAM" "reverse_proxy 127.0.0.1:$new_port" "Caddy moved to the new unit"
  assert_file_contains "$SYSTEMCTL_LOG" "restart ma3@$new_port" "idle unit restarted"
  assert_file_contains "$SYSTEMCTL_LOG" "disable --now ma3-active" "legacy unit disabled"
  assert_file_contains "$SYSTEMCTL_LOG" "enable ma3@$new_port" "new unit enabled"
  assert_file_not_contains "$SYSTEMCTL_LOG" "restart ma3@$legacy_port" \
    "never restarts the legacy port unit"
  assert_not_exists "$LEGACY_ACTIVE_FILE" "legacy active marker cleared"
  assert_ready "$new_port" "new unit answers /readyz"
  assert_not_ready "$legacy_port" "legacy process stopped"
  assert_symlink_to "$r1" "$RUN_DIR/current" "current symlink points at migrated release"

  run_bluegreen migrate-from-legacy-unit
  assert_status 0 "second migration exits 0"
  assert_contains "$OUTPUT" "nothing to migrate" "migration is idempotent"
}

test_run_slot() {
  local r port log_file status
  reset_sandbox runslot
  r="$TEST_ROOT/releases/runslot"
  mkdir -p "$r/bin"
  cat > "$r/bin/ma3" <<'EOF'
#!/usr/bin/env bash
echo "LISTEN=$MA3_LISTEN"
echo "VERSION=$MA3_SERVICE_VERSION"
echo "PWD=$PWD"
echo "ARGS=$*"
EOF
  chmod 0755 "$r/bin/ma3"
  printf 'MA3_TEST_RELEASE=runslot\n' > "$r/runtime.env"
  port="$PORT_A"
  printf '%s\n' "$r" > "$STATE_DIR/slot_${port}_asset_dir"
  printf '%s\n' runslot > "$STATE_DIR/slot_${port}_release"
  printf '%s\n' 9.9.9 > "$STATE_DIR/slot_${port}_service_version"

  set +e
  RUN_DIR="$RUN_DIR" bash "$RUN_SLOT" "$port"
  status=$?
  set -e
  log_file="$RUN_DIR/logs/ma3-$port.log"
  assert_eq "0" "$status" "run-slot exits 0"
  assert_file_contains "$log_file" "LISTEN=127.0.0.1:$port" "run-slot exports MA3_LISTEN"
  assert_file_contains "$log_file" "VERSION=9.9.9" "run-slot exports slot service version"
  assert_file_contains "$log_file" "PWD=$r" "run-slot changes into the release directory"
  assert_file_contains "$log_file" "ARGS=serve" "run-slot execs ma3 serve"

  set +e
  RUN_DIR="$RUN_DIR" bash "$RUN_SLOT" "$PORT_B" >/dev/null 2>&1
  status=$?
  set -e
  assert_ne "0" "$status" "run-slot refuses an unrecorded slot"
}

# ---------------------------------------------------------------------------
# Run
# ---------------------------------------------------------------------------

test_deploy_success
test_readyz_failure
test_public_smoke_failure
test_status_and_rollback
test_migrate_from_legacy_unit
test_run_slot

printf '\n%d passed, %d failed\n' "$PASS" "$FAIL"
[[ "$FAIL" -eq 0 ]]
