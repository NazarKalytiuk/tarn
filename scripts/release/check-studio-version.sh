#!/usr/bin/env bash
# Fail unless every version file of Tarn Studio has the version of TAG.
#
#   scripts/release/check-studio-version.sh studio-v0.1.0
set -euo pipefail

[ $# -eq 1 ] || { echo "usage: $0 TAG" >&2; exit 2; }
WANT="${1#studio-v}"

cd "$(dirname "${BASH_SOURCE[0]}")/../../tarn-desktop"

FAILED=0
check() {
  echo "$1: $2"
  if [ "$2" != "$WANT" ]; then
    echo "error: $1 has version $2, the tag $WANT" >&2
    FAILED=1
  fi
}

check src-tauri/Cargo.toml "$(sed -n '/^\[package\]/,/^\[/p' src-tauri/Cargo.toml \
  | sed -n 's/^version *= *"\([^"]*\)".*/\1/p' | head -n 1)"
check package.json "$(node -p "require('./package.json').version")"
check src-tauri/tauri.conf.json "$(node -p "require('./src-tauri/tauri.conf.json').version")"
exit "$FAILED"
