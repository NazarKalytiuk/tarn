# Tarn MCP Integration Reference

Tarn ships with `tarn-mcp`, an MCP (Model Context Protocol) server over stdio that lets AI agents run, validate and inspect API tests directly. It has 16 tools; `tools/list` returns each one's full input schema.

## Setup

**Prerequisite:** the `tarn-mcp` binary on `$PATH`. The installer lays it down next to `tarn` when the release archive has it; from source: `cargo build --release -p tarn-mcp`.

Every client registers the same stdio server: command `tarn-mcp`, no arguments.

### Claude Code

Project scope is a `.mcp.json` at the project root; commit it so every contributor gets the tools:

```json
{
  "mcpServers": {
    "tarn": {
      "command": "tarn-mcp",
      "args": []
    }
  }
}
```

Or let Claude Code write it: `claude mcp add --scope project tarn -- tarn-mcp`. Without `--scope`, `claude mcp add` registers the server for you alone in this project (local scope, stored in `~/.claude.json`); `--scope user` makes it available in every project.

### opencode

Opencode does **not** read `.mcp.json`. Use its native config — `opencode.jsonc` at the repo root:

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "tarn": {
      "type": "local",
      "command": ["tarn-mcp"],
      "enabled": true
    }
  }
}
```

Note the different schema shape: opencode uses `mcp` (not `mcpServers`), `type: "local"` for stdio, and a `command` array that includes both the executable and its args. See `editors/opencode/README.md` for the full setup (MCP + LSP + skill).

### Cursor, Windsurf and other MCP clients

Register a stdio server named `tarn` whose command is `tarn-mcp`, in the configuration file your client's MCP documentation names. Most JSON-configured clients take the `mcpServers` block shown for Claude Code; check where yours reads it from, since a root-level `.mcp.json` is not read by every client.

### Codex (OpenAI)

Codex uses TOML, not JSON. Register the server with the CLI (writes `~/.codex/config.toml`):

```bash
codex mcp add tarn -- tarn-mcp
```

Or add the block by hand to `~/.codex/config.toml` (user) or `.codex/config.toml` (project):

```toml
[mcp_servers.tarn]
command = "tarn-mcp"
args = []
```

Note the shape: `command` is a bare executable and `args` is a separate array. See `editors/codex/README.md` for the skill (`.agents/skills/`) and `AGENTS.md` setup.

### pi

pi has **no native MCP**. Integrate Tarn via the Agent Skills standard plus the `tarn` CLI: drop the skill at `.agents/skills/tarn-api-testing/SKILL.md` and pi runs `tarn` through its `bash` tool. To expose the `tarn-mcp` tools inside pi, use the community `pi-mcp-adapter`, which reads the same `.mcp.json` shown at the top of this file. See `editors/pi/README.md`.

## Resolving the working directory (`cwd`)

Every tool accepts an optional `cwd` absolute path that drives config discovery (`tarn.config.yaml`, `tarn.env*.yaml`), include-path resolution, and multipart file paths. The server uses it in this priority order:

1. `cwd` argument on the tool call, if the caller passed one. Must be absolute and point at an existing directory; a missing `tarn.config.yaml` there now fails fast with the resolved path in the error — no silent fallback.
2. The workspace root the MCP client announced during `initialize` (`workspaceFolders[0].uri`, `rootUri`, or `rootPath`).
3. The server process's current directory.

This fixes the long-standing "MCP can't resolve `{{ env.base_url }}`" issue — if you previously had to shell out to `tarn` from the terminal because the MCP tool picked up the wrong working dir, pass `cwd` explicitly (or rely on the client's workspace hint) and it will work.

## Tools

All tools accept `cwd` (above). Run ids accept a literal id or an alias: `last` (the default), `prev`, `@latest`.

### Running tests

**`tarn_run`**: run tests and archive the run under `.tarn/runs/<run_id>/`.

- `path`: a `.tarn.yaml` file or a directory; defaults to the project's `test_dir`.
- `env`: environment name (`tarn.env.{name}.yaml` or `environments:` in `tarn.config.yaml`).
- `vars`: object of variable overrides.
- `select`: `FILE[::TEST[::STEP]]` selectors, a string or an array (STEP is a name or 0-based index); ANDed with `tag`.
- `tag`: comma-separated tags that must all match; `!tag` excludes.
- `report_mode`: what `report` holds: `agent` (default), `summary`, `failures` or `full`.
- `allow_exec`: let `command:` steps run; without it they are `skipped_by_policy`.

Returns:

```json
{
  "run_id": "20261209-053113-821215-2c8473",
  "exit_code": 1,
  "workspace_root": "/abs/project",
  "report_mode": "agent",
  "report": { "...": "see below" },
  "artifacts": {
    "run_dir": "/abs/project/.tarn/runs/<run_id>",
    "report": ".../report.json",
    "summary": ".../summary.json",
    "failures": ".../failures.json",
    "state": ".../state.json",
    "events": ".../events.jsonl"
  }
}
```

With `report_mode: "agent"`, `report` is the compact, root-cause-first report: `status` (`passed` / `failed`), `exit_code`, `duration_ms`, `selected`, `totals` and `failed` counts (files, tests, steps, root causes, cascaded skips), `notes`, and `root_causes[]`. Each root cause carries `fingerprint`, `category`, `file`, `test`, `step`, `message`, an optional request/response excerpt and `response_shape_mismatch` diagnosis, the `cascaded_steps` it skipped, and `next_actions[]` (`kind`: `replace_jsonpath`, `inspect_step`, `rerun_failed` or `check_server_reachable`, with a `suggestion` or `command`). `summary` and `failures` return those artifacts' contents; `full` returns the whole JSON report (`schemas/v1/report.json`), which is large: read it from `artifacts.report` only when the agent report is not enough.

**`tarn_run_agent`**: `tarn_run` with `report_mode: "agent"` fixed, plus `test_filter` / `step_filter` (a test or step name across every file) and `no_default_excludes`. Same response.

**`tarn_rerun_failed`**: rerun only the failing `(file, test)` pairs of `run_id`, with `env`, `vars`, `report_mode` and `allow_exec` as for `tarn_run`. Same response.

### Reading a run (no HTTP, nothing re-run)

- **`tarn_last_root_causes`** (`run_id`): only the root-cause failure groups. The fastest first read when planning a fix.
- **`tarn_last_failures`** (`run_id`): the run's `failures.json`, grouped failures with cascades collapsed.
- **`tarn_report`** (`run_id`): a small envelope with totals, exit code and grouped failures, from `summary.json` + `failures.json`.
- **`tarn_coverage`** (`run_id`): which operations and documented responses of the OpenAPI document the run reached (`operations`, `responses`, `documents[].details[]`), and the requests and statuses the document does not have. Needs `openapi:` in `tarn.config.yaml` or a test file.
- **`tarn_inspect`** (`run_id`, `target`, `filter_category`): one run, file (`FILE`), test (`FILE::TEST`) or step (`FILE::TEST::STEP`) from the archived report, with request, response and assertions for a step; `filter_category` narrows the run view to one failure category.
- **`tarn_get_run_artifacts`** (`run_id`): the run's artifact paths and whether each exists.
- **`tarn_pack_context`** (`run_id`, `failed`, `files`, `tests`, `format`: `json` or `markdown`, `max_chars`): a remediation bundle of the failing entries with their YAML snippets, request/response excerpts, capture lineage and rerun hints, trimmed to a character budget.
- **`tarn_fix_plan`** (`run_id` or `report`, `max_items`): a prioritized fix plan with evidence and remediation hints. With neither `run_id` nor `report`, it runs the tests first, taking `path`, `env`, `vars`, `tag` and `allow_exec` as `tarn_run` does.

### Authoring

- **`tarn_validate`** (`path`): parse files without running them; `errors` lists every problem of a file with its line and column.
- **`tarn_lint`** (`path`, `severity`, `allow_absolute_urls`): lint rules TL001–TL008, as `tarn lint`; `findings` carry rule id, severity, location, message and hint.
- **`tarn_list`** (`path`): the files, tests and steps that would run.
- **`tarn_scaffold`** (`mode`: `openapi`, `curl`, `explicit` or `recorded`, the matching payload object, `name`, `out`, `force`, `format`): a minimal `.tarn.yaml` skeleton with TODOs, from an OpenAPI operation, a curl command, a method + URL, or a recorded fixture; `out` writes it to disk.
- **`tarn_impact`** (`files`, `endpoints`, `openapi_ops`, `diff`, `path`, `min_confidence`, `no_default_excludes`): which tests a change most likely affects, with confidence tiers and run hints; `diff: true` reads `git diff --name-only HEAD`.

## Recommended Agent Loop

```
1. After writing or editing .tarn.yaml → tarn_validate
2. tarn_run (report_mode "agent")
3. report.status == "passed" → done
4. Otherwise, for each report.root_causes[] entry:
   a. read category, message and next_actions
   b. response_shape_mismatch present → fix the JSONPath, not the API
   c. need the full request/response → tarn_inspect with target FILE::TEST::STEP
   d. optionally tarn_fix_plan with run_id "last"
