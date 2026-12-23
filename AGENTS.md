# Tarn — AI Agent Integration Guide

Tarn is a CLI API testing tool. Tests are YAML files (`.tarn.yaml`), results are structured JSON.

## Quick Reference

```bash
tarn run                          # run all tests in tests/
tarn run tests/users.tarn.yaml    # run specific file
tarn run --format json            # structured JSON output (for parsing)
tarn validate                     # check syntax without running
tarn list                         # list all tests
tarn coverage                     # OpenAPI operations the last run did not reach
```

## Writing a Test

```yaml
name: User API
steps:
  - name: Create user
    request:
      method: POST
      url: "{{ env.base_url }}/users"
      headers:
        Content-Type: "application/json"
      body:
        name: "Jane Doe"
        email: "jane@example.com"
    capture:
      user_id: "$.id"                  # JSONPath (type-preserving)
      # session:                       # header capture with regex
      #   header: "set-cookie"
      #   regex: "session=([^;]+)"
    assert:
      status: 201                      # also: "2xx", { in: [200,201] }, { gte: 200, lt: 300 }
      body:
        "$.name": "Jane Doe"
        "$.id": { type: string, not_empty: true }

  - name: Get user
    request:
      method: GET
      url: "{{ env.base_url }}/users/{{ capture.user_id }}"
    assert:
      status: 200
      body:
        "$.name": "Jane Doe"
```

## Assertion Operators

| Operator | Example | Description |
|----------|---------|-------------|
| (literal) | `"$.name": "Alice"` | Exact match |
| `eq` | `{ eq: "Alice" }` | Explicit equality |
| `not_eq` | `{ not_eq: "Bob" }` | Not equal |
| `type` | `{ type: string }` | Type check (string/number/boolean/array/object/null) |
| `contains` | `{ contains: "sub" }` | Substring or array element |
| `not_contains` | `{ not_contains: "x" }` | Inverse of contains |
| `starts_with` | `{ starts_with: "usr_" }` | String prefix |
| `ends_with` | `{ ends_with: ".com" }` | String suffix |
| `matches` | `{ matches: "^[a-z]+$" }` | Regex match |
| `not_empty` | `{ not_empty: true }` | Non-empty string/array/object |
| `exists` | `{ exists: true }` | Field exists |
| `length` | `{ length: 5 }` | Exact length |
| `gt`/`gte`/`lt`/`lte` | `{ gt: 0 }` | Numeric comparison |

Multiple operators combine with AND: `{ type: string, contains: "@", not_empty: true }`

Besides `status`, `headers` and `body`, `assert:` takes `duration: "< 500ms"`, `ttfb: "< 200ms"` (time to first byte), `redirect: { url, count }`, `certificate: { expires_in: ">= 30d", subject, issuer, dns_name }` and `openapi: true`.

## OpenAPI, OAuth2 and Test Data

```yaml
name: Users
openapi: ../openapi.yaml           # or once in tarn.config.yaml
defaults:
  openapi: true                    # check every response against the document
  auth:
    oauth2:                        # Tarn gets, shares and renews the token
      token_url: "{{ env.auth_url }}/oauth/token"
      client_id: "{{ env.client_id }}"
      client_secret: "{{ env.client_secret }}"
tests:
  create_user:
    cases: { file: data/users.csv }   # one test per row; JSON arrays work too
    steps:
      - name: POST /users
        request:
          method: POST
          url: "{{ env.base_url }}/users"
          body: { email: "{{ params.email }}" }
        assert:
          status: "{{ params.status | to_int }}"
```

`assert: { openapi: operationId }` names the operation when the URL does not show it; `openapi: false` leaves a step out. After a run, `tarn coverage --format json` (MCP: `tarn_coverage`) lists the operations and responses that still have no test.

## Built-in Functions

- `{{ $uuid }}` — UUID v4 (alias for `$uuid_v4`)
- `{{ $uuid_v4 }}` — Random UUID v4
- `{{ $uuid_v7 }}` — Time-ordered UUID v7 (Unix-ms prefix)
- `{{ $run_id }}` — One id for the whole run of the file, the same in every step
- `{{ $timestamp }}` — Unix timestamp
- `{{ $now_iso }}` — ISO 8601 datetime
- `{{ $random_hex(8) }}` — Random hex string
- `{{ $random_int(1, 100) }}` — Random integer
- Faker (EN locale): `{{ $email }}`, `{{ $first_name }}`, `{{ $last_name }}`, `{{ $name }}`, `{{ $username }}`, `{{ $phone }}`, `{{ $word }}`, `{{ $words(3) }}`, `{{ $sentence }}`, `{{ $slug }}`, `{{ $alpha(8) }}`, `{{ $alnum(8) }}`, `{{ $choice(a, b, c) }}`, `{{ $bool }}`, `{{ $ipv4 }}`, `{{ $ipv6 }}`
- Determinism: set `TARN_FAKER_SEED=<u64>` (wins) or `tarn.config.yaml: faker.seed: <u64>` to freeze every RNG-backed built-in for the process. Wall-clock values (`$timestamp`, `$now_iso`, the v7 timestamp prefix) stay real-time.

