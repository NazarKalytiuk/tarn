# Tarn Test File Format Reference

Complete reference for the `.tarn.yaml` test file structure.

## Top-Level Properties

| Property | Type | Required | Description |
|----------|------|----------|-------------|
| `name` | string | Yes | Human-readable name for this test file |
| `description` | string | No | What this test file covers |
| `version` | string | No | Schema version (always `"1"`) |
| `tags` | string[] | No | Tags for filtering with `--tag` |
| `env` | object | No | Inline env vars (lowest priority) |
| `cookies` | `"auto"`, `"off"`, or `"per-test"` | No | Cookie handling mode (default: `"auto"`) |
| `redaction` | object | No | Header/value redaction policy for reports |
| `openapi` | string | No | The API's OpenAPI 3 document, relative to this file; used by `assert.openapi`, `defaults.openapi` and `tarn coverage` |
| `defaults` | object | No | Default settings for all requests |
| `setup` | step[] | No | Steps run once before all tests |
| `teardown` | step[] | No | Steps run after all tests (even on failure); they see the setup's captures, not a test's |
| `after_each` | step[] | No | Steps run after every test, last of its clean-up; they see the setup's and that test's captures, and are reported in the test's `teardown` |
| `tests` | object | One required | Named test groups (grouped format) |
| `steps` | step[] | One required | Flat step list (simple format) |
| `serial_only` | boolean | No | When true, file is pinned onto the serial worker under `--parallel` |
| `group` | string | No | Resource-group name — files sharing this string run on the same parallel worker |

**Either `steps` or `tests` is required, but not both.**

## Two Formats

### Simple (flat steps)

```yaml
name: Health checks
steps:
  - name: GET /health
    request:
      method: GET
      url: "{{ env.base_url }}/health"
    assert:
      status: 200
```

### Grouped (named tests)

```yaml
name: User API
tests:
  create-user:
    description: "Creates a new user"
    tags: [smoke]
    steps:
      - name: POST /users
        request:
          method: POST
          url: "{{ env.base_url }}/users"
          body:
            name: "Jane"
        assert:
          status: 201
```

## Defaults Block

Applied to every request in the file. Step-level values override defaults.

```yaml
defaults:
  headers:
    Content-Type: "application/json"
    Accept: "application/json"
  auth:
    bearer: "{{ env.api_token }}"   # defaults apply to setup too: a token captured in this file goes on each request's `auth:` instead
  timeout: 5000               # ms
  connect_timeout: 3000       # ms
  follow_redirects: true
  max_redirs: 10
  retries: 0
  delay: "0ms"                # e.g., "100ms", "2s"
  compressed: false           # true: Accept-Encoding: gzip, br; decoded before assertions
  openapi: false              # true: check every response against the `openapi:` document
  bench: { requests: 200, error_rate: "< 1%" }   # for `tarn bench`, see Bench Settings
```

## Step Properties

| Property | Type | Required | Description |
|----------|------|----------|-------------|
| `name` | string | Yes | Human-readable step name |
| `description` | string | No | Optional multi-line description, rendered under the step name in human output |
| `request` | object | One of `request`/`command` is required | HTTP request definition |
| `command` | object | One of `request`/`command` is required | Shell command definition (NAZ-464). Mutually exclusive with `request`. Inert unless `--allow-exec` / `allow_exec: true` |
| `capture` | object | No | Extract values from response (`request:` steps) or from stdout/exit code (`command:` steps) |
| `assert` | object | No | Assertions on response. Only valid on `request:` steps |
| `retries` | integer | No | Retry count on failure |
| `retry_delay` | duration | No | Wait before the first retry (default 100ms) |
| `retry_backoff` | string | No | `linear` (default), `exponential` or `constant` growth of the wait between retries |
| `timeout` | integer | No | Step timeout in ms |
| `connect_timeout` | integer | No | Connect timeout in ms |
| `follow_redirects` | boolean | No | Follow HTTP redirects |
| `max_redirs` | integer | No | Max redirects to follow |
| `delay` | string | No | Delay before step (`"100ms"`, `"2s"`) |
| `poll` | object | No | Polling configuration |
| `script` | string | No | Lua script for custom validation |
| `defer` | step[] | No | Clean-up registered once this step ran and set its captures; runs when the test ends (in `setup`: when the file does), before the teardown, last registered first, with the captures of its moment. Not allowed in `teardown`, `after_each` or another `defer` |
| `compressed` | boolean | No | Ask for a gzip/br response and decode it |
| `bench` | object | No | Load and limits for `tarn bench`; `tarn run` only takes the first row of its `data` |
| `cookies` | bool/string | No | Cookie jar control |
| `if` | string | No | Run step only when interpolated expression is truthy (mutually exclusive with `unless`) |
| `unless` | string | No | Run step only when interpolated expression is falsy (mutually exclusive with `if`) |
| `debug` | boolean | No | Embed request/response in the report for this step even when it passes (opts out of the default `only-on-failure` shape) |

