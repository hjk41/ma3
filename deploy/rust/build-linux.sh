#!/usr/bin/env bash
# Build the ma3 v2 server for Linux x86_64 inside Docker.
#
# The build uses the same Rust toolchain as CI (1.99.1), an offline sqlx
# metadata check (SQLX_OFFLINE=true) and persistent cargo/target caches under
# .tools/linux-build so repeated builds are fast.
#
# Usage: ./deploy/rust/build-linux.sh
# Prints:  artifact path, size, sha256 and `file` output.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
RUST_VERSION="${RUST_VERSION:-1.99.1}"
PLATFORM="${PLATFORM:-linux/amd64}"
IMAGE="${IMAGE:-rust:${RUST_VERSION}-bookworm}"
CACHE_DIR="${CARGO_CACHE_DIR:-$ROOT/.tools/linux-build/cargo}"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/.tools/linux-build/target-v2}"

mkdir -p "$CACHE_DIR" "$TARGET_DIR"

echo "building ma3 for linux/amd64 with $IMAGE"
docker run --rm \
  --platform "$PLATFORM" \
  -v "$ROOT:/work" \
  -w /work \
  -v "$CACHE_DIR:/cache" \
  -v "$TARGET_DIR:/target" \
  -e CARGO_HOME=/cache \
  -e CARGO_TARGET_DIR=/target \
  -e SQLX_OFFLINE=true \
  "$IMAGE" \
  bash -lc 'export PATH=/usr/local/cargo/bin:$PATH; cargo build --release --locked -p ma3 --bin ma3'

ARTIFACT="$TARGET_DIR/release/ma3"
if [[ ! -f "$ARTIFACT" ]]; then
  echo "build finished but artifact is missing: $ARTIFACT" >&2
  exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
  SHA="$(sha256sum "$ARTIFACT" | awk '{print $1}')"
else
  SHA="$(shasum -a 256 "$ARTIFACT" | awk '{print $1}')"
fi
SIZE="$(wc -c < "$ARTIFACT" | tr -d ' ')"

echo "artifact: $ARTIFACT"
echo "size: $SIZE bytes"
echo "sha256: $SHA"
file "$ARTIFACT"
