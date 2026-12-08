#!/usr/bin/env bash
# Print the body of the `## <VERSION>` section of a changelog: everything
# after that heading up to the next `## ` heading.
#
#   scripts/release/changelog-section.sh CHANGELOG.md 0.14.1
#
# Exits 1 when the changelog has no section for VERSION, so a release
# cannot go out with empty notes.
set -euo pipefail

[ $# -eq 2 ] || { echo "usage: $0 CHANGELOG VERSION" >&2; exit 2; }
FILE="$1"
VERSION="${2#v}"

awk -v version="$VERSION" '
  BEGIN { found = 0 }
  /^## / {
    if (found) exit
    heading = substr($0, 4)
    split(heading, words, /[ \t]/)
    if (words[1] == version) { found = 1; next }
  }
  found { print }
  END { if (!found) exit 1 }
' "$FILE" | sed -e '/./,$!d'
