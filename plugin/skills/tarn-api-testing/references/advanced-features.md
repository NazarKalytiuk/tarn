# Advanced Test Features

Read this when a test needs more than a request, captures and assertions: conditional captures and steps, includes, polling, cookie jars, Lua, GraphQL, multipart, auth helpers, redirects, shell `command:` steps, parallel runs and fixtures.

## Conditional captures and steps

### Optional / conditional captures

Use when a field may or may not appear in the response — typical for
idempotent endpoints that return different shapes on `201 Created` vs
`409 Conflict`, or list endpoints that might be empty.

```yaml
capture:
  # optional: missing path → variable unset, not an error. Downstream
  # `{{ capture.X }}` references yield a distinct "was declared
  # optional and not set" error so the root cause is clear.
  middle_name:
    jsonpath: "$.middle_name"
    optional: true

  # default: use this value when the path is missing. Implies optional.
  count:
    jsonpath: "$.total"
    default: 0
  label:
    jsonpath: "$.label"
    default: "unnamed"

  # when: only attempt capture when the status matches. Same matcher
  # grammar as the `status:` assertion (exact, range, `in: [...]`).
  created_id:
    jsonpath: "$.id"
    when:
      status: 201
  ok_id:
    jsonpath: "$.id"
    when:
      status:
        in: [200, 201]
```

### Step-level `if:` / `unless:`

Skip an entire step when an interpolated expression is falsy / truthy.
Pairs well with `optional:` captures for idempotent flows.

```yaml
steps:
  - name: Lookup widget
    request:
      method: GET
      url: "{{ env.base_url }}/widgets/{{ env.slug }}"
    capture:
      widget_id:
        jsonpath: "$.id"
        optional: true

  - name: Create widget (only when missing)
    unless: "{{ capture.widget_id }}"   # unset optional → falsy → run
    request:
      method: POST
      url: "{{ env.base_url }}/widgets"
      body: { slug: "{{ env.slug }}" }

  - name: Audit widget
    if: "{{ capture.widget_id }}"       # only if we have an id
    request:
      method: POST
      url: "{{ env.base_url }}/widgets/{{ capture.widget_id }}/audit"
```

Truthy rules: empty / whitespace / `"false"` / `"0"` / `"null"` / unresolved `{{ ... }}` placeholders are falsy; every other value is truthy. Skipped steps report with `failure_category: skipped_by_condition` and `passed: true` so they never flip the exit code.

## Request features


### Includes

Reuse shared steps across files:

```yaml
setup:
  - include: ./shared/auth-setup.tarn.yaml
    with:
      role: admin
```

### Polling

Wait for async operations:

```yaml
- name: Wait for processing
  request:
    method: GET
    url: "{{ env.base_url }}/jobs/{{ capture.job_id }}"
  poll:
    until:
      body:
        "$.status": "completed"
    fail_when:                     # optional: stop and fail at once
      body:
        "$.status": "failed"
    interval: "2s"
    max_attempts: 10
```

### Named Cookie Jars

Multi-user scenarios:

```yaml
- name: Admin login
  cookies: "admin"
  request:
    method: POST
    url: "{{ env.base_url }}/login"
    body: { email: "admin@test.com", password: "pass" }

- name: User login
  cookies: "user"
  request:
    method: POST
    url: "{{ env.base_url }}/login"
    body: { email: "user@test.com", password: "pass" }
```

### Lua Scripts

Escape hatch for complex validation:

```yaml
- name: Custom check
  request:
    method: GET
    url: "{{ env.base_url }}/data"
  script: |
    local body = response.body        -- a JSON body arrives as a Lua table
    assert(#body.items > 0, "expected items")
    for _, item in ipairs(body.items) do
      assert(item.price > 0, "price must be positive: " .. item.name)
    end
```

### GraphQL

```yaml
- name: Query users
  request:
    method: POST
    url: "{{ env.base_url }}/graphql"
    graphql:
      query: |
        query GetUser($id: ID!) {
          user(id: $id) { name email }
        }
      variables:
        id: "{{ capture.user_id }}"
  assert:
    status: 200
    body:
      "$.data.user.name": { not_empty: true }
```

### Multipart Upload

```yaml
- name: Upload file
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

### Auth Helpers

```yaml
defaults:
  auth:
    bearer: "{{ env.api_token }}"
    # OR
    basic:
      username: "{{ env.api_user }}"
      password: "{{ env.api_pass }}"
```

With `oauth2`, Tarn gets the token itself, shares it between steps and files, renews it before it expires, and masks it in reports:

```yaml
defaults:
  auth:
    oauth2:
      token_url: "{{ env.auth_url }}/oauth/token"
      client_id: "{{ env.client_id }}"
      client_secret: "{{ env.client_secret }}"
      scope: "users:read"          # optional, as are audience and params: { ... }
      # grant_type: password       # with username / password; default client_credentials
      # client_auth: body          # client in the form instead of Authorization: Basic
```

Do not write a login step where this fits. A refused token is `failure_category: auth_failed`.

`defaults:` apply to every step, setup included. A token the file captures itself (from a login step) goes on each request that needs it, since the login runs before the capture exists:

```yaml
request:
  method: GET
  url: "{{ env.base_url }}/users"
  auth:
    bearer: "{{ capture.token }}"
```

### OpenAPI Checks and Coverage

Set `openapi: openapi.yaml` in `tarn.config.yaml` (or at the top of a test file) and `defaults: { openapi: true }` to check every response against the document. Steps opt out with `assert: { openapi: false }` or name the operation with `assert: { openapi: operationId }`.

To find what still needs a test, run the whole suite, then `tarn coverage --format json`: `documents[].details[]` has `covered`, `uncovered_responses` and `undocumented_statuses` per operation. `tarn scaffold --from-openapi SPEC --op-id ID` writes the skeleton of a missing one. When a response does not match, decide whether the API or the document is wrong; do not turn the check off to get a pass.

### Redirect Assertions

```yaml
assert:
  redirect:
    url: "https://api.example.com/final"
    count: 2