## Command Step Properties (NAZ-464)

When a step uses `command:` instead of `request:`, the runner spawns a child process via `sh -c` (Unix) / `cmd /C` (Windows). The step is inert unless `--allow-exec` is on the CLI or `allow_exec: true` is set in `tarn.config.yaml`.

| Property | Type | Required | Description |
|----------|------|----------|-------------|
| `run` | string | Yes | Shell command. Templates (`{{ env.x }}`, `{{ capture.x }}`, built-ins) interpolate before the shell sees the string |
| `pass_env` | string[] | No | Allowlist of parent env vars forwarded to the child. Default child env is `PATH`, `HOME`/`USERPROFILE`, `TMPDIR`/`TEMP`/`TMP` only |
| `workdir` | string | No | Working directory; relative paths resolve from the project root |
| `capture` | object | No | Map of `name` → `{ stdout_regex: ..., optional: bool }` or `{ exit_code: true }`. Use exactly one source per entry |

`assert:` and `poll:` are not allowed on `command:` steps and produce a parse-time error. Tarn's env chain (`{{ env.x }}` / `{{ capture.x }}`) is never automatically forwarded to the child — interpolate it into `run:` or list it in `pass_env`.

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

## Test Group Properties (under `tests:`)

| Property | Type | Required | Description |
|----------|------|----------|-------------|
| `description` | string | No | Description of the test group |
| `tags` | string[] | No | Group-level tags |
| `steps` | step[] | Yes | Steps inside the group |
| `teardown` | step[] | No | Steps run right after the group's steps, however they ended (failure and fail-fast included). They see the setup's and the group's captures; every one runs even after one fails, and a failed one fails the group. Use it to delete what the group created |
| `cases` | mapping[] or `{ file: PATH }` | No | Run the group once per mapping of parameters, written here or read from a CSV / JSON file (CSV values are text: `{{ params.code \| to_int }}`); `{{ params.NAME }}` in the group takes each value. Each case is a group named `NAME [k=v, ...]` |
| `matrix` | mapping of lists | No | Run the group once per combination of the lists' values (first key varies slowest). Use `cases` or `matrix`, not both |
| `skip` | boolean \| string | No | `true` or the reason: the group does not run, its steps are reported skipped (`skipped_by_mark`, passing) and its teardown does not run |
| `only` | boolean | No | When true, only the file's groups marked `only` run; the others are reported skipped. `tarn run --forbid-only` refuses such a file |
| `serial_only` | boolean | No | When true, promotes the entire enclosing file to serial (file is the parallel isolation unit) |

## Truthy / falsy rules for `if:` and `unless:`

Expressions go through normal `{{ ... }}` interpolation, then the resolved string is classified:

- Falsy: empty string, whitespace-only, `"false"` / `"FALSE"`, `"0"`, `"null"` / `"Null"`, a condition that is one `{{ … }}` template which cannot be resolved (an unset or optional-unset capture, a missing env var).
- Truthy: every other non-empty value, including `"true"`, `"1"`, `"ok"`, `"false-but-not"`.

A skipped step reports as `failure_category: skipped_by_condition` with `passed: true` — it never flips the exit code and downstream steps see the previous capture state unchanged.

## Request Properties

| Property | Type | Required | Description |
|----------|------|----------|-------------|
| `method` | string | Yes | HTTP method (GET, POST, PUT, DELETE, PATCH, etc.) |
| `url` | string | Yes | Request URL (supports interpolation) |
| `headers` | object | No | Request headers |
| `auth` | object | No | Auth helper (bearer, basic, api_key or oauth2) |
| `body` | any | No | Request body, sent as JSON. A string under a non-JSON `Content-Type` header (`application/xml`, `text/plain`) is sent as its text, templates resolved |
| `body_file` | string | No | File used as the body, relative to the test file. JSON (interpolated) without a Content-Type or with a JSON one; under any other Content-Type its bytes are sent as they are, never interpolated |
| `query` | object | No | Query parameters appended to `url`, percent-encoded after templates resolve. Values: string, number, boolean or a list of them (repeats the key) |
| `form` | object | No | URL-encoded form body |
| `graphql` | object | No | GraphQL query/mutation |
| `multipart` | object | No | Multipart form data |

