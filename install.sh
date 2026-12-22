#!/bin/sh
# Tarn installer.
#
#   curl -fsSL https://raw.githubusercontent.com/NazarKalytiuk/tarn/main/install.sh | sh
#
# Environment:
#   TARN_VERSION      Release tag to install, e.g. v0.14.1 (default: latest)
#   TARN_INSTALL_DIR  Where to put tarn, tarn-mcp and tarn-lsp
#                     (default: /usr/local/bin; %USERPROFILE%/.tarn/bin on Windows)
#
# The version can also be passed as the first argument:
#   curl -fsSL .../install.sh | sh -s -- v0.14.1
set -eu

REPO="NazarKalytiuk/tarn"
VERSION="${1:-${TARN_VERSION:-latest}}"

fail() {
  echo "Error: $*" >&2
  exit 1
}

# --- Platform -------------------------------------------------------------

OS="$(uname -s)"
ARCH="$(uname -m)"
EXE=""
ARCHIVE_EXT="tar.gz"

case "$OS" in
  Linux)  OS_TAG="linux" ;;
  Darwin) OS_TAG="darwin" ;;
  MINGW*|MSYS*|CYGWIN*)
    OS_TAG="windows"
    EXE=".exe"
    ARCHIVE_EXT="zip"
    ;;
  *) fail "unsupported OS: $OS" ;;
esac

case "$ARCH" in
  x86_64|amd64)  ARCH_TAG="amd64" ;;
  aarch64|arm64) ARCH_TAG="arm64" ;;
  *) fail "unsupported architecture: $ARCH" ;;
esac

if [ "$OS_TAG" = "windows" ] && [ "$ARCH_TAG" != "amd64" ]; then
  fail "only windows/amd64 builds are published"
fi

if [ "$OS_TAG" = "windows" ]; then
  INSTALL_DIR="${TARN_INSTALL_DIR:-$HOME/.tarn/bin}"
else
  INSTALL_DIR="${TARN_INSTALL_DIR:-/usr/local/bin}"
fi

ARTIFACT="tarn-${OS_TAG}-${ARCH_TAG}"
ARCHIVE="${ARTIFACT}.${ARCHIVE_EXT}"

# --- Version --------------------------------------------------------------

if [ "$VERSION" = "latest" ]; then
  echo "Resolving latest release..."
  # Follow the /releases/latest redirect instead of calling the REST API:
  # it is not rate-limited, which matters on shared CI runners.
  LATEST_URL="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")" \
    || fail "could not reach github.com to resolve the latest release"
  VERSION="${LATEST_URL##*/}"
fi

case "$VERSION" in
  v[0-9]*) ;;
  [0-9]*) VERSION="v${VERSION}" ;;
  *) fail "'$VERSION' is not a Tarn CLI release tag (expected something like v0.14.1)" ;;
esac

echo "Installing tarn ${VERSION} (${OS_TAG}/${ARCH_TAG}) into ${INSTALL_DIR}..."

BASE_URL="https://github.com/${REPO}/releases/download/${VERSION}"

# --- Download and verify --------------------------------------------------

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

curl -fsSL "${BASE_URL}/${ARCHIVE}" -o "$TMP/$ARCHIVE" \
  || fail "could not download ${BASE_URL}/${ARCHIVE}"
curl -fsSL "${BASE_URL}/tarn-checksums.txt" -o "$TMP/tarn-checksums.txt" \
  || fail "could not download tarn-checksums.txt for ${VERSION}; refusing to install an unverified binary"

EXPECTED_SHA="$(awk -v f="$ARCHIVE" '$2 == f { print $1 }' "$TMP/tarn-checksums.txt")"
[ -n "$EXPECTED_SHA" ] || fail "tarn-checksums.txt for ${VERSION} has no entry for ${ARCHIVE}"

if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL_SHA="$(sha256sum "$TMP/$ARCHIVE" | awk '{print $1}')"
elif command -v shasum >/dev/null 2>&1; then
  ACTUAL_SHA="$(shasum -a 256 "$TMP/$ARCHIVE" | awk '{print $1}')"
else
  fail "neither sha256sum nor shasum is available to verify the download"
fi

[ "$EXPECTED_SHA" = "$ACTUAL_SHA" ] \
  || fail "checksum mismatch for ${ARCHIVE} (expected ${EXPECTED_SHA}, got ${ACTUAL_SHA})"
echo "Checksum verified."

if [ "$ARCHIVE_EXT" = "zip" ]; then
  # Windows 10 and later ship a tar that reads zip archives. The `tar` on
  # the PATH of Git Bash is GNU tar, which does not.
  WINDOWS_TAR="$(cygpath -S)/tar.exe"
  if [ -x "$WINDOWS_TAR" ]; then
    "$WINDOWS_TAR" -xf "$(cygpath -w "$TMP/$ARCHIVE")" -C "$(cygpath -w "$TMP")"
  elif command -v unzip >/dev/null 2>&1; then
    unzip -q "$TMP/$ARCHIVE" -d "$TMP"
  else
    fail "neither the tar of Windows 10 or later nor unzip is available to unpack ${ARCHIVE}"
  fi
else
  tar xzf "$TMP/$ARCHIVE" -C "$TMP"
fi

# --- Install --------------------------------------------------------------

SUDO=""
if [ -d "$INSTALL_DIR" ]; then
  [ -w "$INSTALL_DIR" ] || SUDO="sudo"
elif ! mkdir -p "$INSTALL_DIR" 2>/dev/null; then
  SUDO="sudo"
  $SUDO mkdir -p "$INSTALL_DIR"
fi
if [ -n "$SUDO" ]; then
  echo "Need sudo to write to ${INSTALL_DIR}"
fi

for BIN in tarn tarn-mcp tarn-lsp; do
  SRC="$TMP/${BIN}${EXE}"
  [ -f "$SRC" ] || fail "release archive is missing ${BIN}${EXE}"
  chmod +x "$SRC"
  $SUDO mv -f "$SRC" "$INSTALL_DIR/${BIN}${EXE}"
done

echo ""
echo "  tarn, tarn-mcp and tarn-lsp ${VERSION} installed to ${INSTALL_DIR}"
case ":${PATH}:" in
  *":${INSTALL_DIR}:"*) ;;
  *) echo "  Add ${INSTALL_DIR} to your PATH to use them." ;;
esac
echo "  Run 'tarn --help' to get started."
echo ""
