---
name: tarn-api-testing
description: |
  Write, run, debug, and iterate on API tests using Tarn — a CLI-first API testing tool with .tarn.yaml files and structured JSON output. Use when: writing API tests, running tarn commands, debugging test failures, generating tests from OpenAPI specs or curl commands, setting up CI smoke tests, or integrating with tarn-mcp. Triggers: "API test", "tarn", ".tarn.yaml", "test this endpoint", "smoke test", "integration test for API".
---

# Tarn API Testing Skill

Tarn is a CLI-first API testing tool. Tests are declarative YAML files (`.tarn.yaml`). Results are structured JSON designed for AI agent consumption. Single binary, zero runtime dependencies.

## Core Workflow — Failures-First Loop

**This is the canonical sequence.** Default to it for every debugging task. Do not reach for the full JSON report until steps 3–6 have failed to answer the question.

```
1. tarn validate <path>                  # syntax/config before running
2. tarn run <path>                       # produces .tarn/runs/<run_id>/
3. tarn failures                         # root-cause groups; cascades collapsed
4. tarn inspect last FILE::TEST::STEP    # full context for ONE failure
5. Patch tests or application code
6. tarn rerun --failed                   # reruns only the failing subset
7. tarn coverage                         # OpenAPI operations and responses the latest run did not reach
tarn coverage --format json --fail-under 80
tarn diff prev last                   # confirm fixed / new / persistent
8. Full report.json only when 3–6 are insufficient
```

### Agent rules (read before doing anything else)

- **Never slurp `report.json` if `failures.json` is sufficient.** `failures.json` is a 1–50 KB file with one entry per failing step. `report.json` is often megabytes. `tarn failures` is the correct entry point, not `cat .tarn/last-run.json | jq ...`.
- **Never parse the full run JSON when a summary + inspect will answer the question.** `tarn inspect last FILE::TEST::STEP` opens one step's request/response/assertion block directly. Use it instead of grepping the whole report.
- **Never blame business logic before confirming the response shape didn't drift.** See the "Response-shape drift" section below — most `assertion_failed` + `skipped_due_to_failed_capture` clusters are a single upstream capture path that no longer matches the new response body.
- **Cascade skips (`skipped_due_to_failed_capture`) are suppressed noise.** Fix the root cause first. `tarn failures` already collapses them into `└─ cascades: N skipped`. Do NOT open each cascade skip individually; they will all resolve when the upstream step is fixed.
- Always `tarn validate` before `tarn run`. Always use `--format json` (or `llm`) when parsing results programmatically.

### Failures-first commands

```bash
tarn failures                         # group latest run's failures by root cause, collapse cascades
tarn failures --format json           # structured root-cause groups for programmatic consumption
tarn failures --include-cascades      # expand the cascade list (only when you actually need it)
tarn failures --run <run_id>          # triage a specific historical archive
tarn inspect last                     # run-level summary of the latest archive
tarn inspect last tests/users.tarn.yaml::create-user::1   # one failing step, full context
tarn inspect last --format json --filter-category assertion_failed
tarn rerun --failed                   # rerun only failing (file, test) pairs from the latest run
tarn rerun --failed --run <run_id>    # rerun failures from a specific archive
tarn diff prev last                   # see which failures were fixed / added / persistent
tarn diff prev last --format json --filter-category assertion_failed
```

Aliases for run ids: `last`, `latest`, `@latest` (most recent finished run), `prev` (the one before it).

### Deep-inspection flow (only when failures-first is insufficient)

Reach for the full JSON report ONLY when you genuinely need something `failures` + `inspect` can't surface — e.g. a cross-step captures map, a passed-step response body, or a bespoke grep against every executed request. Otherwise the small artifacts are always preferred:

- `.tarn/runs/<run_id>/summary.json` — run id, timings, exit code, failed-file list
- `.tarn/runs/<run_id>/failures.json` — one entry per failing step with coordinates, category, message, request method/url, response status, ~500-char redacted body excerpt
- `.tarn/runs/<run_id>/report.json` — full structured report (megabytes; last resort)
- `.tarn/summary.json` / `.tarn/failures.json` — pointers to the latest run's artifacts

