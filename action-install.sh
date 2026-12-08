#!/usr/bin/env bash
# Installs Tarn for the GitHub Action by delegating to install.sh, so the
# action and `curl | sh` share one download-and-verify path.
set -euo pipefail

ACTION_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Install into a runner-owned directory: no sudo, and the same code path
# on Linux, macOS and Windows (Git Bash) runners.
INSTALL_DIR="${RUNNER_TEMP:-$HOME}/tarn-bin"
if command -v cygpath >/dev/null 2>&1; then
  # Windows runners hand out native paths (C:\...); Git Bash wants
  # POSIX ones, GITHUB_PATH wants native ones.
  INSTALL_DIR="$(cygpath -u "$INSTALL_DIR")"
  NATIVE_INSTALL_DIR="$(cygpath -w "$INSTALL_DIR")"
else
  NATIVE_INSTALL_DIR="$INSTALL_DIR"
fi

TARN_INSTALL_DIR="$INSTALL_DIR" TARN_VERSION="${TARN_VERSION:-latest}" \
  sh "${ACTION_DIR}/install.sh"

echo "$NATIVE_INSTALL_DIR" >> "$GITHUB_PATH"
"$INSTALL_DIR/tarn" --version
