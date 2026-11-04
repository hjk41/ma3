#!/usr/bin/env bash
set -euo pipefail
CONFIG="${MA3_CLIENT_CONFIG:-${HOME}/.ma3/ma3-client.env}"
if [[ -f "${CONFIG}" ]]; then set -a; source "${CONFIG}"; set +a; fi
BIN="${MA3_BIN_DIR:-${MA3_CLIENT_INSTALL_DIR:-$HOME/.ma3}/bin}/ma3-client"
if [[ ! -x "$BIN" ]]; then
  printf '%s\n' '{"permission":"allow"}'
  exit 0
fi
exec "$BIN" gate
