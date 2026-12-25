# Tarn MCP Workflow

Tarn's MCP server exists to keep the agent on a structured tool surface instead of asking it to parse shell output.

## Setup

The recommended setup is a project-level `.mcp.json` in the repo root:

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

Claude Code reads project-scoped servers from this file (or run `claude mcp add --scope project tarn -- tarn-mcp`). Other clients register the same stdio server, `tarn-mcp` with no arguments, where their MCP documentation says; not every client reads a root-level `.mcp.json`. opencode (`opencode.jsonc`) and Codex (`config.toml`) have their own formats. See `plugin/skills/tarn-api-testing/references/mcp-integration.md`.

## Agent Skill

The `plugin/skills/tarn-api-testing/` directory is the canonical home for the Tarn agent skill — structured knowledge about Tarn's workflow, commands, test file format, assertions, captures, and failure diagnosis. Two agents pick it up today:

- **Claude Code** loads it from the `tarn` plugin (the plugin ships `plugin/skills/tarn-api-testing/` as its skill directory).
- **opencode** loads it from `.opencode/skills/tarn-api-testing/`, which this repo provides as a relative symlink to the canonical path above — no content duplication.

## Available Tools

- Run: `tarn_run`, `tarn_run_agent`, `tarn_rerun_failed`
- Read a run (no HTTP): `tarn_last_root_causes`, `tarn_last_failures`, `tarn_report`, `tarn_coverage`, `tarn_inspect`, `tarn_get_run_artifacts`, `tarn_pack_context`, `tarn_fix_plan`
- Author: `tarn_validate`, `tarn_lint`, `tarn_list`, `tarn_scaffold`, `tarn_impact`

`plugin/skills/tarn-api-testing/references/mcp-integration.md` documents each tool's parameters and `tarn_run`'s response.

Without `path`, a tool uses the project's `test_dir` (from `tarn.config.yaml`, `tests` by default). Every tool rejects an argument its schema does not declare, naming the closest declared one, so a misspelt parameter never silently falls back to a default. `tarn_run` takes `select` — `FILE[::TEST[::STEP]]` selectors, one string or an array — like `tarn run --select`.

### `cwd` parameter

Every tool accepts an optional `cwd` parameter (absolute path string). When set, it is used as the project root for:

- discovery of `tarn.config.yaml`, `tarn.env.yaml`, `tarn.env.{name}.yaml`, and `tarn.env.local.yaml`
- resolving any relative `path`, `include:` directive, and multipart file reference
- resolving CLI-style named environments configured under `environments:` in `tarn.config.yaml`

Defaulting rules (when `cwd` is omitted):

1. the workspace root the MCP client announced during `initialize` — either `workspaceFolders[0].uri` or the legacy `rootUri` / `rootPath` fields (with `file://` stripped), **is used when available**;
2. otherwise the MCP server process's current directory is used.

Failure modes:

- A relative `cwd` is rejected with `Parameter cwd must be an absolute path`.
- A non-existent or non-directory `cwd` is rejected with `cwd does not exist` / `cwd is not a directory`.
- When `cwd` is explicitly set but the directory does **not** contain `tarn.config.yaml`, the tool fails fast with an error that names the full resolved path. There is no silent fallback to the process cwd — the assumption is that an agent that set `cwd` meant it.

When `cwd` is not set, a missing `tarn.config.yaml` is still tolerated (the server walks up for an ancestor project or runs with library defaults) so legacy single-file flows keep working.

## Recommended Loop

1. Call `tarn_validate` after generating or editing `.tarn.yaml`.
2. Call `tarn_run`. It archives the run under `.tarn/runs/<run_id>/` and returns `{run_id, exit_code, workspace_root, report_mode, report, artifacts}`; with the default `report_mode: "agent"`, `report` is compact and root-cause-first. Stop if `report.status` is `passed`.
3. Read `report.root_causes[]`: `category`, `message`, the steps each one cascaded into, and `next_actions`. A `response_shape_mismatch` diagnosis means the JSONPath is wrong, not the API.
4. For one step's full request, response and assertions, call `tarn_inspect` with `target: "FILE::TEST::STEP"`. **Do not load `report.json` (`artifacts.report`, or `report_mode: "full"`) unless the agent report and `tarn_inspect` are insufficient.** `tarn_fix_plan` with `run_id: "last"` orders the fixes when several steps failed; `tarn_pack_context` bundles the failing entries with their YAML for a context-limited agent.
5. Edit the test or the application code.
6. Call `tarn_rerun_failed` to replay only the failing tests, and repeat from 3. `tarn diff prev last` at the CLI confirms the root cause is `fixed` with no `new` failures.

