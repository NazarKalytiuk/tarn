<p align="center">
  <strong>Tarn</strong><br>
  <em>API tests an AI agent can write, run, and debug.</em>
</p>

<p align="center">
  <a href="https://github.com/NazarKalytiuk/tarn/actions/workflows/ci.yml"><img src="https://github.com/NazarKalytiuk/tarn/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/NazarKalytiuk/tarn/blob/main/docs/CONFORMANCE.md"><img src="https://img.shields.io/github/actions/workflow/status/NazarKalytiuk/tarn/conformance.yml?branch=main&label=conformance" alt="Conformance"></a>
  <a href="https://github.com/NazarKalytiuk/tarn/releases/latest"><img src="https://img.shields.io/github/v/release/NazarKalytiuk/tarn" alt="Release"></a>
  <a href="https://github.com/NazarKalytiuk/tarn/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="License"></a>
</p>

<p align="center">
  <a href="https://nazarkalytiuk.github.io/tarn/">Docs</a> &middot;
  <a href="https://nazarkalytiuk.github.io/tarn/getting-started.html">Get started</a> &middot;
  <a href="https://nazarkalytiuk.github.io/tarn/mcp.html">MCP integration</a> &middot;
  <a href="./docs/AI_WORKFLOW_DEMO.md">Agent loop demo</a>
</p>

---

Tarn is a CLI-first API testing tool written in Rust. Tests are `.tarn.yaml` files. Output is structured JSON with categorized failures and remediation hints, so an agent &mdash; Claude Code, Codex, opencode, Cursor, Windsurf, pi &mdash; can write a test, run it, read what broke, and fix it without scraping logs.

```yaml
# tests/health.tarn.yaml
name: Health check
steps:
  - name: GET /health
    request:
      method: GET
      url: "{{ env.base_url }}/health"
    assert:
      status: 200
```

```
$ tarn run
 TARN  Running tests/health.tarn.yaml

 ● Health check
   ✓ GET /health (4ms)

 Results: 1 passed (15ms)
```

When something breaks, `--format json` returns the same run as machine-readable data with `failure_category`, `error_code`, and the offending request/response. The `tarn-mcp` companion exposes a `tarn_fix_plan` tool that turns that report into actionable suggestions an agent can apply directly.

## Why Tarn?