## Reference files

This file covers the everyday loop. Read a reference only when the task needs it:

- `references/yaml-format.md`: every `.tarn.yaml` key.
- `references/assertion-reference.md`: every assertion operator.
- `references/advanced-features.md`: conditional captures and steps (`optional:`, `when:`, `if:` / `unless:`), includes, polling, named cookie jars, Lua, GraphQL, multipart, auth helpers (OAuth2 included), OpenAPI checks and coverage, redirects, shell `command:` steps, parallel runs and fixtures.
- `references/json-output.md`: the JSON report's schema.
- `references/mcp-integration.md`: `tarn-mcp` setup and its 16 tools.
- `references/editor-lsp.md`: what `tarn-lsp` offers in an editor.

## Commands

```bash
tarn run                              # run all .tarn.yaml files in tests/
tarn run tests/users.tarn.yaml        # run specific file
tarn run --format json                # structured JSON output
tarn run --format json --json-mode compact  # compact JSON (no pretty-print)
tarn run --format llm                 # LLM-friendly: verdict line + failures only
tarn run --format compact             # one-line-per-file with inline failures
tarn run --tag smoke                  # run only tests tagged "smoke"
tarn run --env staging                # use tarn.env.staging.yaml
tarn run --only-failed                # hide passing tests, show failures only
tarn run --only-fails                 # alias for --only-failed
tarn run --verbose-responses          # embed request/response on passing steps too
tarn run --max-body 16384             # override 8 KiB truncation cap
tarn run --no-progress                # disable streaming progress (batch dump)
tarn run --test-filter create-user    # run only the named test across all files
tarn run --step-filter 2              # run only step #2 (0-based)
tarn run --step-filter "Login"        # run only steps named "Login"
tarn run --select tests/users.tarn.yaml::create-user        # narrow to a single test
tarn run --select tests/users.tarn.yaml::create-user::0     # narrow to a single step (0-based)
tarn run --ndjson                     # stream one JSON event per line on stdout
tarn run --ndjson --format json=out.json  # NDJSON stream + final JSON report to file
tarn run --redact-header x-custom-secret  # ad-hoc redaction for this run
tarn run --no-fixtures                # skip writing .tarn/fixtures/** this run
tarn run --fixture-retention 10       # keep last N fixtures per step (default 5)
tarn run --parallel -j 4              # 4-worker parallel file scheduling
tarn run --parallel --no-parallel-warning  # silence the opt-in warning in CI
tarn summary .tarn/last-run.json      # re-render a saved JSON report as llm output
tarn summary - --format compact       # re-render from stdin as compact output
tarn validate                         # check syntax without executing
tarn validate tests/users.tarn.yaml   # validate specific file
tarn validate --format json           # structured validation output (line/column errors)
tarn env                              # print resolved env chain (human)
tarn env --json                       # structured env dump with provenance
tarn fmt                              # reformat all .tarn.yaml files in place
tarn fmt tests/users.tarn.yaml        # reformat a specific file
tarn fmt --check                      # CI mode: exit 1 if any file needs formatting
tarn list                             # list all tests and steps (dry run)
tarn failures                         # group latest run's failures by root cause (see Failures-First Loop)
tarn failures --run <id> --format json
tarn rerun --failed                   # rerun just the failing (file, test) pairs
tarn inspect last                     # run-level summary of the latest archive
tarn inspect last FILE::TEST::STEP    # drill into one failing step
tarn diff prev last                   # diff two runs' failure sets (fixed/new/persistent)
```

`failures`, `rerun --failed`, `inspect`, and `diff` all read the per-run archives under `.tarn/runs/<run_id>/` introduced in NAZ-400/401. They are the preferred failure-triage entry points. See the **Failures-First Loop** section near the top of this file.

### Benchmarks

