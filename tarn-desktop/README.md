# Tarn Studio

A desktop app for running Tarn tests and investigating their failures. Studio runs the `tarn` CLI for you: it lists a project's tests as a file → test → step tree, streams their status live, and shows each step's request, response and failed assertions.

Studio versions independently of the CLI; its releases are tagged `studio-vX.Y.Z`. See [CHANGELOG.md](./CHANGELOG.md).

## Install

Download the build for your platform from the [Tarn Studio release](https://github.com/NazarKalytiuk/tarn/releases/tag/studio-v0.1.0) (later `studio-v*` releases are on the same [releases page](https://github.com/NazarKalytiuk/tarn/releases)):

| Platform | File |
|---|---|
| macOS (Apple Silicon and Intel) | `Tarn.Studio_<version>_universal.dmg` |
| Windows | `Tarn.Studio_<version>_x64-setup.exe` or `_x64_en-US.msi` |
| Linux | `Tarn.Studio_<version>_amd64.AppImage` or `_amd64.deb` |

`tarn-studio-checksums.txt` holds the SHA-256 of each file.

The builds are not code-signed yet. On macOS, open the app the first time with right-click → Open (or System Settings → Privacy & Security → Open Anyway). On Windows, SmartScreen asks you to confirm with More info → Run anyway.

## Which `tarn` it runs

Each build bundles the `tarn` CLI built from the same commit. Studio uses the first of:

1. the binary chosen in Settings (the gear in the title bar), remembered across sessions;
2. `TARN_BIN`;
3. the bundled binary next to the app;
4. `tarn` on `PATH`;
5. `target/release/tarn` or `target/debug/tarn` of this repository, for development.

If the binary chosen in Settings no longer answers `tarn --version` when Studio starts, Studio runs the one it finds and Settings says why; if it disappears while Studio is open, the next command fails with the path it expected.

## Using it

Run history, Settings and the graceful Cancel come with the first release after 0.1.0 (see *Unreleased* in the [changelog](./CHANGELOG.md)); 0.1.0 stops a run at once.

- **Open a project**: the folder you run `tarn` from (⌘O). Studio lists its tests with `tarn list` and re-reads them whenever the window regains focus, so edits made in your editor show up.
- **Run**: everything (⌘R), the selected step (⇧⌘R), or a file, test or step from the tree. Tag chips filter the run like `tarn run --tag`.
- **Environment**: the `env` picker lists what `tarn env` lists: `tarn.env.<name>.yaml` files and `environments:` in `tarn.config.yaml`. `default` runs without `--env`.
- **Cancel** (⌘.): the first press lets tarn finish the step in flight and run teardown, like Ctrl-C in a terminal; press again (**Stop now**) to stop at once. On Windows a run is always stopped at once, and teardown does not run.
- **Run history** (the clock in the title bar): the project's last 10 runs, from `tarn runs`. Picking one shows its results in the tree.

Every run is archived under the project's `.tarn/runs/<run_id>/`, as with `tarn run` in a terminal, so `tarn failures`, `tarn inspect` and `tarn diff` work on runs started from Studio.

## Development

Studio is a [Tauri 2](https://tauri.app) app with a Solid frontend. From `tarn-desktop/`:

```bash
pnpm install
pnpm tauri:dev      # builds the tarn sidecar if needed, then runs Studio
pnpm typecheck
pnpm tauri:build    # a release bundle for this machine
```

Backend tests: `cargo test` in `src-tauri/`. Design decisions are in [`docs/adr/`](../docs/adr/) (0001: the shell, 0002: the interface) and the [design brief](../docs/design/tarn-studio-design-brief.md).
