#!/usr/bin/env bash
# Fail unless TAG has a draft release with the macOS files, built from
# COMMIT. scripts/release/macos.sh makes it.
#
#   scripts/release/check-macos-draft.sh TAG COMMIT FILE...
#
# FILE is a name or a pattern (`*.dmg`). Needs GH_TOKEN with write access
# to the contents: others do not see drafts.
set -euo pipefail

[ $# -ge 3 ] || { echo "usage: $0 TAG COMMIT FILE..." >&2; exit 2; }
TAG="$1"
COMMIT="$2"
shift 2

fail() {
  echo "error: $*" >&2
  echo "Run scripts/release/macos.sh $TAG on a Mac, then run this workflow again." >&2
  exit 1
}

field() {
  gh release view "$TAG" --json "$1" --jq "$2"
}

DRAFT="$(field isDraft .isDraft)" || fail "$TAG has no draft release"
[ "$DRAFT" = "true" ] || fail "the release $TAG is already published"

BUILT_FROM="$(field targetCommitish .targetCommitish)"
[ "$BUILT_FROM" = "$COMMIT" ] \
  || fail "the macOS files are built from $BUILT_FROM, but $TAG is $COMMIT"

ASSETS="$(field assets '.assets[].name')"
for FILE in "$@"; do
  FOUND=""
  while IFS= read -r ASSET; do
    # Unquoted: FILE is a pattern.
    # shellcheck disable=SC2254
    case "$ASSET" in
      $FILE) FOUND="$ASSET" ;;
    esac
  done <<< "$ASSETS"
  [ -n "$FOUND" ] || fail "the draft release has no $FILE"
  echo "found $FOUND"
done