```bash
tarn bench FILE --step NAME -n 500 -c 20 --format json   # one step
tarn bench tests/ --all --export json=before.json        # every step, one table, one exit code
tarn bench tests/ --all --baseline before.json --fail-on-regression 20%
tarn bench FILE --scenario TEST --duration 1m            # a whole test per virtual user
tarn bench FILE --rate 20/s --duration 1m                # fixed request rate
tarn bench FILE --stages 50/s:1m,200/s:1m -c 50 --fail-above-p95-ms 300   # how much load it takes
tarn bench FILE --duration 30s --export html=bench.html  # a page with charts, for a person
```

Exit 1 when a limit is not met, or when any request failed and no error-rate limit is set. Read `passed`, `gates[]`, `latency`, `errors[]`; with more than one step, `steps[]`. `stages[].passed` says up to which rate the limits hold; many `late` or `dropped` requests mean that `-c` is too low or the server too slow. `stopped` is why a run ended early (every request failed, or a limit broke with `--bail`). `server_timings` splits the time by the server's `Server-Timing` header.

To compare two versions, use the same flags on both sides and `--repeat 5`: the medians of the runs are compared, so noise does not look like a regression. Load and limits can live in a `bench:` block (see `references/yaml-format.md`). Only benchmark a server the user owns or named.

### Output formats for agents vs humans

When stdout is not a TTY and no `--format` is set, tarn auto-selects `llm` so piped output is always LLM-digestible without an external parser. When stdout is a TTY, the default is `human`. Pass `--format human` explicitly to force boxed human output into a pipe.

- **`--format llm`** — one-line grep-friendly verdict (`tarn: PASS 498/500 steps, 2 failed, 14 files, 16.3s`) followed by only failure blocks with request/response/assertion details. Stable ordering across runs. Use this when an LLM will read the output.
- **`--format compact`** — per-file badge + inline failure expansion + grouped failure summary. Middle ground between `human` and `llm`. Respects `-v` to show captured values per test.
- **`--format human`** — the colored TTY-friendly boxed output. Default on a TTY.
- **`--format json`** — the full structured report. Huge; pipe into `tarn summary` or `--only-failed`.
- **`tarn summary <run.json>`** — re-render a saved JSON report as `llm` or `compact` format without re-running the tests. Accepts `-` for stdin (`tarn run --format json | tarn summary -`).

### Streaming and filtering

- `tarn run` streams per-test output as each test finishes (per-file in `--parallel` mode). With `--format human` the stream writes to stdout; with structured formats (`json`, `junit`, `tap`, `html`, `curl`) it writes to stderr so stdout stays parseable.
- `--only-failed` drops passing files, tests, and steps from both human and JSON output. Summary counts still reflect the full run.
- `--no-progress` disables streaming and prints the final report in one batch at the end — use it when a CI harness already timestamps every line.
- `--verbose-responses` embeds request/response bodies and resolved captures in the JSON / compact / llm report for every step, pass or fail. Per-step opt-in via step-level `debug: true`. Default body cap is 8 KiB; override with `--max-body <bytes>`.

### Streaming and selective execution

