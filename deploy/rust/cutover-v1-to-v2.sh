#!/usr/bin/env bash
# ma3 v1 -> v2 production cutover. Runs ON the production host as root.
# Usage: cutover.sh prepare <sha> | cutover <sha> | rollback
#   prepare : create release dir + ma3-v2.env (no service impact)
#   cutover : maintenance page -> stop v1 -> backup -> migrate -> migrate-v1 ->
#             switch blue/green state + current symlink -> start v2 -> smoke -> restore Caddy
#   rollback: maintenance -> point state/current back to v1 -> start v1 -> restore Caddy
set -euo pipefail
ROOT=/opt/ma3_deploy
STATE=$ROOT/data/bluegreen
UPSTREAM=$STATE/upstream.caddy
V1_ENV=$ROOT/ma3-rust.env
V2_ENV=$ROOT/ma3-v2.env
CAND=${CAND:-$ROOT/candidates/v2-rehearsal}
PORT=8000
log() { printf '[%s] %s\n' "$(date -u +%H:%M:%S)" "$*"; }

maintenance_on() {
  cp "$UPSTREAM" "$STATE/upstream.caddy.pre-maintenance"
  cat > "$UPSTREAM" <<'EOF'
header Retry-After "120"
respond "ma3 is being upgraded to 2.0; back in a few minutes." 503
EOF
  if ! caddy reload --config /etc/caddy/Caddyfile >/dev/null 2>&1; then
    cp "$STATE/upstream.caddy.pre-maintenance" "$UPSTREAM"
    caddy reload --config /etc/caddy/Caddyfile >/dev/null 2>&1 || true
    echo "maintenance snippet rejected by caddy; nothing changed" >&2
    exit 1
  fi
  log "maintenance page on"
}
maintenance_off() {
  printf 'reverse_proxy 127.0.0.1:%s\n' "$PORT" > "$UPSTREAM"
  caddy reload --config /etc/caddy/Caddyfile >/dev/null 2>&1
  log "caddy upstream -> 127.0.0.1:$PORT"
}
wait_ready() {
  for _ in $(seq 1 60); do
    curl -fs "http://127.0.0.1:$PORT/readyz" >/dev/null 2>&1 && return 0
    sleep 1
  done
  return 1
}
set_state() { # release_dir release_id
  local dir="$1" id="$2"
  printf '%s\n' "$dir/bin/ma3" > "$STATE/active_binary"
  printf '%s\n' "$dir" > "$STATE/active_asset_dir"
  printf '%s\n' "$id" > "$STATE/active_release"
  printf '%s\n' "$PORT" > "$STATE/active_port"
  ln -sfn "$dir" "$ROOT/current"
}

case "${1:-}" in
prepare)
  SHA="${2:?sha}"; REL=$ROOT/releases/v2-$SHA
  mkdir -p "$REL/bin"
  install -m 0755 "$CAND/ma3" "$REL/bin/ma3"
  printf 'source %s\nMA3_GIT_COMMIT=%s\n' "$V2_ENV" "$SHA" > "$REL/runtime.env"
  if [[ ! -f "$V2_ENV" ]]; then
    set -a; . "$V1_ENV"; set +a
    umask 077
    {
      echo "MA3_MODE=saas"
      echo "MA3_DATABASE_URL=${MA3_DATABASE_URL/postgresql+psycopg:/postgresql:}"
      echo "MA3_PUBLIC_BASE_URL=${MA3_PUBLIC_BASE_URL}"
      echo "MA3_SECRET_KEY=$(openssl rand -hex 32)"
      echo "MA3_ADMIN_USER_IDS=$(printf '%s' "${MA3_AUTH_ADMIN_USERS}" | tr ',' '\n' | sed '/^$/d; s/^user://; s/^/user:/' | paste -sd, -)"
      echo "MA3_AUTHING_ISSUER=${MA3_AUTHING_ISSUER}"
      echo "MA3_AUTHING_CLIENT_ID=${MA3_AUTHING_APP_ID}"
      echo "MA3_AUTHING_CLIENT_SECRET=${MA3_AUTHING_APP_SECRET}"
      echo "MA3_EMBEDDING_BASE_URL=${MA3_EMBEDDING_BASE_URL}"
      echo "MA3_EMBEDDING_API_KEY=${MA3_EMBEDDING_API_KEY}"
      echo "MA3_EMBEDDING_MODEL=${MA3_EMBEDDING_MODEL}"
      echo "MA3_EMBEDDING_DIM=${MA3_EMBEDDING_DIM}"
      echo "MA3_DB_MAX_CONNECTIONS=20"
      echo "MA3_LOG_FORMAT=json"
    } > "$V2_ENV"
    chmod 600 "$V2_ENV"
  fi
  ( set -a; . "$V2_ENV"; set +a; "$REL/bin/ma3" check-config >/dev/null ) && log "check-config ok"
  log "prepared $REL"
  ;;
