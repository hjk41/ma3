#!/usr/bin/env bash
# ma3 client sync wrapper - bootstraps and invokes the Rust runtime.
set -euo pipefail
CONFIG="${MA3_CLIENT_CONFIG:-${HOME}/.ma3/ma3-client.env}"
if [[ -f "${CONFIG}" ]]; then
  set -a; source "${CONFIG}"; set +a
fi
BASE_URL="${MA3_BASE_URL:-${MA3_PUBLIC_BASE_URL:-http://127.0.0.1:8000}}"
BASE_URL="${BASE_URL%/}"
INSTALL_DIR="${MA3_CLIENT_INSTALL_DIR:-${HOME}/.ma3}"
BIN_DIR="${MA3_BIN_DIR:-${INSTALL_DIR}/bin}"
mkdir -p "${BIN_DIR}"
BIN="${BIN_DIR}/ma3-client"
cmd="${1:-sync}"
if [[ "${cmd}" == "gate" && ! -x "${BIN}" ]]; then
  printf '%s\n' '{"permission":"allow"}'
  exit 0
fi

sha256_file() {
  if command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    sha256sum "$1" | awk '{print $1}'
  fi
}

if [[ ! -x "${BIN}" || "${cmd}" != "gate" ]]; then
  command -v curl >/dev/null 2>&1 || { echo "curl is required to bootstrap ma3-client" >&2; exit 1; }
  os="$(uname -s | tr '[:upper:]' '[:lower:]')"
  arch="$(uname -m)"
  case "$os" in darwin) os=apple-darwin;; linux) os=unknown-linux-gnu;; esac
  case "$arch" in x86_64|amd64) arch=x86_64;; arm64|aarch64) arch=aarch64;; esac
  target="${arch}-${os}"
  manifest="$(mktemp)"
  part="${BIN}.part.$$"
  trap 'rm -f "${manifest}" "${part}"' EXIT
  curl -fsSL "${BASE_URL}/client/rust/manifest.txt" -o "${manifest}"
  url="$(awk -v target="$target" '$1==target {print $2; exit}' "$manifest")"
  expected="$(awk -v target="$target" '$1==target {print $3; exit}' "$manifest")"
  if [[ -z "$url" || -z "$expected" ]]; then
    echo "No Rust artifact for target ${target} at ${BASE_URL}/client/rust/manifest.txt" >&2
    echo "The server operator must build it with deploy/rust/build-artifacts.sh." >&2
    exit 1
  fi
  if [[ "$url" != /* ]]; then
    echo "Invalid Rust artifact URL for target ${target}: ${url}" >&2
    exit 1
  fi
  actual=""
  if [[ -x "${BIN}" ]]; then
    actual="$(sha256_file "${BIN}")"
  fi
  if [[ "$actual" != "$expected" ]]; then
    curl -fsSL "${BASE_URL}${url}" -o "${part}"
    actual="$(sha256_file "${part}")"
    [[ "$actual" == "$expected" ]] || { echo "artifact sha256 mismatch" >&2; exit 1; }
    chmod 0755 "${part}"
    mv "${part}" "${BIN}"
  fi
fi

case "${cmd}" in
  check) exec "${BIN}" client-check "${@:2}" ;;
  gate) exec "${BIN}" gate "${@:2}" ;;
  self-update|sync|"") exec "${BIN}" sync "${@:2}" ;;
  *) exec "${BIN}" "$@" ;;
esac