- `--select FILE[::TEST[::STEP]]` narrows a run to specific files, tests, or steps. Repeatable — multiple selectors union. ANDs with `--tag`. `STEP` accepts either a step name or a 0-based integer index. Step-level selection runs ONLY that step with no prior steps, so any captures produced by earlier steps will be unset — prefer test-level selectors for chained flows and reserve step-level selection for isolated smoke checks.
- `--test-filter NAME` / `--step-filter NAME-OR-INDEX` apply a wildcard selector across every discovered file — shorter than `--select` when you want the same filter everywhere.
- A filter (`--tag`, `--select`, `--test-filter`, `--step-filter`) that matches no test fails the run with exit code 2 and `no tests matched ...` on stderr; check names with `tarn list`. Pass `--pass-with-no-tests` only when an empty run is expected.
- A named test with `cases:` (a list of parameter mappings, or `{ file: users.csv }` for the rows of a CSV or JSON file) or `matrix:` (lists whose every combination runs) runs once per set, as tests named `TEST [k=v, ...]` with `case_of: TEST` in reports; `{{ params.NAME }}` in the test takes the set's value (typed when it is the whole string; CSV values are text, so write `"{{ params.status | to_int }}"`). `--select FILE::TEST` runs every case.
- A named test marked `skip: true` (or `skip: "reason"`) does not run; `only: true` on some tests of a file runs just those. Their steps report `failure_category: skipped_by_mark` with `passed: true`. `--forbid-only` makes a run with any `only:` exit 2, for CI.
- `--ndjson` streams one JSON event per line on stdout: `file_started`, `step_started` and `step_finished` as each step starts and ends (with `phase: setup|test|test_teardown|teardown`), `test_finished`, `file_finished`, and a final `done` event carrying the aggregated summary. Failing `step_finished` events include `failure_category`, `error_code`, and `assertion_failures`. In parallel mode each file's events are emitted atomically on `file_finished` to avoid interleaving across files. `--ndjson` composes with `--format json=path` to write a final report to a file while streaming events on stdout. It collides with any other structured format that would also write to stdout — pick one stdout consumer.

## Writing Tests

### Minimal Test

```yaml
name: Health check
steps:
  - name: GET /health
    request:
      method: GET
      url: "{{ env.base_url }}/health"
    assert:
      status: 200
```

### Full-Featured Test

```yaml
name: User CRUD
env:
  base_url: "http://localhost:3000"

defaults:
  headers:
    Content-Type: "application/json"

setup:
  - name: Authenticate
    request:
      method: POST
      url: "{{ env.base_url }}/auth/login"
      body:
        email: "admin@example.com"
        password: "{{ env.admin_password }}"
    capture:
      token: "$.token"
    assert:
      status: 200

tests:
  create-and-fetch:
    description: Create a user then fetch it
    steps:
      - name: Create user
        request:
          method: POST
          url: "{{ env.base_url }}/users"
          headers:
            Authorization: "Bearer {{ capture.token }}"
          body:
            name: "Jane Doe"
            email: "jane-{{ $uuid }}@example.com"
        capture:
          user_id: "$.id"
        assert:
          status: 201
          duration: "< 500ms"
          body:
            "$.name": "Jane Doe"
            "$.id": { type: string, not_empty: true }

      - name: Fetch user
        request:
          method: GET
          url: "{{ env.base_url }}/users/{{ capture.user_id }}"
          headers:
            Authorization: "Bearer {{ capture.token }}"
        assert:
          status: 200
          body:
            "$.name": "Jane Doe"
    teardown:
      - name: Delete user
        if: "{{ capture.user_id }}"
        request:
          method: DELETE
          url: "{{ env.base_url }}/users/{{ capture.user_id }}"
          headers:
            Authorization: "Bearer {{ capture.token }}"
        assert:
          status: { in: [200, 204, 404] }
```

### Key Rules

- File extension must be `.tarn.yaml`
- `name` is required at top level
- Must have either `steps` (flat) or `tests` (grouped) — not both
- `setup` runs once before all tests; `teardown` runs even if tests fail
- Each test works on a copy of the setup captures: the file's `teardown` never sees a test's captures. Clean up what a test created in that test's own `teardown:` (under `tests.<name>`), which runs after its steps however they ended (fail-fast included), sees their captures, and fails the test when one of its steps fails. Guard the delete with `if: "{{ capture.id }}"` so it is skipped when the create step never captured an id
- Or put the clean-up on the step that creates: `defer:` holds steps that are registered only when the step ran and set its captures (no `if:` needed) and run when the test ends, last registered first. `after_each:` at the top of the file runs after every test. All of these are reported in the test's `teardown`
- `{{ $run_id }}` is the same in every step of a file's run: put it in names and emails of created records so a sweep finds exactly this run's
- Steps within a test are sequential and share captures
- Each test group is independent
- Captures preserve JSON types (numbers stay numbers, not strings)
- Put query parameters in `request.query:` (`q: "{{ capture.term }}"`, `tag: [a, b]`): they are percent-encoded after templates resolve. Templates written directly in `url` are not encoded; use `{{ capture.x | urlencode }}` for a path segment
- `body` and `body_file` are JSON unless the request sets a non-JSON `Content-Type`: then a string `body` is sent as its text (XML, plain text, templates resolved) and a `body_file` as its bytes (images, archives; never interpolated)
- Automatic cookie jar is on by default; disable with `cookies: "off"` or set `cookies: "per-test"` to clear the default jar between named tests within a file. Setup and teardown still share the file-level jar, and named cookie jars (multi-user scenarios) are untouched. The `--cookie-jar-per-test` CLI flag is equivalent at the command line and overrides the file setting except when the file sets `cookies: "off"` — that always wins.