5. Fix the YAML or the application code
6. tarn_rerun_failed, and repeat from 3
```

Cascaded skips (`skipped_due_to_failed_capture`) resolve with their root cause; do not chase them one by one.

## When to Use MCP vs CLI

**Use MCP** when the agent runs inside an MCP client and should get structured results straight into its context while iterating on failures.

**Use the CLI** in CI/CD, for other output formats (junit, tap, html, curl), for benchmarks, or when a human reads the output. The CLI has the same failures-first commands: `tarn failures`, `tarn inspect`, `tarn rerun --failed`, `tarn diff`.

## JSONPath Evaluation via tarn-lsp

`tarn-lsp` exposes a `workspace/executeCommand` handler for command `tarn.evaluateJsonpath`. It evaluates a JSONPath expression against either an inline response payload or a recorded step response resolved via the sidecar convention. An agent can use it to verify an `assert.body.*` expression against a real response before committing it to the YAML, without re-parsing the `.tarn.yaml` or round-tripping through `tarn run`.

Two call shapes are supported.

Inline response:

```json
{
  "path": "$.data[0].id",
  "response": { "data": [{ "id": "u_123", "name": "Jane" }] }
}
```

Recorded step reference:

```json
{
  "path": "$.data[0].id",
  "step": {
    "file": "tests/users.tarn.yaml",
    "test": "create-user",
    "step": 2
  }
}
```

Both shapes return:

```json
{ "matches": ["u_123"] }
```

See `docs/TARN_LSP.md` for the full handler spec.

## Recorded responses

The `tarn-lsp` features that need a step's last response (JSONPath hover, the *scaffold assert from response* code action, `tarn.evaluateJsonpath` with a step reference) read the fixtures `tarn run` records under `.tarn/fixtures/` at the workspace root: a step's last passing response first, else its newest recording. Run the tests once and they light up; `tarn run --no-fixtures` turns recording off.