**A request may set only one of `body`, `body_file`, `form`, `graphql`, `multipart`.**

## Auth Config

```yaml
# Bearer token
auth:
  bearer: "{{ capture.token }}"

# Basic auth
auth:
  basic:
    username: "{{ env.api_user }}"
    password: "{{ env.api_pass }}"

# API key, in a header or a query parameter (exactly one); masked in reports
auth:
  api_key:
    header: X-API-Key          # or: query: api_key
    value: "{{ env.api_key }}"

# OAuth2: Tarn gets and renews the token; masked in reports
auth:
  oauth2:
    token_url: "https://auth.example.com/oauth/token"
    client_id: "{{ env.client_id }}"
    client_secret: "{{ env.client_secret }}"
    grant_type: client_credentials   # default; or password, refresh_token, an extension URN
    scope: "users:read"              # optional: scope, audience, username, password, refresh_token, params
    client_auth: basic               # default; or body
```

Exactly one of `bearer`, `basic`, `api_key`, `oauth2`. A step's own `Authorization` header (or the API key's header / `query:` parameter) wins over `auth`.

## Capture Formats

### JSONPath shorthand

```yaml
capture:
  user_id: "$.id"
  token: "$.auth.token"
```

### Extended capture

```yaml
capture:
  session:                       # from header
    header: "set-cookie"
    regex: "session=([^;]+)"     # optional regex
  csrf:                          # from cookie
    cookie: "csrf_token"
  final_url:                     # final URL after redirects
    url: true
  status_code:                   # HTTP status code
    status: true
  raw_body:                      # whole response body
    body: true
  explicit_jsonpath:             # explicit JSONPath form
    jsonpath: "$.data.id"
  first_admin:                   # identity-based array matching
    jsonpath: "$.users[*]"
    where:                       # pick the first element matching
      role: "admin"
```

### Optional / conditional captures

| Property | Type | Description |
|----------|------|-------------|
| `optional` | boolean | Missing path → variable unset, not an error. Downstream unresolved references produce a distinct "declared optional and not set" message. |
| `default` | any (number/string/bool/null) | Value to use when the path is missing. Implies `optional`. `null` is preserved (not treated as unset). |
| `when` | object | Only attempt capture when the response matches. Only `when.status` is supported; grammar matches the `status:` assertion (exact, `in: [...]`, ranges). |

```yaml
capture:
  maybe_id:
    jsonpath: "$.id"
    optional: true

  total:
    jsonpath: "$.count"
    default: 0

  created_id:
    jsonpath: "$.id"
    when:
      status: 201

  error_code:
    jsonpath: "$.error.code"
    when:
      status:
        gte: 400
        lt: 500
```

Invalid combinations (e.g. `optional: false` with `default:`) fail validation at parse time.

## Include Directive

Reuse steps from another file:

```yaml
setup:
  - include: ./shared/auth-setup.tarn.yaml
    with:                          # inject parameters
      role: admin
    override:                      # deep-merge into each imported step
      timeout: 10000
```

Included file receives `with` values as `{{ params.name }}`.

## Polling Config

```yaml
poll:
  until:                           # assertions that must pass
    body:
      "$.status": "completed"
  fail_when:                       # optional; when all pass, stop and fail the step
    body:
      "$.status": "failed"
  interval: "2s"                   # time between attempts
  max_attempts: 10                 # max tries
  timeout: 1m                      # and/or: longest the polling may take in all
```

Set `max_attempts`, `timeout`, or both. Set `fail_when` whenever the API has a state the job cannot recover from, so the test fails at once and not after the last attempt. It is checked before `until`.

## Redaction Config

```yaml
redaction:
  headers:                         # replaces the default list; case-insensitive, `*` matches anything
    - authorization
    - "*-token"
    - cookie
    - set-cookie
    - x-api-key
  replacement: "***"               # replacement string
  env:                             # env var values to redact
    - api_key
    - secret
  captures:                        # capture values to redact
    - token
```

