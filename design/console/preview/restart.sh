#!/usr/bin/env bash
# Rebuild and restart the local preview server on :8090 (templates and static files are compiled in).
set -euo pipefail
cd "$(dirname "$0")/../../.."
source design/console/preview/env.sh
cargo build -p ma3 2>&1 | grep -E '^(error|warning)' -A6 || true
test -x target/debug/ma3
pkill -f 'target/debug/ma3 serve' || true
sleep 0.5
MA3_ADMIN_USER_IDS=user:local:hct nohup ./target/debug/ma3 serve > /tmp/ma3preview.log 2>&1 &
for _ in $(seq 1 40); do
  curl -sf -o /dev/null http://127.0.0.1:8090/healthz && { echo "preview ready on http://127.0.0.1:8090"; exit 0; }
  sleep 0.25
done
echo "preview failed to start; see /tmp/ma3preview.log" >&2
exit 1
