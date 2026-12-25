#!/usr/bin/env bash
# Build the macOS files of a release on this Mac and put them into a draft
# release. The workflow the tag starts adds the other platforms and
# publishes it.
#
#   scripts/release/macos.sh v0.18.0          # the CLI
#   scripts/release/macos.sh studio-v0.2.0    # Tarn Studio
#   scripts/release/macos.sh --no-upload TAG  # only build
#
# Builds the committed HEAD in a directory of its own, so that neither
# local changes nor earlier builds get into a release. The files are left
# in target/macos-release/TAG.
set -euo pipefail

fail() {
  echo "error: $*" >&2
  exit 1
}

step() {
  printf '\n==> %s\n' "$*"
}

UPLOAD=true
if [ "${1:-}" = "--no-upload" ]; then
  UPLOAD=false
  shift
fi
[ $# -eq 1 ] || { echo "usage: $0 [--no-upload] TAG" >&2; exit 2; }
TAG="$1"
case "$TAG" in
  studio-v[0-9]*) PRODUCT=studio ;;
  v[0-9]*) PRODUCT=cli ;;
  *) fail "'$TAG' is not a release tag (v0.18.0 or studio-v0.2.0)" ;;
esac

[ "$(uname -s)" = "Darwin" ] || fail "this needs macOS"

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
COMMIT="$(git rev-parse HEAD)"
OUT="$PWD/target/macos-release/$TAG"
# As in rust-toolchain.toml: the targets are added to that toolchain.
TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)

# --- Before the long part --------------------------------------------------

if [ "$UPLOAD" = "true" ]; then
  git fetch --quiet origin
  git merge-base --is-ancestor "$COMMIT" origin/main \
    || fail "HEAD ($COMMIT) is not in origin/main: a release is built from what is merged"
  TAGGED="$(git ls-remote origin "refs/tags/$TAG" "refs/tags/$TAG^{}" | tail -n 1 | cut -f 1)"
  [ -z "$TAGGED" ] || [ "$TAGGED" = "$COMMIT" ] \
    || fail "$TAG is already at $TAGGED, HEAD is $COMMIT"
  DRAFT="$(gh release list --limit 100 --json tagName,isDraft \
    --jq ".[] | select(.tagName == \"$TAG\") | .isDraft")"
  [ "$DRAFT" != "false" ] || fail "the release $TAG is already published"
fi

WORK="$(mktemp -d)"
# The path without symlinks, as compilers record it.
WORK="$(cd "$WORK" && pwd -P)"
SRC="$WORK/src"
cleanup() {
  git worktree remove --force "$SRC" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT
git worktree add --quiet --detach "$SRC" "$COMMIT"
unset CARGO_TARGET_DIR

(
  cd "$SRC"
  if [ "$PRODUCT" = "cli" ]; then
    bash scripts/versions.sh check "$TAG"
    bash scripts/release/changelog-section.sh CHANGELOG.md "$TAG" > /dev/null \
      || fail "CHANGELOG.md has no notes for $TAG"
  else
    bash scripts/release/check-studio-version.sh "$TAG"
    bash scripts/release/changelog-section.sh tarn-desktop/CHANGELOG.md "${TAG#studio-v}" > /dev/null \
      || fail "tarn-desktop/CHANGELOG.md has no notes for $TAG"
  fi
  rustup target add "${TARGETS[@]}"
)

# --- Build -----------------------------------------------------------------

if [ "$PRODUCT" = "cli" ]; then
  # CI has no macOS, so these are the only macOS tests of the release.
  bash "$SRC/scripts/ci/macos.sh"
fi

# Panic messages and the like contain source paths, and those the name of
# the user.
CARGO_DIR="${CARGO_HOME:-$HOME/.cargo}"
SEPARATOR="$(printf '\037')"
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$CARGO_DIR=/cargo${SEPARATOR}--remap-path-prefix=$SRC=/tarn"
export CFLAGS="-ffile-prefix-map=$CARGO_DIR=/cargo -ffile-prefix-map=$SRC=/tarn"
export CXXFLAGS="$CFLAGS"

# check_binary FILE ARCH...: built for exactly these, and nothing private.
check_binary() {
  local file="$1" found
  shift
  [ -f "$file" ] || fail "$file was not built"
  found="$(lipo -archs "$file" | tr ' ' '\n' | sort | xargs)"
  [ "$found" = "$*" ] || fail "$file is for '$found', not for '$*'"
  if grep -aqF -e "$HOME" "$file"; then
    fail "$file contains paths in $HOME"
  fi
}

rm -rf "$OUT"
mkdir -p "$OUT"

build_cli() {
  local target arch artifact bin package
  for target in "${TARGETS[@]}"; do
    case "$target" in
      aarch64-*) arch=arm64 artifact=tarn-darwin-arm64 ;;
      *) arch=x86_64 artifact=tarn-darwin-amd64 ;;
    esac
    step "Build $artifact"
    (cd "$SRC" && cargo build --release --target "$target" -p tarn -p tarn-mcp -p tarn-lsp)
    package="$WORK/$artifact"
    mkdir "$package"
    for bin in tarn tarn-mcp tarn-lsp; do
      check_binary "$SRC/target/$target/release/$bin" "$arch"
      cp "$SRC/target/$target/release/$bin" "$package/$bin"
    done
    # No name of the user in the archive either, nor attributes of macOS,
    # which other tars unpack as files.
    /usr/bin/tar --no-xattrs --no-mac-metadata \
      --uid 0 --gid 0 --uname root --gname wheel \
      -czf "$OUT/$artifact.tar.gz" -C "$package" tarn tarn-mcp tarn-lsp
  done
  "$WORK/tarn-darwin-$(uname -m | sed s/x86_64/amd64/)/tarn" --version \
    | grep -F "${TAG#v}" || fail "the built tarn does not say it is ${TAG#v}"
}

build_studio() {
  step "Build Tarn Studio"
  local target=universal-apple-darwin
  local tauri="$SRC/tarn-desktop/src-tauri"
  (
    cd "$SRC/tarn-desktop"
    pnpm install --frozen-lockfile
    node scripts/prepare-sidecar.mjs --target="$target"
    # CI: without it the disk image is laid out by driving the Finder.
    CI=true pnpm tauri build --target "$target"
  )
  check_binary "$tauri/binaries/tarn-$target" arm64 x86_64
  check_binary "$tauri/target/$target/release/tarn-desktop" arm64 x86_64
  cp "$tauri/target/$target/release/bundle/dmg/"*.dmg "$OUT/"
}

"build_$PRODUCT"

step "Built from $COMMIT"
(cd "$OUT" && shasum -a 256 -- *)

# --- Upload ----------------------------------------------------------------

if [ "$UPLOAD" = "false" ]; then
  echo "Not uploaded: $OUT"
  exit 0
fi

step "Draft release $TAG"
if [ "$DRAFT" = "true" ]; then
  gh release edit "$TAG" --draft --target "$COMMIT"
  gh release upload "$TAG" --clobber "$OUT"/*
else
  gh release create "$TAG" --draft --target "$COMMIT" --title "$TAG" \
    --notes "The workflow of the tag adds the other platforms and publishes this." "$OUT"/*
fi

cat <<DONE

The draft has the macOS files. To build the rest and publish:

  git tag $TAG $COMMIT
  git push origin $TAG
DONE