- **Structured failures, not log scraping** &mdash; every failure carries a stable category, error code, and remediation hints. Agents branch on taxonomy, not regex.
- **MCP-native** &mdash; `tarn-mcp` exposes 16 structured tools (run, validate, inspect a failure, rerun the failing tests, fix plans, scaffolding and more) for Claude Code, Codex, opencode, Cursor, and Windsurf (and pi via the skill + CLI). See [AI agent integrations](#ai-agent-integrations).
- **Held to the API's contract** &mdash; responses are checked against your OpenAPI document, and `tarn coverage` lists the operations no test reaches.
- **YAML the model already knows** &mdash; no DSL to teach, no test framework to bootstrap. An LLM writes a `.tarn.yaml` and ships.
- **One static binary** &mdash; `curl | sh` install, no runtime, drops into any CI image.
- **Batteries included** &mdash; REST + GraphQL, captures, cookies, OAuth2, multipart, includes, CSV/JSON test data, polling, Lua, parallel execution, 7 output formats.

## Install

Every channel ships `tarn` with its companions `tarn-mcp` (MCP server) and `tarn-lsp` (language server), except crates.io, where each is its own crate.

**macOS / Linux, install script** (puts the binaries in `/usr/local/bin`; set `TARN_INSTALL_DIR` to install elsewhere):

```bash
curl -fsSL https://raw.githubusercontent.com/NazarKalytiuk/tarn/main/install.sh | sh
```

**Homebrew** (macOS, Linux):

```bash
brew tap nazarkalytiuk/tarn
brew install nazarkalytiuk/tarn/tarn
```

Recent Homebrew refuses formulae from a tap you have not trusted; if it says so, run `brew trust nazarkalytiuk/tarn` and install again.

**Windows** (PowerShell; the release zip holds `tarn.exe`, `tarn-mcp.exe` and `tarn-lsp.exe`):

```powershell
$dir = "$env:LOCALAPPDATA\Programs\tarn"
Invoke-WebRequest https://github.com/NazarKalytiuk/tarn/releases/latest/download/tarn-windows-amd64.zip -OutFile "$env:TEMP\tarn.zip"
Expand-Archive "$env:TEMP\tarn.zip" -DestinationPath $dir -Force
[Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$dir", "User")
```

Open a new terminal afterwards so it picks up the `Path` change.

**Cargo** (builds from source; needs a Rust toolchain):

```bash
cargo install tarn            # the CLI
cargo install tarn-mcp        # the MCP server, if you use it
cargo install tarn-lsp        # the language server, if you use it
```

**Docker** (`ghcr.io/nazarkalytiuk/tarn`, tagged `latest` and per release, e.g. `v0.14.1`; the working directory is `/work`):

```bash
docker run --rm -v "$PWD:/work" ghcr.io/nazarkalytiuk/tarn run
```

To reach a server on the host, use `--network host` on Linux, or `host.docker.internal` as the host name on Docker Desktop.

Pre-built binaries for **macOS** (Intel + Apple Silicon), **Linux** (amd64 + arm64) and **Windows** (amd64) are on the [releases page](https://github.com/NazarKalytiuk/tarn/releases/latest), with `tarn-checksums.txt` for SHA-256 verification (`shasum -a 256 -c tarn-checksums.txt`). `tarn update` replaces an installed binary with the latest release.

## Quick Start

The 60-second path:

```bash
tarn init --demo                       # scaffold a project whose first test calls a public demo API
tarn run                               # green: runs every .tarn.yaml under tests/
```

For your own API, point the scaffold at it; `tests/health.tarn.yaml` expects `GET <base_url>/health` to answer 200:

```bash
tarn init --base-url http://localhost:8080
tarn run
```

Layer on the flags you actually need:

```bash
tarn run --format json --json-mode compact   # structured output for agents and CI
tarn run --env staging                       # use a named environment
tarn run --only-failed                       # quiet down a noisy run
tarn run --watch                             # rerun on file changes
tarn run --parallel                          # run files in parallel
tarn list --tag smoke                        # what would run, without running
tarn fmt --check                             # canonical YAML, CI-gateable
```

## Debugging a failed run

Default to the **failures-first loop** &mdash; it keeps agents and humans off the megabyte-scale full report until they actually need it:

```bash
tarn validate <path>                  # syntax/config before running
tarn run <path>                       # writes .tarn/runs/<run_id>/
tarn failures                         # root-cause groups; cascades collapsed
tarn inspect last FILE::TEST::STEP    # full context for ONE failure
# patch tests or application code
tarn rerun --failed                   # replay only failing (file, test) pairs
tarn diff prev last                   # confirm fixed / new / persistent
```

`tarn failures` groups by root-cause fingerprint and collapses `skipped_due_to_failed_capture` cascades into their upstream entry &mdash; one failing step with five downstream skips surfaces as one entry with `cascades: 5`, not six. `tarn inspect` takes the run like the other commands (`--run last`, or as the first argument; the latest run by default), supports the aliases `last` / `latest` / `@latest` / `prev` and drills into one record via `FILE[::TEST[::STEP]]`. `tarn rerun --failed` reuses the source run's `--env` and `--var` values (explicit ones on the rerun win) and stamps `rerun_source` onto the new report. `tarn diff prev last` buckets failure fingerprints into `new` / `fixed` / `persistent` so you can confirm a patch without re-reading the full report.

`tarn runs` lists the archived runs, newest first (`--limit N`; `--format json` gives each run's `summary.json` plus `report`, the absolute path of its report), so you can pick a run id for `inspect` or `diff`.

Reach for `.tarn/runs/<run_id>/report.json` only when `failures` + `inspect` cannot answer the question. See [`plugin/skills/tarn-api-testing/SKILL.md`](./plugin/skills/tarn-api-testing/SKILL.md) (Failures-First Loop) and [`docs/TROUBLESHOOTING.md`](./docs/TROUBLESHOOTING.md) for the canonical agent-facing guidance, including a worked example of a mutation endpoint whose response shape changed from `{"uuid": "..."}` to `{"request": {"uuid": "..."}}` and the `$.uuid` &rarr; `$.request.uuid` fix.

## Hello World

A fully local demo with no external network dependency:

```bash
PORT=3000 cargo run -p demo-server &
cargo run -p tarn -- run examples/demo-server/hello-world.tarn.yaml
```

More local scenarios &mdash; redirects, cookies, forms, error responses, authenticated CRUD, and one file per feature (includes, conditions, retries, GraphQL, Lua, auth and redaction, shell steps) &mdash; live in `examples/demo-server/`; [`examples/README.md`](./examples/README.md) maps them all.

## Documentation

Full guides, CLI reference, AI workflow walkthroughs, and editor setup live on the docs site:

**<https://nazarkalytiuk.github.io/tarn/>**

In-repo docs to start with:

- [`docs/INDEX.md`](./docs/INDEX.md) &mdash; canonical map of all in-repo docs
- [`docs/AI_WORKFLOW_DEMO.md`](./docs/AI_WORKFLOW_DEMO.md) &mdash; end-to-end agent loop walkthrough
- [`docs/MCP_WORKFLOW.md`](./docs/MCP_WORKFLOW.md) &mdash; MCP server usage patterns
- [`docs/TARN_PRODUCT_STRATEGY.md`](./docs/TARN_PRODUCT_STRATEGY.md) &mdash; product direction
- [`docs/TARN_VS_HURL_COMPARISON.md`](./docs/TARN_VS_HURL_COMPARISON.md) and [`docs/HURL_MIGRATION.md`](./docs/HURL_MIGRATION.md) &mdash; comparison and migration
- [`docs/TARN_LSP.md`](./docs/TARN_LSP.md) &mdash; `tarn-lsp` Language Server (LSP 3.17) for Neovim, Helix, Zed, and other compatible clients
- [`docs/VSCODE_EXTENSION.md`](./docs/VSCODE_EXTENSION.md) &mdash; VS Code extension in [`editors/vscode`](./editors/vscode)
- [`editors/zed/README.md`](./editors/zed/README.md) &mdash; Zed extension (installed as a dev extension; not in Zed's registry yet)

The reference sections below mirror what's on the docs site &mdash; useful when reading on GitHub directly.

## AI agent integrations

Tarn drives any agent that speaks MCP or has a shell. `tarn-mcp` exposes 16 tools, from `tarn_validate` and `tarn_run` to the failures-first `tarn_last_root_causes` / `tarn_inspect` / `tarn_rerun_failed`; the [`tarn-api-testing` skill](#claude-code-skill) teaches the loop. This table is the canonical supported-agents list &mdash; per-agent setup kits live under [`editors/`](./editors).

| Agent | How Tarn plugs in | Setup |
|-------|-------------------|-------|
| **Claude Code** | `tarn-mcp` + skill plugin, plus the `tarn-lsp` plugin | [marketplace](#claude-code-plugin) · [`editors/claude-code/tarn-lsp-plugin`](./editors/claude-code/tarn-lsp-plugin/README.md) |
| **OpenAI Codex** | `tarn-mcp` (`codex mcp add`) + `.agents/skills/` skill + `AGENTS.md` | [`editors/codex`](./editors/codex/README.md) |
| **opencode** | `tarn-mcp` + `tarn-lsp` + skill via `opencode.jsonc` | [`editors/opencode`](./editors/opencode/README.md) |
| **pi** | `tarn-api-testing` skill + `tarn` CLI (no native MCP; optional MCP via adapter) | [`editors/pi`](./editors/pi/README.md) |
| **Cursor**, **Windsurf** | `tarn-mcp` registered as a stdio server in the client's MCP config | [MCP setup](#mcp-server) |
| Neovim / Helix / Zed / VS Code | `tarn-lsp` language server | [`docs/TARN_LSP.md`](./docs/TARN_LSP.md) |

A reproducible write → run → read-failure → fix loop for any of these lives in [`examples/agent-loop/`](./examples/agent-loop/).

## Table of Contents

- [Test File Format](#test-file-format)
- [Request Body](#request-body)
- [Assertions](#assertions)
- [OpenAPI contract](#openapi-contract)
- [Variables](#variables)
- [Cookies](#cookies)
- [Auth](#auth)
- [Form URL-Encoding](#form-url-encoding)
- [Multipart / File Upload](#multipart--file-upload)
- [Includes](#includes)
- [GraphQL](#graphql)
- [Polling](#polling)
- [Lua Scripting](#lua-scripting)
- [CLI Reference](#cli-reference)
- [Output Formats](#output-formats)
- [Performance Testing](#performance-testing)
- [MCP Server](#mcp-server)
- [Claude Code Plugin](#claude-code-plugin)
- [Claude Code Skill](#claude-code-skill)
- [Troubleshooting](#troubleshooting)
- [GitHub Action](#github-action)
- [Configuration](#configuration)
- [Step Options](#step-options)
- [JSON Schema](#json-schema)
- [VS Code Extension](#vs-code-extension)
- [Zed Extension](#zed-extension)
- [Tarn Studio](#tarn-studio)
- [Shell Completions](#shell-completions)
- [Development](#development)

## Test File Format

Test files use `.tarn.yaml` and can be organized in any directory structure.

### Minimal Test

```yaml
name: Health check
steps:
  - name: GET /health
    request:
      method: GET
      url: "http://localhost:3000/health"
    assert:
      status: 200
```

`request.method` accepts standard verbs and custom tokens such as `PURGE` or `PROPFIND`.

### Full Format

```yaml
version: "1"
name: "User CRUD Operations"
description: "Tests complete user lifecycle"
tags: [crud, users, smoke]

env:
  base_url: "http://localhost:3000/api/v1"

defaults:
  headers:
    Content-Type: "application/json"
  timeout: 5000
  retries: 1

tests:
  create_and_verify:
    description: "Create a user, then verify it exists"
    tags: [smoke]
    steps:
      - name: Create user
        request:
          method: POST
          url: "{{ env.base_url }}/users"
          body:
            name: "Jane Doe"
            email: "jane.{{ $random_hex(6) }}@example.com"
        capture:
          user_id: "$.id"
        assert:
          status: 201
          body:
            "$.name": "Jane Doe"
            "$.id": { type: string, not_empty: true }

      - name: Verify user
        request:
          method: GET
          url: "{{ env.base_url }}/users/{{ capture.user_id }}"
        assert:
          status: 200
          body:
            "$.id": "{{ capture.user_id }}"
```

### Setup and Teardown

`setup` runs once before all tests. `teardown` runs after all tests **even if tests fail**. Each test works on its own copy of the setup's captures, so the file's `teardown` sees the setup's captures, not the ones a test set: to clean up after a test, give the test its own `teardown:` (see [Cleaning up test data](#cleaning-up-test-data)).

```yaml
name: "CRUD with auth"

setup:
  - name: Login
    request:
      method: POST
      url: "{{ env.base_url }}/auth/login"
      body:
        email: "{{ env.admin_email }}"
        password: "{{ env.admin_password }}"
    capture:
      auth_token: "$.token"

teardown:
  - name: Cleanup
    request:
      method: POST
      url: "{{ env.base_url }}/test/cleanup"

tests:
  my_test:
    steps:
      - name: Authenticated request
        request:
          method: GET
          url: "{{ env.base_url }}/users"
          headers:
            Authorization: "Bearer {{ capture.auth_token }}"
        assert:
          status: 200
```

### Cleaning up test data

A test's own `teardown:` runs right after its steps and sees what they captured, so a record is deleted by the id the test got back:

```yaml
tests:
  user_lifecycle:
    steps:
      - name: Create user
        request:
          method: POST
          url: "{{ env.base_url }}/users"
          body: { name: "Jane", email: "jane@example.com" }
        capture:
          user_id: "$.id"
        assert:
          status: 201
      - name: Rename user
        request:
          method: PATCH
          url: "{{ env.base_url }}/users/{{ capture.user_id }}"
          body: { name: "Janet" }
        assert:
          status: 200
    teardown:
      - name: Delete user
        if: "{{ capture.user_id }}"
        request:
          method: DELETE
          url: "{{ env.base_url }}/users/{{ capture.user_id }}"
        assert:
          status: { in: [200, 204, 404] }
```

- It runs after the test passes, after it fails, and after `fail_fast_within_test` stops it. When the create step never captured an id, `if:` is falsy and the delete is skipped cleanly.
- It sees the setup's captures and those of its test, never another test's. A teardown step's own captures are visible to the teardown steps after it.
- Every teardown step runs, even after one of them fails (so does every step of the file's `teardown`). A failed teardown step fails its test; reports list it apart from the test's steps.
- It runs in the same worker and cookie jar as its test. `--select FILE::TEST::STEP` narrows the test's steps, not its teardown: whatever the chosen steps create is cleaned up.
- `include:` works in it like in `steps:`, so a cleanup helper can be shared between files.
- Reports name the phase: the test's `teardown` array in JSON, `phase: "test_teardown"` in NDJSON and `events.jsonl`, `FILE::TEST::<teardown>::STEP` in `--format llm`, and the label `TEST teardown` in human, compact, JUnit and TAP output.

**`defer:` puts the clean-up next to the step that needs it.** The steps in it are registered once the step has run and set its captures, and run when the test ends:

```yaml
- name: Create user
  request:
    method: POST
    url: "{{ env.base_url }}/users"
    body: { name: "Jane {{ $run_id }}", email: "jane.{{ $run_id }}@example.com" }
  capture:
    user_id: "$.id"
  defer:
    - name: Delete user
      request:
        method: DELETE
        url: "{{ env.base_url }}/users/{{ capture.user_id }}"
```

- The last registered runs first, so what was created last is deleted first. Deferred steps run before the test's `teardown:`.
- They see the captures as they stood when they were registered: a later step that captures the same name does not change what is deleted.
- Nothing is registered by a step that was skipped, got no response, or did not set its captures, so no `if:` guard is needed. A step that captured its id and then failed an assertion does register.
- In `setup:`, deferred steps run when the file ends, before its `teardown:`. In `teardown:`, `after_each:` and inside another `defer:` it is an error: those are clean-up already.

**`after_each:`** at the top of a file runs after every test (or after the flat `steps:`), last of its clean-up, and sees the setup's captures and that test's:

```yaml
after_each:
  - name: Delete what the test left
    request:
      method: DELETE
      url: "{{ env.base_url }}/users?email_contains={{ $run_id }}"
```

Deferred and `after_each` steps follow the rules of a test's teardown above, and are reported with it.

**`{{ $run_id }}`** is one random id for the whole run of a file, the same in every step. Put it in the names and emails of what the tests create, so a sweep in `after_each` or `teardown` finds exactly this run's records, also when files run in parallel.

If you know the hooks of other test frameworks:

| There | Here |
|---|---|
| `beforeAll` | `setup:` |
| `afterAll` | `teardown:` of the file |
| `afterEach` | `after_each:` |
| `t.Cleanup` (Go), `addCleanup` (Python) | `defer:` on the step |
| `try` / `finally` in one test | `teardown:` of the test |

Use the file's `teardown` for what the whole file set up (a fixture created in `setup`, a final sweep), `defer` or a test's `teardown` for what that test created. [`examples/demo-server/cleanup.tarn.yaml`](./examples/demo-server/cleanup.tarn.yaml) runs them all.

### Skipping and focusing tests

Mark a named test `skip: true`, or give the reason instead of `true`, to keep it in the file without running it. Mark one or more tests `only: true` to run just those while you work on them:

```yaml
tests:
  create_user:
    only: true          # run this one; the file's other tests are skipped
    steps: [...]
  export_report:
    skip: "export service is down, see #42"
    steps: [...]
```

- A test that does not run sends no request, and its `teardown` does not run. Each of its steps is reported skipped with the reason (`failure_category: skipped_by_mark`, `passed: true`), so the run stays green.
- `only:` works within its file: tests in other files run as usual. `skip:` wins over `only:` on the same test.
- The file's `setup` and `teardown` still run.
- `tarn list` shows the reason next to each test that will not run (`skip_reason` in `--format json`).
- Human output marks such steps `⊘ … (skipped)` and counts them apart: `Results: 3 passed, 2 skipped`.
- An `only:` left in a commit hides the rest of the file. Run CI with `tarn run --forbid-only`: it exits 2, naming each test marked `only`, before anything runs.

### Parameterized tests

Give a named test `cases:`, a list of parameter sets, to run it once per set. `{{ params.NAME }}` anywhere in the test is replaced with the set's value:

```yaml
tests:
  create_user_rejects_bad_input:
    cases:
      - { name: "", email: "ann@example.com", field: name }
      - { name: "Bob", email: "not-an-email", field: email }
    steps:
      - name: POST /users
        request:
          method: POST
          url: "{{ env.base_url }}/users"
          headers: { Authorization: "Bearer {{ capture.token }}" }
          body: { name: "{{ params.name }}", email: "{{ params.email }}" }
        assert:
          status: 422
          body:
            "$.details[0].field": "{{ params.field }}"
```

`matrix:` runs every combination of its lists instead, the first parameter varying slowest. This runs four tests:

```yaml
tests:
  pages:
    matrix:
      page: [1, 2]
      per_page: [10, 50]
    steps:
      - name: GET /users
        request:
          method: GET
          url: "{{ env.base_url }}/users"
          query: { page: "{{ params.page }}", per_page: "{{ params.per_page }}" }
        assert:
          status: 200
```

The cases can also come from a file, relative to the test file: a CSV file with a header line, or a JSON array of objects.

```yaml
tests:
  create_user:
    cases:
      file: data/users.csv       # email,status
    steps:
      - name: POST /users
        request:
          method: POST
          url: "{{ env.base_url }}/users"
          body: { name: Ann, email: "{{ params.email }}" }
        assert:
          status: "{{ params.status | to_int }}"
```

- Every value of a CSV file is text; `to_int`, `to_float`, `to_bool` and the other [capture transforms](#captures-chaining) convert it. JSON values keep their types.
- All columns are part of the test's name, so keep secrets out of the file.
- Each case is a test of its own, named `TEST [k=v, ...]` (`pages [page=2, per_page=10]`): it has its own captures, cookies and `teardown`, and is reported on its own. Reports give the written name in `case_of`.
- `--select FILE::TEST` runs every case; `--select "FILE::TEST [k=v, ...]"` runs one. `tarn list` shows the cases.
- Parameters are replaced when the file is loaded, as the `with:` of an `include:` is. A template that is the whole value keeps the value's type, so `status: "{{ params.code }}"` gets a number; inside a longer string the value is written as text (a list or mapping as JSON, `null` as nothing).
- Every case must set every parameter the test uses, and two cases may not end up with the same name. `tarn validate` reports either at the case.
- Use `cases` or `matrix`, not both. Parameter names use letters, digits and `_`.

### Query parameters

Put query parameters in `query:` instead of building them into `url`. Templates in keys and values are resolved first, then both are percent-encoded, so a value with a space, `&`, `=`, `/` or non-ASCII text cannot break the URL:

```yaml
request:
  method: GET
  url: "{{ env.base_url }}/users?sort=name"
  query:
    q: "{{ capture.search }}"   # "rock & roll" is sent as q=rock%20%26%20roll
    page: 2
    tag: [new, sale]            # tag=new&tag=sale
```

The parameters are added after any query already in `url`, in the order written; a list repeats the key once per item. Values are strings, numbers or booleans. Templates written directly in `url` are inserted as they are: encode a path segment with [`| urlencode`](#captures-chaining) (`/files/{{ capture.name | urlencode }}`).

## Request Body

The most common case &mdash; `POST` (or `PUT`/`PATCH`) an endpoint with a JSON body. Write the body inline as YAML; Tarn serializes it as JSON and sets `Content-Type: application/json` automatically.

```yaml
name: Create a user
steps:
  - name: POST /users
    request:
      method: POST
      url: "{{ env.base_url }}/users"
      body:
        name: "Jane Doe"
        email: "jane@example.com"
        role: "editor"
        tags: ["content", "marketing"]
    assert:
      status: 201
      body:
        "$.id": { type: string, not_empty: true }
```

`body` accepts any JSON value &mdash; object, array, string, number, boolean, or `null`. Templates resolve inside it, type-preservingly (`"{{ capture.count }}"` becomes the captured number, not a string):

```yaml
request:
  method: POST
  url: "{{ env.base_url }}/orders"
  body:
    customer_id: "{{ capture.user_id }}"
    idempotency_key: "{{ $uuid }}"
    quantity: "{{ capture.qty }}"     # stays a JSON number
```

### Text and binary bodies

The `Content-Type` header decides how `body` and `body_file` are sent. Without one, or with a JSON type (`application/json`, `application/*+json`), the body is JSON as described above. Under any other type, a string `body` is sent as its text and a `body_file` as its bytes:

```yaml
- name: Create a user from XML
  request:
    method: POST
    url: "{{ env.base_url }}/users"
    headers:
      Content-Type: application/xml
    body: |
      <user>
        <name>Jane</name>
        <team>{{ capture.team_id }}</team>
      </user>

- name: Upload an avatar
  request:
    method: PUT
    url: "{{ env.base_url }}/users/{{ capture.user_id }}/avatar"
    headers:
      Content-Type: image/png
    body_file: fixtures/avatar.png
```

- Templates in a text `body` are resolved as text: `"{{ capture.count }}"` sends `5`, not a JSON number.
- A `body_file` sent as it is is never interpolated, so binary files and files that contain `{{` arrive byte for byte. To template a text payload, write it inline in `body`.
- The `Content-Type` can come from the file's `defaults.headers`. A body that is an object or a list is always sent as JSON.
- Reports name the file instead of inlining it (`request.body_file: { path, bytes }` in JSON), and `--format curl` replays it with `--data-binary @path`.

### Body from a file (`body_file`)

For larger or shared payloads, keep the JSON in its own file and reference it with `body_file`. The path resolves relative to the test file, the content is parsed as JSON, and it is interpolated exactly like an inline `body` (so `{{ env }}`, `{{ capture }}`, and builtins work inside the file). `body_file` is mutually exclusive with `body`. Under a non-JSON `Content-Type` the file is sent as it is instead (see [Text and binary bodies](#text-and-binary-bodies)).

```yaml
request:
  method: POST
  url: "{{ env.base_url }}/users"
  body_file: "payloads/create-user.json"
```

```json
// payloads/create-user.json
{
  "name": "Grace Hopper",
  "email": "grace.{{ $random_hex(6) }}@example.com",
  "role": "admin"
}
```

A missing file or invalid JSON fails that step with `failure_category: parse_error` (the run continues; it does not abort; the exit code is 2). Runnable end-to-end example: [`examples/post-json.tarn.yaml`](./examples/post-json.tarn.yaml).

> Sending a non-JSON body? Set its `Content-Type` and send text or a file as it is ([Text and binary bodies](#text-and-binary-bodies)), or use [`form`](#form-url-encoding) for URL-encoded data, [`multipart`](#multipart--file-upload) for file uploads, or [`graphql`](#graphql) for GraphQL queries.

## Assertions

### Status

```yaml
assert:
  status: 200              # exact match
  status: "2xx"            # any 2xx status
  status:                  # set of allowed codes
    in: [200, 201, 204]
  status:                  # range
    gte: 400
    lt: 500
```

### Body (JSONPath)

All body assertions use [JSONPath](https://www.rfc-editor.org/rfc/rfc9535) expressions.

**Equality:**

```yaml
body:
  "$.name": "Alice"              # string
  "$.age": 30                    # number
  "$.active": true               # boolean
  "$.deletedAt": null            # null
  "$.field": { eq: "value" }     # explicit
  "$.field": { not_eq: "bad" }   # inequality
```

**Numeric comparisons:**

```yaml
body:
  "$.age": { gt: 18, lt: 100 }
  "$.count": { gte: 1, lte: 50 }
```

**String assertions:**

```yaml
body:
  "$.email": { contains: "@example.com" }
  "$.id": { starts_with: "usr_", matches: "^usr_[a-z0-9]+$" }
  "$.name": { not_empty: true }
  "$.notes": { empty: true }
  "$.code": { length: 6 }
  "$.msg": { not_contains: "error" }
```

**Format assertions:**

```yaml
body:
  "$.request_id": { is_uuid: true }
  "$.created_at": { is_date: true }
  "$.client_ip": { is_ipv4: true }
  "$.server_ip": { is_ipv6: true }
```

**Integrity assertions:**

```yaml
body:
  "$": { bytes: 15 }                                # raw response body length
  "$.payload": { sha256: "2cf24dba5fb0a30e..." }    # matched value digest
  "$.legacy": { md5: "5d41402abc4b2a76..." }
```

**JSON Schema:**

`schema:` checks the value at the path against a JSON Schema written inline; `schema_file:` reads the schema from a JSON or YAML file, relative to the test file:

```yaml
body:
  "$": { schema_file: ./schemas/user.json }
  "$.data":
    schema:
      type: array
      items:
        type: object
        required: [id, email]
        properties:
          id: { type: string, pattern: "^usr_" }
```

- A failure lists the first five violations, each with where in the value it is: `JSONPath $ does not match the schema: /id: 7 is not of type "string"; (root): "email" is a required property`.
- The schema is draft 2020-12 unless its `$schema` names another draft. `$ref` within the schema resolves; a `$ref` to a URL or another file is not followed.
- A `schema_file` is read before the request is sent, as it is (no templates). A missing or broken file fails the step without sending it (`failure_category: parse_error`). `tarn validate` checks both forms.

**Type checks:**

```yaml
body:
  "$.name": { type: string }
  "$.tags": { type: array, length_gt: 0, length_lt: 50 }   # also length_gte, length_lte
  "$.meta": { type: object }
```

**Existence:**

```yaml
body:
  "$.id": { exists: true }
  "$.internal": { exists: false }
```

**Combined (AND logic):**

```yaml
body:
  "$.id": { type: string, not_empty: true, starts_with: "usr_" }
```

### Headers

```yaml
assert:
  headers:
    content-type: "application/json"                    # exact match
    content-type: contains "application/json"           # substring
    x-request-id: matches "^[a-f0-9-]{36}$"            # regex
    etag: { exists: true }                              # present, any value
    x-powered-by: { exists: false }                     # absent
```

Header names are case-insensitive. Results are reported in the order the headers are written.

### Duration

```yaml
assert:
  duration: "< 500ms"
  duration: "<= 1s"
```

### Time to first byte

```yaml
assert:
  ttfb: "< 200ms"
```

The time until the response headers arrived, written like `duration`. Redirects that were followed count towards it; reading the body does not.

### Redirects

```yaml
assert:
  redirect:
    url: "https://api.example.com/health"
    count: 2
```

`redirect.url` checks the final response URL after following redirects. `redirect.count` checks how many redirects were actually followed.

### TLS certificate

```yaml
assert:
  certificate:
    expires_in: ">= 30d"                 # d (days) or h (hours)
    subject: 'contains "CN=example.com"'
    issuer: 'matches "DigiCert|Amazon"'
    dns_name: api.example.com
```

Checks the certificate of the server that sent the final response; name at least one field. `subject` and `issuer` take the text, `contains "..."` or `matches "..."`, as headers do. `dns_name` must be one of the names the certificate is valid for, wildcards included. Over plain HTTP the assertion fails.

A certificate that is already expired or not trusted fails the connection before any assertion runs (`connection_error`), unless the run uses `insecure`.

## OpenAPI contract

Name the API's OpenAPI document, and Tarn checks responses against it:

```yaml
name: Users
openapi: ../openapi.yaml       # relative to this file
defaults:
  openapi: true                # check every response

steps:
  - name: Get a user
    request:
      method: GET
      url: "{{ env.base_url }}/users/7"

  - name: The gateway rewrites the path, so name the operation
    request:
      method: GET
      url: "{{ env.gateway_url }}/u/7"
    assert:
      openapi: getUser

  - name: Not checked
    request:
      method: GET
      url: "{{ env.base_url }}/users/7/raw"
    assert:
      openapi: false
```

A checked response must have a documented status (`200`, `4XX` or `default`), the headers marked `required`, one of the documented content types, and, for JSON, a body that matches its schema, `format`s included. Requests are not checked. A failure reads like this:

```
GET /users/{id}: the body of the 200 response does not match its schema: /email: 7 is not of type "string"
```

- **The document** is OpenAPI 3.0, 3.1 or 3.2, JSON or YAML. `$ref`s to other files are followed; those to a URL are not. Swagger 2.0 has to be converted first. `openapi:` in [`tarn.config.yaml`](#configuration), relative to the project root, serves every test file that names none.
- **The operation** is found by method and path, with or without the base path of `servers:`. After a redirect, the final request counts.
- **`assert: { openapi: true }`** on a step also requires that the document has the request. Under `defaults:` a request it does not have is left alone, and `tarn coverage` lists it.
- `poll: { until: { openapi: true } }` waits for a response that matches, and `tarn bench` counts one that does not as failed.
- `tarn validate` reports a missing or broken document and unknown operation ids.

### Coverage

`tarn coverage` reads the last run and shows what the tests did not reach:

```
$ tarn coverage
OpenAPI coverage of run 20261222-232513-350349-7c69bd

openapi.yaml
  Operations  3/5 (60%)
  Responses   3/14 (21.4%)

  Operations not reached:
    GET /users (listUsers)
    PATCH /users/{id} (updateUser)

  Responses not seen:
    POST /users: 401, 422
    GET /users/{id}: 401, 404
    DELETE /users/{id}: 401, 404

  Requests not documented:
    GET /health
```

It counts one run, so run the whole suite first. An operation is reached when a request to it got a response, whether or not the step passed or was checked. `--run ID` reads another run, `--format json` lists every operation, and `--fail-under 80` exits with 1 when less than 80% of the operations were reached.

## Variables

### Environment Variables

| Priority | Source | Example |
|----------|--------|---------|
| 1 (highest) | CLI `--var` | `--var base_url=http://staging` |
| 2 | `tarn.env.local.yaml` | (gitignored, for secrets) |
| 3 | `environments.<name>.vars` in `tarn.config.yaml` | `--env staging` |
| 4 | `tarn.env.{name}.yaml` | `--env staging` loads this |
| 5 | `tarn.env.yaml` | default env file |
| 6 (lowest) | Inline `env:` block | in the test file itself |

Values in any of these files can read the shell environment with `${VAR}` or `${VAR:-default}`:

```yaml
# tarn.env.yaml
base_url: "${API_BASE_URL:-http://localhost:3000}"
password: "${ADMIN_PASSWORD}"
```

`${VAR:-default}` uses the default when `VAR` is unset or empty. A plain `${VAR}` whose variable is not set stops the run with exit code 2 and names the key and file, unless `--var` overrides that key. Shell variables are only read through these placeholders; they are not a layer of their own.

`--env NAME` must name a `tarn.env.NAME.yaml` file or an `environments.NAME` entry in `tarn.config.yaml`; an unknown name is an error that lists the known ones (`tarn env` prints them).

Env values are text. In a JSON body, a value that is exactly one template with a type transform keeps that type, for env values and built-ins as for captures:

```yaml
body:
  limit: "{{ env.page_size | to_int }}"      # 50, a number
  ratio: "{{ env.sample_ratio | to_float }}" # 0.25
  debug: "{{ env.debug | to_bool }}"         # true (from "true" / "false", any case)
  seed: "{{ $random_int(1, 100) | to_int }}" # a number; without `| to_int` it is "42", text
```

### Captures (Chaining)

Capture values from responses to use in subsequent steps. Captured values preserve their original JSON types (numbers stay numbers, booleans stay booleans).

```yaml
steps:
  - name: Login
    request:
      method: POST
      url: "{{ env.base_url }}/auth/login"
      body:
        email: "admin@example.com"
        password: "password123"
    capture:
      token: "$.token"              # JSONPath capture from body
      user_id: "$.user.id"          # nested path

  - name: Use token
    request:
      method: GET
      url: "{{ env.base_url }}/users"
      headers:
        Authorization: "Bearer {{ capture.token }}"
```

**Header capture** &mdash; capture values from response headers with optional regex:

```yaml
capture:
  session_token:
    header: "set-cookie"
    regex: "session_token=([^;]+)"
  request_id:
    header: "x-request-id"
```

**Cookie capture** &mdash; capture a response cookie by name from `Set-Cookie`:

```yaml
capture:
  session_cookie:
    cookie: "session"
```

**Status capture** &mdash; capture the HTTP status code as a number:

```yaml
capture:
  status_code:
    status: true
```

**Final URL capture** &mdash; capture the final response URL after redirects:

```yaml
capture:
  final_url:
    url: true
```

**JSONPath with regex** &mdash; extract a sub-match from a body field:

```yaml
capture:
  user_id:
    jsonpath: "$.message"
    regex: "ID: (\\w+)"
```

**Whole-body regex** &mdash; extract from the full response body string:

```yaml
capture:
  body_word:
    body: true
    regex: "plain (text)"
```

**Transform-lite in interpolation** &mdash; reshape captured arrays and collections without dropping into Lua:

```yaml
request:
  form:
    first_tag: "{{ capture.tags | first }}"
    last_tag: "{{ capture.tags | last }}"
    tag_count: "{{ capture.tags | count }}"
    joined_tags: "{{ capture.tags | join('|') }}"
    words: "{{ capture.message | split(' ') | count }}"
    normalized: "{{ capture.message | replace(' response', '') }}"
    status_code: "{{ capture.status_text | to_int }}"
    ratio: "{{ capture.ratio_text | to_float }}"
    enabled: "{{ capture.enabled_text | to_bool }}"
    payload: "{{ capture.user | to_string }}"
```

`first` and `last` expect arrays. `count` works on arrays, objects, and strings. `join(...)` joins array items after converting each item to its string form. `split(...)` and `replace(..., ...)` operate on strings. `to_int` parses integer strings, `to_float` numeric strings, `to_bool` `true` / `false` (any case), and `to_string` stringifies any captured value. Transforms work on `env.*` values and built-ins too (`{{ env.port | to_int }}`); a value that is exactly one template keeps the type its last transform gives. `urlencode` percent-encodes a value's string form for a URL path segment (`/files/{{ capture.name | urlencode }}` sends `a/b c` as `a%2Fb%20c`); values in [`query:`](#query-parameters) are encoded without it.

### Built-in Functions

```yaml
# UUIDs
"{{ $uuid }}"                    # UUID v4 (alias for $uuid_v4)
"{{ $uuid_v4 }}"                 # random UUID v4
"{{ $uuid_v7 }}"                 # time-ordered UUID v7 (Unix-ms prefix)

# One id for the whole run of the file, the same in every step
"{{ $run_id }}"                  # 12 hex digits

# Random primitives
"{{ $random_hex(8) }}"           # 8-char hex string
"{{ $random_int(1, 100) }}"      # random integer in range

# Wall-clock
"{{ $timestamp }}"               # unix timestamp
"{{ $now_iso }}"                 # ISO 8601 datetime

# Faker (EN locale)
"{{ $email }}"                   # random email
"{{ $first_name }}" "{{ $last_name }}" "{{ $name }}" "{{ $username }}"
"{{ $phone }}"                   # random phone number
"{{ $word }}" "{{ $words(3) }}" "{{ $sentence }}" "{{ $slug }}"
"{{ $alpha(8) }}"                # n lowercase letters
"{{ $alnum(8) }}"                # n lowercase alphanumerics
"{{ $choice(red, green, blue) }}"
"{{ $bool }}"                    # "true" or "false"
"{{ $ipv4 }}" "{{ $ipv6 }}"
```

**Typos are caught early.** `tarn validate` and `tarn run` reject a call no built-in answers, before any request is sent, and suggest the nearest name (``unknown built-in function `$uuidd`; did you mean `$uuid`?``). Wrong arguments (`$random_int(5)`) are reported with the expected signature. Editors show the same error at the call.

**Reproducible runs.** Set `TARN_FAKER_SEED=<u64>` (or `faker.seed: <u64>` in `tarn.config.yaml`) to freeze every RNG-backed built-in for the process. Wall-clock values (`$timestamp`, `$now_iso`, the timestamp prefix of `$uuid_v7`) stay real-time, and `$run_id` differs on every run.

### Literal `{{`

A quoted string inside `{{ }}` is that text, so `{{ '{{' }}` writes a literal `{{`:

```yaml
body:
  template: "Hello {{ '{{' }} user.name }}!"   # sends "Hello {{ user.name }}!"
assert:
  body:
    "$.template": "Hello {{ '{{' }} user.name }}!"
```

Inside a double-quoted YAML string, quote with `'`. A lone `}}` needs no escape. Text a template produced is never interpolated again: a captured value or env var that contains `{{ … }}` is sent and compared as it is.

### UUID Version Assertions

```yaml
body:
  "$.id":        { is_uuid: true }    # any UUID version
  "$.legacy_id": { is_uuid_v4: true } # must be random v4
  "$.event_id":  { is_uuid_v7: true } # must be time-ordered v7
```

## Cookies

Tarn automatically captures `Set-Cookie` headers and sends stored cookies on subsequent requests. This is enabled by default.

```yaml
name: Auth flow
steps:
  - name: Login
    request:
      method: POST
      url: "{{ env.base_url }}/auth/login"
      body:
        email: "admin@test.com"
        password: "secret"
    # Set-Cookie from response is automatically stored
    assert:
      status: 200

  - name: Access protected resource
    request:
      method: GET
      url: "{{ env.base_url }}/profile"
    # Cookie header is automatically sent
    assert:
      status: 200
```

Disable automatic cookies per file:

```yaml
cookies: "off"
```

Or reset the default jar between named tests in a file so IDE subset runs and flaky suites never see session state from a prior test. Setup and teardown still share the file-level jar. Named jars (multi-user scenarios) are untouched.

```yaml
cookies: "per-test"
```

The `--cookie-jar-per-test` CLI flag forces per-test isolation regardless of the file's declared mode (except when the file sets `cookies: "off"`, which always wins).

### Step-Level Cookie Control

Use `cookies: false` on a step to bypass the cookie jar entirely. No cookies are sent and no `Set-Cookie` headers are captured:

```yaml
steps:
  - name: Login
    request:
      method: POST
      url: "{{ env.base_url }}/auth/login"
      body:
        email: "admin@test.com"
        password: "secret"
    assert:
      status: 200

  - name: Test unauthenticated access
    cookies: false
    request:
      method: GET
      url: "{{ env.base_url }}/profile"
    assert:
      status: 401
```

### Named Cookie Jars

For multi-user scenarios, use named jars to maintain separate cookie sessions:

```yaml
steps:
  - name: Login as admin
    cookies: "admin"
    request:
      method: POST
      url: "{{ env.base_url }}/auth/login"
      body:
        email: "admin@test.com"
        password: "secret"

  - name: Login as viewer
    cookies: "viewer"
    request:
      method: POST
      url: "{{ env.base_url }}/auth/login"
      body:
        email: "viewer@test.com"
        password: "secret"

  - name: Admin can manage users
    cookies: "admin"
    request:
      method: GET
      url: "{{ env.base_url }}/admin/users"
    assert:
      status: 200

  - name: Viewer cannot manage users
    cookies: "viewer"
    request:
      method: GET
      url: "{{ env.base_url }}/admin/users"
    assert:
      status: 403
```

Each named jar is independent &mdash; cookies captured in `"admin"` are never sent with `"viewer"` requests. Steps without a `cookies:` field (or with `cookies: true`) use the default jar.

### Persist Cookie Jars

Use `tarn run --cookie-jar .tarn-cookies.json` to preload jars from disk and write back the updated state after the run. The file stores named jars too, so multi-user sessions can survive across runs.

`--cookie-jar` currently works only with sequential execution. Combine it with `--parallel` only after jar sharing becomes deterministic.

### CSRF Protection

When the cookie jar sends cookies automatically, frameworks with CSRF protection (e.g., Better Auth) may reject requests that lack an `Origin` header. Add it to `defaults` to fix:

```yaml
defaults:
  headers:
    Content-Type: "application/json"
    Origin: "http://localhost:3000"
```

If your app derives the expected origin from the request URL, set `Origin` to match `env.base_url`:

```yaml
defaults:
  headers:
    Origin: "{{ env.base_url }}"
```

## Auth

Tarn supports first-class `bearer`, `basic`, `api_key` and `oauth2` auth helpers, while keeping explicit headers as the escape hatch:

```yaml
request:
  auth:
    bearer: "{{ env.token }}"
```

Basic auth:

```yaml
request:
  auth:
    basic:
      username: "{{ env.username }}"
      password: "{{ env.password }}"
```

API key, in a header or a query parameter (name exactly one):

```yaml
request:
  auth:
    api_key:
      header: X-API-Key            # or: query: api_key
      value: "{{ env.api_key }}"
```

The key is masked in every report, in the header or in the URL, whatever the redaction settings.

OAuth2, where Tarn gets the token itself:

```yaml
defaults:
  auth:
    oauth2:
      token_url: "https://auth.example.com/oauth/token"
      client_id: "{{ env.client_id }}"
      client_secret: "{{ env.client_secret }}"
      scope: "users:read users:write"
```

- `grant_type` is `client_credentials` unless you set `password` (with `username` and `password`), `refresh_token` (with `refresh_token`) or the URN of an extension grant. `audience` and any other form fields under `params:` are sent along.
- The client goes in an `Authorization: Basic` header, or in the form with `client_auth: body`.
- One token serves all steps and files of a run that use the same credentials. Tarn renews it shortly before it expires. Its request is not part of the step's `duration`.
- The token and the secrets are masked in every report. `--dry-run` asks for no token.
- When the endpoint refuses, the step fails with `failure_category: auth_failed` and the endpoint's error; when it cannot be reached, with `connection_error`.

You can also set `defaults.auth` (in the file or in `tarn.config.yaml`) once. A step that sets the credentials itself keeps them: an `Authorization` header for `bearer` / `basic` / `oauth2`, the API key's header or `query:` parameter for `api_key`.

## Form URL-Encoding

Send `application/x-www-form-urlencoded` payloads with `form:`:

```yaml
steps:
  - name: Login form
    request:
      method: POST
      url: "{{ env.base_url }}/auth/login"
      form:
        email: "user@example.com"
        password: "{{ env.password }}"
    assert:
      status: 200
```

Tarn URL-encodes the fields and auto-sets `Content-Type: application/x-www-form-urlencoded` unless you override it explicitly.

> Note: `form` cannot be combined with `body`, `graphql`, or `multipart` on the same step.

## Multipart / File Upload

Send multipart form data for file uploads using the `multipart:` field:

```yaml
steps:
  - name: Upload photo
    request:
      method: POST
      url: "{{ env.base_url }}/api/photos"
      headers:
        Authorization: "Bearer {{ capture.token }}"
      multipart:
        fields:
          - name: "albumId"
            value: "{{ capture.album_id }}"
          - name: "title"
            value: "Upload {{ $random_hex(8) }}"
          - name: "description"
            value: "A test upload"
        files:
          - name: "photo"
            path: "{{ env.fixtures }}/test.jpg"
            content_type: "image/jpeg"
          - name: "thumbnail"
            path: "./fixtures/thumb.png"
            filename: "custom-name.png"
    assert:
      status: 201
```

Every string in `multipart` — field names and values, plus each file's `path`, `filename`, and `content_type` — is interpolated exactly like a JSON `body`. `{{ env.* }}`, `{{ capture.* }}`, and builtins such as `{{ $random_hex(8) }}` all resolve before the request is sent, so multipart fields can chain captured IDs and randomized values for test isolation. (Capture values are coerced to strings, since multipart fields are inherently textual.)

> Note: `multipart` cannot be combined with `body`, `form`, or `graphql` on the same step.

## Includes

Reuse shared step sequences across test files with `include:` directives:

```yaml
name: User tests
setup:
  - include: ./shared/auth-setup.tarn.yaml
steps:
  - name: Get users
    request:
      method: GET
      url: "{{ env.base_url }}/users"
    assert:
      status: 200
```

The included file's `setup` and `steps` are inlined at the include point. Includes work in `setup`, `teardown`, `after_each`, `steps`, `tests.*.steps`, `tests.*.teardown` and a step's `defer`. Circular includes are detected and rejected.

Includes also support lightweight parametrization and deep overrides for reusable step packs:

```yaml
steps:
  - include: ./shared/user-pack.tarn.yaml
    with:
      tenant: "acme"
      user_id: 42
    override:
      request:
        headers:
          X-Tenant: "acme"
```

Inside the included file, use `{{ params.tenant }}` and `{{ params.user_id }}` placeholders.

## GraphQL

Native GraphQL support with the `graphql:` block. Automatically sets `Content-Type: application/json` and constructs the standard GraphQL JSON body.

```yaml
steps:
  - name: Get user
    request:
      method: POST
      url: "{{ env.base_url }}/graphql"
      graphql:
        query: |
          query GetUser($id: ID!) {
            user(id: $id) {
              id
              name
              email
            }
          }
        variables:
          id: "{{ capture.user_id }}"
        operation_name: "GetUser"
    assert:
      status: 200
      body:
        "$.data.user.name": "Alice"
        "$.errors": { exists: false }
```

## Polling

Re-execute a step until a condition is met. Useful for async workflows where you need to wait for a state change.

```yaml
steps:
  - name: Create export
    request:
      method: POST
      url: "{{ env.base_url }}/exports"
    capture:
      export_id: "$.id"
    assert:
      status: 202

  - name: Wait for completion
    request:
      method: GET
      url: "{{ env.base_url }}/exports/{{ capture.export_id }}"
    poll:
      until:
        body:
          "$.status": "completed"
      fail_when:
        body:
          "$.status": "failed"
      interval: "2s"
      max_attempts: 15
    assert:
      status: 200
      body:
        "$.status": "completed"
```

`poll.until` uses the same assertion syntax. The step re-executes every `interval` until the `until` condition passes or a bound is reached: `max_attempts`, or `timeout`, the longest the polling may take in all (`timeout: 30s`: no attempt starts once waiting for it would pass 30 seconds). Set either or both. A poll that runs out reports how many attempts it made, how long they took and the last response.

`poll.fail_when` is optional and also uses the assertion syntax. It names the state from which `until` cannot be reached any more: as soon as a response passes all of its assertions, polling stops and the step fails (`failure_category: assertion_failed`), instead of waiting for the bound. For several such states use `"$.status": { matches: "^(failed|cancelled)$" }`. It is checked before `until`, so a response that meets both fails the step.

## Lua Scripting

For logic that goes beyond declarative assertions, use inline Lua scripts. Scripts run after the HTTP response is received and have access to `response` and `captures`.

```yaml
steps:
  - name: Validate complex logic
    request:
      method: GET
      url: "{{ env.base_url }}/users"
    script: |
      -- Access response
      assert(response.status == 200, "Expected 200")

      -- Work with the response body (Lua table)
      local users = response.body.users
      assert(#users > 0, "Expected at least one user")

      -- Cross-field validation
      for _, user in ipairs(users) do
        assert(user.email:find("@"), "Invalid email for " .. user.name)
      end

      -- Set captures for subsequent steps
      captures.first_user_id = users[1].id
    assert:
      status: 200
```

**Available in Lua:**
- `response.status` &mdash; HTTP status code
- `response.headers` &mdash; response headers table
- `response.body` &mdash; response body as Lua table (auto-parsed from JSON)
- `captures` &mdash; read/write captures table
- `assert(condition, message)` &mdash; assertion (collected, not thrown)
- `json.decode(string)` &mdash; parse a JSON string into a Lua table
- `json.encode(value)` &mdash; serialize a Lua value to a JSON string

## Shell Command Steps

Some test suites need to prep, stamp, or transform fixture files before running HTTP tests &mdash; for example, generating XML fixtures from a template or bumping a `<ClassLibrary version>` to a per-run unique value. A `command:` step runs an arbitrary shell command via `sh -c` (Unix) or `cmd /C` (Windows), with captured outputs feeding `{{ capture.x }}` like any HTTP step. Each step is either `request:` (HTTP) or `command:` (shell), never both.

```yaml
setup:
  - name: Bump fixture version
    command:
      run: "python3 bin/bump-version.py --version {{ $timestamp }}"
      pass_env: [PATH, PYTHON]
      workdir: "scripts/fixtures"
      capture:
        bumped_version:
          stdout_regex: "version=([^\\s]+)"
        exit_status:
          exit_code: true
```

### Security: inert by default

Shell commands inside a `.tarn.yaml` could otherwise be a supply-chain attack vector &mdash; a malicious test file could exfiltrate secrets from the environment if cloning and running a freshly checked-out project executed shell automatically. Tarn refuses to spawn `command:` children unless one of these is set:

- CLI flag: `tarn run --allow-exec` (preferred for ad-hoc runs, CI, and reruns)
- Project config: `allow_exec: true` in `tarn.config.yaml` (for trusted, project-owned repos)
- MCP: pass `"allow_exec": true` in the `tarn_run` / `tarn_run_agent` / `tarn_rerun_failed` tool params

Without an opt-in, every `command:` step is recorded with `failure_category: skipped_by_policy` and `passed: true`. The child process is never spawned. A freshly cloned repo therefore never executes shell on a default `tarn run`.

### Working directory, timeout and quoting

- The command runs in the **project root** &mdash; the nearest directory above the test file with `tarn.config.yaml` or `tarn.env.yaml` (the test file's directory when there is none). A relative `workdir:` resolves from that root.
- A step-level `timeout:` (milliseconds) limits the command. When it runs longer, Tarn kills it together with every process it started and the step fails with `failure_category: command_failed`. Without `timeout:` the command may run indefinitely; `defaults.timeout` is an HTTP budget and does not apply to `command:` steps.
- Templates are substituted into `run:` **as plain text, before the shell parses it** &mdash; Tarn does not quote them. A value containing spaces, quotes, `;`, `$(...)` or a newline changes the command. Keep untrusted values (response captures, anything from the API) out of `run:`, or wrap them in single quotes when you know they cannot contain `'`.

```yaml
- name: Seed fixtures
  timeout: 60000
  command:
    run: "./bin/seed --tenant '{{ env.tenant }}'"
    workdir: "scripts"
```

### Env scrubbing &mdash; `pass_env`

The child process gets a tiny baseline env: `PATH`, `HOME` (`USERPROFILE` on Windows), and `TMPDIR` / `TEMP` / `TMP`. **Tarn's own `{{ env.x }}` chain is never implicitly forwarded** &mdash; secrets in `tarn.env.local.yaml` stay scoped to template interpolation. To forward an additional parent-process variable to the child:

```yaml
command:
  run: "deploy --token $API_TOKEN"
  pass_env: [API_TOKEN]
```

If you need a Tarn env variable in the shell, either interpolate it into `command.run` directly (`run: "TOKEN={{ env.api_token }} deploy"`) or list the corresponding parent-process variable in `pass_env`.

### Captures from commands

Each entry under `command.capture:` must use exactly one of:

- `stdout_regex: "PATTERN"` &mdash; capture group 1 (full match if no group). A miss fails the step under `failure_category: command_failed` unless `optional: true`.
- `exit_code: true` &mdash; capture the literal exit code as an integer.

`assert:` and `poll:` are HTTP-only and rejected at parse time on `command:` steps.

### Failure surfaces

- **`failure_category: skipped_by_policy`** &mdash; benign skip; the run did not opt in. Step `passed: true`, exit code unaffected.
- **`failure_category: command_failed`** &mdash; non-zero exit, signal kill (Unix), or a non-optional `stdout_regex` that did not match. Step `passed: false`, the run exits with 1.

## CLI Reference

```
tarn run [PATH...] [OPTIONS]        Run test files
tarn bench <PATH...> [OPTIONS]      Benchmark steps or whole scenarios
tarn validate [PATH...] [--format] [--env NAME] [--var K=V]   Validate without running
tarn lint [PATH...]                 Flag brittle test patterns
tarn fmt [PATH...] [--check]        Normalize Tarn YAML
tarn list [PATH...]                 List all tests
tarn env [--format json]            List the project's named environments
tarn init                           Scaffold a new project (--base-url URL, or --demo)
tarn scaffold --from-openapi SPEC --out DIR   One test file per OpenAPI operation (--op-id ID for one)
tarn scaffold --from-curl FILE | --method M --url URL | --from-recorded PATH   One skeleton from a curl command, a request, or a recorded fixture
tarn import-hurl <PATH> [--force]   Convert common-case Hurl files to Tarn
tarn impact [--diff] [--files F] [--endpoints E] [--openapi-ops OPS]   Which tests a change most likely affects

# A finished run, from .tarn/runs/ (RUN: an id, or last / prev; the latest by default)
tarn runs [--limit N]               List archived runs, newest first
tarn coverage [--run RUN] [--fail-under PERCENT]   OpenAPI operations and responses the run reached
tarn failures [--run RUN]           Failures grouped by root cause, cascades collapsed
tarn inspect [RUN] [FILE[::TEST[::STEP]]]   One run, file, test or step in full
tarn report [--run RUN]             One-screen verdict
tarn rerun --failed [--run RUN]     Rerun only the failing tests
tarn diff <RUN_A> <RUN_B>           New / fixed / persistent failures between two runs
tarn pack-context --failed [--max-chars N]   A remediation bundle for an agent
tarn summary <PATH|->               Re-render a prior JSON report (llm/compact)

tarn update                         Update to the latest version
tarn update --check                 Check for updates without installing
tarn completions <SHELL>            Generate shell completions
```

Every command takes `-C <DIR>` to run as if started in `DIR` (`tarn -C services/api run`).

`PATH...` is any mix of test files, directories (searched recursively for `*.tarn.yaml` and `*.tarn.yml`) and glob patterns; quoted globs such as `'tests/**/*.tarn.yaml'` are expanded by Tarn, so they work on Windows too. Without a path, commands use the project's `test_dir`.

### `tarn run` Options

| Flag | Description |
|------|-------------|
| `--format <FORMAT>` | Repeatable. Supports `human`, `json`, `junit`, `tap`, `html`, `curl`, `curl-all`, `compact`, `llm`, or `FORMAT=PATH`. When omitted, tarn picks `human` on a TTY and `llm` when stdout is piped. `html` without a path opens the report in the browser on a terminal and prints it when stdout is piped. |
| `--json-mode <MODE>` | For JSON outputs: `verbose` (default) or `compact` |
| `--tag <TAGS>` | Filter by tag (comma-separated, AND logic); `!tag` excludes, e.g. `--tag smoke,!slow` |
| `--exclude-tag <TAGS>` | Skip tests with any of these tags (comma-separated) |
| `--select <FILE[::TEST[::STEP]]>` | Narrow execution to specific files, tests, or steps (repeatable; ANDs with `--tag`) |
| `--test-filter <NAME>` / `--step-filter <INDEX\|NAME>` | Same as `--select` applied to every discovered file; cannot be combined with `--select` |
| `--forbid-only` | Exit 2 before running when any test is marked `only: true` (see [Skipping and focusing tests](#skipping-and-focusing-tests)). Meant for CI. |
| `--pass-with-no-tests` | Exit 0 when the filters above match no test. By default such a run fails with exit code 2, so a typo in a filter cannot turn CI green. Files the filters exclude are not run (not even their `setup:`) and are left out of the report. |
| `--var <KEY=VALUE>` | Override env variables (repeatable) |
| `--env <NAME>` | Load `tarn.env.{name}.yaml` |
| `-v, --verbose` | Print full request/response for every step in the streaming progress |
| `--verbose-responses` | Include response body, headers, and captures in the report for every step (not just failed ones). Applies to `json`, `html`, `compact`, and `llm`. |
| `--max-body <BYTES>` | Cap the response body size embedded when `--verbose-responses` or step-level `debug: true` is active (default 8192). Larger bodies are truncated with a `"...<truncated: N bytes>"` marker. |
| `-q, --quiet` | Print only failures and the summary: `--only-failed --no-progress`, without the discovery summary and the `run id:` / `run artifacts:` lines on stderr. The run is still recorded under `.tarn/`. |
| `--only-failed` | Show only failed tests and steps (summary counts stay accurate). `--only-fails` is accepted as an alias. |
| `--no-progress` | Disable streaming progress output; print the final report in one batch |
| `--ndjson` | Stream machine-readable NDJSON events to stdout (for editor integrations, MCP, structured CI) |
| `--dry-run` | Print each interpolated request (method, URL, headers, body; secrets redacted) without sending anything. `delay:` and polling are skipped, `{{ capture.* }}` stays as a placeholder (captures need real responses), and a missing env key still fails the step. |
| `-w, --watch` | Re-run on file changes: a changed test file, or a file it reads (`include:`, `body_file:`, multipart uploads, bench data, the file of `cases:`, the OpenAPI document), reruns that file; a new test file runs; `tarn.env*.yaml` or `tarn.config.yaml` reruns everything |
| `--parallel` | Run test files in parallel (see [Parallel Execution](#parallel-execution)) |
| `-j, --jobs <N>` | Number of parallel workers (default: CPU count); implies `--parallel` |
| `--no-parallel-warning` | Suppress the `--parallel` isolation warning (use in CI after the suite is audited) |
| `--fail-fast-within-test` | Stop each test at its first failing step; the rest are reported with `failure_category: skipped_due_to_fail_fast`. Teardown steps, the file's and each test's, all still run. Same as `fail_fast_within_test: true` in `tarn.config.yaml`. |
| `--bail` | Stop the run after the first file that fails; files not started yet are not run, and stderr says how many. |
| `--timeout <DURATION>` | Request timeout (`500ms`, `5s`, `1m`) for steps that do not set their own `timeout:`; overrides the project's `timeout` and the file's `defaults.timeout`. |
| `-H, --header <'NAME: VALUE'>` | Send a header with every request (repeatable). Replaces the same header from `defaults:` (case-insensitive); a step's own header still wins. |
| `--compressed` | Ask for compressed responses and decode them (see [Compressed responses](#compressed-responses)) |

### Examples

```bash
tarn run                                        # all tests
tarn run tests/auth.tarn.yaml                   # specific file
tarn run --tag smoke                            # filter by tag
tarn run --tag smoke --exclude-tag slow         # smoke tests, minus the slow ones
tarn run -H "Authorization: Bearer $TOKEN"      # one header on every request
tarn run --timeout 2s --bail -q                 # fast CI gate: stop at the first broken file
tarn run --env staging                          # staging env
tarn run --var base_url=http://localhost:8080    # override var
tarn run --format json                          # JSON for LLM/CI
tarn run --format json --json-mode compact     # smaller JSON for automation loops
tarn run --format html                          # HTML dashboard
tarn run --format curl                          # failed requests as curl
tarn run --format curl-all=reports/replay.sh    # full suite replay script
tarn run --format human --format json=reports/run.json --format junit=reports/junit.xml
tarn run --format human,json=reports/run.json   # comma-separated also works
tarn run --watch                                # re-run on changes
tarn run --parallel --jobs 4                    # parallel execution
tarn run -v                                     # verbose
tarn run --dry-run                              # preview only
tarn run --only-failed                          # hide passing tests, show failures only
tarn run --no-progress                          # disable streaming, batch dump at end
tarn run --only-failed --format json            # CI-friendly: only failed items in JSON
tarn run --select tests/users.tarn.yaml::login   # run just the "login" test in one file
tarn run --select tests/users.tarn.yaml::login::2   # run just step index 2 of login
tarn run --select "a.tarn.yaml::login" --select "b.tarn.yaml::checkout"  # union across files
tarn fmt tests/                                  # rewrite a directory in place
tarn fmt tests/auth.tarn.yaml --check            # CI-style formatting check
```

`tarn fmt` puts fields in canonical order, resolves aliases (`redact:` → `redaction:`), and writes the style this README's examples use: strings unquoted unless YAML needs quotes (templates such as `"{{ env.base_url }}"` and JSONPath such as `"$.id"` are always quoted), multi-line strings as `|` blocks, list items indented under their key, short lists inline (`tags: [smoke, auth]`), short JSONPath assertions inline (`"$.id": { type: string }`), and a blank line between sections, tests and steps. A file keeps its line endings: CRLF stays CRLF.

`tarn fmt` skips files that contain comments (with a note on stderr) instead of rewriting them without the comments. The `# yaml-language-server: $schema=...` directive is not counted and stays at the top.

### LLM-friendly output (`--format llm`)

`--format llm` emits a grep-friendly summary line followed by only the
failed steps, each expanded with request, response, and the assertion
that failed (`assert:   status: expected 200, got 500`; for a step that
never got to compare, the cause: `assert:   runtime: HTTP error:
Connection refused ...`). It strips ANSI colors automatically when stdout
is piped and omits boxed/colored headers entirely.

```bash
tarn run tests/                    # emits llm format when piped (auto-selected)
tarn run tests/ --format llm       # force llm format explicitly
tarn summary .tarn/last-run.json   # re-summarize a prior run as llm
```

`tarn summary` reads a prior JSON report (`.tarn/last-run.json` is
written after every run, or whatever you produced with `tarn run
--format json`) and re-renders it as the llm format without re-running
the tests. Use `-` to stream from stdin:

```bash
tarn run tests/ --format json > run.json
tarn summary run.json              # render run.json as llm
cat run.json | tarn summary -      # same, piped
tarn summary run.json --format compact  # render as compact instead
```

The sibling `--format compact` format is a shorter human-ish variant
for quick console scanning — one line per file, inline expansion of
failed tests, and a trailing `HTTP 500: 3 | JSONPath mismatch: 18`
tally of failure categories. Both formats strip colors in non-TTY
output.

### Structured Validation (`tarn validate --format json`)

`tarn validate --format json` emits a machine-readable report so editors and CI can surface parse errors inline. The schema:

```json
{
  "files": [
    {
      "file": "tests/users.tarn.yaml",
      "valid": false,
      "errors": [
        { "code": "tarn_validation", "message": "Unknown field 'methd' at root.steps[0].request. Did you mean 'method'?", "line": 5, "column": 7 },
        { "code": "tarn_validation", "message": "unknown built-in function `$uuidd`; did you mean `$uuid`? at root.steps[0].request.url", "line": 6, "column": 22 }
      ],
      "warnings": []
    }
  ]
}
```

- Every problem of a file is reported in one run, ordered by position. Problems are found in stages (YAML syntax, includes, unknown fields and shape, value types, semantic checks); a later stage runs only when the earlier ones found nothing, so it never reports noise caused by an earlier mistake. Alongside them, whenever the YAML parses: misspelled built-in calls, `{{ capture.x }}` that no step the reference can see sets (setup captures are visible everywhere; each test, the flat `steps` and the file's teardown add only their own, a test's teardown also sees its test's, a `defer:` what its step sees, and `after_each` what any test sets; captures a `script:` assigns count, and `if:` / `unless:` may name an unset capture), and invalid JSONPath or regex in assertions and captures.
- A `{{ env.x }}` that the file's resolved environment does not define is a warning with code `undefined_env`: validation often runs without the secrets a run gets. `tarn validate` takes `--env` and `--var` like `tarn run` to check against the same environment.
- `line` and `column` (1-based) point at the offending key or value. A problem in a step that comes from an `include:`, or after one in the same list, points at that step list. `line`/`column` are absent only when no node can be named: an unreadable file or an include that cannot be resolved.
- `code` is `yaml_syntax`, `tarn_parse` or `tarn_validation`; `warnings` holds brittle-pattern findings for files that load.
- Exit code is `0` when every file is valid, `2` otherwise. The human format prints one `file:line:column: message` line per problem.

### Environment Discovery (`tarn env --format json`)

`tarn env --format json` (or `--json`) prints the project's named environments in a stable schema so editors can populate pickers and previews:

```json
{
  "project_root": "/path/to/project",
  "default_env_file": "tarn.env.yaml",
  "environments": [
    {
      "name": "staging",
      "source_file": "tarn.env.staging.yaml",
      "vars": {
        "base_url": "https://staging.example.com",
        "api_token": "***"
      }
    }
  ]
}
```

Inline `vars` from `tarn.config.yaml` are redacted when the key matches `redaction.env` (case-insensitive), so `tarn env --format json` never prints literal secrets. Environments are sorted alphabetically by name.

### Parallel Execution

`tarn run --parallel` dispatches test files across multiple rayon workers. The parallelism unit is the **file**: all setup, teardown, captures, and cookie jars stay file-scoped, but files may execute concurrently. That's unsafe when tests share mutable state (DB rows, singletons, filesystem fixtures, rate-limited upstreams). Tarn ships three isolation primitives to close the gap:

- **`serial_only: true`** on a `TestFile` (top-level) or on an individual named test under `tests:` pins the file onto a single worker that runs sequentially after every parallel bucket completes. A single `serial_only` test escalates its whole file to the serial bucket so per-file isolation (setup/teardown, cookie jars) stays intact.
- **`group: "postgres"`** on a `TestFile` buckets files by resource name. Files sharing a group run on the same worker (serialized within the group), while different groups run in parallel. Use this to serialize "all the postgres tests" without giving up concurrency across unrelated resources.
- **`parallel_opt_in: true`** in `tarn.config.yaml` silences the startup warning once the suite has been audited. While this flag is absent (or set to `false`), running `tarn run --parallel` emits a one-line stderr warning: `warning: --parallel enabled without parallel_opt_in: true in tarn.config.yaml. Tests without serial_only may share state.` Pass `--no-parallel-warning` on the CLI to suppress it for one-off CI runs.

```yaml
# tarn.config.yaml
parallel: true
parallel_opt_in: true  # opts in once the suite has been audited

# any .tarn.yaml that shares DB state
name: Users CRUD
serial_only: true

# or bucket by resource so postgres tests serialize while S3 tests run in parallel
name: Postgres integration
group: postgres
```

### Streaming Progress

By default `tarn run` streams per-test output as each test finishes instead of dumping everything at the end. The behaviour adapts to how stdout is used:

- **Sequential (default)** &mdash; each test is printed the moment it completes. You see progress live as the suite runs.
- **Parallel (`--parallel`)** &mdash; each file is printed atomically when it completes, so output from concurrently running files never interleaves.
- **Stdout is `human`** &mdash; streaming writes directly to stdout and the final emit prints only the summary line (no duplication).
- **Stdout is a structured format** (`json`, `junit`, `tap`, `html`, `curl`) &mdash; progress streams to stderr so stdout stays pure and parseable.

Pass `--no-progress` to disable streaming entirely and restore the old "batch at end" behaviour (useful for CI logs that already capture per-line timestamps).

### NDJSON Streaming (`--ndjson`)

`tarn run --ndjson` streams machine-readable events to stdout, one JSON object per line. Designed for editor integrations (live Test Explorer updates), MCP clients, and CI pipelines that want structured progress without post-processing the final report.

Event types, in order:

- `file_started` &mdash; a test file has begun running
- `step_started` &mdash; a step is about to run (`phase`, `test`, `step`, `step_index`, and `progress` for test steps), so a hung step is visible while it hangs
- `step_finished` &mdash; one step finished, right after it ran (with `phase: "setup" | "test" | "test_teardown" | "teardown"`; a test's own teardown, deferred and `after_each` steps carry its name in `test`). On failure, also carries `failure_category`, `error_code`, and `assertion_failures[]`; a passing step that was skipped on purpose (`if:`, `skip:` / `only:`, no `--allow-exec`) carries its `failure_category`
- `test_finished` &mdash; a named test finished, with per-step counts
- `file_finished` &mdash; a file finished, with its own summary
- `done` &mdash; emitted once at the very end, carrying the aggregated summary for the whole run, plus `run_id` and `report`: the absolute path of the report archived under the project's `.tarn/runs/<run_id>/report.json` (absent under `--no-last-run-json`). The report is written after `done`; read it once the process has exited

`--ndjson` composes with file-bound `--format` targets, so you can stream live progress **and** write a final report at the same time:

```bash
# Stream NDJSON to stdout, final JSON report to disk
tarn run --ndjson --format json=reports/run.json | jq '.event'

# Pure NDJSON (default human output is silently dropped on stdout)
tarn run --ndjson
```

`--ndjson` collides with any other structured format writing to stdout (e.g. `--format json`). Route the other format to a file, or pick one of the two streams.

In parallel mode (`--parallel`), each file's event stream is emitted atomically on `file_finished` so events from concurrently running files never interleave.

`--only-failed` works with both streaming and batch modes: passing tests and steps are omitted everywhere, but the final summary still reports total passed/failed counts.

### Exit Codes

| Code | Meaning |
|------|---------|
| `0` | All tests passed |
| `1` | One or more tests failed (assertions, captures, unmet `poll:` conditions, `script:` and `command:` failures, a refused OAuth2 token), or `tarn coverage --fail-under` was not met |
| `2` | Configuration/parse error |
| `3` | A request got no response (connection refused, DNS, TLS, request timeout, too many redirects) |
| `130` | The run was interrupted (SIGINT / SIGTERM, Ctrl-C) |

**Interrupting a run.** The first SIGINT or SIGTERM (Ctrl-C) stops a run gracefully: the step in flight finishes, every setup or test step not yet started is reported with `failure_category: skipped_due_to_interrupt` (`error_code: interrupted`), a test already started still runs its `teardown:` (one not started does not), and each file's `teardown:` runs unless the interrupt came before the file started. The report is written as usual, and the exit code is `130`. A second interrupt stops at once. Under `--watch`, Ctrl-C stops watching at once.

## Output Formats

You can emit multiple formats in one run. Keep at most one bare non-HTML format for stdout and send the rest to files:

```bash
tarn run \
  --format human \
  --format json=reports/run.json \
  --format junit=reports/junit.xml \
  --format html=reports/run.html \
  --format curl=reports/failures.sh \
  --format curl-all=reports/replay.sh
```

### JSON (`--format json`)

Structured JSON with versioned schema. Key design:
- `schema_version: 1` for forward compatibility
- Full request/response included **only for failed steps**
- `failure_category` on failures: `assertion_failed`, `response_shape_mismatch`, `connection_error`, `timeout`, `parse_error`, `capture_error`, `unresolved_template`, `skipped_due_to_failed_capture`, `skipped_due_to_fail_fast`, `skipped_due_to_interrupt`, `command_failed`, `auth_failed`
- Stable `error_code` and `remediation_hints` are included on failed steps for automation-friendly diagnostics
- `response_status` and `response_summary` on all executed steps (passed and failed) &mdash; AI agents can see what a passed step returned
- `openapi` on steps of a file with an OpenAPI document: the operation the request belongs to, and whether it is documented
- `captures_set` on steps listing which capture variables were set; `captures` map on test groups showing all resolved values
- `--json-mode compact` keeps the same top-level schema but drops passed assertion details and truncates response bodies to ~200 chars
- Sensitive headers are redacted by default: `authorization`, `proxy-authorization`, `cookie`, `set-cookie`, `x-api-key`, `ocp-apim-subscription-key` and every `*-token`. Top-level `redaction:` replaces the list for a file; `--redact-header` adds to it. `*` in a name stands for any characters
- `request` is present for failed executed steps; `response` is omitted for connection/setup failures where no response exists

Schema files:
- test files: `schemas/v1/testfile.json`
- JSON report output: `schemas/v1/report.json`

```json
{
  "schema_version": 1,
  "summary": { "status": "FAILED", "steps": { "total": 5, "passed": 4, "failed": 1 } },
  "files": [{
    "tests": [{
      "captures": { "user_id": "usr_123", "token": "abc" },
      "steps": [{
        "name": "Create user",
        "status": "PASSED",
        "response_status": 201,
        "response_summary": "201 Created: Object{3 keys}",
        "captures_set": ["user_id"]
      }, {
        "name": "Update user",
        "status": "FAILED",
        "response_status": 400,
        "response_summary": "400 Bad Request: name required",
        "failure_category": "assertion_failed",
        "error_code": "assertion_mismatch",
        "remediation_hints": ["..."],
        "assertions": {
          "failures": [{ "assertion": "status", "expected": "201", "actual": "400", "message": "..." }]
        },
        "request": { "method": "POST", "url": "..." },
        "response": { "status": 400, "body": { "error": "name required" } }
      }]
    }]
  }]
}
```

### Curl (`--format curl`, `--format curl-all`)

`curl` exports only failed executed requests. `curl-all` exports every executed request in run order, including setup and teardown.

```bash
tarn run --format human --format curl=reports/failures.sh
tarn run --format curl-all=reports/replay.sh
```

Also supports: **Human** (colored terminal), **JUnit XML**, **TAP**, **HTML** (self-contained dashboard).

Example:

```yaml
redaction:
  headers:
    - authorization
    - "x-session-*"
  env:
    - api_token
  captures:
    - session_token
  replacement: "[redacted]"
```

## Performance Testing

Reuses your existing test files for benchmarking.

```bash
tarn bench tests/health.tarn.yaml -n 1000 -c 50                    # one step
tarn bench tests/users.tarn.yaml --test crud --step "List users"   # pick it by name
tarn bench tests/ --all --duration 30s                             # every step, one after another
tarn bench tests/shop.tarn.yaml --scenario checkout -c 20          # a whole test per virtual user
tarn bench tests/health.tarn.yaml --rate 50/s --duration 5m        # a fixed request rate
tarn bench tests/health.tarn.yaml --stages 50/s:1m,200/s:1m        # how much it can take
tarn bench tests/health.tarn.yaml --fail-above-p95-ms 80 --fail-above-error-rate 1
```

```
 TARN BENCH GET http://localhost:3000/users — 200 requests, 5 concurrent

  Requests:      200 total, 200 ok, 0 failed (0.0%)
  Warm-up:       10 requests in 1ms, 0 failed (not measured)
  Duration:      6ms
  Throughput:    29579.4 req/s

  Latency:
    min        0.086ms
    p50        0.121ms
    p90        0.152ms
    p95        0.169ms
    p99        0.184ms
    max        0.214ms
    stdev      0.022ms
```

How a bench run works:

- The file's `setup:` runs once first, so the benchmarked step can use its captures (an auth token, a created fixture id). `teardown:` runs once at the end; its failures are reported but do not change the numbers.
- `--step` takes a 0-based index or an exact step name. `--test` picks a named test; without it the file's flat `steps:` are used, or its first named test.
- The request is built exactly as `tarn run` builds it (`body`, `body_file`, `form`, `multipart`, `graphql`, auth, cookies from setup) and interpolated per request, so `{{ $uuid }}` differs on every request.
- Every response is checked against the step's whole `assert:` block, with the same matchers as `tarn run` (`status: { in: [...] }`, ranges, `"2xx"`, body, headers). A step without `assert.status` counts 4xx/5xx responses as failures.
- The step's `timeout`, `connect_timeout`, `follow_redirects` and `max_redirs` apply (default timeout 30 s). `poll:` and `command:` steps cannot be benchmarked; a reference to a capture that only an earlier step of the test produces is rejected before any request is sent (use `--scenario`).
- A step's `defer:` runs after each of its requests, so a benchmarked create step does not pile up records. Those requests are not measured, but they take the worker's time, which lowers the throughput.

### How much load

| Flag | `bench:` key | Meaning |
|---|---|---|
| `-n`, `--requests` | `requests` | How many requests (default 100) |
| `--duration 5m` | `duration` | Send for this long instead. When the time is up no new request starts; those in flight finish and count |
| `-c`, `--concurrency` | `concurrency` | Requests in flight at a time (default 10) |
| `--ramp-up 5s` | `ramp_up` | Start the workers evenly over this time. Throughput is then measured after the ramp, when the run is longer than it |
| `--rate 20/s` | `rate` | Start requests on a fixed schedule (`/s` or `/m`), whatever the responses do |
| `--stages 50/s:1m,200/s:1m` | `stages` | Fixed rates one after another, instead of the four above (`-n`, `--duration`, `--ramp-up`, `--rate`) |
| `--warmup 20`, `--warmup 5s` | `warmup` | Requests sent first over the same connections and left out of every number. If all of them fail, the benchmark stops there |
| `--repeat 5` | `repeat` | Measure this many times, after one setup and one warm-up |

With `--rate`, latency counts from the moment a request was due, so a slow server shows as growing latency and not as a lower rate. `-c` limits the requests in flight; the report gives the achieved rate, how many requests started late and how many never did (`dropped`).

With `--repeat`, percentiles and throughput are the medians of the runs, so one noisy run does not decide about a limit or a regression. Counts, errors, the smallest and the largest latency are of all runs; `runs` in the JSON has the key numbers of each.

### How much the service can take

`--stages` raises the rate step by step. Every stage has its own numbers and has to keep the latency and error-rate limits by itself:

```bash
tarn bench tests/items.tarn.yaml --stages 30/s:4s,80/s:4s,130/s:4s,200/s:4s -c 40 --fail-above-p95-ms 200
```

```
    Stage      Requests   Failed  Started/s       p50       p95       p99     Late  Dropped  Gates
    30/s            120        0       30.0    34.3ms    49.8ms    59.5ms        0        0  PASS
    80/s            320        0       80.0    32.2ms    50.3ms    59.4ms        0        0  PASS
    130/s           520        0      129.9     179ms     312ms     349ms        0        0  FAIL
    200/s           479        0      119.7    1181ms    1875ms    1943ms      475      321  FAIL
    Passed up to 80/s
    Late or dropped: all 40 workers were busy (--concurrency)
```

A request counts in the stage in which it was due, and what a stage did not get to start is dropped when the next one begins. Give enough workers with `-c`: at 200 requests a second of 100 ms each, 20 are in flight all the time. In a `bench:` block: `stages: [{ rate: 50/s, for: 1m }, { rate: 200/s, for: 1m }]`.

Ctrl-C ends the measurement: requests in flight finish, the teardown runs, the report covers what was measured, and the exit code is 130.

### Settings and limits in the test file

A `bench:` block on a step keeps its load and limits next to it. `defaults.bench` sets them for the file, and `defaults.bench` in `tarn.config.yaml` for the project; the nearest one wins key by key, and flags win over all. `tarn run` ignores the settings, `tarn validate` checks them.

```yaml
defaults:
  bench: { requests: 500, concurrency: 20, warmup: 20, error_rate: "< 1%" }

steps:
  - name: Search
    request:
      method: GET
      url: "{{ env.base_url }}/search"
      query: { q: "{{ data.term }}" }
    bench:
      p95: "< 800ms"
      data: { file: ./data/terms.csv, order: random }
```

Limits are `p50`, `p90`, `p95`, `p99` (`"< 800ms"`), `error_rate` (`"< 1%"`) and `rps` (`"> 50"`); `<=` and `>=` work too, and so do fractions (`"< 0.5ms"`). On the command line: `--fail-above-p95-ms`, `--fail-above-p99-ms`, `--fail-above-error-rate`, `--fail-under-rps`.

`data` gives every request a row of a CSV file (with a header row) or a JSON array of objects, as `{{ data.COLUMN }}`. Rows are taken in order and start again after the last, or `order: random` (repeatable with `TARN_FAKER_SEED`). An empty file or a column some row lacks is an error before any request. `tarn run` uses the first row.

### When it fails

`tarn bench` exits with 1 when a limit is not met, or when any request failed and no error-rate limit is set. With one, that limit decides. A latency limit fails when no request succeeded: there is nothing to measure. Failed requests are timed apart from successful ones (`failed_latency`), timeouts included. Configuration errors exit with 2.

A run in which every request fails ends after 100 requests, or after 10 seconds with one per worker: there is nothing to measure on a server that is down. An error-rate limit that allows it (`"<= 100%"`) keeps it going. `--bail` (`bail: true`) also stops as soon as a latency, `Server-Timing` or error-rate limit is broken. The limits are checked every second, in each stage from 100 requests of the step on. The JSON then has the reason in `stopped`, and the exit code is 1.

### Where the server spends the time

When responses have the standard [`Server-Timing`](https://www.w3.org/TR/server-timing/) header, `tarn bench` reports every metric in it like its own timings:

```
Server-Timing: db;dur=24.6, total;dur=80.4
```

```
  Server timing:
    db         p50=24.6ms p95=42.0ms p99=51.1ms
    outside    p50=0.390ms p95=0.749ms p99=1.38ms
    total      p50=80.4ms p95=103ms p99=118ms
```

`outside` is the time to the first byte that is not in the server's `total`: network, gateway, and waiting before the handler. The metrics are in the JSON as `server_timings`, are compared by `--baseline`, and can have limits:

```yaml
bench:
  server_timing:
    db: { p95: "< 500ms" }
```

### Many steps, scenarios and mixes

`--all` benchmarks every step of the files, directories and globs given, one after another, with one setup and teardown per file, one table and one exit code. `--tag` and `--select` narrow it, as in `tarn run`. Steps that cannot run on their own are listed with the reason.

`--scenario TEST` runs the steps of a named test in order, as one virtual user with its own captures and cookies; `-n` and `--rate` count runs of the test. A failed step ends that run. `--mix=search=70,details=30` runs several tests by weight (`--mix` alone takes `defaults.bench.mix`). Results are given per step, per scenario and in total; clean-up of each run (`defer`, `teardown`, `after_each`) is not measured.

[`examples/demo-server/benchmark.tarn.yaml`](./examples/demo-server/benchmark.tarn.yaml) has settings, data, a mix and clean-up to try.

### Comparing with an earlier run

```bash
tarn bench tests/ --all --export json=before.json
tarn bench tests/ --all --baseline before.json --fail-on-regression 20%
```

Steps are matched by file, test and name. The change of p50, p95, p99, throughput and error rate is printed, and steps on one side only are listed. With `--fail-on-regression` the exit code is 1 when a metric is worse by more than that. Latency changes up to `--regression-floor` (default 1ms) never count, nor does an error rate up to one percentage point higher. Without the flag, changes are only shown.

Two runs of the same service differ too. `--repeat 5` on both sides compares the medians of five runs, which makes a low limit usable; on a noisy machine, such as a shared CI runner, raise the floor as well.

### Output

`--format human` (default), `json`, `csv` or `html`; `--export json=PATH,csv=PATH,html=PATH,human=PATH` writes files as well. The HTML report is one page without outside resources: latency and throughput over time, latency by stage, limits, the comparison with the baseline, and all tables.

`--export raw=PATH` writes one CSV line per request, with the position of its `bench.data` row in the file (`data_row`, from 1) and a column for each `Server-Timing` metric (`st_db`).

Latencies are in milliseconds with microseconds behind the point (`"p95_ms": 0.169`). The JSON holds p50, p90, p95, p99, p99.9 (from 1000 requests on), response sizes as received and decoded, the gates, and a time series (`intervals`, one second each; `--interval` changes it). With more than one step it is `{ "steps": [...], "scenarios": [...], "total": ..., "passed": ... }`. On a terminal, progress is shown while it runs (`--no-progress` turns it off).

## MCP Server

Tarn includes an MCP (Model Context Protocol) server for direct integration with AI coding tools.

### Setup

`tarn-mcp` is a stdio server with no arguments. For Claude Code, commit a project-level `.mcp.json` at the repo root, or run `claude mcp add --scope project tarn -- tarn-mcp`:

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

Other clients (Cursor, Windsurf, …) take the same server: register `tarn-mcp` as a stdio server where their MCP documentation says; not every client reads a root-level `.mcp.json`. opencode and Codex have their own formats: see [`editors/opencode`](./editors/opencode/README.md) and [`editors/codex`](./editors/codex/README.md).

### Available Tools

| Tool | Description |
|------|-------------|
| `tarn_run` | Run tests (narrowed by `tag` and `select`) and archive the run; returns the compact agent report by default, plus artifact paths |
| `tarn_run_agent` | `tarn_run` with the agent report fixed, plus test / step name filters |
| `tarn_rerun_failed` | Rerun only the failing tests of a run |
| `tarn_last_root_causes` | The root-cause failure groups of a run |
| `tarn_last_failures` | A run's grouped failures (`failures.json`) |
| `tarn_report` | A run's totals, exit code and grouped failures |
| `tarn_coverage` | Which operations of the OpenAPI document a run reached, and which it did not |
| `tarn_inspect` | One run, file, test or step of an archived run, with request, response and assertions |
| `tarn_get_run_artifacts` | A run's artifact paths and whether each exists |
| `tarn_pack_context` | A remediation bundle: failing entries with YAML snippets, request/response excerpts and rerun hints, within a size budget |
| `tarn_fix_plan` | Prioritized next actions for a run: `run_id` (e.g. `"last"`), the `report` of a `tarn_run` (any `report_mode`), or, with neither, a fresh run |
| `tarn_validate` | Validate YAML syntax without executing |
| `tarn_lint` | Lint test files for likely mistakes (rules TL001–TL008, as `tarn lint`) |
| `tarn_list` | List all tests and their steps |
| `tarn_scaffold` | A `.tarn.yaml` skeleton from an OpenAPI operation, a curl command, a method + URL, or a recorded fixture |
| `tarn_impact` | Which tests a change (files, endpoints, OpenAPI operations, `git diff`) most likely affects |

The MCP server lets your AI agent write `.tarn.yaml` tests, execute them, parse structured results, and iterate &mdash; all without leaving the editor.

Typical agent loop:

1. `tarn_validate` after generating YAML
2. `tarn_run`; stop if `report.status` is `passed`
3. read `report.root_causes[]`: `category`, `message`, `next_actions`
4. `tarn_inspect` with `target: "FILE::TEST::STEP"` for one step's full request and response; `tarn_fix_plan` with `run_id: "last"` to order several fixes
5. patch the test or application code
6. `tarn_rerun_failed`, and repeat from 3

See [docs/MCP_WORKFLOW.md](./docs/MCP_WORKFLOW.md), [docs/AI_WORKFLOW_DEMO.md](./docs/AI_WORKFLOW_DEMO.md), and [docs/CONFORMANCE.md](./docs/CONFORMANCE.md).

## Claude Code Plugin

Tarn ships **two** Claude Code plugins from a single marketplace. They solve different problems and can be installed independently or together:

1. **`tarn`** (top-level `plugin/`) &mdash; bundles the `tarn-mcp` MCP server and the `tarn-api-testing` skill. Gives your agent the 15 `tarn-mcp` tools (see [MCP Server](#mcp-server)) and the skill that teaches the failures-first loop.
2. **`tarn-lsp`** ([`editors/claude-code/tarn-lsp-plugin/`](./editors/claude-code/tarn-lsp-plugin/)) &mdash; registers the `tarn-lsp` language server with Claude Code's LSP plugin system so you get full `.tarn.yaml` language intelligence (diagnostics, hover, completion, code lens, code actions, quick fix, rename, go-to-definition, and the JSONPath evaluator) while editing in Claude Code.

Both plugins live in the same marketplace (the repo root `.claude-plugin/marketplace.json`). Register it once, then install either or both:

```bash
# 1. Register the marketplace (once)
claude plugin marketplace add NazarKalytiuk/tarn

# 2a. Install the MCP + skill plugin
claude plugin install tarn@tarn

# 2b. Install the LSP plugin (project scope — see caveat below)
claude plugin install tarn-lsp@tarn --scope project
```

After installing `tarn`, Claude Code can write, run, and debug `.tarn.yaml` tests directly via the bundled MCP server and skill. See [MCP Server](#mcp-server) and [Claude Code Skill](#claude-code-skill) for what each component provides.

### `tarn` &mdash; MCP + skill plugin

#### Manual setup

If you prefer manual configuration, add the MCP server to a project-level `.mcp.json` in the repo root:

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

Claude Code reads project-scoped MCP servers from this file.

#### Plugin metadata

The `tarn` plugin configuration lives in `.claude-plugin/`:

- **`plugin.json`** &mdash; name, version, description, author, and repository URL
- **`marketplace.json`** &mdash; marketplace listing with owner info and the plugin registry (both `tarn` and `tarn-lsp`)

### `tarn-lsp` &mdash; language server plugin

Separate install from the MCP plugin above (same marketplace though). This one registers `tarn-lsp` for `.tarn.yaml` / `.yaml` / `.yml` via Claude Code's LSP plugin system so every feature documented in [`docs/TARN_LSP.md`](./docs/TARN_LSP.md) is available while you edit in Claude Code.

**Prerequisites:**

- Claude Code **2.0.74+**
- `tarn-lsp` binary available on `$PATH` &mdash; install with `cargo install --path tarn-lsp` from this repo, or symlink a workspace build (`ln -s $(pwd)/target/release/tarn-lsp /usr/local/bin/tarn-lsp`)

**Install** (from inside a Claude Code session):

```
/plugin marketplace add NazarKalytiuk/tarn
/plugin install tarn-lsp@tarn --scope project
/reload-plugins
```

Already registered the marketplace for the `tarn` plugin? Skip the `add` line &mdash; both plugins share the same marketplace now. Substitute `/absolute/path/to/repo` for `NazarKalytiuk/tarn` if you want to install from a local checkout instead.

**Compound-extension caveat:** Claude Code's LSP plugin system only supports simple file extensions, so the `tarn-lsp` plugin claims **all** `.yaml` and `.yml` files in any project it is installed in (not just `.tarn.yaml`). Always install with `--scope project` in Tarn-focused repos only &mdash; do not install it globally if you also edit unrelated YAML in Claude Code.

See [`editors/claude-code/tarn-lsp-plugin/README.md`](./editors/claude-code/tarn-lsp-plugin/README.md) for the full spec, troubleshooting, and the list of supported LSP features.

## opencode

[opencode](https://opencode.ai) supports Tarn through config only — there is no plugin installer or marketplace, so integration is three files checked into your repo:

```
your-repo/
├── opencode.jsonc                          # MCP + LSP registration
└── .opencode/skills/tarn-api-testing/      # agent-visible skill
    └── SKILL.md
```

This repo ships exactly this layout at [`opencode.jsonc`](./opencode.jsonc) and [`.opencode/skills/tarn-api-testing/`](./.opencode/skills/tarn-api-testing/) (the skill is a symlink to the canonical [`plugin/skills/tarn-api-testing/`](./plugin/skills/tarn-api-testing/)). Clone the repo, install `tarn-mcp` and `tarn-lsp` on `$PATH`, run `opencode` inside — MCP tools, `.tarn.yaml` diagnostics/hover/completion, and the `tarn-api-testing` skill light up immediately.

To mirror the setup in your own repo, copy the snippet from [`editors/opencode/opencode.example.jsonc`](./editors/opencode/opencode.example.jsonc) into your own `opencode.jsonc`:

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "tarn": { "type": "local", "command": ["tarn-mcp"], "enabled": true }
  },
  "lsp": {
    "tarn": { "command": ["tarn-lsp"], "extensions": [".yaml", ".yml"] }
  }
}
```

**Compound-extension caveat:** opencode's LSP matcher uses `path.parse(file).ext`, so the `tarn` LSP entry claims every `.yaml` / `.yml` file in the workspace (not just `.tarn.yaml`) — the same limitation as Claude Code. Keep this in project-level `opencode.jsonc`, not your global config.

See [`editors/opencode/README.md`](./editors/opencode/README.md) for prerequisites, troubleshooting, and the full skill-install flow.

## Claude Code Skill

The [`plugin/skills/tarn-api-testing/`](./plugin/skills/tarn-api-testing/) directory contains a Claude Code skill that teaches AI agents how to write, run, debug, and iterate on Tarn tests. The skill is automatically loaded when an agent encounters API testing tasks.

**What the skill provides:**

- Core workflow (write &rarr; validate &rarr; run &rarr; inspect &rarr; fix &rarr; rerun)
- Complete command reference with all CLI flags
- Test file format with minimal and full-featured examples
- Environment variable resolution chain
- Capture formats (JSONPath, headers, cookies, URL, status, body)
- Assertion operator quick reference
- JSON output schema and failure category taxonomy
- Diagnosis loop for structured failure triage
- MCP integration: setup and all 15 `tarn-mcp` tools

**Reference docs** in `plugin/skills/tarn-api-testing/references/`, read only when a task needs them:

| File | Contents |
|------|----------|
| `yaml-format.md` | Complete `.tarn.yaml` schema with all properties |
| `assertion-reference.md` | Every assertion operator with examples |
| `json-output.md` | Structured JSON report schema and diagnosis algorithm |
| `mcp-integration.md` | MCP server setup and tool reference |
| `advanced-features.md` | Conditional captures and steps, includes, polling, cookie jars, Lua, GraphQL, multipart, auth, redirects, `command:` steps, parallel runs, fixtures |
| `editor-lsp.md` | What `tarn-lsp` offers in an editor |

The skill triggers on keywords like "API test", "tarn", ".tarn.yaml", "test this endpoint", "smoke test", and "integration test for API".

## Troubleshooting

See [`docs/TROUBLESHOOTING.md`](./docs/TROUBLESHOOTING.md) for the full
guide, including the NestJS-style [route ordering](./docs/TROUBLESHOOTING.md#route-ordering-nestjs-and-similar)
trap that Tarn flags automatically.

Common cases:

- `connection_error`: server is down, wrong host/port, DNS issue, TLS/connect failure
- `timeout`: step timed out before receiving a complete response
- `assertion_failed`: request succeeded, but status/header/body/duration check failed
- `capture_error`: the step passed assertions, but extraction failed afterward
- `parse_error`: invalid YAML, invalid JSONPath, or invalid config surface

Agent diagnosis loop:

1. run `tarn validate` first for syntax/config errors
2. run `tarn run --format json`
3. read `failure_category` before reading the message text
4. if a failed `status` assertion carries `hints`, follow the first hint before second-guessing the test
5. if `response` exists, inspect it before editing assertions
6. if `request.url` still contains `{{ ... }}`, fix env/capture interpolation before retrying

Non-JSON bodies:

- Tarn preserves plain text / HTML responses as JSON strings in the structured report
- use `body: { "$": "plain text response" }` to assert the whole root string when needed

## Intentional Gaps

Tarn does not aim for full Hurl parity. The main intentionally unclosed gaps are:

- XPath / HTML assertions and captures
- full Hurl-style filter DSL
- exotic auth (Digest, NTLM, Negotiate, AWS SigV4) and libcurl-specific transport features
- spec-driven test generation beyond skeletons: `tarn scaffold --from-openapi` writes one skeleton per operation, with TODOs for the assertions, not a complete suite

## GitHub Action

```yaml
- uses: NazarKalytiuk/tarn@v0.18.0
  with:
    path: tests/
    format: junit
    env: staging
```

Pin the action to a release tag. There is no moving `v1` / `v0` tag: while Tarn is 0.x, minor releases can change behaviour. The action's own `version` input picks the `tarn` binary it installs (default `latest`).

**Inputs:**

| Input | Default | Description |
|-------|---------|-------------|
| `path` | `tests` | Test file or directory |
| `format` | `human` | Output format |
| `env` | &mdash; | Environment name |
| `tag` | &mdash; | Tag filter |
| `version` | `latest` | Tarn version |
| `vars` | &mdash; | Variables (newline-separated `KEY=VALUE`) |

## Configuration

### `tarn.config.yaml` (optional)

```yaml
test_dir: "tests"
env_file: "tarn.env.yaml"
timeout: 10000
retries: 0
parallel: false
parallel_opt_in: false  # set to `true` once tests have been audited for cross-file state sharing; silences the --parallel warning
openapi: "openapi.yaml" # the API's OpenAPI document, relative to this file
runs_retention: 20      # runs kept under .tarn/runs/ (0 keeps all)
defaults:
  connect_timeout: 1000
  follow_redirects: true
redaction:
  headers: ["authorization", "cookie"]
environments:
  staging:
    env_file: "env/staging.yaml"
    vars:
      base_url: "https://staging.example.com"
```

Behavior:
- `test_dir` sets the default discovery directory for `tarn run`, `tarn validate`, and `tarn list`
- `env_file` changes the root env file name; Tarn also checks `.{name}` and `.local` variants
- `defaults` acts as project-wide request policy for headers/auth/timeouts/retries/redirects/delay/compression, and `defaults.bench` for [`tarn bench`](#performance-testing)
- `openapi` names the document for test files that name none, and `defaults: { openapi: true }` checks every response against it (see [OpenAPI contract](#openapi-contract))
- `redaction` provides a project-wide default report sanitization policy
- `environments` makes named `--env` profiles first-class and powers `tarn env`
- `parallel: true` makes parallel file execution the default for `tarn run`
- `parallel_opt_in: true` acknowledges the isolation tradeoff (see [Parallel Execution](#parallel-execution)) and silences the `--parallel` warning; pair it with `serial_only:` and `group:` markers on files that share mutable state
- `runs_retention` caps the run archives under `.tarn/runs/` (default 20): after each run, from the CLI or MCP, the oldest beyond the cap are deleted. `0` keeps every run.

### File-level defaults

```yaml
defaults:
  headers:
    Content-Type: "application/json"
  timeout: 5000
  retries: 1
  delay: "100ms"    # default delay before each request
```

## Step Options

### Retries

```yaml
retries: 3                  # retry up to 3 times on failure
retry_delay: 500ms          # wait before the first retry (default 100ms)
retry_backoff: exponential  # 500ms, 1s, 2s; or linear (default: 500ms, 1s, 1.5s) or constant
```

`retry_delay` and `retry_backoff` can also be set in `defaults:` of a file or of `tarn.config.yaml`; a step's own value wins.

### Timeout

```yaml
timeout: 30000    # 30 seconds for this step
```

### Delay

```yaml
delay: "2s"    # wait before executing
```

### Compressed responses

```yaml
compressed: true    # Accept-Encoding: gzip, br
```

The response is decoded before assertions and captures see it. Off by default, so the body is what the server sends to a client that does not ask. Set it on a step, in `defaults:` of a file or of `tarn.config.yaml`, or for a run with `--compressed`; the step has the last word. A request that sets its own `Accept-Encoding` header keeps it. `tarn bench` reports sizes as received and as decoded.

### Debug

Mark an individual step so the report always records its response body,
response headers, and captures — even when the step passes. Equivalent
to running with `--verbose-responses` but scoped to a single step:

```yaml
- name: fetch user
  debug: true    # keep response in the report for this step
  request:
    method: GET
    url: "{{ env.base_url }}/users/42"
  assert:
    status: 200
```

The global `--verbose-responses` flag plus `--max-body <BYTES>` give
the same behavior for every step in the run; `debug: true` is a
targeted override for one-off debugging. Bodies exceeding the
`--max-body` cap (8 KiB by default) are truncated with a
`"...<truncated: N bytes>"` marker.

## JSON Schema

Add to the top of your `.tarn.yaml` files for IDE autocompletion:

```yaml
# yaml-language-server: $schema=https://raw.githubusercontent.com/NazarKalytiuk/tarn/main/schemas/v1/testfile.json
name: My test
steps: ...
```

The schema is bundled at `schemas/v1/testfile.json` in the repository.
The structured report schema is bundled at `schemas/v1/report.json`.

## VS Code Extension

A full-featured Tarn extension lives in [`editors/vscode`](./editors/vscode) and is published from tagged releases to both the **VS Marketplace** (`nazarkalytiuk.tarn-vscode`) and **Open VSX** via [`.github/workflows/vscode-extension-release.yml`](./.github/workflows/vscode-extension-release.yml). Current version: **0.6.1**.

### Running tests from the editor

- **Test Explorer discovery** &mdash; `.tarn.yaml` files are indexed into a file &rarr; test &rarr; step tree. Run and Dry Run profiles, cancellable runs, and live streaming via `tarn run --ndjson` keep the UI in sync with long runs.
- **CodeLens** above every test and step for Run, Dry Run, and Run step &mdash; no Test Explorer navigation required.
- **Rich failure peek view** &mdash; on failure you get a unified diff of expected vs actual, plus the full request, response, remediation hints, `failure_category`, and `error_code` pulled straight from Tarn's JSON report.
- **Tag filter** command and an **"Install / Update Tarn"** helper command, both surfaced in the command palette.
- **Output channel** streams `tarn` stdout/stderr for each run.

### Environment management

- **Environment picker** with a status-bar entry, persisted per workspace.
- `tarn.defaultEnvironment` setting for the initial pick.
- Status bar entries summarize active environment, tag filter, and last-run status.

### Language features

- Tarn file association for `*.tarn.yaml` and `*.tarn.yml`.
- Full JSON schema validation for both test files and `tarn-report.json` via the [`redhat.vscode-yaml`](https://marketplace.visualstudio.com/items?itemName=redhat.vscode-yaml) extension dependency.
- Snippet library for test skeletons, polling, multipart, GraphQL, form requests, and includes. Prefix and coverage details live in [`editors/vscode/README.md`](./editors/vscode/README.md).
- **Experimental LSP client** (off by default) &mdash; the window-scoped `tarn.experimentalLspClient` setting spawns the `tarn-lsp` server alongside the extension's in-process providers. This is Phase V scaffolding; no feature has migrated to the LSP path yet, so leave it disabled unless you are testing the handoff.

### Workspace trust and remote development

- **Trusted / Untrusted workspace** aware. In untrusted workspaces, Tarn features run in a read-only mode &mdash; discovery and schema validation still work, but commands that would execute `tarn` are disabled.
- **Remote Development** audited end-to-end: Dev Container, GitHub Codespaces, WSL, and Remote SSH all work without additional configuration. See [`docs/VSCODE_REMOTE.md`](./docs/VSCODE_REMOTE.md).

### Public API

The extension exports a `TarnExtensionApi` for other extensions to consume:

```ts
const tarn = vscode.extensions
  .getExtension('nazarkalytiuk.tarn-vscode')
  ?.exports as TarnExtensionApi | undefined;
```

See [`editors/vscode/docs/API.md`](./editors/vscode/docs/API.md) for the surface and stability guarantees.

### Reference

- Canonical user docs: [`editors/vscode/README.md`](./editors/vscode/README.md)
- Design / internals: [`docs/VSCODE_EXTENSION.md`](./docs/VSCODE_EXTENSION.md)
- Changelog: [`editors/vscode/CHANGELOG.md`](./editors/vscode/CHANGELOG.md)

## Zed Extension

A Zed extension lives in [`editors/zed`](./editors/zed). It is not in Zed's extension registry yet: install it with `zed: install dev extension` and pick `editors/zed/` in a checkout of this repository. The extension wraps the same `tarn-lsp` binary used by the VS Code extension and downloads the matching `tarn-lsp` release on first activation.

Coverage:

- Syntax highlighting for `.tarn.yaml` / `.tarn.yml`, backed by `tree-sitter-yaml`.
- Full `tarn-lsp` language intelligence: diagnostics, completion, hover, code actions, code lens, formatting, symbols, rename, references.
- Snippet library ported from the VS Code extension (`tarn-test`, `tarn-step`, `tarn-capture`, `tarn-poll`, `tarn-form`, `tarn-graphql`, `tarn-multipart`, `tarn-lifecycle`, `tarn-include`).
- Runnable tasks: `tarn: run file`, `tarn: dry-run file`, `tarn: validate file`, plus whole-workspace variants. Accessible from the task picker or the gutter runnable at the top of each file.
- `lsp.tarn-lsp.binary.path` / `.arguments` in Zed's `settings.json` choose the server binary.

Zed has no custom UI surface for extensions, so the VS Code-only features (Test Explorer tree, environment picker, run-history panel, HTML report viewer, walkthrough) are not ported. Users who need them stay on VS Code; Zed users rely on LSP-driven feedback and the task runner.

See [`editors/zed/README.md`](./editors/zed/README.md) for install and configuration.

## Tarn Studio

Tarn Studio is a desktop app (macOS, Windows, Linux) in [`tarn-desktop`](./tarn-desktop) that runs a project's tests through the bundled `tarn` CLI: a file → test → step tree with live status, each step's request, response and failed assertions, and an environment picker. Builds are on the [releases page](https://github.com/NazarKalytiuk/tarn/releases) under `studio-v*` tags, starting with [studio-v0.1.0](https://github.com/NazarKalytiuk/tarn/releases/tag/studio-v0.1.0); they are not code-signed yet. Runs started from Studio are archived like any other, so `tarn failures` and `tarn inspect` work on them. See [`tarn-desktop/README.md`](./tarn-desktop/README.md).

## Shell Completions

```bash
tarn completions bash > /etc/bash_completion.d/tarn
tarn completions zsh > ~/.zsh/completions/_tarn
tarn completions fish > ~/.config/fish/completions/tarn.fish
```

## Development

```bash
git clone https://github.com/NazarKalytiuk/tarn.git
cd tarn

cargo build                    # build
cargo test --all               # test suite
cargo clippy                   # lint
cargo fmt                      # format
bash scripts/ci/smoke.sh       # release-path smoke test

# Run demo server + the examples written for it (see examples/README.md)
PORT=3333 cargo run -p demo-server &
cargo run -p tarn -- run examples/demo-server/ examples/*.tarn.yaml --allow-exec --var base_url=http://127.0.0.1:3333
```

See [docs/RELEASE_VERIFICATION.md](docs/RELEASE_VERIFICATION.md) for the broader release-candidate checklist, including watch-mode and installer verification.

### Architecture

Pipeline: **parse YAML &rarr; resolve env &rarr; interpolate &rarr; execute HTTP &rarr; assert &rarr; report**

| Module | Role |
|--------|------|
| `model.rs` | Serde structs for `.tarn.yaml` |
| `parser.rs` | YAML loading + validation |
| `env.rs` | 6-layer env resolution |
| `interpolation.rs` | `{{ }}` template engine |
| `runner.rs` | Orchestrator (setup &rarr; tests &rarr; teardown) |
| `http.rs` | HTTP client (reqwest) |
| `capture.rs` | JSONPath + header extraction |
| `cookie.rs` | Automatic cookie jar |
| `oauth2.rs` | OAuth2 tokens, shared between steps and files |
| `openapi/` | OpenAPI document: matching requests, checking responses, coverage |
| `data_file.rs` | Rows of CSV and JSON files for `cases:` and `bench.data` |
| `config.rs` | `tarn.config.yaml` parsing |
| `builtin.rs` | Built-in functions (`$uuid`, `$uuid_v7`, `$email`, `$name`, `$timestamp`, etc.) |
| `faker.rs` | Seedable RNG source for built-ins (`TARN_FAKER_SEED` / `faker.seed`) |
| `update.rs` | Self-update mechanism |
| `assert/` | Status, body, headers, duration, time to first byte, redirects, certificate |
| `report/` | Human, JSON, JUnit, TAP, HTML |
| `scripting.rs` | Lua scripting engine (mlua) |
| `watch.rs` | File watcher (notify) |
| `bench/` | Performance testing (async): settings, load engine, statistics, `Server-Timing`, reports (HTML too), baseline |

## License

MIT
