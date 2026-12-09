# Editor Integration via tarn-lsp


Tarn ships `tarn-lsp`, an editor-agnostic LSP 3.17 stdio server delivered as its own binary in the same release pipeline as `tarn` and `tarn-mcp` (and bundled inside the Tarn Docker image). Any LSP client — Claude Code, VS Code, Neovim, Helix, Zed, IntelliJ — can register it against `.tarn.yaml` files to get the same static intelligence the VS Code extension provides.

Agent-relevant capabilities:

- **Schema-aware completion** — top-level and nested keys from the bundled Tarn testfile schema, env keys sorted by resolution priority, captures in scope for the current step, builtin snippets with parameter placeholders.
- **Hover** — provenance for `{{ env.* }}` (full resolution chain), `{{ capture.* }}` (declaring step + JSONPath source), and `{{ $builtin }}` signatures. Hover over a JSONPath literal in `assert.body.*` also evaluates the expression against the step's last recorded response and appends the result inline.
- **Diagnostics** — `publishDiagnostics` driven by `tarn::validation::validate_document`, with ranges matching the JSON report locations.
- **Navigation** — go-to-definition and references for env keys (workspace-scoped) and captures (per-test), plus rename with collision detection.
- **Code lens** — `Run test` and `Run step` lenses on every test and step. Stable command IDs `tarn.runTest` / `tarn.runStep`, selector format `FILE::TEST::STEP_INDEX`. A client runs the selector with `tarn run --select ...` itself, or sends the command back via `workspace/executeCommand` and the server runs it, streaming a `tarn/progress` notification per step.
- **Formatting** — `textDocument/formatting` shares the `tarn::format::format_document` library surface with the `tarn fmt` CLI, so edits are byte-identical to a CLI reformat.
- **Code actions** — `extract env var` (lift a string literal into an inline `env:` key), `capture this field` (stub a `capture:` from a JSONPath literal under the cursor), `scaffold assert from response` (generate a pre-typed `assert.body` block from a recorded response).
- **Quick fix** — `CodeActionKind::QUICKFIX` shares the `tarn::fix_plan` library with the MCP tool `tarn_fix_plan`. The MCP path is report-driven, the LSP path is diagnostic-driven, the remediation engine is the same.
- **`workspace/executeCommand tarn.evaluateJsonpath`** — evaluates a JSONPath expression against either an inline response payload or a recorded step fixture. Returns a typed result: `{ result: "match", value }`, `{ result: "no_match", available_top_keys }`, or `{ result: "no_fixture", message }`. Agents iterate on a wrong JSONPath path without ever rerunning the test.
- **`tarn.explainFailure`** — given `{ file, test?, step? }`, returns a structured blob: expected vs actual, the last passing step's captures, and a root-cause hint (`5xx → server error`, `401/403 → auth`, `JSONPath no-match → response shape changed`, `unresolved capture → upstream failed`). Paste the blob into a reasoning loop.
- **Run-from-gutter commands** — `tarn.runFile`, `tarn.runTest`, `tarn.runStep`, `tarn.runLastFailures`. Stream `tarn/progress` notifications, return the final `RunOutcome`.
- **Step-through debugger** — `tarn.debugTest` starts a session that pauses between steps and publishes `tarn/captureState` notifications carrying the current captures map and last response. Drive it with `tarn.debugContinue`, `tarn.debugStepOver`, `tarn.debugRerunStep`, `tarn.debugRestart`, `tarn.debugStop`. `tarn.getCaptureState` polls the current snapshot.
- **Response diff vs last passing** — `tarn.diffLastPassing` returns a structured status / headers / body diff against the most recent passing fixture for a step, or `{ error: "no_baseline" }` when no passing run exists.
- **Fixture store access** — `tarn.getFixture` reads the latest fixture for a step (or `{ error: "no-fixture" }`); `tarn.clearFixtures` removes them.

All commands return `{ schema_version: 1, data: ... }` envelopes so the contract can evolve without breaking clients. See `docs/commands.json` for the full manifest and parameter shapes.

Recorded fixtures live under `.tarn/fixtures/<file-hash>/<test-slug>/<step-index>/` — the runner writes them automatically on every run. The LSP reads this directory to drive hover / JSONPath evaluation / diff. No more manual sidecar convention.

See `docs/TARN_LSP.md` for the full spec and `editors/claude-code/tarn-lsp-plugin/README.md` for the Claude Code plugin install flow.
