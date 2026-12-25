# Examples

| Folder | Runs against | What it shows |
|---|---|---|
| `*.tarn.yaml` (this folder) | the demo server | the basics: a minimal test, auth, every assertion type, CRUD, variables, a JSON body from a file |
| [`demo-server/`](./demo-server/) | the demo server | redirects, cookies, forms, error responses, a user lifecycle, and one file per feature (see below) |
| [`public-api/`](./public-api/) | httpbin.org, JSONPlaceholder | the same ideas against public APIs, and a TLS `certificate:` check; needs internet |
| [`agent-loop/`](./agent-loop/) | JSONPlaceholder | the write → run → read failure → fix loop an agent follows |
| [`studio-demo/`](./studio-demo/) | public APIs | a project to open in Tarn Studio, with environments and deliberate failures |

The templates `tarn init` writes into a new project's `examples/` live in [`tarn/init-scaffolds/`](../tarn/init-scaffolds/); they are for your own API's endpoints.

## Running the demo-server examples

From the repository root:

```bash
PORT=3000 cargo run -p demo-server &
cargo run -p tarn -- run examples/demo-server/ examples/*.tarn.yaml --allow-exec
```

They expect the demo server at `http://127.0.0.1:3000` (each folder's `tarn.env.yaml`); point them elsewhere with `--var base_url=http://127.0.0.1:PORT`. `--allow-exec` lets `command-steps.tarn.yaml` run its shell step; without it that step is skipped. CI runs this set on every change (`scripts/ci/smoke.sh`), so every example here passes.

Benchmark the same server, every step or the mix of its tests:

```bash
cargo run --release -p tarn -- bench examples/demo-server/benchmark.tarn.yaml --all
cargo run --release -p tarn -- bench examples/demo-server/benchmark.tarn.yaml --mix
cargo run --release -p tarn -- bench examples/demo-server/benchmark.tarn.yaml --mix --stages 100/s:5s,400/s:5s --export html=bench.html
```

## One file per feature

In `demo-server/`:

| File | Feature |
|---|---|
| `includes-and-conditions.tarn.yaml` | `include:` with `with:` parameters (`shared/login.yaml`), `optional:` captures, `if:` / `unless:`, a test's own `teardown:` |
| `retries.tarn.yaml` | `retries:`, `retry_delay:`, `retry_backoff:` against `/flaky`, which fails twice before it succeeds |
| `graphql.tarn.yaml` | a `graphql:` step with variables and an operation name |
| `lua-script.tarn.yaml` | a Lua `script:` that checks the response and sets a capture |
| `auth-and-redaction.tarn.yaml` | request-level `auth:` with a captured token, and `redaction:` keeping that token out of reports |
| `command-steps.tarn.yaml` | a shell `command:` step whose output feeds an HTTP step |
| `openapi.tarn.yaml` | every response checked against `openapi.yaml`, `auth: { oauth2 }`, `ttfb:`; then `tarn coverage` shows the operations it leaves out |
| `data-driven.tarn.yaml` | `cases: { file: ... }`: a test per row of `../payloads/user-checks.csv` |
| `cleanup.tarn.yaml` | `defer:` next to the step that creates, `after_each:`, `{{ $run_id }}` in the names of what is created |
| `benchmark.tarn.yaml` | `bench:` settings, limits, a data file and a mix for `tarn bench`; also runs as a test |
| `cookies.tarn.yaml`, `redirects.tarn.yaml`, `form-and-text.tarn.yaml`, `error-responses.tarn.yaml`, `auth-user-lifecycle.tarn.yaml` | cookie jars, redirect assertions, form bodies and text responses, error payloads, a create → read → update → delete flow |

Polling and multipart uploads are shown in the `tarn init` templates (`polling-job.tarn.yaml`, `multipart-upload.tarn.yaml`).