cutover)
  SHA="${2:?sha}"; REL=$ROOT/releases/v2-$SHA
  [[ -x "$REL/bin/ma3" && -f "$V2_ENV" ]] || { echo "run prepare first" >&2; exit 2; }
  V1_REL="$(cat "$STATE/active_release")"; V1_DIR="$(cat "$STATE/active_asset_dir")"
  [[ "$V1_REL" != v2-* ]] || { echo "already on v2 ($V1_REL)" >&2; exit 2; }
  printf '%s\n' "$V1_DIR" > "$STATE/v1_rollback_asset_dir"
  printf '%s\n' "$V1_REL" > "$STATE/v1_rollback_release"
  maintenance_on
  systemctl stop ma3-active; log "v1 stopped ($V1_REL)"
  set -a; . "$V2_ENV"; set +a
  mkdir -p "$ROOT/data/backups"
  BK="$ROOT/data/backups/pre-v2-$(date -u +%Y%m%dT%H%M%SZ).dump"
  pg_dump -Fc "$MA3_DATABASE_URL" -f "$BK"; log "backup $BK ($(du -h "$BK" | cut -f1))"
  "$REL/bin/ma3" migrate; log "schema migrated"
  V1SECRET="$(set -a; . "$V1_ENV"; printf '%s' "${MA3_API_KEY_ENCRYPTION_SECRET:-}")"
  if ! MA3_V1_API_KEY_ENCRYPTION_SECRET="$V1SECRET" "$REL/bin/ma3" migrate-v1 --json > "$ROOT/data/backups/migrate-v1-report.json"; then
    log "migrate-v1 FAILED; restarting v1"; set_state "$V1_DIR" "$V1_REL"
    systemctl start ma3-active; wait_ready; maintenance_off; exit 1
  fi
  log "migrate-v1 passed"
  printf '%s\n' "$V1_DIR/bin/ma3" > "$STATE/previous_binary"
  printf '%s\n' "$V1_DIR" > "$STATE/previous_asset_dir"
  printf '%s\n' "$V1_REL" > "$STATE/previous_release"
  ln -sfn "$V1_DIR" "$ROOT/previous"
  set_state "$REL" "v2-$SHA"
  printf '%s\n' "2.0.0" > "$STATE/active_service_version"
  systemctl start ma3-active
  if ! wait_ready; then
    log "v2 not ready; rolling back"; systemctl stop ma3-active
    set_state "$V1_DIR" "$V1_REL"; printf '%s\n' "1.0.0" > "$STATE/active_service_version"
    systemctl start ma3-active; wait_ready; maintenance_off; exit 1
  fi
  log "v2 ready: $(curl -s http://127.0.0.1:$PORT/healthz)"
  code=$(curl -s -o /dev/null -w '%{http_code}' -X POST "http://127.0.0.1:$PORT/mcp")
  [[ "$code" == 401 ]] || { log "unexpected /mcp code $code"; }
  maintenance_off
  psql "$MA3_DATABASE_URL" -XqAt -c "SET search_path=ma3v2; INSERT INTO admin_audit(actor_id, action, target, detail) VALUES ('system', 'cutover_completed', 'v2-$SHA', jsonb_build_object('backup', '$BK', 'v1_release', '$V1_REL'))"
  log "cutover complete"
  ;;
rollback)
  DIR="$(cat "$STATE/v1_rollback_asset_dir")"; REL_ID="$(cat "$STATE/v1_rollback_release")"
  if ! systemctl is-active --quiet ma3-active && [[ -f /etc/systemd/system/ma3@.service ]]; then
    # After `bluegreen.sh migrate-from-legacy-unit` both slots are ma3@<port>
    # units: rolling back to v1 is a zero-downtime deploy of the v1 release dir.
    RUN_DIR=$ROOT CADDY_UPSTREAM_FILE=$UPSTREAM RELEASE_DIR="$DIR" RELEASE_ID="$REL_ID" \
      SERVICE_VERSION=1.0.0 "$ROOT/bin/bluegreen.sh" deploy
    log "rolled back to $REL_ID"
    exit 0
  fi
  maintenance_on
  systemctl stop ma3-active
  set_state "$DIR" "$REL_ID"; printf '%s\n' "1.0.0" > "$STATE/active_service_version"
  systemctl start ma3-active
  wait_ready || log "WARNING: v1 not ready"
  maintenance_off
  log "rolled back to $REL_ID"
  ;;
*) echo "usage: $0 prepare <sha> | cutover <sha> | rollback" >&2; exit 2 ;;
esac