## Environment Variables

Priority (highest to lowest): `--var` flag > shell env > `tarn.env.local.yaml` > `tarn.env.{name}.yaml` > `tarn.env.yaml` > inline `env:` block.

## JSON Output Structure

`tarn run --format json` returns:

```json
{
  "schema_version": 1,
  "summary": {
    "status": "PASSED|FAILED"
  },
  "files": [{
    "file": "tests/users.tarn.yaml",
    "tests": [{
      "steps": [{
        "name": "Create user",
        "status": "PASSED|FAILED",
        "failure_category": "assertion_failed",
        "assertions": {
          "failures": [{
            "assertion": "status",
            "expected": "201",
            "actual": "400",
            "message": "..."
          }]
        },
        "request": { "method": "POST", "url": "..." },
        "response": { "status": 400, "body": {...} }
      }]
    }]
  }]
}

```

Request/response are only included for failed steps.
`request` is available for failed executed steps; `response` is omitted when no HTTP response exists (for example, connection failure).
Schema files live in `schemas/v1/testfile.json` and `schemas/v1/report.json`.

## MCP Server

Tarn includes an MCP server (`tarn-mcp`) for direct integration with Claude Code, Codex, opencode, Cursor, and Windsurf. (pi has no native MCP — it uses the `tarn-api-testing` skill plus the `tarn` CLI.) Per-agent setup kits live under `editors/` (`codex/`, `opencode/`, `pi/`).

### Setup

Register a stdio server named `tarn` whose command is `tarn-mcp`. For Claude Code, commit a `.mcp.json` at the project root (or run `claude mcp add --scope project tarn -- tarn-mcp`):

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

Other clients: see `plugin/skills/tarn-api-testing/references/mcp-integration.md`.

### MCP Tools

`tarn-mcp` has 16 tools; `tools/list` gives each one's input schema, and `references/mcp-integration.md` documents them.

- Run: **`tarn_run`**, **`tarn_run_agent`** (agent report fixed), **`tarn_rerun_failed`** (only the failing tests of a run).
- Read a run without re-running it: **`tarn_last_root_causes`**, **`tarn_last_failures`**, **`tarn_report`**, **`tarn_coverage`** (OpenAPI operations reached and not), **`tarn_inspect`** (`FILE[::TEST[::STEP]]`), **`tarn_get_run_artifacts`**, **`tarn_pack_context`**, **`tarn_fix_plan`**.
- Author: **`tarn_validate`**, **`tarn_lint`**, **`tarn_list`**, **`tarn_scaffold`**, **`tarn_impact`**.

`tarn_run` archives the run under `.tarn/runs/<run_id>/` and returns `{run_id, exit_code, workspace_root, report_mode, report, artifacts}`. With the default `report_mode: "agent"`, `report` is compact and root-cause-first: `status` (`passed` / `failed`), counts, and `root_causes[]`, each with `category`, `file` / `test` / `step`, `message`, the steps it cascaded into, and `next_actions[]`. The full report is at `artifacts.report`; `report_mode: "full"` returns it inline, but it is large.

### Recommended Agent Loop

1. Call `tarn_validate` after generating or editing YAML.
2. Call `tarn_run`. If `report.status` is `passed`, stop.
3. For each `report.root_causes[]` entry, read `category`, `message` and `next_actions`. A `response_shape_mismatch` diagnosis means the JSONPath is wrong, not the API.
4. When you need the full request and response of one step, call `tarn_inspect` with `target: "FILE::TEST::STEP"`. `tarn_fix_plan` with `run_id: "last"` orders the fixes when several steps failed.
5. Fix the YAML or the application code, then call `tarn_rerun_failed` and repeat from 2.

Steps skipped as `skipped_due_to_failed_capture` resolve with their root cause; do not chase them one by one.

### Failure Categories

