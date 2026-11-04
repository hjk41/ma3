#!/usr/bin/env bash
# Runs ON the production host. Copies the live v1 DB into a scratch database,
# runs v2 migrate + migrate-v1 there, prints the verification report, then
# drops the scratch DB. The live database (ma3db) is only read by pg_dump.
set -euo pipefail
DIR=/opt/ma3_deploy/candidates/v2-rehearsal
set -a; . /opt/ma3_deploy/ma3-rust.env; set +a
LIVE="${MA3_DATABASE_URL/postgresql+psycopg:/postgresql:}"
SCRATCH="${LIVE%/*}/ma3_rehearsal"
[[ "$SCRATCH" != "$LIVE" ]] || { echo "refusing: scratch == live" >&2; exit 2; }
psql "$LIVE" -XqAt -c "DROP DATABASE IF EXISTS ma3_rehearsal" -c "CREATE DATABASE ma3_rehearsal"
trap 'psql "$LIVE" -XqAt -c "DROP DATABASE IF EXISTS ma3_rehearsal WITH (FORCE)" >/dev/null 2>&1 || true' EXIT
pg_dump "$LIVE" --no-owner --no-privileges | psql -XqAt "$SCRATCH" >/dev/null
echo "scratch copy: $(psql "$SCRATCH" -XAtc 'select count(*) from public.records') v1 records"
export MA3_DATABASE_URL="$SCRATCH"
MA3_SECRET_KEY="$(openssl rand -hex 32)"; export MA3_SECRET_KEY
export MA3_V1_API_KEY_ENCRYPTION_SECRET="${MA3_API_KEY_ENCRYPTION_SECRET:-}"
export MA3_PUBLIC_BASE_URL=https://ma3.io
start=$(date +%s)
"$DIR/ma3" migrate
"$DIR/ma3" migrate-v1 --json > "$DIR/report.json" || echo "migrate-v1 exit=$?"
mid=$(date +%s)
"$DIR/ma3" migrate-v1 --verify-only --json > "$DIR/verify.json" || echo "verify exit=$?"
end=$(date +%s)
echo "timing: migrate+migrate-v1 $((mid-start))s, verify $((end-mid))s"
psql "$SCRATCH" -XAt -c "select 'public tables untouched (v1 records)', count(*) from public.records" \
  -c "select 'v2 records', count(*) from ma3v2.records" \
  -c "select 'v2 attestations', count(*) from ma3v2.attestations" \
  -c "select 'v2 links', count(*) from ma3v2.record_links" \
  -c "select 'v2 status', status, count(*) from ma3v2.records group by status" \
  -c "select 'v2 outcome', outcome, count(*) from ma3v2.records group by outcome order by 3 desc" \
  -c "select 'v2 api_keys', count(*) from ma3v2.api_keys" \
  -c "select 'v2 users / tombstones', count(*), count(*) filter (where handle like 'deleted-%') from ma3v2.users" \
  -c "select 'jobs queued', kind, count(*) from ma3v2.jobs group by kind"
