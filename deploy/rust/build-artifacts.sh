#!/usr/bin/env bash
# Build real Rust client artifacts for distribution. Never fabricates binaries.
# Usage: ./deploy/rust/build-artifacts.sh [target ...]
#   No target -> host target. Targets must be installed via rustup.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"
DIST="${MA3_RUST_DIST_DIR:-$ROOT/code/rust/dist}"
mkdir -p "$DIST"
targets=("$@")
if [[ ${#targets[@]} -eq 0 ]]; then
  targets=("$(rustc -vV | awk '/^host:/{print $2}')")
fi
for target in "${targets[@]}"; do
  echo "building ma3-client for $target"
  cargo build -p ma3 --release --bin ma3 --target "$target"
  src="target/$target/release/ma3"
  [[ -f "$src" ]] || { echo "missing $src" >&2; exit 1; }
  mkdir -p "$DIST/$target"
  cp "$src" "$DIST/$target/ma3"
  chmod 0755 "$DIST/$target/ma3"
  if command -v shasum >/dev/null 2>&1; then
    sha=$(shasum -a 256 "$DIST/$target/ma3" | awk '{print $1}')
  else
    sha=$(sha256sum "$DIST/$target/ma3" | awk '{print $1}')
  fi
  printf '%s  %s\n' "$sha" "$target/ma3" > "$DIST/$target/SHA256SUMS"
  tar -czf "$DIST/ma3-client-$target.tar.gz" -C "$DIST/$target" ma3 SHA256SUMS
  echo "$target sha256=$sha"
done
echo "artifacts written to $DIST"