## Environment Variables

Six-layer resolution (highest priority wins):

1. `--var key=value` CLI flag
2. `tarn.env.local.yaml` (git-ignored secrets)
3. `environments.<name>.vars` in `tarn.config.yaml` (selected via `--env name`)
4. `tarn.env.{name}.yaml` (per-environment, selected via `--env name`)
5. `tarn.env.yaml` (shared defaults)
6. Inline `env:` block in the test file

Values in env files may read the shell with `${VAR}` or `${VAR:-default}`. An unset `${VAR}` without a default fails with exit code 2 (unless `--var` overrides that key); an unknown `--env NAME` fails with a list of known environments.

Reference in YAML: `{{ env.variable_name }}`

**Environment file format:**

```yaml
# tarn.env.yaml
base_url: "http://localhost:3000"
api_version: "v1"
```

## Captures

Capture values from responses for use in subsequent steps via `{{ capture.name }}`.

```yaml
capture:
  user_id: "$.id"                          # JSONPath (shorthand)
  token: "$.auth.token"                    # nested JSONPath
  session:                                 # header with regex
    header: "set-cookie"
    regex: "session=([^;]+)"
  csrf_cookie:                             # cookie by name
    cookie: "csrf_token"
  final_url:                               # final URL after redirects
    url: true
  status_code:                             # HTTP status code
    status: true
  body_text:                               # whole response body
    body: true
    regex: "ID: (\\d+)"                    # optional regex extraction
```

## Assertions

See `references/assertion-reference.md` for the complete operator list. To check a response's whole shape at once, use `"$": { schema_file: ./schemas/x.json }` (or an inline `schema:`): a failure names each violation with its location.

**Quick reference for the most common assertions:**

```yaml
assert:
  status: 200                              # exact
  status: "2xx"                            # range shorthand
  status: { in: [200, 201] }              # set
  duration: "< 500ms"                      # response time
  ttfb: "< 200ms"                          # time to first byte
  openapi: true                            # matches the file's `openapi:` document
  certificate: { expires_in: ">= 30d" }    # TLS certificate
  headers:
    content-type: "application/json"       # exact
    x-request-id: 'matches "^[a-f0-9-]+"' # regex
  body:
    "$.name": "Jane"                       # exact match
    "$.id": { type: string, not_empty: true }
    "$.age": { gt: 0, lt: 200 }           # numeric range
    "$.tags": { type: array, contains: "admin" }
    "$.email": { matches: "^[^@]+@[^@]+$" }
```

Multiple operators on the same JSONPath combine with AND logic.

## Built-in Functions

Use in any string field:

- `{{ $uuid }}` — UUID v4 (alias for `$uuid_v4`)
- `{{ $uuid_v4 }}` — random UUID v4
- `{{ $uuid_v7 }}` — time-ordered UUID v7 (Unix-ms prefix)
- `{{ $run_id }}` — one id for the whole run of the file (12 hex digits)
- `{{ $timestamp }}` — Unix epoch seconds
- `{{ $now_iso }}` — ISO 8601 datetime
- `{{ $random_hex(8) }}` — random hex string of length N
- `{{ $random_int(1, 100) }}` — random integer in range

### Faker (EN locale)