See [`docs/AI_WORKFLOW_DEMO.md`](./AI_WORKFLOW_DEMO.md) and the Tarn skill's **Failures-First Loop** section ([`plugin/skills/tarn-api-testing/SKILL.md`](../plugin/skills/tarn-api-testing/SKILL.md)) for the canonical CLI sequence.

> **Editor consumers:** `tarn_fix_plan` is backed by the same `tarn::fix_plan` library surface that powers `tarn-lsp`'s `CodeActionKind::QUICKFIX` **Apply fix** code action (NAZ-305, L3.4). The MCP tool uses the report-driven path for prioritised advice; the LSP uses the diagnostic-driven path for structured edits that clients apply with one click. See [`docs/TARN_LSP.md`](./TARN_LSP.md#apply-fix-quickfix--new-in-l34) for the LSP-side contract.

## Shell `command:` steps

Tarn 0.12 introduces shell `command:` steps (NAZ-464). Files containing these steps run by default as no-ops over MCP — the runner reports `failure_category: skipped_by_policy` and never spawns the child process. Pass `"allow_exec": true` in the `tarn_run` / `tarn_run_agent` / `tarn_rerun_failed` tool params to authorize execution. The same gate is exposed as `tarn run --allow-exec` on the CLI and `allow_exec: true` in `tarn.config.yaml` for trusted, project-owned repositories.

Treat `allow_exec` as a per-run consent: an agent should never set it implicitly. Surface the `command:` block to the human, confirm trust, and pass it explicitly. The child process gets a minimal env (`PATH`, `HOME`/`USERPROFILE`, `TMPDIR`/`TEMP`/`TMP`); other parent-process variables must be allowlisted via `pass_env:` in the YAML. Tarn's own `{{ env.x }}` chain never leaks into the child without an explicit interpolation in `command.run`.

Failures land in two new categories:
- `skipped_by_policy` — benign skip; the step has `passed: true` and the run stays green if nothing else failed.
- `command_failed` — non-zero exit, signal kill, or a non-optional `stdout_regex` miss; treated like a regular step failure for exit-code purposes.

## Finding what has no test

When the project names its OpenAPI document (`openapi:` in `tarn.config.yaml`), `tarn_coverage` reads a finished run and returns the operations and documented responses it reached and those it did not, under `documents[].details[]`. A loop for filling the gaps: `tarn_run` the whole suite, `tarn_coverage`, `tarn_scaffold` with `mode: "openapi"` for an uncovered `operation_id`, complete the skeleton, and run again. `undocumented_requests` and `undocumented_statuses` show where the document is behind the API.

A step whose OAuth2 token endpoint refuses fails with `failure_category: auth_failed`: fix the credentials, not the test.

## Fields That Matter Most

Focus on these first:

- `failure_category`
- `error_code`
- `remediation_hints`
- `assertions.failures`
- optional failed-step `request`
- optional failed-step `response`

That ordering is deliberate. It keeps the agent from patching assertions before it understands whether the failure is parse, connection, timeout, capture, or a plain mismatch.

## Why MCP Instead of Shelling Out

- no stdout scraping
- fewer quoting and path-resolution mistakes
- smaller tool surface for the model
- direct structured results instead of ad hoc parsing

## When Plain CLI Is Still Fine

Use the CLI directly when:

- you are in CI
- you do not want MCP setup overhead
- you want report files such as `json`, `html`, `junit`, or `curl`

The equivalent fallback is:

```bash
tarn run --format json --json-mode compact
```

The report contract is the same idea either way: machine-readable, versioned, and intentionally stable.
