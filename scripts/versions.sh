#!/usr/bin/env bash
# Single source of truth for the version files that must move together.
#
#   scripts/versions.sh check           # fail if any file disagrees with tarn/Cargo.toml
#   scripts/versions.sh check v0.15.0   # ... or with an explicit tag/version
#   scripts/versions.sh set 0.15.0      # rewrite every file to 0.15.0
#
# Covered: the three crates and their internal `tarn` dependency,
# Cargo.lock, the VS Code extension (package.json + package-lock.json),
# the Claude Code plugin manifests and marketplace entries, the GitHub
# Action tag in README.md, and the CHANGELOG heading. Zed and Tarn Studio are versioned independently.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

usage() {
  echo "usage: $0 check [VERSION] | set VERSION" >&2
  exit 2
}

[ $# -ge 1 ] || usage
MODE="$1"
shift

package_version() {
  sed -n '/^\[package\]/,/^\[/p' "$1" | sed -n 's/^version *= *"\([^"]*\)".*/\1/p' | head -n 1
}

case "$MODE" in
  check)
    WANT="${1:-$(package_version tarn/Cargo.toml)}"
    ;;
  set)
    [ $# -eq 1 ] || usage
    WANT="$1"
    ;;
  *) usage ;;
esac
WANT="${WANT#v}"
if ! [[ "$WANT" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "error: '$WANT' is not a MAJOR.MINOR.PATCH version" >&2
  exit 2
fi

python3 - "$MODE" "$WANT" <<'PY'
import json
import re
import sys

mode, want = sys.argv[1], sys.argv[2]
problems = []

def report(path, found):
    problems.append(f"{path}: {found} (expected {want})")

def edit_text(path, pattern, replacement, label, flags=re.M):
    text = open(path, encoding="utf-8").read()
    match = re.search(pattern, text, flags)
    if match is None:
        problems.append(f"{path}: could not find {label}")
        return
    if match.group("v") == want:
        return
    if mode == "set":
        new = text[: match.start("v")] + want + text[match.end("v") :]
        open(path, "w", encoding="utf-8").write(new)
    else:
        report(f"{path} ({label})", match.group("v"))

for crate in ("tarn", "tarn-mcp", "tarn-lsp"):
    edit_text(
        f"{crate}/Cargo.toml",
        r'\[package\][^\[]*?^version\s*=\s*"(?P<v>[^"]+)"',
        want,
        "package version",
        re.M | re.S,
    )
for crate in ("tarn-mcp", "tarn-lsp"):
    edit_text(
        f"{crate}/Cargo.toml",
        r'^tarn\s*=\s*\{[^}]*version\s*=\s*"(?P<v>[^"]+)"',
        want,
        "dependency on tarn",
    )
for crate in ("tarn", "tarn-mcp", "tarn-lsp"):
    edit_text(
        "Cargo.lock",
        r'^name = "' + re.escape(crate) + r'"\nversion = "(?P<v>[^"]+)"',
        want,
        f"lock entry for {crate}",
    )

def edit_json(path, getters):
    data = json.load(open(path, encoding="utf-8"))
    changed = False
    for label, get, put in getters:
        found = get(data)
        if found == want:
            continue
        if mode == "set":
            put(data, want)
            changed = True
        else:
            report(f"{path} ({label})", found)
    if changed:
        with open(path, "w", encoding="utf-8") as fh:
            json.dump(data, fh, indent=2, ensure_ascii=False)
            fh.write("\n")

def key(*path):
    def get(d):
        for p in path:
            d = d[p]
        return d
    def put(d, v):
        for p in path[:-1]:
            d = d[p]
        d[path[-1]] = v
    return get, put

edit_json("editors/vscode/package.json", [("version", *key("version"))])
edit_json(
    "editors/vscode/package-lock.json",
    [("version", *key("version")), ("packages[''].version", *key("packages", "", "version"))],
)
for manifest in (
    "plugin/.claude-plugin/plugin.json",
    "editors/claude-code/tarn-lsp-plugin/.claude-plugin/plugin.json",
):
    edit_json(manifest, [("version", *key("version"))])

marketplace = json.load(open(".claude-plugin/marketplace.json", encoding="utf-8"))
edit_json(
    ".claude-plugin/marketplace.json",
    [
        (f"plugins[{p['name']}].version", *key("plugins", i, "version"))
        for i, p in enumerate(marketplace["plugins"])
    ],
)

edit_text(
    "README.md",
    r"uses: NazarKalytiuk/tarn@v(?P<v>[0-9][^\s]*)",
    want,
    "GitHub Action tag",
)

changelog = open("CHANGELOG.md", encoding="utf-8").read()
if not re.search(r"^## " + re.escape(want) + r"\b", changelog, re.M):
    if mode == "set":
        print(f"note: add a '## {want} — <summary>' section to CHANGELOG.md", file=sys.stderr)
    else:
        problems.append(f"CHANGELOG.md: no '## {want}' section")

if problems:
    label = "could not update" if mode == "set" else "version drift"
    print(f"{label}:", file=sys.stderr)
    for p in problems:
        print(f"  {p}", file=sys.stderr)
    sys.exit(1)
print(f"all version files {'set to' if mode == 'set' else 'agree on'} {want}")
PY