- `{{ $email }}`, `{{ $first_name }}`, `{{ $last_name }}`, `{{ $name }}`, `{{ $username }}`, `{{ $phone }}`
- `{{ $word }}`, `{{ $words(3) }}`, `{{ $sentence }}`, `{{ $slug }}`
- `{{ $alpha(8) }}`, `{{ $alnum(8) }}`, `{{ $choice(a, b, c) }}`, `{{ $bool }}`
- `{{ $ipv4 }}`, `{{ $ipv6 }}`

### Reproducible runs

Set `TARN_FAKER_SEED=<u64>` or `tarn.config.yaml: faker.seed: <u64>` to freeze every RNG-backed built-in for the process. The environment variable wins. Wall-clock generators (`$timestamp`, `$now_iso`, and the timestamp prefix of `$uuid_v7`) stay real-time — seeding only pins randomness.

## Formatting

Tarn ships `tarn fmt`, a canonical `.tarn.yaml` formatter.

- `tarn fmt [PATH...]` reformats whole files in place. Paths may be files, directories or globs; omit them to reformat every test file in the project's `test_dir`.
- `tarn fmt --check` is the CI variant: exit `0` if every file is already formatted, `1` if any file would change. No files are written in check mode.
- The `tarn::format::format_document` library surface is shared with `tarn-lsp`'s `textDocument/formatting` request, so CLI and editor output are byte-identical.
- Range formatting is deliberately unsupported — `tarn fmt` is whole-document only.

## Structured Validation and Env Introspection

Two CLI subcommands return structured JSON for editors and CI.

- `tarn validate --format json` emits `{"files": [{"file", "valid", "errors": [{"code", "message", "line", "column"}], "warnings": [...]}]}`. Every problem of a file is reported in one run, each with its 1-based `line` and `column`: unknown fields (with a suggestion), wrong types, bad durations or status codes, misspelled built-ins, `{{ capture.x }}` no earlier step sets, invalid JSONPath or regex. Fix them all before re-running. A `{{ env.x }}` the environment lacks is a warning (`undefined_env`); pass `--env` / `--var` as for `run`. Exit code is `0` when every file is valid, `2` otherwise.
- `tarn env --json` dumps the resolved env chain with provenance. Inline vars declared in `tarn.config.yaml` environments are redacted against `redaction.env` (case-insensitive) so secrets never appear in stdout. The per-environment file field is `source_file` (matching the VS Code extension contract). Environments are sorted alphabetically. Exit code is `0` on success, `2` on configuration error.

## JSON Output

`tarn run --format json` returns structured results. Key fields for diagnosis:

- `summary.status` — `"PASSED"` or `"FAILED"`
- `files[].tests[].steps[].status` — per-step result
- `files[].tests[].steps[].failure_category` — why it failed
- `files[].tests[].steps[].assertions.failures[]` — assertion details with `expected`, `actual`, `message`
- `files[].tests[].steps[].request` — sent request (failed steps only)
- `files[].tests[].steps[].response` — received response (failed steps only)
- `files[].tests[].steps[].remediation_hints` — suggested fixes

See `references/json-output.md` for the full schema.

### Failure Categories

