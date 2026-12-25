#!/usr/bin/env bash
# The checks CI runs on Linux and Windows, for macOS.
#
#   scripts/ci/macos.sh
#
# GitHub's macOS runners are too scarce to wait for, so this runs on a
# Mac: before merging a change that may behave differently on macOS, and
# in scripts/release/macos.sh before a release. Formatting, lints and the
# audit do not depend on the system; CI has them on Linux.
set -euo pipefail

[ "$(uname -s)" = "Darwin" ] || { echo "error: this needs macOS" >&2; exit 1; }

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT_DIR"

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

step() {
  printf '\n==> %s\n' "$*"
}

step "Rust tests"
cargo build --workspace
cargo test --workspace --no-fail-fast

step "Release build and smoke test"
cargo build --release -p tarn -p tarn-mcp -p tarn-lsp -p demo-server
bash scripts/ci/smoke.sh

step "VS Code extension"
(
  cd editors/vscode
  npm ci
  npm run lint
  npm run test:unit
  npm run build
)

# As users of the action get it: the latest release, through install.sh.
step "GitHub Action"
RUNNER_TEMP="$TMP_DIR" GITHUB_PATH="$TMP_DIR/path" bash action-install.sh
PATH="$TMP_DIR/tarn-bin:$PATH" TARN_PATH=.github/action-smoke TARN_ARGS=--dry-run \
  bash action-run.sh

step "All macOS checks passed"