Default `headers`: `authorization`, `proxy-authorization`, `cookie`, `set-cookie`, `x-api-key`, `ocp-apim-subscription-key`, `*-token`.

## Bench Settings

`bench:` on a step, in `defaults:`, or in `defaults:` of `tarn.config.yaml`; the nearest wins key by key, `tarn bench` flags win over all.

```yaml
bench:
  requests: 500                    # or duration: 5m
  concurrency: 20
  ramp_up: 5s                      # or rate: 20/s
  warmup: 20                       # or 5s
  repeat: 5                        # percentiles and throughput are the medians of the runs
  bail: true                       # stop as soon as a limit is broken
  p95: "< 800ms"                   # also p50, p90, p99; fractions work ("< 0.5ms")
  error_rate: "< 1%"
  rps: "> 50"
  server_timing:                   # metrics of the Server-Timing response header
    db: { p95: "< 500ms" }
  data:                            # one row per request, as {{ data.COLUMN }}
    file: ./data/products.csv      # or a JSON array of objects
    order: random                  # default sequential
  mix: { search: 70, details: 30 } # only in a file's defaults, for `tarn bench --mix`
```

Instead of `requests` / `duration` and `ramp_up` / `rate`, fixed rates one after another; each stage has to keep the limits by itself:

```yaml
bench:
  stages: [{ rate: 50/s, for: 1m }, { rate: 200/s, for: 1m }]
  concurrency: 50
  p95: "< 300ms"
```

## Multipart Config

```yaml
multipart:
  fields:
    - name: "title"
      value: "My Document"
  files:
    - name: "file"
      path: "./fixtures/test.pdf"
      content_type: "application/pdf"
      filename: "renamed.pdf"      # optional override
```

## GraphQL Config

```yaml
graphql:
  query: |
    query GetUser($id: ID!) {
      user(id: $id) { name email }
    }
  variables:
    id: "{{ capture.user_id }}"
  operation_name: "GetUser"        # optional, for multi-operation queries
```

## Interpolation

All string values support template interpolation:

- `{{ env.name }}` — environment variable
- `{{ capture.name }}` — captured value from previous step
- `{{ params.name }}` — parameter from include `with:` block
- `{{ data.column }}` — column of the row of `bench.data` this request takes (`tarn run`: the first row)
- `{{ $run_id }}` — one id for the whole run of the file (12 hex digits)
- `{{ $uuid }}` — UUID v4 (alias for `$uuid_v4`)
- `{{ $uuid_v4 }}` — random UUID v4
- `{{ $uuid_v7 }}` — time-ordered UUID v7 (Unix-ms prefix)
- `{{ $timestamp }}` — Unix epoch seconds
- `{{ $now_iso }}` — ISO 8601 datetime
- `{{ $random_hex(N) }}` — random hex string
- `{{ $random_int(min, max) }}` — random integer
- Faker (EN): `{{ $email }}`, `{{ $first_name }}`, `{{ $last_name }}`, `{{ $name }}`, `{{ $username }}`, `{{ $phone }}`, `{{ $word }}`, `{{ $words(n) }}`, `{{ $sentence }}`, `{{ $slug }}`, `{{ $alpha(n) }}`, `{{ $alnum(n) }}`, `{{ $choice(a, b, ...) }}`, `{{ $bool }}`, `{{ $ipv4 }}`, `{{ $ipv6 }}`
- Seed for reproducible runs: `TARN_FAKER_SEED=<u64>` (env wins) or `tarn.config.yaml: faker.seed: <u64>`. Wall-clock values stay real-time.
- Transforms after `|` work on captures, `env.*` and built-ins: `first`, `last`, `count`, `join(d)`, `split(d)`, `replace(a, b)`, `to_int`, `to_float`, `to_bool`, `to_string`, `urlencode`. A JSON value that is exactly one template keeps the result's type: `limit: "{{ env.page_size | to_int }}"` sends a number.
- `{{ '{{' }}` — a literal `{{` (a quoted string inside `{{ }}` is that text): `"Hello {{ '{{' }} user.name }}!"` is `Hello {{ user.name }}!`. A captured value or env var containing `{{ … }}` is used as it is, never interpolated again.

## Schema Validation

Add to the top of test files for IDE autocompletion:

```yaml
# yaml-language-server: $schema=https://raw.githubusercontent.com/NazarKalytiuk/tarn/main/schemas/v1/testfile.json
```