- `assertion_failed`: the request got a response; an assertion did not hold.
- `response_shape_mismatch`: an assertion or capture path no longer matches the response's shape.
- `capture_error`: a capture could not be extracted.
- `unresolved_template`: a `{{ … }}` placeholder had no value.
- `connection_error` / `timeout`: no usable response (DNS, connect, TLS, timeout).
- `parse_error`: invalid YAML, config or JSONPath.
- `command_failed`: a shell `command:` step exited non-zero or its capture missed.
- `auth_failed`: the OAuth2 token endpoint refused; check `client_id`, `client_secret` and `grant_type`.
- Skips: `skipped_due_to_failed_capture`, `skipped_due_to_fail_fast`, `skipped_by_condition`, `skipped_by_policy` (a `command:` step without `--allow-exec`), `skipped_by_mark`, `skipped_due_to_interrupt`.

### Non-JSON Responses

- Plain text / HTML responses are preserved as JSON strings in structured output.
- To assert a whole string response body, use `body: { "$": "expected text" }`.

## Editor Integration (tarn-lsp)

`tarn-lsp` is a standalone LSP 3.17 stdio binary shipped alongside `tarn` and `tarn-mcp` in the same releases (every Tarn release since 0.6.0). It is designed for agents running inside an editor client — Claude Code, VS Code, Neovim, Helix, Zed — so language features come from the same Tarn core the CLI uses, with no feature drift.

### Agent-Relevant Capabilities

- Diagnostics via `textDocument/publishDiagnostics` on open / save / debounced change — YAML and schema errors with precise ranges.
- Hover with inline JSONPath evaluation against the step's last recorded response.
- Schema-aware completion: env keys, captures in scope, builtins, nested schema keys.
- Go-to-definition / references / rename for env keys (workspace-wide) and captures (per-test).
- Code lens above every test and step emitting stable `tarn.runTest` / `tarn.runStep` commands. A client runs `tarn run --select FILE::TEST::STEP_INDEX` itself or sends the command back via `workspace/executeCommand`, and the server runs it.
- Whole-document formatting, shared with the `tarn fmt` CLI via `tarn::format::format_document`.
- Code actions: **extract env var**, **capture this field**, **scaffold assert from recorded response**.
- **Quick fix** (`CodeActionKind::QUICKFIX`) backed by the same `tarn::fix_plan` engine the MCP `tarn_fix_plan` tool uses.
- `workspace/executeCommand` handler for `tarn.evaluateJsonpath` — agents can evaluate a JSONPath against either an inline response payload or a step reference without re-parsing the `.tarn.yaml`.

### Recorded Responses

`tarn-lsp` reads a step's last response from the fixtures `tarn run` records under `.tarn/fixtures/` at the workspace root, so hover JSONPath evaluation and *scaffold assert from response* work once the tests have run (not with `--no-fixtures`).

### Claude Code Install

```
/plugin marketplace add NazarKalytiuk/tarn
/plugin install tarn-lsp@tarn --scope project
/reload-plugins
```

Compound-extension caveat: the plugin claims all `.yaml` / `.yml` files, so install `--scope project` in Tarn-focused repos only. See `editors/claude-code/tarn-lsp-plugin/README.md` for the full spec.

### opencode Install

Commit `opencode.jsonc` at your repo root (the Tarn repo itself ships one):

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": { "tarn": { "type": "local", "command": ["tarn-mcp"], "enabled": true } },
  "lsp": { "tarn": { "command": ["tarn-lsp"], "extensions": [".yaml", ".yml"] } }
}
```

For the `tarn-api-testing` skill, copy the whole `plugin/skills/tarn-api-testing/` directory (`SKILL.md` plus `references/`) to `.opencode/skills/tarn-api-testing/` (this repo symlinks it). Same compound-extension caveat as Claude Code: project scope only. See `editors/opencode/README.md` for the full flow.

### Other Clients

For Neovim / Helix / Zed / any LSP 3.17 client, see `docs/TARN_LSP.md` for client-specific setup.

## Cookies

Automatic cookie handling is on by default. Set-Cookie headers are captured and Cookie headers are sent on subsequent requests. Disable per file with `cookies: "off"`.

## Multipart Upload

```yaml
request:
  method: POST
  url: "{{ env.base_url }}/upload"
  multipart:
    fields:
      - name: "title"
        value: "My Photo"
    files:
      - name: "file"
        path: "./fixtures/test.jpg"
        content_type: "image/jpeg"
```

## Includes

Reuse shared steps: `- include: ./shared/auth.tarn.yaml` in setup/teardown/after_each/steps/defer.

Clean up what a step creates with `defer:` on that step (runs when the test ends, last registered first), a test's `teardown:`, or `after_each:` for every test of the file.

## File Extension

Tests use `.tarn.yaml`. Schema validation: add `# yaml-language-server: $schema=https://raw.githubusercontent.com/NazarKalytiuk/tarn/main/schemas/v1/testfile.json` at the top of test files for IDE autocompletion.