| Category | Meaning | Typical Fix |
|----------|---------|-------------|
| `assertion_failed` | Request succeeded, assertion mismatch | Fix assertion or application |
| `response_shape_mismatch` | JSONPath missed because the response shape drifted | Replace the JSONPath with the suggested candidate and add a guard assertion |
| `connection_error` | DNS/connect/TLS failure | Check URL, server status, network |
| `timeout` | Request exceeded allowed time | Increase timeout or fix server |
| `parse_error` | Invalid YAML, JSONPath, or config | Fix syntax |
| `capture_error` | Capture extraction failed | Fix JSONPath or response shape |
| `unresolved_template` | `{{ ... }}` couldn't resolve before send | Check env or upstream capture; optional captures produce a distinct message |
| `skipped_due_to_failed_capture` | Downstream step skipped because a capture it needed failed earlier | Fix the root cause; skips are suppressed noise, not new failures |
| `skipped_due_to_fail_fast` | Downstream step skipped after an earlier failure in the same test | Fix the first failing step |
| `skipped_due_to_interrupt` | The run was interrupted (SIGINT / SIGTERM) before the step started; teardowns still ran | Not a failure to fix; run again |
| `skipped_by_condition` | Step-level `if:` / `unless:` evaluated to skip | Intentional; `passed: true`, never flips exit code |
| `skipped_by_mark` | The step's test is marked `skip:`, or another test of the file is marked `only:` | Intentional; `passed: true`. Remove the mark to run it; never leave `only:` in a commit (`tarn run --forbid-only` catches it) |
| `skipped_by_policy` | Shell `command:` step skipped because the run was not granted `--allow-exec` | Intentional security default; pass `--allow-exec` (CLI) or set `allow_exec: true` in `tarn.config.yaml` once the file is trusted |
| `command_failed` | Shell `command:` step exited non-zero, was killed, or its `stdout_regex` capture missed | Inspect the failure message for the exit code / signal / regex pattern; rerun the script manually to reproduce |
| `auth_failed` | The token endpoint of `auth: { oauth2: ... }` refused | Read its error in the message; fix the credentials or `grant_type`, not the test |

### Diagnosis Loop (structured report, step level)

Use this when you already have a single failing step open (e.g. via `tarn inspect last FILE::TEST::STEP --format json`):

```
1. Read failure_category first — it tells you which branch below applies
2. If assertion_failed       → read assertions.failures[].expected vs actual
3. If response_shape_mismatch → apply the suggested replacement JSONPath after checking response.body
4. If connection_error       → check request.url for unresolved {{ }} templates
5. If timeout                → check server state / increase step timeout
6. If capture_error          → check previous step's response shape (see "Response-shape drift")
7. If unresolved_template    → check env chain or upstream capture
8. If skipped_due_to_failed_capture/skipped_due_to_fail_fast → IGNORE; fix the root cause grouped by `tarn failures`
9. Fix YAML or application → tarn rerun --failed → tarn diff prev last
```

### Response-shape drift (check this before blaming business logic)

**Symptom.** One step fails with a status-mismatch or capture error. Several downstream steps in the same test are marked `skipped_due_to_failed_capture`. `tarn failures` collapses them into one root-cause group plus `└─ cascades: N skipped`.

**Why it usually happens.** The endpoint's response shape changed. The old capture JSONPath no longer matches. Every downstream step that needed the captured value is now unreachable.

**Worked example — the reopen-request incident.** A create/reopen endpoint used to return:

```json
{ "uuid": "e4f2…", "status": "pending" }
```

and the test captured `user_id: "$.uuid"`. The endpoint now returns an envelope:

```json
{ "request": { "uuid": "e4f2…" }, "stageStatus": "pending" }
```

`$.uuid` no longer matches. The step's own status/body assertions fail (or its capture fails); every downstream `GET /requests/{{ capture.user_id }}` step skips with `skipped_due_to_failed_capture`.

**Recovery loop.**

1. `tarn failures --format json` — read the one root-cause group. Cascade count tells you how many steps will unblock once the root cause is fixed.
2. `tarn inspect last FILE::TEST::STEP --format json` — open the failing step. Read `response.body_excerpt` (or the full `response` block) and identify the new shape.
3. Find the field in the new response. For the example above: `$.request.uuid` instead of `$.uuid`.
4. Patch the capture path **and** add a body-type assertion as a guard rail so the next drift is caught at the failing step, not at the downstream cascade.

Before:

```yaml
capture:
  user_id: "$.uuid"
assert:
  status: 201
```

After:

```yaml
capture:
  user_id: "$.request.uuid"
assert:
  status: 201
  body:
    "$.request": { type: object }
    "$.request.uuid": { type: string, not_empty: true }
```

5. `tarn rerun --failed` — replay only the failing `(file, test)` pair; don't rerun the whole suite.
6. `tarn diff prev last --format json` — confirm the root cause moved to `fixed` and that no `new` failures appeared. `persistent` items need another pass.