```

## Shell `command:` steps (NAZ-464)

A step can be either a `request:` (HTTP) or a `command:` (shell) — never both. `command:` lets you run fixture-prep / version-stamping helpers inline with your suite without a wrapper script.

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
        result_code:
          exit_code: true
```

### Security model — `command:` is INERT by default

Without an explicit opt-in, every `command:` step is skipped with `failure_category: skipped_by_policy`. The runner does not spawn the child process at all. To authorize execution:

- CLI: `tarn run --allow-exec ...` (preferred for ad-hoc runs and CI)
- Project config: `allow_exec: true` in `tarn.config.yaml` (for trusted, project-owned repos)
- MCP: pass `"allow_exec": true` in the `tarn_run` / `tarn_run_agent` / `tarn_rerun_failed` tool params

A freshly cloned repo never executes commands until the human opts in. This is intentional — a malicious `.tarn.yaml` cannot exfiltrate secrets just by being cloned and a default `tarn run`.

### Working directory, timeout and quoting

- The command runs in the **project root** — the nearest directory above the test file with `tarn.config.yaml` or `tarn.env.yaml` (the test file's directory when there is none). A relative `workdir:` resolves from that root.
- A step-level `timeout:` (milliseconds) limits the command. When it runs longer, Tarn kills it together with every process it started and the step fails with `failure_category: command_failed`. Without `timeout:` the command may run indefinitely; `defaults.timeout` is an HTTP budget and does not apply to `command:` steps.
- Templates are substituted into `run:` **as plain text, before the shell parses it** — Tarn does not quote them. A value containing spaces, quotes, `;`, `$(...)` or a newline changes the command. Keep untrusted values (response captures, anything from the API) out of `run:`, or wrap them in single quotes when you know they cannot contain `'`.

```yaml
- name: Seed fixtures
  timeout: 60000
  command:
    run: "./bin/seed --tenant '{{ env.tenant }}'"
    workdir: "scripts"
```

### Env scrubbing (`pass_env`)

The child process gets a tiny baseline env: `PATH`, `HOME` (`USERPROFILE` on Windows), `TMPDIR`/`TEMP`/`TMP`. Anything else must be allowlisted via `pass_env: [VAR1, VAR2]`. **Tarn's own `{{ env.x }}` and `{{ capture.x }}` chain is NEVER implicitly forwarded** — secrets in `tarn.env.local.yaml` stay scoped to template interpolation. If you need a tarn env variable in the shell, add it to `pass_env` only if the parent process actually exports it; otherwise interpolate it into `command.run` directly (`run: "FOO={{ env.foo }} python3 ..."`).

### Captures from commands

Each entry under `command.capture:` must use exactly one of:

- `stdout_regex: "PATTERN"` — capture group 1 (or full match if no group). A miss fails the step under `failure_category: command_failed` unless `optional: true`.
- `exit_code: true` — capture the literal exit code as an integer.

`assert:` and `poll:` are **only** valid on `request:` steps; the runner rejects them on command steps at parse time.

### When commands fail

`failure_category: command_failed` covers all of: non-zero exit, signal kill (Unix), and required-but-missed stdout regex. The error message identifies which case fired. `skipped_by_policy` is a benign skip (`passed: true`) — the run keeps green when nothing else failed.

## Parallel Execution and Isolation

`--parallel -j N` schedules whole files across N workers. Tests within a file always run sequentially. Two markers let you opt files in or out of the parallel pool:

```yaml
# tests/flows/payments.tarn.yaml
name: Payments
serial_only: true            # file stays on the serial worker under --parallel
group: postgres              # or: bucket with other pg-group files onto one worker

tests:
  refund:
    serial_only: true        # promotes the whole file to serial (file is the isolation unit)
    steps: [...]
```

- `serial_only: true` on a file (or any of its named tests) pins it onto the serial worker after every parallel bucket finishes.
- `group: "name"` runs every file with the same group string on the same worker, serially — useful when tests share an external resource (DB, message broker, S3 bucket) but different resources can still parallelize across buckets.
- Running `--parallel` without `parallel_opt_in: true` in `tarn.config.yaml` prints a one-line stderr warning. Set it once after you've verified your suite is safe to parallelize.

```yaml
# tarn.config.yaml
parallel_opt_in: true
parallel: false              # don't parallelize by default, but allow --parallel
```

## Fixtures (.tarn/fixtures/** and .tarn/state.json)

Every run writes two kinds of artifacts under `.tarn/` (gitignored by default):

- **`.tarn/fixtures/<file-hash>/<test-slug>/<step-index>/`** — per-step request/response/captures (redacted), retaining up to 5 rolling-history files plus a `latest-passed.json` copy. Feeds the LSP's inline JSONPath hover and the `tarn.diffLastPassing` debug command. Disable with `--no-fixtures`; override retention with `--fixture-retention N`.
- **`.tarn/state.json`** — human-readable snapshot of the last run (pass/fail counts, failure list, env metadata, argv). Atomic rewrite. Tail this file from an LLM harness to answer "what just happened?" without re-running.
- **`.tarn/last-run.json`** — always-on machine-readable report of the last run (includes `args`, `env_name`, `working_directory`, `start_time`, `end_time` so "rerun last failures" replays with the same env). Override path with `--report-json PATH`, disable with `--no-last-run-json`.
