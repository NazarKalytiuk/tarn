# Changelog

All notable changes to the Zed Tarn extension will be documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Unreleased

### Fixed
- The `tarn-lsp` download took the newest release created, so once a Tarn Studio release (`studio-v*`) came out after a CLI release, the extension looked for `tarn-<os>-<arch>` among Studio's assets and failed to start the server. It now takes the release `github.com/NazarKalytiuk/tarn/releases/latest` points to, which is always a CLI release (`v<version>`), as `install.sh` does.
- On a platform without a release archive, the error message suggests installing `tarn-lsp` from the Git repository. crates.io no longer gets new releases.

## [0.1.0] - 2026-04-16

Initial public release.

### Added
- Language registration for `.tarn.yaml` / `.tarn.yml` files.
- Syntax highlighting via a pinned `tree-sitter-yaml` grammar.
- `tarn-lsp` language server adapter with auto-download from GitHub releases, `$PATH` lookup, and `lsp.tarn-lsp.binary.path` override.
- Forwarding of `lsp.tarn-lsp.settings` via `workspace/configuration`.
- Snippets: `tarn-test`, `tarn-step`, `tarn-capture`, `tarn-poll`, `tarn-form`, `tarn-graphql`, `tarn-multipart`, `tarn-lifecycle`, `tarn-include`.
- Runnable tasks: `tarn: run file`, `tarn: dry-run file`, `tarn: validate file`, `tarn: run all`, `tarn: list all`, `tarn: validate all`.
- Gutter runnable for whole-file execution (`tarn-file` tag).
- Outline and bracket-matching queries.