### Mutation vs read-response patterns

Shape drift is disproportionately common on mutation endpoints. Use these defaults:

- **Mutation endpoints (`POST`/`PUT`/`PATCH`)** often return an envelope distinct from the read shape — e.g. `{"request": {...}, "meta": {...}}` vs the read endpoint's `{"uuid": "..."}`. Assert the envelope explicitly with a type assertion and capture from the wrapped path (`$.request.uuid`, not `$.uuid`). Do NOT reuse a read-shape capture on a mutation response.
- **Read endpoints (`GET /resource/:id`)** typically return the resource directly and drift less, but paginated/list endpoints wrap in `{"items": [...], "page": N}` and must never be flattened — capture from `$.items[0].id`, not `$[0].id`.
- **When authoring a new capture**, do a one-shot `GET /resource/:id` (or, for mutations, a live `POST` with `--dry-run: false` and `debug: true` on the step) and copy the minimal JSONPath from the *observed* body. Never capture from memory.

## Exit Codes

- **0** — all tests passed
- **1** — one or more tests failed (assertions, captures, unmet `poll:` conditions, `script:` / `command:` failures)
- **2** — configuration or parse error
- **3** — a request got no response (connection refused, DNS, TLS, request timeout, too many redirects)
- **130** — the run was interrupted (SIGINT / SIGTERM); steps not started are `skipped_due_to_interrupt`, teardowns still ran

## MCP Integration

`tarn-mcp` exposes the same loop as tools: `tarn_validate`, `tarn_run` (or `tarn_run_agent`), `tarn_last_root_causes` / `tarn_last_failures`, `tarn_inspect`, `tarn_rerun_failed`, `tarn_fix_plan`, plus `tarn_list`, `tarn_lint`, `tarn_report`, `tarn_coverage`, `tarn_get_run_artifacts`, `tarn_impact`, `tarn_scaffold` and `tarn_pack_context`. `tarn_run` returns `{run_id, exit_code, workspace_root, report_mode, report, artifacts}`; with the default `report_mode: "agent"`, `report` is the compact root-cause-first report, and the full report stays on disk at `artifacts.report`. pi has no native MCP and uses this skill with the `tarn` CLI.

See `references/mcp-integration.md` for setup and every tool's parameters, and `editors/codex/`, `editors/opencode/` and `editors/pi/` for per-agent kits.

## Troubleshooting

Always start at `tarn failures` — it groups by root cause, collapses cascade skips, and points at a single failing step. Only after that does it make sense to inspect a specific step.

**"Unresolved template" in URL** — The `{{ env.x }}` or `{{ capture.x }}` was not resolved. Check that the env var exists in the resolution chain or that the previous capture step passed. If the cascade count is non-zero, fix the upstream capture first, then `tarn rerun --failed`.

**"Connection refused"** — The target server is not running. Start it before running tests.

**"Capture extraction failed"** — The JSONPath does not match the actual response body. See "Response-shape drift" above. Open the failing step with `tarn inspect last FILE::TEST::STEP --format json`, read `response.body_excerpt`, and fix the JSONPath against the *observed* body, not from memory.

**"Parse error"** — Invalid YAML syntax. Run `tarn validate` to see the exact error location.

**Tests pass individually but fail together** — Steps share captures within a test group. Check for capture name collisions or ordering issues.

**A lot of downstream steps are skipped** — That's `skipped_due_to_failed_capture` fanning out from one upstream failure. Do NOT open each skipped step. Run `tarn failures` and fix the single root-cause group at the top.

## File Organization

Recommended project structure:

```
tests/
  health.tarn.yaml          # simple smoke tests
  users.tarn.yaml           # user CRUD flows
  auth.tarn.yaml            # authentication tests
  shared/
    auth-setup.tarn.yaml    # reusable auth steps
tarn.env.yaml               # shared env defaults
tarn.env.local.yaml         # local secrets (git-ignored)
tarn.env.staging.yaml       # staging environment
tarn.config.yaml            # optional project config
```
