# Changelog

## 0.18.0 — Polls that stop at a failure, faster fixtures

A `poll:` can name the state from which there is no success, and the test fails there instead of waiting for the last attempt. Recording fixtures no longer slows a run down.

### Added

- `poll: { fail_when: ... }`: assertions that stop the polling and fail the step as soon as all of them pass. A job that ends in `failed` fails the test at once, not after the last attempt.

### Changed

- `tarn run` records fixtures (`.tarn/fixtures/`) with fewer disk operations and on a thread of their own, so the next step does not wait for the disk. A file of 200 steps against an API that answers in 5 ms takes as long as with `--no-fixtures`; before, it took a third longer.
- `_index.json` is no longer written next to the fixtures: the names of the history files sort in the order they were recorded. `tarn scaffold --from-recorded DIR` finds the newest one by name.

### Fixed

- Two runs of the same file at the same time could lose entries of each other's fixture history, and the lost files were never removed.
- A template in `poll.until` that does not resolve (`{{ capture.typo }}`) was compared as text: the step polled until its bound, and with `not_eq` it passed. It now fails the step before the request is sent, as in `assert:`.
- The `polling_timeout` event in `events.jsonl` always said `"attempts": 1`. It now has the number of requests the poll made.
- Poll messages repeated the status code (`HTTP 200 200 OK`).

### Removed

- New releases are no longer published to Homebrew and crates.io. The tap stays at 0.16.0 and the crates at 0.14.1, where `tarn update` still names the old commands. To move from Homebrew, run `brew uninstall tarn` and then the install script; from crates.io, `cargo install --git https://github.com/NazarKalytiuk/tarn --locked tarn tarn-mcp tarn-lsp`, which replaces the old binaries. The install script, the archives on the releases page and the Docker image stay.

## 0.17.0 — OpenAPI contracts and coverage, OAuth2, test data from files, benchmark stages

Responses can be checked against the API's OpenAPI document, and `tarn coverage` shows which operations the tests do not reach. OAuth2 is a built-in auth helper, `cases:` reads CSV and JSON files, and two assertions are new: time to first byte and the TLS certificate. `tarn bench` measures in microseconds, shows how much load a service takes, and writes an HTML report.

### Added

- `openapi: PATH` at the top of a test file or in `tarn.config.yaml` names the API's OpenAPI 3.0, 3.1 or 3.2 document (JSON or YAML, in one file or several). `assert: { openapi: true }` checks the response against it: the status is documented, required headers are there, the content type is one of the documented ones, and a JSON body matches its schema. `defaults: { openapi: true }` checks every response, `openapi: OPERATION_ID` names the operation when the URL does not show it, and `openapi: false` leaves a step out. Works in `poll: { until: ... }` and `tarn bench` too; `tarn validate` reports a missing document and unknown operation ids.
- `tarn coverage`: which operations and documented responses a run reached, and which requests and statuses the document does not have. `--run ID`, `--format json`, and `--fail-under PERCENT` for CI. The MCP server has it as `tarn_coverage`, and steps in the JSON report carry the operation as `openapi`.
- `auth: { oauth2: ... }` on a request, in `defaults:` or in `tarn.config.yaml`: Tarn gets the token (client credentials, password, refresh token or an extension grant), shares it between steps and files, renews it before it expires, and masks it in reports. A token endpoint that refuses fails the step with the new `failure_category: auth_failed`.
- `cases: { file: users.csv }`: the cases of a parameterized test from a CSV or JSON file. Transforms work on parameters: `{{ params.status | to_int }}`.
- `assert: { ttfb: "< 200ms" }`: time to first byte.
- `assert: { certificate: { expires_in: ">= 30d" } }`: the server's TLS certificate; also `subject`, `issuer` and `dns_name`.
- `tarn validate` checks the form of `duration:`, `ttfb:` and `certificate:` assertions before a run does.
- `tarn bench --stages 50/s:1m,200/s:1m` (`bench.stages`): fixed rates one after another. Each stage has its own numbers and has to keep the latency and error-rate limits by itself; the report says up to which rate they hold.
- `tarn bench --repeat 5` (`bench.repeat`): measures several times. Percentiles and throughput are the medians of the runs, for limits and `--baseline` too.
- `tarn bench --bail` (`bench.bail`): stops as soon as a latency or error-rate limit is broken.
- `tarn bench --format html` and `--export html=PATH`: one page with charts over time and by stage, limits, the comparison and all tables.
- `tarn bench` reports the metrics of the `Server-Timing` response header, compares them with the baseline and takes limits for them (`bench.server_timing`). `outside` is the time to the first byte that is not in the server's `total` (#71).
- `--export raw=PATH` has the row of the data file each request used (`data_row`, after `step`) and a column per `Server-Timing` metric (#70).

### Changed

- **`tarn bench` measures in microseconds.** The `*_ms` values in JSON and CSV may have a fraction now (`"p95_ms": 0.169`; before, everything under a millisecond was 0). A program that reads them as integers has to read decimal numbers. Baselines saved by 0.16 still work. Limits take fractions as well.
- `--regression-floor` is 1ms by default, not 10ms, which hid a service getting five times slower at a few milliseconds. On a noisy machine use `--repeat`, or set the floor back.
- `tarn bench` gives a run up when every request fails (after 100 requests, or 10 seconds) instead of sending the whole load to a server that is down. `stopped` in the JSON says so.
- `--watch` also follows the data files of `cases:` and the OpenAPI document.
- A failed `redirect:` assertion points at its own line, `url:` or `count:`, instead of at `redirect:`.

### Fixed

- `tarn fmt` and formatting in the editor failed on a file with a relative `include:` unless they ran in that file's directory.
- Text in a response or a test name could end the script of the HTML report (`tarn run --format html`) and run as part of the page. It is now escaped.

## 0.16.0 — Benchmarks for whole suites, clean-up next to the step that needs it

`tarn bench` grows from one step to every step of a suite, scenarios and weighted mixes, with limits kept in the test file, a baseline to compare with, and a fixed request rate. Clean-up gets `defer:` and `after_each:`.

### Fixed

- `tarn bench --ramp-up` added the workers' delays up: 20 workers with `--ramp-up 1s` took about 10 s to start. They now start evenly within the ramp, and throughput is measured after it (#54).
- `tarn bench` exited with 1 on any failed request even when `--fail-above-error-rate` allowed it. When an error-rate limit is set it decides; without one any failed request still fails the run (#55).
- Failed requests, timeouts included, were left out of the latency of `tarn bench`, and `--fail-above-p95-ms` passed with 0 ms when every request failed. They are timed and reported apart (`failed_latency`), and a latency limit without a successful request fails with "no data" (#56).
- Headers that carry tokens (`X-Access-Token`, `X-CSRF-Token`, every `*-token`), `Proxy-Authorization` and `Ocp-Apim-Subscription-Key` were printed in reports. They are redacted by default, and names in `redaction.headers` and `--redact-header` may contain `*` (#67). A file that lists `redaction.headers` itself keeps its own list.
- `tarn bench` lost the cookies set by a redirect, always counted 0 redirects, and printed secrets in its error messages and URL.
- `tarn validate` did not warn about steps in a test's `teardown:`, and `--watch` did not follow the files they read.
- `install.sh` and the GitHub Action needed `unzip` on Windows, which the current GitHub runners no longer have. They unpack with the `tar` that Windows ships.

### Added

- `defer:` on a step: clean-up that is registered when the step ran and set its captures, and runs when the test ends, the last registered first, with the captures of its moment. `after_each:` at the top of a file: steps that run after every test. Both are reported with the test's teardown. `{{ $run_id }}`: one id for the whole run of a file (#8).
- `tarn bench --all` benchmarks every step of files, directories and globs, narrowed by `--tag` and `--select`, with one setup and teardown per file, one table, one export and one exit code (#57).
- A `bench:` block on a step, in `defaults:` and in `tarn.config.yaml` holds the load and limits (`p95: "< 800ms"`). Flags win; `tarn run` ignores it, `tarn validate` checks it (#58).
- `tarn bench --baseline before.json --fail-on-regression 20%` compares with an earlier export, with `--regression-floor` for noise (#59).
- `tarn bench --warmup N|DURATION`: requests left out of the results (#60).
- `compressed: true` on a step or in `defaults:`, and `--compressed`: ask for gzip or brotli and decode the response before assertions. `tarn bench` reports sizes as received and as decoded (#61). The curl export adds `--compressed`.
- `bench.data`: a row of a CSV or JSON file for every request, as `{{ data.COLUMN }}` (#62).
- `tarn bench --duration 5m`; Ctrl-C prints a report of what was measured (#63).
- `tarn bench --rate 20/s` starts requests on a fixed schedule and counts latency from when each was due; late and dropped requests are reported (#64).
- `tarn bench --scenario TEST` and `--mix=a=70,b=30` run whole tests as virtual users with their own captures and cookies (#65).
- `tarn bench` reports p90 and p99.9, a time series in the JSON (`intervals`), one CSV line per request with `--export raw=PATH`, and progress on a terminal (#66).

### Changed

- The JSON of `tarn bench` for one step keeps its fields and adds new ones, among them `passed`, the verdict of the run; the CSV keeps its columns and appends new ones.
- The faker built-ins (`$email`, `$name`, `$uuid`, `$random_int`, …) now use `fake` 5 and `rand` 0.10. With `TARN_FAKER_SEED` / `faker.seed` a run still repeats itself, but the values a given seed produces differ from 0.15.0.

## 0.15.0 — Audit fixes: Windows CI green, `tarn fmt` house style, runnable examples

The result of a project-wide audit: bugs that gave wrong results are fixed (`tarn bench` ignoring assertions, redacted captures printed in the JSON report, `--watch` rerunning on its own reads on Linux, CRLF files reported as unformatted on Windows), `tarn fmt` writes the style the docs use, every feature has a runnable example checked in CI, and the full test suite runs on Windows again.

### Fixed

- `tarn run --watch` on Linux ran files again after every run: the watcher reports a file being opened for reading, and tarn reads the test files on each run. Reads no longer count as changes.
- `tarn fmt` wrote LF line endings into CRLF files, so on Windows (where Git checks files out with CRLF) `tarn fmt --check` reported every file, and the files `tarn init` writes, as needing formatting. A file now keeps its line endings, judged by its first line break; the `tarn init` templates are kept LF in Git so every build embeds the same bytes.
- Dependencies updated past the RustSEC advisories `cargo audit` reports, among them rustls, rustls-webpki, webpki-roots, h2, quinn-proto, url and serde_json; `zip` (used by `tarn update` on Windows) goes from 2 to 9.
- `tarn` on GitHub Actions Windows runners: the action pasted its own path (`D:\a\...`) into a bash script, which ate the backslashes, so the install step failed with exit code 127.
- The Zed extension downloaded `tarn-lsp` from the newest release created, which after a Tarn Studio release is a Studio release without `tarn-<os>-<arch>` assets; the server then failed to start. It now follows `releases/latest`, which Studio releases do not take.
- The release job's "already published" check and two `scripts/ci/smoke.sh` checks piped output into `grep -q` under `pipefail`: when `grep` exited at the first match the writer could die of `SIGPIPE` and fail the pipeline, so a match read as a miss. They read a here-string now.
- The files `tarn init` writes are in `tarn fmt` form, so `tarn fmt --check` in a new project's CI passes from the start.
- `redaction.captures` now masks the captured value in a test's `captures` map of the JSON report (and in verbose compact output); before, only requests, responses and assertions were masked, so a redacted token was printed in full there.
- `tarn-lsp` ran `tarn.runFile` / `runTest` / `runStep` / `runLastFailures` on its message loop, so hover, completion and diagnostics stopped for as long as a run waited on the network, and it ran the file on disk rather than the open buffer. Runs now go on a thread of their own and use the buffer, unsaved edits included. `docs/commands.json` no longer lists these, `tarn.diffLastPassing` and `tarn.getCaptureState` as stubs.
- `tarn-lsp` rename and find-references walked the workspace once per session: a `.tarn.yaml` created, changed or deleted on disk afterwards (a `git checkout`, another editor) was missed, or a deleted file was still edited. Each query now brings the index up to date, re-reading only files whose size or mtime changed; open buffers still win over their files.
- `tarn-lsp` advertised `tarn.captureField`, `tarn.scaffoldAssertFromResponse` and `tarn.renameCapture` but answered them with `not_yet_implemented`. They now return the `WorkspaceEdit` the matching code action or rename makes, for the open buffer or the file on disk (see `docs/commands.json`).
- `tarn-lsp` exited when a client sent a notification whose params did not parse (one bad `didChange` ended the session); it now logs and drops it.
- `tarn-lsp` diagnostics underlined nothing (zero-width ranges); they now span the token at the problem. They also report what `tarn validate` and `tarn lint` do: a `{{ env.x }}` the file's environment does not define, and `tarn lint`'s findings (TL001–TL007 at its default threshold).
- `tarn-lsp` takes `initializationOptions.clientCommands`, command ids the client implements itself, and leaves them out of the commands it advertises (it still runs them), so a client that registers every advertised command does not collide with its own.
- `tarn-mcp` always answered `initialize` with protocol revision `2024-11-05`, had no `ping`, and replied "Parse error" to valid JSON that was not a valid request. It now speaks the revision the client asks for (`2025-06-18`, `2025-03-26` or `2024-11-05`; otherwise the newest), answers `ping`, accepts batches, answers a malformed request with "Invalid Request" (keeping its `id`), and a `tools/call` without `name` with "Invalid params".
- The Codex example config gave tool calls 60 s, too little for `tarn_run` over a large suite; it now gives 600 s.
- `last` and `prev` (CLI `--run`, MCP `run_id`) could name a run directory with no artifacts — a run still going, or one interrupted before it wrote them — so `tarn failures`, `tarn_last_failures`, `tarn_report` and `tarn_inspect` failed until the next complete run. They now name the most recent run that finished; an unfinished run is still reachable by its id.
- MCP tools ignored arguments they do not take, so a misspelt one (`pth`, `env_name` on `tarn_run`) silently ran with the default. Every tool now rejects an argument its schema does not declare, naming the closest one and listing the rest.
- MCP `tarn_rerun_failed` and `tarn_run_agent` took the environment as `env_name` where the other tools take `env`; all take `env` now (`env_name` is still accepted).
- MCP `vars` dropped any value that was not a string; numbers and booleans are now taken as their text, and other values are an error.
- MCP tools without `path` used `tests` (`tarn_run`, `tarn_run_agent`), the whole `cwd` (`tarn_list`) or failed (`tarn_validate`); they now use the project's `test_dir`, as the CLI does.
- MCP `tarn_fix_plan` rejected the report `tarn_run` returns by default (`report_mode: agent`, which has no `files`). It now plans from that report's run on disk, and takes `run_id` (`"last"`, `"prev"` or an id) to plan from any run without re-running it.
- `tarn scaffold --from-openapi` wrote path parameters as `{{ test.id }}`, which nothing resolves, so the file could not run although its TODO said to pass `--var id=...`. They are now `{{ env.id }}`.
- A step's captures were taken in a random order, so with two failing captures the one reported could change between runs. They are now taken in the order written.
- `tarn run -v` printed each request's URL unmasked; it now masks secret values (redacted env vars and captures, API keys) as reports do.
- A bearer token or a cookie whose value contained `{{` was interpolated a second time; credentials and cookies are now added after the request's templates are resolved.
- A captured value or env var that contained `{{ … }}` (e.g. an API that stores templates) failed the next step as an unresolved template. Unresolved templates are now recorded while a template is interpolated, so the text it produces is never mistaken for one; an unresolved key of a JSON body is now reported too.
- The README said `retries` back off exponentially; they back off linearly by default (100ms, 200ms, ...), which `retry_backoff` can now change.
- The site's assertion reference showed header assertions as `{ contains: "json" }` / `{ matches: "..." }`, which tarn rejects; it now shows the string forms `contains "json"` / `matches "..."`.
- The VS Code extension showed no results for a run with a skipped step, a `command:` failure or a response-shape mismatch: it rejected any report whose failure category or error code it did not know, and it knew only some of them. `tarn summary` also lost the `skipped_by_policy` and `command_failed` categories of a stored report.
- Docs: the Zed extension was described as published in Zed's registry; it is not, and the docs now explain installing it as a dev extension. They also no longer promise that `lsp.tarn-lsp.settings` reaches the server, which reads no settings.
- Docs: the README's GitHub Action example used `@v1`, a tag that does not exist; it now pins the release tag (kept current by `scripts/versions.sh`). The VS Code dev container and remote docs installed the non-existent crate `tarn-cli`; they install `tarn`. The Codex and pi guides ran `cargo install --path .` on the workspace root, which fails; they use `cargo install tarn --locked` or `--path tarn`.
- `tarn run --watch` runs test files created while it watches (and stops watching deleted ones), reruns a file when its `body_file:` or multipart upload changes, and no longer drops a save made within 300 ms of the previous run: a burst of events is collected and run once.
- `last` and `prev` pick the right run when several start within the same second (watch mode, scripts): run ids now carry microseconds (`20261209-005054-123456-a1b2c3`), so their order is the order the runs started. Before, two runs in one second were ordered by their random suffix.
- `--format llm` (the default when piped) shows why a step failed when it never got to compare: a connection error, a `body_file` that does not load, a capture that missed or a Lua error now reads `assert:   runtime: HTTP error: Connection refused ...` instead of `runtime: expected step completed successfully, got runtime error`.
- **`tarn bench` checks responses the way `tarn run` does** (issue #9). Every response is evaluated against the step's whole `assert:` block, so `status: { in: [...] }`, ranges, `"2xx"` and body/header assertions now count mismatches as failures; before, only an exact `status: 200` was checked and everything else was reported as success. A step without `assert.status` counts 4xx/5xx as failures.
- `tarn bench` builds requests through the runner: `graphql`, `multipart` and `body_file` are sent (they were silently dropped), templates are interpolated per request (fresh `$uuid` each time), and the step's `timeout` / redirect settings apply instead of a fixed 30 s.
- `tarn bench -c 0` no longer hangs; `-n 0`, malformed `--ramp-up` and unknown `--format` values are rejected instead of being ignored.
- Assertion expectations keep the captured JSON type: `"$.id": "{{ capture.user_id }}"` now compares a numeric id as a number (it compared the string `"42"` with the number `42` and failed). Mixed text such as `"user-{{ capture.id }}"` stays a string.
- An unresolved `{{ capture.* }}` / `{{ env.* }}` inside `assert:` fails the step as `unresolved_template` instead of being compared as literal text (which made `not_eq` / `not_contains` pass silently).
- `starts_with`, `ends_with` and `matches` with a non-text expectation fail with a clear message instead of matching everything; `length*` with a non-integer expectation fails instead of being treated as 0.
- **A filter that matches nothing no longer passes.** `tarn run --tag nope` (or `--select`, `--test-filter`, `--step-filter`) used to report `PASS 0/0` with exit code 0; it now exits 2 with `no tests matched ...`. New `--pass-with-no-tests` restores the old behaviour when an empty run is expected. Files the filters exclude are no longer listed in reports as passed, empty files. MCP `tarn_run` / `tarn_run_agent` return `ERR_NO_TESTS` in the same case.
- **`--env` with an unknown name is an error.** It used to fall back silently to the default environment; the error lists the known environments.
- **An unset `${VAR}` in an env file is an error** naming the key and file, instead of silently becoming an empty string (an empty base URL or token). New `${VAR:-default}` gives a fallback; `--var` on the key also satisfies it. Placeholders are expanded in one pass, so a shell value containing `${...}` is no longer expanded again. Docs no longer claim shell variables are a priority layer of their own.
- `tarn rerun --failed` reuses the source run's `--env` and `--var` values (read from its `state.json`), so a rerun hits the same environment. An explicit `--env` / `--var` on the rerun wins.
- **One broken file or script no longer aborts the whole run.** A Lua error in `script:` fails that step (the next steps, the teardown and the other files still run). A file that does not parse, or whose inline `env:` cannot be resolved, is reported as a failed file with a `load file` step (`failure_category: parse_error`, exit code 2) while the other files run; before, the run stopped with no report. Project-wide problems (unknown `--env`, unset `${VAR}` in a shared env file, a missing `cacert`) are still refused up front. The same applies to MCP `tarn_run` / `tarn_run_agent`.
- Lua errors name the step (`script of step 'login'`) instead of a Rust source path.
- **`tarn fmt` no longer deletes comments.** It used to drop every comment (including the `# TODO` notes `tarn scaffold` writes); files with comments are now skipped with a note on stderr, and LSP formatting leaves them unchanged.
- **`--dry-run` is dry and works on chains.** It no longer sends `poll:` requests or sleeps for `delay:`; a step that uses `{{ capture.* }}` from an earlier step no longer fails as unresolved (the placeholder is listed instead), while a missing env key still fails. The preview now shows headers and body, with secrets redacted.
- **`tarn validate` finds what a run would only hit at the step:** a `{{ capture.x }}` that no step the reference can see sets (used before its step, set in another test, or never set), invalid JSONPath (`$.headers.X-Custom` needs brackets) and invalid regex in assertions and captures. A `{{ env.x }}` the resolved environment lacks is a warning; `validate` takes `--env` and `--var` like `run`. `status: "200"` (a string, which never matched) now says to write the number. The editor shows the capture and pattern errors too.
- **Typos in `tarn.config.yaml` are errors.** An unknown key (`test_dirr`, `defaults.timeuot`) was silently ignored; the error now names it and lists the valid ones.
- Examples: `examples/demo-server` runs as documented (its env file lacked the login credentials and one assertion expected a UUID where the server returns `usr_…` ids), and `examples/public-api/httpbin.tarn.yaml` uses a valid JSONPath for a hyphenated header.
- **`tarn validate` reports every problem at once, with its line and column.** It stopped at the first, so a file with three typos took three runs, and only YAML syntax errors had a position. Unknown fields, wrong value types (`steps[0].retries: invalid type ...`), semantic errors and misspelled built-ins now all point at their node, in the human and JSON output, the editor diagnostics and MCP `tarn_validate` (new `errors` array; `error` is kept). Familiar operator names get the Tarn spelling: `equals` suggests `eq`, `regex` suggests `matches`. A request may set only one of `body`, `body_file`, `form`, `graphql` and `multipart`; `body_file` with the last three was accepted and one of them silently dropped.
- **Several paths and globs.** `tarn run`, `validate`, `lint`, `fmt` and `list` take any number of files, directories and glob patterns (`tarn run a.tarn.yaml b.tarn.yaml`, `tarn validate 'tests/**/*.tarn.yaml'`); they used to reject a second path, so a shell-expanded glob failed. Quoted globs are expanded by Tarn, which also makes them work on Windows. `tarn list` takes paths too (`--file` still works).
- **`.tarn.yml` files are discovered** by every command and by watch mode, as the editor extension already did.
- `tarn list` exits 2 when a file does not parse, like `tarn validate`; it exited 0 except for `--file` with JSON.
- **A file runs the same from the CLI, MCP and the editor.** MCP `tarn_run` / `tarn_run_agent` / `tarn_rerun_failed` and the editor's run commands now apply the project's `defaults:` (headers, auth, timeouts, retries), its `redaction:` and `fail_fast_within_test`, as `tarn run` does. Before, a file that needed a header from `tarn.config.yaml` passed in the terminal and failed from an agent or the editor, and headers the config hides were reported unmasked. These runs also record fixtures under `.tarn/fixtures/`, so hover, `tarn_inspect` and `scaffold --from-recorded` see their responses. `allow_exec` stays an explicit opt-in per MCP call.
- **The editor's "Diff Last Passing" finds recorded runs.** It looked for fixtures in a layout the runner never wrote, so it always answered "no passing run recorded". It now reads `.tarn/fixtures/` as the runner records it. Fixtures recorded by `tarn run` from a subdirectory of the project are found by the editor too (the path was hashed as typed instead of relative to the project root).
- **The schemas match what Tarn accepts and writes.** `schemas/v1/testfile.json` accepts the kebab-case spellings the parser takes (`connect-timeout`, `follow-redirects`, `max-redirs`, `body-file`, `pass-env`, `stdout-regex`, `exit-code`), the `redact` alias, every duration form (`500`, `1.5s`, `1m`) and `2XX`. The copy bundled in `tarn-lsp` had lost `body_file`; its drift test compared the copy with itself and now compares it with the real schema. `schemas/v1/report.json` documents `progress`, `rerun_source` and the archived-run fields, and tests check every report Tarn writes against it.
- **`pass-env`, `stdout-regex` and `exit-code` work.** They passed `tarn validate` and were then silently ignored (`pass-env`) or rejected (`stdout-regex`, `exit-code`). `body` with `body-file` is rejected like `body` with `body_file`.
- **Malformed `delay`, `poll.interval` and status shorthands fail `tarn validate`.** `delay: abc` was skipped at run time and `status: "2x"` failed every response; both are now validation errors.
- The JSON report shows the text fields and files of a failed `multipart:` request instead of `body: null`.
- **Misspelled built-ins are caught by `tarn validate`.** `{{ $uuidd }}` used to pass validation and fail the step at run time with advice about captures and env vars. It is now a validation error with the position and the nearest name (``did you mean `$uuid`?``), also shown as an editor diagnostic; wrong arguments (`$random_int(5)`) name the expected signature. A half-typed `{{ $` does not stop editors from completing and hovering the rest of the file.
- **`tarn lint` no longer says "No lint findings." about a file it could not parse.** The summary says how many files were not linted, and `--format json` lists them under `errors`.
- `tarn validate` and `tarn list` name a broken file once instead of twice, and include errors name the file that includes. `exists: false` failures read "expected field not to exist" (no double space).
- **Exit code 3 means a transport failure only.** A missed capture or a `poll:` whose condition never held exited 3 like a refused connection; both now exit 1, as a test failure. A poll that times out also reports the time it spent polling instead of `duration_ms: 0`.
- **`command:` steps honour `timeout:`.** A step-level `timeout:` now limits the child process; when it expires the command is killed together with every process it started (its process group on Unix) and the step fails as `command_failed`. Before, a hanging command hung the whole run.
- **`command:` steps run in the project root, as documented.** They ran in the test file's directory, so `workdir: scripts` and `python3 bin/...` resolved differently from a run in the repo root. The docs now also warn that templates in `run:` are inserted unquoted.
- **Cookies set on a redirect are kept.** Redirects are now followed by Tarn instead of inside the HTTP library, so a login that answers `302` + `Set-Cookie` leaves its session in the jar, and each hop is sent with the jar's cookies for its URL. Redirects follow browser rules (`301`/`302` after `POST` and `303` continue as `GET` without the body; `307`/`308` resend it), and `Authorization` / a hand-set `Cookie` are not forwarded to another origin.
- **Cookie `Expires` dates are parsed.** They never were (the formats have no numeric offset), so `Expires` in the past did not delete a cookie and future dates were ignored.
- Steps with their own `timeout`, `follow_redirects` or `max_redirs` reuse the shared HTTP client (and its connections) instead of building a new client per request; only `connect_timeout` still needs its own.
- `tarn update` verifies the SHA-256 of the download, updates `tarn-mcp` and `tarn-lsp` alongside `tarn`, works on Windows, and defers to Homebrew/cargo when they own the install.
- `install.sh` fails closed when the checksum cannot be verified and creates a missing install directory.

### Added

- `tarn runs` lists the project's archived runs, newest first, from anywhere in the project: id, start, status and counts; `--format json` gives each run's `summary.json` plus the absolute path of its `report.json`; `--limit N`.
- Interrupting a run (SIGINT / SIGTERM, Ctrl-C) stops it gracefully instead of killing it: the step in flight finishes, steps not yet started are reported `skipped_due_to_interrupt` (`error_code: interrupted`), teardowns of started tests and files still run, the report is written, and the exit code is `130`. A second interrupt stops at once. Library callers pass an `Interrupt` in `RunOptions`.
- `tarn run --ndjson`: the `done` event names the run's `run_id` and `report`, the absolute path of its archived `.tarn/runs/<run_id>/report.json`, so a consumer reads that run's report wherever the project root is.
- MCP `tarn_lint`: the `tarn lint` rules (TL001–TL008) for agents, with the same finding shape as `tarn lint --format json`, a `severity` threshold, and the files that could not be parsed.
- MCP `tarn_run` takes `select` (`FILE[::TEST[::STEP]]`, a string or an array), like `tarn run --select`.
- **`query:` for query parameters, and a `urlencode` transform.** A request's `query:` map (values: strings, numbers, booleans or lists of them) is appended to `url` with keys and values percent-encoded after templates resolve, so `q: "{{ capture.search }}"` with `rock & roll` no longer breaks the URL; a list repeats the key. `{{ capture.name | urlencode }}` encodes a value for a path segment. Templates written directly in `url` are still inserted as they are.
- **Text and binary request bodies.** Under a non-JSON `Content-Type` header a string `body` is sent as its text (XML, plain text, CSV; templates resolved as text) and a `body_file` as its bytes (images, archives, any file; never interpolated). Before, `body: "<user/>"` went out JSON-quoted and `body_file` had to hold JSON. Without a Content-Type, or with a JSON one (`application/json`, `application/*+json`), nothing changes. Reports name a file sent this way (`request.body_file: { path, bytes }`) instead of inlining it; `--format curl` replays it with `--data-binary @path`, `--dry-run` shows it, and `tarn bench` sends both kinds.
- **A test can clean up after itself** (issue #8). New `teardown:` under `tests.<name>` runs right after the test's steps, whether they passed, failed or were stopped by `fail_fast_within_test`, and sees the test's captures, so `DELETE /users/{{ capture.user_id }}` deletes the user the test created. Every teardown step runs even when one fails; a failed one fails its test. It runs in the test's cookie jar and worker, works with `include:`, and still runs when `--select` picks a single step. Reports show it apart from the test's steps: `teardown` on the test in JSON, `phase: "test_teardown"` in NDJSON and `events.jsonl`, `FILE::TEST::<teardown>::STEP` in `--format llm`, `TEST teardown` in human, compact, JUnit, TAP and curl output. `tarn list`, `tarn validate`, `lint`, `impact`, fix plans, MCP `tarn_list`, the language server (outline, hover, go-to-definition, references, rename, code actions) and the VS Code extension know it too. The README has a new section, "Cleaning up test data".
- **`tarn run` flags for everyday control:** `--exclude-tag` (and `!tag` inside `--tag`, also in MCP's `tag`), `--fail-fast-within-test` (as in `tarn.config.yaml`), `--bail` (stop after the first failed file, sequential or parallel), `--timeout <DURATION>` and `-H/--header 'Name: value'` (override the file's defaults; a step's own setting still wins), and `-q/--quiet` (failures and the summary only).
- **`tarn init --base-url URL` and `tarn init --demo`.** The scaffold's first test called `http://localhost:3000/health`, so the first `tarn run` failed for almost everyone. `--base-url` writes your API's URL to `tarn.env.yaml`; `--demo` starts with `tests/demo.tarn.yaml`, which calls the public JSONPlaceholder API and passes as it is. `tarn init` ends by saying what `tarn run` will call.
- **See which step is running.** On a terminal, `tarn run` shows the running step on a live line (`… [3/10] login › POST /session`) until it ends. `--ndjson` has a new `step_started` event and sends `step_finished` as each step ends instead of all of a test's steps when the test ends; `events.jsonl` sends `test_started` and `step_started` when they happen, not afterwards. A hung step is now visible while it hangs. `step_started` in `events.jsonl` carries the URL as written in the file.
- **`.tarn/runs/` no longer grows forever.** New `runs_retention` in `tarn.config.yaml` (default 20, `0` keeps all): after each run the oldest archives beyond it are deleted, for CLI and MCP runs alike.
- `tarn bench` runs the file's `setup:` once before benchmarking and `teardown:` after, so authenticated endpoints can be benchmarked with captured tokens. New `--test <NAME>`; `--step` accepts a step name.
- `install.sh` accepts a version (`TARN_VERSION=v0.14.1` or `sh -s -- v0.14.1`) and supports Windows (Git Bash).
- GitHub Action: new `args` input; runs on Windows and needs no `sudo`.
- `tarn-mcp` and `tarn-lsp` answer `--version` and `--help` instead of waiting on stdin; other arguments (such as the `--stdio` editors pass) still start the server.
- `tarn scaffold --from-openapi SPEC --out DIR` without `--op-id` scaffolds every operation of the spec, one `<operationId>.tarn.yaml` each (method and path when an operation has no `operationId`). It writes nothing if a file would be overwritten, unless `--force`; `--format json` lists each file's metadata.
- `auth: { api_key: { header | query, value } }` sends an API key in a header or a query parameter and masks it in every report (and in `tarn bench` output), whatever the redaction settings.
- Transforms (`| to_int`, ...) work on `env.*` values and built-ins, not only captures, and a JSON body value that is exactly one template keeps the type the transform gives: `limit: "{{ env.page_size | to_int }}"` sends a number. New `to_float` and `to_bool` transforms; the VS Code grammar highlights them and `urlencode`.
- `{{ '{{' }}` writes a literal `{{`: a quoted string inside `{{ }}` is that text.
- `retry_delay` and `retry_backoff` (`linear`, the default, `exponential` or `constant`) on a step or in `defaults:` (of a file or `tarn.config.yaml`) set the waits between retries, which were fixed at 100ms, 200ms, 300ms, ...
- `poll.timeout` bounds polling by time: no attempt starts once waiting for it would pass the timeout. `max_attempts` becomes optional when `timeout` is set (one of them is required). A poll that runs out reports the attempts it made and how long they took.
- `length_lt` body assertion, next to `length_gt` / `length_gte` / `length_lte`.
- Header assertions take `{ exists: false }` (the header is absent) and `{ exists: true }` (present with any value), and a number or boolean as the expected value. Results follow the order the headers are written in.
- JSON Schema body assertions: `schema:` (inline) and `schema_file:` (a JSON or YAML file relative to the test file) check the value at a JSONPath against a schema. A failure lists the first five violations with where each is. A schema file is read before the request is sent, so a missing or broken one fails the step without sending it; `tarn validate` checks both forms. `$ref` to URLs or other files is not followed.
- Parameterized tests: `cases:` (a list of parameter sets) or `matrix:` (every combination of some lists) on a named test runs it once per set, as tests named `TEST [k=v, ...]`. `{{ params.NAME }}` in the test is replaced with each value when the file loads, typed when it is the whole value. `--select FILE::TEST` runs every case; reports and `tarn list` give the written name in `case_of`. `tarn validate` reports a case that misses a parameter, cases with the same name, and malformed lists, at the case.
- `skip: true` / `skip: "reason"` and `only: true` on a named test. A test that does not run sends nothing and skips its teardown; its steps are reported skipped with the reason (`failure_category: skipped_by_mark`, passing). `only:` works within its file. `tarn run --forbid-only` exits 2 when any test is marked `only`, for CI. `tarn list` shows the reason.
- Human output marks steps skipped on purpose (`if:` / `unless:`, `skip:` / `only:`, a `command:` step without `--allow-exec`) as `⊘ … (skipped)` with the reason, and its summary counts them apart (`3 passed, 2 skipped`). Such passing steps now carry their `failure_category` in `--ndjson` `step_finished` events too.

### Changed

- The conformance suite runs in its own workflow, `.github/workflows/conformance.yml`, so the README's conformance badge shows that suite rather than the whole CI matrix; a release tag still has to pass it.
- `tarn fmt` (and Format Document in `tarn-lsp` and VS Code) writes the style Tarn's docs and examples use instead of `serde_yaml`'s raw dump: strings unquoted unless YAML needs quotes, with templates and JSONPath always double-quoted (never single-quoted), list items indented under their key, short lists and short JSONPath assertions inline, literal blocks for multi-line strings, and blank lines between sections, tests and steps. Already formatted files are reformatted once. The examples are now in that style and CI checks them with `tarn fmt --check`.
- Repository hygiene: the root `tests/health.tarn.yaml`, `tarn.config.yaml` and `tarn.env.yaml`, a leftover project nothing ran, are removed (run the examples instead, see `examples/README.md`). `CLAUDE.md`'s commands use `cargo run -p tarn --` (a bare `cargo run` cannot pick among the workspace's four binaries) and its crate table no longer names `handlebars`. `docs/TARN_PRODUCT_STRATEGY.md` lists what has shipped since April: the agent report, the run archive commands, `tarn-lsp`, `lint` / `scaffold` / `impact`, `command:` steps and Tarn Studio.
- Editor setup for `tarn-lsp` that keeps YAML highlighting: Neovim gives `.tarn.yaml` buffers the compound filetype `yaml.tarn` (a plain `tarn` filetype attached the server but lost YAML syntax and tree-sitter highlighting), and the deprecated `require("lspconfig")` recipe is gone. Helix and Emacs, named as supported, now have configurations: a Helix `tarn` language on the YAML grammar with `; inherits: yaml` queries, and an Emacs `tarn-mode` derived from `yaml-ts-mode` for `eglot`. The issue templates drop a link to a file that no longer exists, point to the docs and troubleshooting guide, add a Question form, and list the editor integrations and Studio as bug areas.
- Every example has a home and a check: `examples/README.md` maps the folders, `examples/demo-server/` gains one runnable file per feature (includes and conditions, retries, GraphQL, Lua, request-level auth with redaction, shell steps; the demo server adds `/flaky` and `/graphql` for them), and CI runs all the demo-server examples. `examples/init/`, a stale copy of the `tarn init` templates that could not pass, is gone (the templates live in `tarn/init-scaffolds/`). The skill's references no longer suggest `defaults.auth` with a token captured in the same file, which cannot resolve in the login step, nor `json.decode(response.body)` in Lua, where the body already is a table.
- The install docs (README, site) cover every published channel: the install script, the Homebrew tap, Windows (PowerShell, with `Path`), crates.io (`tarn`, `tarn-mcp`, `tarn-lsp`) and the `ghcr.io/nazarkalytiuk/tarn` image with a `docker run` example. The script's default directory is stated correctly (`/usr/local/bin`).
- Docs no longer drift from the code unnoticed: tests fail when a `tarn` subcommand is missing from the README's CLI reference or the site's CLI page, or an MCP tool from any hand-written tool list, and the site's MCP tools reference is rendered from the server's `tools/list` (`TARN_UPDATE_DOCS=1 cargo test -p tarn-mcp --test docs_drift_test` rewrites it). The README's CLI reference lists every subcommand; the site's Neovim setup, `--only-failed` (it trims output; `tarn rerun --failed` replays failures) and code-lens descriptions (the server runs `tarn.runTest` / `tarn.runStep` too) are corrected.
- Agent docs describe all 15 `tarn-mcp` tools and the current `tarn_run` response (`run_id`, `report`, `artifacts`; the compact agent report by default) in the skill's `references/mcp-integration.md`, `AGENTS.md`, the README, `docs/MCP_WORKFLOW.md` and the site. MCP setup no longer names config files that were not verified: Claude Code reads `.mcp.json` (not `.claude/settings.json`), and other clients get the stdio server to register. The skill's `SKILL.md` is about 500 lines instead of 800: advanced features and editor integration moved to `references/advanced-features.md` and `references/editor-lsp.md`, which it points to. `tarn-lsp`'s docs describe the recorded responses it reads, the fixtures `tarn run` writes under `.tarn/fixtures/`.
- `--format curl` and the HTML report's "Copy cURL" replay what Tarn sent: a JSON body without a Content-Type gets `-H 'Content-Type: application/json'` (curl would have sent a form type), a JSON string body stays JSON-quoted, and "Copy cURL" now includes multipart fields and files and URL-encodes form bodies.
- Every step of the file's `teardown:` now runs under `fail_fast_within_test` / `--fail-fast-within-test`; a failure stopped the rest of it, leaving data behind. Fail-fast still stops setup and each test's steps.
- `events.jsonl` step events (`step_started`, `step_completed`, `capture_failed`) carry `phase`, so a teardown step is no longer mistaken for a test step.
- The language server and the VS Code extension no longer offer a test's captures in the file's `teardown:` (completion, hover, go-to-definition): each test runs on its own copy of the setup captures, so the file's teardown only ever sees the setup's. `tarn validate` already reported such references.
- The language server's step debugger runs a test's teardown before the file's, and the file's teardown gets the setup's captures, as in `tarn run`.
- **Flags behave the same across commands.** New global `-C <DIR>` runs any command as if started in `DIR`. `-j N` turns on `--parallel` (it was silently ignored without it) and `-j 0` is rejected. `tarn env` takes `--format json` like the other commands (`--json` still works). `tarn inspect` takes `--run <id>` like `report`, `failures` and `pack-context`, defaults to the latest run, and finds a file by any spelling of its path (`h.tarn.yaml`, `./h.tarn.yaml` or the absolute path). `tarn import-hurl` no longer overwrites an existing file without `--force`. `--format html` without a path prints the HTML when stdout is piped instead of opening a browser. Contradictory flags are errors instead of one being ignored: `--select` with `--test-filter` / `--step-filter`, and `--report-json` with `--no-last-run-json`.
- Reports no longer name files `/repo/./tests/x.tarn.yaml` when tarn runs without a path.
- A run ends with two lines on stderr (`run id:` and `run artifacts:`) instead of four: the archive's `report.json` and the `.tarn/last-run.json` copy are no longer announced on their own (twice as "json report saved"). A path you pass with `--report-json` or `--format json=PATH` is still announced.
- Human output shows the first 300 characters of a failed step's response body (redacted), so the server's error message is visible without `--format llm` or `-v`. A flat `steps:` file no longer prints its name twice.
- JUnit and TAP report skipped steps as skipped: `<skipped message="…"/>` with a `skipped` count on `<testsuites>` / `<testsuite>`, and `ok N - … # SKIP reason`. This covers `if:` / `unless:` skips, `command:` steps without `--allow-exec`, and steps skipped after an earlier failure in their test, which were counted as more failures.
- **`tarn run -h` fits on a screen.** Flags are grouped (Selection, Environment, Output, Execution, Transport and TLS, Artifacts) and `-h` shows one short line per flag; `--help` keeps the details. Internal ticket numbers are gone from the help and from the MCP tool descriptions.

## 0.14.1 — Resolve templates in `multipart` fields (NAZ-470)

`multipart` field values now go through the same template resolution as every other request part. Previously a multipart field shipped its raw text, so `value: "{{ capture.mfg_id }}"` sent the literal string `{{ capture.mfg_id }}` to the server while the identical placeholder inside a JSON `body` resolved correctly.

```yaml
multipart:
  fields:
    - name: "manufacturerId"
      value: "{{ capture.mfg_id }}"          # was sent literally — now resolves
    - name: "documentNumber"
      value: "UC04-DOC-{{ $random_hex(8) }}" # builtins resolve for test isolation
```

### Behavior

- Every string in a `multipart` body is interpolated: field `name`/`value`, and each file's `path`, `filename`, and `content_type`. `{{ env.* }}`, `{{ capture.* }}` (type-coerced to string), and builtins all resolve.
- The resolved values flow into the JSON report and `curl` / `curl-all` export, so output shows what was actually sent rather than raw templates.
- A multipart field that references a missing variable now fails the step with `failure_category: unresolved_template` — the same pre-flight guard already applied to URLs, headers, JSON bodies, and form fields — instead of silently sending a literal `{{ ... }}`.

### Surfaces touched

- `runner::prepare_request` resolves multipart via the new `interpolate_multipart` helper and stores it on `PreparedRequest`; both sending (`execute_prepared_request`) and reporting (`build_request_info`) read that one resolved copy.
- `runner::unresolved_template_step` extends the unresolved-template scan to multipart fields.
- Docs: README **Multipart / File Upload** section documents the interpolation surface.

## 0.14.0 — Load a JSON request body from a file (`body_file`)

Requests can now source their JSON body from an external file instead of inlining it:

```yaml
request:
  method: POST
  url: "{{ env.base_url }}/users"
  body_file: "payloads/create-user.json"
```

`body_file` resolves relative to the test file (matching multipart file paths), parses the file as JSON, and interpolates it exactly like an inline `body` — `{{ env }}`, `{{ capture }}`, and builtins all work inside the file, type-preservingly. It is the direct equivalent of Hurl's `file,…;` body for JSON payloads, easing migration.

### Behavior

- Mutually exclusive with `body` — setting both is a validation error (`tarn validate` / parse, exit 2).
- A missing file or invalid JSON fails that step with `failure_category: parse_error` and the full request context; the run continues rather than aborting.
- The resolved body flows into the JSON report and `curl` / `curl-all` export identically to an inline body.
- Accepts the `body-file` alias; `tarn fmt` normalizes it to `body_file`.

### Surfaces touched

- `model::Request.body_file`, resolved in `runner::prepare_request` via the new `load_body_file` helper.
- Schema `schemas/v1/testfile.json` gains the `body_file` property plus a `not: { required: [body, body_file] }` constraint.
- New runnable example `examples/post-json.tarn.yaml` (+ `examples/payloads/create-user.json`).
- Docs: README **Request Body** section, docs site **Writing Tests**, and the Hurl migration guide.

## 0.13.1 — Per-step `[X/Y]` progress indicator

> The v0.13.0 tag was pushed but the release pipeline rejected it because `editors/vscode/package.json` had not been bumped, so no artifacts shipped. v0.13.1 is the first published release that carries the progress-indicator feature; the changes below are otherwise identical to what v0.13.0 staged.


Every test-phase step now carries a global `[index/total]` position that streams during the run and persists into the final report. The total is computed up front after tag/selector filtering, so running `tarn run --tag smoke` against a 345-step suite that selects 12 will print `[1/12] … [12/12]` — not `[1/345]`. Setup and teardown steps are intentionally excluded; only real test work participates in the sequence.

The counter is a single `Arc<ProgressCounter>` shared across the whole run, so the parallel runner hands out unique positions across rayon workers without coordination. Step indices are stamped onto each `StepResult` so both streaming and batch renderers can display the same `[X/Y]` from one source of truth.

### Visible output

`human` format prefixes the step name with a dimmed `[X/Y]`:

```
 ● users.tarn.yaml

   create user
   ✓ [121/345] POST /users (12ms)
   ✓ [122/345] GET /users/{{id}} (8ms)
```

`compact` format includes the prefix in `FAIL:` lines. `--ndjson` `step_finished` events and the persisted JSON report both carry a new additive `progress: { "index": N, "total": M }` object on test-phase steps; setup/teardown step events omit the key entirely, so consumers can distinguish counted work without parsing the `phase` field.

### Implementation notes

- New `runner::ProgressCounter` (`AtomicU32`) and `runner::count_planned_test_steps(parsed_files, tag_filter, selectors)` source the `Y`.
- New `RunObservers::progress_counter` field plumbs the shared counter into `run_file_with_observers` without changing existing call sites — library callers that don't attach one leave `StepResult.progress_index` and `progress_total` as `None`, and renderers silently omit the prefix.
- `StepResult` now derives `Default` so future fields don't have to be added to every test fixture; ~110 literals across the codebase use `..Default::default()` instead.

## 0.12.1 — Tag-filter and project TLS regression fixes (NAZ-465, NAZ-466)

Two bug fixes for regressions in 0.12.0.

### `tarn run --tag` now actually filters (NAZ-465)

`tarn run --tag <TAG>` was running the full discovered suite instead of only the matching files. `tarn list --tag <TAG>` filtered correctly, so the two surfaces had drifted out of lock-step.

Root cause: the runner's file-level skip guard only fired for simple-format files. Full-format files (with `tests:`) whose every named test group was filtered out still had their `setup:` block executed, so every discovered file showed up in the run summary even though no real test ran.

Fix: extracted `runner::file_matches_tag_filter` and used it on both the `tarn run` and `tarn list` paths so they share one predicate. Files with no matching simple-format steps **and** no matching named test groups now skip setup, tests, and teardown entirely.

### `insecure: true` and `cacert:` from `tarn.config.yaml` reach the runner (NAZ-466)

TLS settings declared in `tarn.config.yaml` (`insecure`, `cacert`, `cert`, `key`, `proxy`, `no_proxy`) were silently dropped when tests were launched via the MCP server (`tarn-mcp`) or the LSP (`tarn-lsp` from VS Code, Neovim, etc.). The CLI path was unaffected.

Root cause: both the MCP and LSP code paths constructed `RunOptions` with `http: HttpTransportConfig::default()` and never merged the project config. The HTTP client was therefore built without the project's TLS bypass / custom CA chain, so requests against self-signed endpoints kept aborting with `UnknownIssuer` even though the user had set `insecure: true`.

Fix:
- `tarn-mcp` now merges `project_config.http_transport()` into the per-file `RunOptions.http` in both `execute_and_persist` and `execute_and_persist_with_selectors`.
- `tarn-lsp` now walks up from the test file to find the project root via `config::find_project_root`, loads `tarn.config.yaml`, and merges its HTTP transport block into the runner's options. Previously the LSP used the test file's parent directory as the project root and ignored project config entirely.

Both fixes have proof-by-side-effect regression tests: pointing `cacert:` at a missing file now surfaces a config error from the runner, demonstrating that the project config truly reaches `HttpClient::new`.

## 0.12.0 — Shell `command:` steps with deny-by-default execution (NAZ-464)

A test step can now run an arbitrary shell command alongside the existing
HTTP step shape. Use this for fixture prep, version stamping, and other
inline scripting that previously required a wrapper around `tarn run`.

```yaml
setup:
  - name: Bump fixture version
    command:
      run: "python3 bin/bump-version.py --version {{ $timestamp }}"
      pass_env: [PATH, PYTHON]
      capture:
        bumped_version:
          stdout_regex: "version=([^\\s]+)"
        exit_status:
          exit_code: true
```

### Security: deny-by-default

`command:` is **inert** unless the run was authorized:

- CLI flag: `tarn run --allow-exec`
- Project config: `allow_exec: true` in `tarn.config.yaml`
- MCP: `"allow_exec": true` in `tarn_run` / `tarn_run_agent` /
  `tarn_rerun_failed` tool params

Without an opt-in, the step is recorded as
`failure_category: skipped_by_policy` with `passed: true` and the child
process is **never spawned**. A freshly cloned repo therefore never
executes shell on a default `tarn run`.

### Env scrubbing

The child process gets a tiny baseline env (`PATH`, `HOME` /
`USERPROFILE`, `TMPDIR` / `TEMP` / `TMP`). Tarn's own `{{ env.x }}`
chain is **never** implicitly forwarded; secrets in
`tarn.env.local.yaml` stay scoped to template interpolation.
Additional parent-process variables must be allowlisted via
`pass_env: [VAR1, VAR2]`.

### Captures

`command.capture:` accepts exactly one source per entry:

- `stdout_regex: "PATTERN"` — capture group 1 (or full match). Misses
  fail the step under `command_failed` unless `optional: true`.
- `exit_code: true` — capture the literal exit code as an integer.

`assert:` and `poll:` are HTTP-only and rejected at parse time on
`command:` steps.

### Surface-area changes

- New `FailureCategory` variants: `skipped_by_policy`, `command_failed`.
- New `ErrorCode::CommandFailed`. Skipped-by-policy is exit-code-neutral
  (run stays green); `command_failed` is treated as a regular failure
  (exit 1).
- JSON report always emits `failure_category` when set, including for
  benign skips on otherwise-passing steps. Lets consumers distinguish
  `skipped_by_condition` / `skipped_by_policy` without re-deriving from
  `response_summary`.
- `tarn list` now marks command steps with a `[command]` suffix in
  human output and a `kind` field in `--format json` output.
- Schemas (`schemas/v1/testfile.json`, `schemas/v1/report.json`) and
  the bundled LSP copy gained `CommandStep`, `CommandCapture`, and the
  two new `failure_category` / `error_code` enum entries.
- `tarn-mcp` tool descriptors expose `allow_exec` on `tarn_run`,
  `tarn_run_agent`, and `tarn_rerun_failed`.
- Skill (`plugin/skills/tarn-api-testing/`) and docs (README,
  `docs/MCP_WORKFLOW.md`) updated with end-to-end coverage.

### Bug fix

- Closes NAZ-432: confirmed Windows `tarn-mcp::env_resolution_parity_*`
  test is green on `main` after the NAZ-423 / 424 / 425 cascade fixes.

## 0.11.7 — Windows CI green + VS Code Marketplace publish unbroken

CI / release-pipeline release. No CLI surface or behavior changes on
Linux or macOS.

- **Windows integration suite fully green** for the first time
  (167/167, was 2/167 before NAZ-422 was opened, 157/167 after the
  stack-overflow fix). Three platform-handling bugs the suite caught
  were genuinely cross-platform issues, not test artifacts:
  - Golden test fixtures (`tarn/tests/golden/*.golden`) now lock to
    LF on every platform via `.gitattributes`. Git for Windows'
    default `core.autocrlf=true` was rewriting them to CRLF, breaking
    `*_report_matches_golden` (NAZ-423).
  - JSON path strings serialized into run artifacts and
    `tarn failures` / `tarn inspect` output now go through a new
    `tarn::path_util::to_forward_slash` helper. Previously
    `Path::display()` leaked native `\` separators into Windows
    artifacts and broke `failures_subcommand_loads_specific_run_by_id`,
    `last_run_json_artifact_is_written_in_human_mode`,
    `rerun_failed_only_reruns_failing_tests_from_latest_run`,
    `rerun_failed_with_explicit_run_id_uses_archive` (NAZ-424).
  - `tarn impact` Direct-edit detection is now separator-agnostic.
    The CLI / `git diff` always emits `/` while Windows discovery
    emits `\`; matches now collapse to `Direct` regardless of which
    side wears which separator (NAZ-425).
- **VS Code Marketplace publish race fixed.** The extension publish
  workflow used to start in parallel with the Rust release and gave
  up after 3 minutes of polling for binaries that take 5–6 minutes
  to build. It now triggers via `workflow_run` once the Rust release
  completes, so the binary release is guaranteed on disk before the
  extension ships. `workflow_dispatch` with a `tag` input is kept
  for manual recovery (NAZ-433).

## 0.11.6 — VS Code Marketplace artwork

VS Code extension changes only; no CLI behavior changes.

- Adds a real 128×128 extension icon and wires it into
  `editors/vscode/package.json` (top-level `"icon"`). The Marketplace
  listing now renders branded artwork instead of the default placeholder.
- Replaces the 1×1 placeholder marketplace banner with a real 1376×400
  brand banner matching `galleryBanner.color`.
- Drops the six 1×1 screenshot placeholders and the placeholder demo
  GIF from `editors/vscode/media/marketplace/`, plus the README image
  references that pointed at them — those slots will come back when
  real editor captures are recorded.
- `editors/vscode/media/marketplace/README.md` is rewritten to document
  the shipped artwork instead of the old placeholder capture plan.

The CLI bump keeps the verify-version-alignment release gate happy and
keeps the VS Code extension's `tarn.minVersion` in lockstep with the
tagged CLI build.

## 0.11.5 — Drop HIVE_INSTALL_DIR backwards-compat alias

Breaking change for the small set of users who set `HIVE_INSTALL_DIR`
to control where `install.sh` placed the tarn binaries. Use
`TARN_INSTALL_DIR` instead. The fallback was introduced in 0.11.4 as a
short-lived rename-transition shim and is now removed; `install.sh`
honors only `TARN_INSTALL_DIR`. README updated to match.

## 0.11.4 — Rename hotfix: complete hive→tarn coverage

Patch release that finishes the `hive`→`tarn` rename started in the
NAZ-426/427/428/429/430 sequence. The bulk renames missed a handful
of references that silently broke real functionality:

- `tarn/src/update.rs` had `REPO_NAME = "hive"` hardcoded, so
  `tarn update` was hitting `github.com/NazarKalytiuk/hive` (404)
  instead of the renamed repo.
- The Zed extension constructed the release-asset filename as
  `hive-{os}-{arch}.{ext}`, but the release pipeline now publishes
  `tarn-{os}-{arch}.{ext}`, so `tarn-lsp` could not be auto-installed
  through the Zed extension.
- Three Cargo.toml files (`tarn`, `tarn-lsp`, `tarn-mcp`) still
  pointed `homepage`/`documentation` at `nazarkalytiuk.github.io/hive/`.
- `scripts/release/render-homebrew-formula.sh` rendered all five
  download URLs against `github.com/NazarKalytiuk/hive`, so the
  generated formula would have produced 404s.
- Five `examples/demo-server/*.tarn.yaml` files still referenced
  the schema at `raw.githubusercontent.com/NazarKalytiuk/hive/main/...`.
- Three documentation surfaces (`docs/TARN_LSP.md`,
  `docs/site/tarn-lsp.html`, the Claude Code plugin README) still
  said "the hive repo".
- Test-only env-var names in `tarn/src/env.rs` (`HIVE_TEST_*`) were
  renamed to `TARN_TEST_*` for consistency.

`HIVE_INSTALL_DIR` is still honored in `install.sh` as a documented
backward-compatible alias for `TARN_INSTALL_DIR`.

## 0.11.2 — Release-pipeline patch for 0.11.0

Hot-fix release for the broken 0.11.0 publish pipeline. Functionally
identical to 0.11.0 for end users; the only deltas are workflow
fixes that let `tarn-mcp`, `tarn-lsp`, and the VS Code extension
actually reach their registries.

(0.11.1 was tagged but never produced any artifacts: a YAML literal-
block indentation bug in the release.yml fix made the workflow file
fail to parse before any job started, so no commit at v0.11.1 ever
reached crates.io, the GitHub releases page, or the VS Code
Marketplace. 0.11.2 lands the version-bump-and-fix on a fresh tag
with the YAML fix applied.)

### Why a hot-fix release instead of re-running 0.11.0

The 0.11.0 tag baked in workflow files with two latent bugs that
only surfaced at publish time:

- `wait_for_crate_version` parsed `cargo search` output, which on
  the runner emits ANSI color codes because release.yml sets
  `CARGO_TERM_COLOR: always`. The grep never matched, so the wait
  always timed out and aborted the publish before `tarn-mcp` and
  `tarn-lsp` could be uploaded.
- The new VS Code extension integration tests (added in 0.11.0)
  expect a `target/debug/tarn` binary, but the workflow had no
  `cargo build` step before invoking them.

Re-running the v0.11.0 jobs would have re-executed the same broken
workflows because tag pushes pin the workflow file to the tagged
commit. 0.11.2 lands the fixes on a fresh tag so the publish
pipeline can finish end-to-end.

### Workflow fixes

- **`release.yml`**: `wait_for_crate_version` now polls the
  crates.io HTTP API directly (`/api/v1/crates/<name>` →
  `crate.max_version`) instead of grepping `cargo search`. The
  authoritative source removes the ANSI dependency, the sparse-
  index propagation lag, and the `cargo search` ranking quirks
  in one move. Retry budget bumped from 6 minutes to 9 minutes.
  The JSON parse uses an inline `python3 -c` so it stays a single
  YAML literal-block line and does not retrip the indentation
  hazard that bricked the v0.11.1 attempt.
- **`vscode-extension.yml` / `vscode-extension-release.yml`**:
  add `dtolnay/rust-toolchain@stable` and
  `cargo build -p tarn -p tarn-lsp` ahead of the integration
  test step so `target/debug/tarn` and `target/debug/tarn-lsp`
  exist when `runTest.ts` looks for them.

No source code or report-schema changes vs. 0.11.0.

## 0.11.0 — Release hardening + failure-category surface

Release-engineering polish on top of the 0.10.0 Agent Loop shipment,
plus a small surface bump in the report schema so the newer
cascade/shape-drift taxonomy is first-class in parser and docs.

### Report schema (`tarn`)

- `failure_category` now enumerates `response_shape_mismatch`,
  `skipped_due_to_fail_fast`, and `skipped_by_condition` alongside the
  existing categories; `error_code` adds `skipped_dependency`.
- `report::json_parse` recognizes the new categories so consumers of
  archived `report.json` files can round-trip them through the
  Rust types.
- Human-format failure grouping labels `response_shape_mismatch` steps
  as "Response shape mismatch" instead of falling back to a generic
  assertion label.

### Release + CI hardening

- Release workflow validates that `tarn`, `tarn-mcp`, and `tarn-lsp`
  all declare the tag version, and that `tarn-mcp`/`tarn-lsp` depend
  on the same `tarn` version — prevents skewed publishes.
- `publish-crates` job publishes in dependency order with a
  `cargo search`-based index wait between crates and treats "already
  uploaded" as success, so a partial publish can be safely retried.
- `release`, `publish-crates`, and `docker` jobs are now gated on
  `refs/tags/v*` so manual `workflow_dispatch` smoke runs can exercise
  `build` in isolation without accidentally cutting a release.
- CI runs `cargo audit`, the full `tarn` integration suite, and
  `cargo test -p tarn-lsp`; release binaries now include `tarn-lsp`.
- VS Code extension CI adds `npm audit --omit=dev` and integration
  tests; `RELEASE_VERIFICATION.md` documents the expanded gate.

### Installers

- `install.sh` and `action-install.sh` install `tarn-lsp` alongside
  `tarn` and `tarn-mcp` when the binary is present in the archive.

### Docs

- README, `plugin/skills/tarn-api-testing/SKILL.md`, and
  `docs/site/ai-workflows.html` list the full failure-category
  taxonomy and the new diagnosis-loop branch for response-shape
  drift.

## 0.10.0 — Agent Loop: artifact-oriented runs, root-cause-first diagnostics, MCP parity (NAZ-400..416)

Ships the Agent Loop epic (NAZ-409): every `tarn run` now persists an
immutable archive under `.tarn/runs/<run_id>/` with `report.json`,
`summary.json`, `failures.json`, `state.json`, and a streaming
`events.jsonl` so a failed run is triagable from disk without replay.
Diagnostics lead with root-cause-first fingerprinting plus
response-shape drift detection that proposes replacement JSONPaths,
and cascade fallout collapses under its upstream root cause instead
of inflating failure counts. Nine new CLI surfaces land in this
release — `tarn failures`, `tarn rerun --failed`, `tarn inspect`,
`tarn diff`, `tarn report`, `tarn lint`, `tarn impact`,
`tarn scaffold`, `tarn pack-context`, plus `tarn run --agent` — and
`tarn-mcp` reaches full CLI parity through artifact-oriented tools so
an agent can drive the whole impact → scaffold → run → inspect → fix
loop without shell fallbacks.

### Runner + CLI (`tarn`, unless marked otherwise)

Bullets below cover the `tarn` crate unless explicitly flagged
otherwise. Two bullets (NAZ-407, NAZ-416) affect `tarn-mcp`; NAZ-408
is docs-only.

#### Artifact & reporting pipeline (NAZ-400, NAZ-401, NAZ-403, NAZ-404, NAZ-405)

- **Immutable per-run artifact directories (NAZ-400).** Every `tarn run`
  now writes its JSON report and `state.json` into
  `.tarn/runs/<run_id>/`, where `<run_id>` is a stable identifier of
  the form `YYYYmmdd-HHMMSS-xxxxxx` (6 hex chars of random suffix to
  break same-second ties). A second run no longer destroys the
  previous run's debugging context — the archive is append-only and
  compares cleanly between runs. The existing `.tarn/last-run.json`
  and `.tarn/state.json` paths are preserved as pointers to the most
  recent run so tooling that already reads them keeps working. The
  CLI announces `run id:` and `run artifacts:` on stderr at the end
  of every run; both files embed the same `run_id` so automation can
  correlate archives without string-matching on paths.
  `--no-last-run-json` now suppresses both the pointer and the
  per-run directory (the transient-run behavior it already
  advertised).
- **Triage artifacts `summary.json` and `failures.json` (NAZ-401).**
  Every run now also writes a condensed `summary.json` (run id,
  timings, exit code, total/failed counts, list of failed files) and
  a `failures.json` (one entry per failing step with file/test/step
  coordinates, failure category, message, request method/url,
  response status, a ~500-char redacted body excerpt, and — when
  trivially derivable — a `root_cause` pointer for cascade skips).
  Both land next to `report.json` under `.tarn/runs/<run_id>/` and
  are mirrored to `.tarn/summary.json` / `.tarn/failures.json` as
  discoverability pointers. A failed run can now be triaged from
  `failures.json` alone, without parsing the full report; the full
  report stays available for deep inspection. Both artifacts are
  emitted unconditionally (passing runs still produce
  `failures: []`) so tooling can key off stable filenames, and both
  are suppressed under `--no-last-run-json`.
- **`tarn rerun --failed` reruns only the failing subset (NAZ-403).**
  New subcommand that reads `failures.json` from a prior run and
  executes just the `(file, test)` pairs that failed. `--failed`
  is required (so `tarn rerun` never silently becomes a full run);
  `--run <run_id>` selects a specific historical archive under
  `.tarn/runs/<id>/failures.json`, otherwise the workspace-level
  latest-run pointer at `.tarn/failures.json` is used. Granularity
  is test-level (a failing `FILE::TEST` becomes one selector);
  setup/teardown failures escalate to a whole-file rerun because
  their fixtures feed every test in the file. User-supplied
  `--select` / `--test-filter` compose with the rerun selection
  (union), so additional narrowing still works. The command prints
  `rerun: selected N tests from run <id>:` followed by a bullet
  list of `FILE::TEST` labels (truncated at 20 with `…and M more`)
  on stderr before dispatching to the runner. The rerun produces a
  fresh run artifact set — its own `run_id`, `report.json`,
  `summary.json`, `failures.json`, `state.json`, and refreshed
  `last-run.json` pointer — and stamps the source provenance onto
  both `report.json` and `summary.json` under a new `rerun_source`
  field (`{run_id, source_path, selected_count}`) so automation can
  chain reruns. A source run with no failures exits 0 with
  `rerun: no failing tests to rerun` and does not create an empty
  archive. Source lookup is anchored at the current workspace root;
  `cd` into the project before invoking the command if you have
  moved away.
- **Built-in concise report subcommand `tarn report` (NAZ-404).**
  New CLI subcommand that re-renders a prior run's persisted
  `summary.json` + `failures.json` without re-running the tests,
  replacing external helper scripts (such as `parse-results.py`) in
  the common local-debugging loop. `tarn report` reads the
  workspace-level pointers at `.tarn/summary.json` /
  `.tarn/failures.json` by default; `--run <run_id>` (with the same
  `last` / `latest` / `@latest` / `prev` / bare-id aliases supported
  by `tarn inspect` and `tarn diff`) opens any historical archive
  under `.tarn/runs/<run_id>/`. `--format concise` (the default)
  prints a one-line verdict header followed — on failing runs — by
  up to 10 root-cause groups (reusing the NAZ-402 fingerprinting so
  cascade fallout collapses into `└─ cascades: N skipped` rather
  than inflating the group count), with a trailing
  `…and N more groups (run \`tarn failures\` for full list)` when
  the run has more. `--format json` emits a stable envelope
  (`schema_version: 1`) with totals, failed counts, and a
  `groups_truncated` / `groups_total` pair so agents can paginate or
  fall back to `tarn failures`. Color output is honored on a TTY and
  suppressed automatically on a pipe (plus `--no-color` for explicit
  override), mirroring the llm renderer. Exit codes: 0 when the
  loaded `failures.json` is empty, 1 when it has any failure, 2 on
  missing / malformed artifacts or an unknown `--run <id>`.
- **`tarn inspect` and `tarn diff` for run drill-down and comparison
  (NAZ-405).** `tarn inspect <run_id> [target]` loads
  `.tarn/runs/<run_id>/report.json` and renders a run / file /
  test / step view depending on the `FILE[::TEST[::STEP]]` address
  passed — so opening a single failing step no longer needs `jq`
  against the full report. Run id aliases `last` / `latest` /
  `@latest` / `prev` are supported (`prev` resolves to the archive
  immediately before the latest). The run-level view accepts
  `--filter-category <cat>` to narrow the listed failed files to
  those carrying a failure in the given category; pass
  `--fail-on-failure` to exit 1 when the inspected entity is
  failing. `tarn diff <run_a> <run_b>` loads both runs'
  `summary.json` and `failures.json`, computes the totals delta,
  and classifies failure fingerprints (reusing the grouping
  machinery from `tarn failures`) into `new` (only in B), `fixed`
  (only in A), and `persistent` (both). `--file`, `--test`, and
  `--filter-category` compose additively against the root-cause
  coordinates so diffs can be scoped to a single suite. Both
  subcommands support `--format human|json` with a stable JSON
  envelope (`schema_version` 1). Exit codes: 0 on success, 2 on
  unknown run id / missing artifact / parse error.

#### Diagnostics & agent loop (NAZ-402, NAZ-412, NAZ-413, NAZ-414, NAZ-415)

- **`tarn failures` groups failures by root cause and suppresses
  cascades (NAZ-402).** New top-level subcommand that loads a prior
  run's `failures.json` (defaulting to `.tarn/failures.json`, or the
  archive at `.tarn/runs/<id>/failures.json` with `--run`) and groups
  entries by a stable fingerprint. Status mismatches key off expected
  vs actual plus method and a UUID/digit-normalized URL path; body
  JSONPath misses split between `missing` and `value_mismatch`;
  connection/timeout errors key off host + coarse kind; unknown shapes
  fall back to a deterministic `unclassified` bucket. Cascade
  categories (`skipped_due_to_failed_capture`, `skipped_due_to_fail_fast`)
  are never fingerprinted — they attach as `blocked_steps` to the
  group they came from (via the `root_cause` pointer NAZ-401 writes,
  or a same-test fallback), so repeated fallout no longer dilutes the
  signal. Renders human-readable output by default (with
  `--include-cascades` to expand the blocked list) and a stable JSON
  envelope with `--format json`; exit code 0 on a clean archive, 1
  when failures exist, 2 on load/parse errors. The fingerprinter is
  exposed as a library (`tarn::report::failures_command`) so
  `tarn report`, `tarn diff`, `tarn run --agent`, and the MCP
  `tarn_last_root_causes` tool all group failures the same way.
- **Streaming run lifecycle events to `events.jsonl` (NAZ-413).**
  Every `tarn run` now also writes an append-only NDJSON stream to
  `.tarn/runs/<run_id>/events.jsonl`, mirrored to `.tarn/events.jsonl`
  as a convenience pointer. Each line is one event; consumers tail
  the file to react to failures as they happen rather than waiting
  for `report.json` to land. The envelope is stable and versioned
  (`schema_version: 1`, plus `run_id`, UTC `ts`, monotonic 0-based
  `seq`), and every event carries `file_id` / `test_id` (8-hex
  truncation of SHA-256) so lines correlate with `failures.json`
  entries and the full report after the fact. Emitted kinds:
  `run_started`, `file_started`, `file_completed`, `test_started`,
  `test_completed`, `step_started`, `step_completed`,
  `capture_failure`, `polling_timeout`, `run_completed`. Bodies and
  headers are intentionally absent — the stream is a correlation
  spine, not a payload transport. Each write flushes so an early
  crash still produces a correct line-bounded prefix; parallel
  workers serialize through one mutex, with `seq` providing the
  total order readers should sort by. `--no-last-run-json`
  suppresses both the archive file and the pointer, matching
  existing transient-run semantics.
- **Response-shape drift detection with candidate fix paths
  (NAZ-415).** A body-assertion or capture JSONPath miss on a JSON
  object response now runs a pure tail-segment heuristic that
  proposes replacement paths: `$.uuid` missing on
  `{"request": {"uuid": "…"}}` suggests `$.request.uuid` at high
  confidence, `$.data.items[0].id` on `{"items":[…]}` suggests
  `$.items[0].id` at medium confidence. When at least one candidate
  is high confidence the failure is reclassified from
  `assertion_failed` / `capture_error` to a new
  `response_shape_mismatch` category; lower-confidence drift keeps
  the original category but still carries the observed shape and
  candidates on a new `response_shape_mismatch` field of each
  `failures.json` entry. `tarn failures` groups drift by
  `shape_drift:<expected_path>:<observed_keys_hash>` so one
  contract change surfaces as a single group across every file
  that hit it, and cascade fallout of drift still points its
  `root_cause` back at the drift step so agents can trace blocked
  skips to the real cause.
- **Agent-oriented compact run payload `tarn run --agent` (NAZ-412).**
  New flag on `tarn run` that emits a single `AgentReport` JSON
  object on stdout — run id, pass/fail status, exit code, totals,
  root-cause-first failure groups (reusing the NAZ-402 fingerprinter
  so `tarn failures` and the agent payload agree), per-cause
  request/response excerpts capped at 300 chars, the full NAZ-415
  `response_shape_mismatch` hint, a `cascaded_steps` list that
  folds downstream `skipped_due_to_failed_capture` noise under its
  upstream root cause, and up to three machine-dispatchable
  `next_actions` per cause (`replace_jsonpath` first when a
  high-confidence drift candidate exists, always an `inspect_step`
  command, plus `rerun_failed` when there are ≥2 causes and
  `check_server_reachable` for network failures). Root causes are
  capped at 10 with a `notes` entry pointing to `tarn failures`
  for the full list. Stdout is the AgentReport only; normal
  stdout-bound formatters are suppressed, progress is silenced, and
  stderr still prints `run id:` and `run artifacts:` so humans
  watching the run see progress. File-bound `--format` targets
  compose; `--agent` refuses combination with `--ndjson`, `--watch`,
  or another stdout-bound non-JSON format with exit code 2.
  Payload is `schema_version: 1` so MCP / agent clients can depend
  on the envelope.
- **Minimum remediation bundles `tarn pack-context` (NAZ-414).**
  New CLI subcommand that reads a run's persisted `summary.json` +
  `failures.json` (and opportunistically `report.json` / `state.json`)
  and emits a compact, deterministic payload carrying the same
  small bundle of context an agent needs after a failed run: failed
  YAML snippets (re-extracted from source with the parser's line
  locations so the exact failing step block is surfaced verbatim
  with two lines of leading context, capped at 40 lines), request
  and response excerpts for only the failing steps, captures
  lineage (produced by the failing step, `consumed_by` later steps
  via `{{ capture.X }}` interpolation, `blocked` from cascade
  assertions and shape-drift diagnoses), related same-test cascade
  fallout, and a rerun command + selector per entry. `--failed`
  (default), `--file`, and `--test` filters compose as AND and are
  repeatable. `--run <id>` reads any historical archive (`last` /
  `latest` / `@latest` / `prev` aliases honored); without it the
  workspace-level pointers under `.tarn/` are used. `--format json`
  (default) emits a stable envelope (`schema_version: 1`);
  `--format markdown` renders the same data as headings + fenced
  YAML + bullet lists. `--max-chars N` caps serialized output
  (default 16000) and trims lowest-priority sections first
  (markdown-only snippet stripping past entry 3 → drop
  `consumed_by` past 3 per entry → drop `related_steps` past 3 per
  entry → truncate response bodies → drop entries past the 10th)
  with a trailing `notes` entry pointing to the full `report.json`
  when anything was cut. Source files edited since the run degrade
  gracefully with a `yaml_snippet_warning: "source changed since
  run"` instead of blocking the whole command. Exit codes: 0 on
  success, 2 on unknown run id / missing artifacts / parse error.

#### CLI UX & workflows (NAZ-404, NAZ-406, NAZ-408)

- **`tarn lint` with eight structural reliability rules (NAZ-406).**
  New subcommand separate from `tarn validate` — validate answers
  "will this parse?"; lint answers "will this test fall over next
  month?". Ships eight rules with stable ids: TL001 (positional
  capture on a shared list endpoint), TL002 (same-list capture
  reused across tests in a file), TL003 (polling with a weak stop
  condition — no body assertion, broad status shorthand), TL004
  (mutation step asserts a body but no status), TL005 (shorthand
  `"2xx"` status on a step whose name implies a specific code like
  201/204), TL006 (capture from response body with no body
  assertion to anchor shape drift), TL007 (duplicate named test
  within a file — correctness error), and TL008 (hard-coded
  absolute URL). Severity is bucketed into `error` (TL007),
  `warning` (TL001..TL004), and `info` (TL005, TL006, TL008). CLI
  supports `--format human|json`, `--severity error|warning|info`
  (default `warning`), `--lint-allow-absolute-urls`, and
  `--no-default-excludes` for discovery parity with `run`. JSON
  output carries a stable `schema_version: 1` envelope with
  `files_scanned` and an array of `findings` whose entries include
  `rule_id`, `severity`, `file`, `line`, `column`, `step_path`
  (`FILE::TEST::STEP` for jump-to-source), `message`, and `hint`.
  Exit codes: 0 when no findings reach the threshold, 1 when
  findings at or above threshold exist, 2 on I/O or parse error.
  Each rule lives in its own `src/lint/tl00N_*.rs` module with
  per-rule unit tests; the orchestrator runs all rules, merges and
  sorts findings by `(line, rule_id)`, and hands the result to the
  CLI for rendering.
- **Failures-first debugging workflow in docs + skill (NAZ-408,
  docs-only).** The `tarn-api-testing` skill, README, AI workflow
  demo, troubleshooting guide, docs index, and MCP workflow doc now
  lead with the canonical failures-first loop
  (`validate → run → failures → inspect last FILE::TEST::STEP →
  patch → rerun --failed → diff prev last`) and deprecate
  full-`report.json` parsing to a last-resort path. Agents are
  explicitly instructed never to slurp `report.json` when
  `failures.json` suffices, never to open cascade skips
  (`skipped_due_to_failed_capture`) individually, and to rule out
  response-shape drift before blaming business logic. A
  reusable "reopen-request" incident walkthrough (mutation response
  changed from `{"uuid": "..."}` to `{"request": {"uuid": "..."}}`
  → capture path needs to move from `$.uuid` to `$.request.uuid` +
  envelope type assertion) lands in `docs/TROUBLESHOOTING.md` and
  the skill. Mutation-response vs read-response conventions are
  documented so tests default to asserting the envelope on `POST`/
  `PUT`/`PATCH` responses.

#### Code generation & test discovery (NAZ-410, NAZ-411)

- **`tarn impact` maps changes to test targets (NAZ-410).** New CLI
  subcommand that answers "what should I run next for this change?"
  without executing any tests. Accepts four additive input flavors:
  `--diff` (reads `git diff --name-only HEAD` in the CWD), `--files
  PATH[,…]`, `--endpoints METHOD:PATH[,…]` (e.g.
  `GET:/users/:id,POST:/users`), and `--openapi-ops ID[,…]`. At
  least one source is required (exit 2 otherwise). Matching is a
  ranked sum of boring per-signal heuristics — URL method+path
  equality after normalizing query strings, scheme+host, leading
  `{{ env.* }}`, and concrete UUID / integer / `{id}` / `:id` /
  `{{ capture.x }}` segments (high, weight 40); path prefix match
  on the same method (medium, 15); shared `openapi_operation_ids`
  (high, 38; new optional `Vec<String>` field on `TestFile`
  persisted via serde `#[serde(default)]`); tag token synthesized
  from the endpoint path (medium, 12); direct edit to a
  `.tarn.yaml` (high, 50); shared topic directory segment between
  a changed source file and a test file (medium, 10, with
  `src`/`tests`/`lib`/… treated as non-informative); `include:` /
  multipart fixture reference match via literal substring search in
  the test's raw YAML (medium, 8); and a last-resort name-token
  substring hit on test file name / test name / step URL (low, 3).
  Output is available as `--format human` (grouped by confidence,
  one line per match, tailed with an advice section) or
  `--format json` (stable `schema_version: 1` envelope with
  `inputs`, `matches[]` carrying `file` / `test` / `confidence` /
  `score` / `reasons[]` / `run_hint.command`, `low_confidence_only`
  boolean, and `advice[]`). `--min-confidence low|medium|high`
  filters the result set post-scoring. `--path` narrows test
  discovery and `--no-default-excludes` disables the standard
  ignore list; otherwise the same discovery contract as `tarn run`
  applies. Advice messages call out weak signals explicitly —
  empty results get "provide `--endpoints` or narrow `--path`",
  low-only results get "declare `openapi_operation_ids:` to
  strengthen the signal", and any `--openapi-ops` call on a suite
  without declarations gets "adopting the field sharpens impact
  analysis". Exit codes: 0 on success, 2 on missing inputs /
  invalid `METHOD:PATH` / git or filesystem errors.
- **`tarn scaffold` bootstraps a valid `.tarn.yaml` skeleton
  deterministically (NAZ-411).** New CLI subcommand that turns one
  of four inputs — an OpenAPI operation id
  (`--from-openapi SPEC --op-id ID`), a raw `curl` command
  (`--from-curl FILE`, backslash-continuations folded and
  `$VAR` / `${VAR}` rewritten to `{{ env.VAR }}`), an explicit
  method + URL pair (`--method M --url U`), or a previously
  recorded fixture (`--from-recorded PATH`, accepts a file, a step
  directory auto-picking `latest-passed.json` / the newest history
  entry, or the legacy `request.json` + `response.json` split
  form) — into a scaffold-quality Tarn file with the request
  block, default headers/body shape where known, a placeholder
  `status: 2xx` + `body: $: { type: object }` assertion, obvious
  id-shaped captures pulled from the response schema / recorded
  response, and a machine-greppable `# TODO:` comment on every
  inferred-but-unverified field (categories: `env`, `method`,
  `url`, `path_param`, `headers`, `auth`, `body`, `assertion`,
  `capture`). Exactly one input mode is required (exit 2 on zero
  or multiple). `--out PATH` writes to disk; default is stdout.
  `--force` is required to overwrite an existing `--out`.
  `--name NAME` overrides the inferred top-level `name:`.
  `--format yaml` (default) emits the skeleton itself; `--format
  json` emits a stable `schema_version: 1` envelope carrying
  `source_mode`, the inferred request (method / url / headers /
  body_shape / response_captures / response_shape_keys /
  path_params), every TODO with final 1-based `line` number, the
  YAML as a string, and a `validation.parsed_ok` / `schema_ok`
  round-trip summary. Output is deterministic byte-for-byte across
  runs with identical inputs: headers use `BTreeMap`, body keys
  preserve the input order, captures are rendered sorted, and no
  clock / RNG state is read at scaffold time (random placeholders
  emit Tarn built-in names like `$uuid_v4` / `$random_hex(8)` so
  resolution happens under the faker seed at run time, not at
  scaffold time). Every generated file round-trips through
  `parser::parse_str` before being written — a scaffold that
  produces invalid YAML is reported as an internal bug with the
  offending text attached, never silently persisted. Exit codes:
  0 on success, 2 on bad inputs / I/O errors / round-trip
  validation failures.

### MCP server (`tarn-mcp`) — NAZ-407, NAZ-416

- **MCP parity with the CLI plus artifact-oriented APIs (NAZ-407).**
  The MCP server now writes every run's artifacts under
  `.tarn/runs/<run_id>/` — `report.json`, `summary.json`, `failures.json`,
  `state.json`, `events.jsonl` plus the `.tarn/` pointer files — through
  the same library helpers the CLI uses (`report::state_writer`,
  `report::summary`, `report::agent_report`, etc.) so an MCP-driven run
  is byte-identical to a CLI-driven one for the same inputs. `tarn_run`
  gained a `report_mode` enum (`full`/`summary`/`failures`/`agent`,
  default `agent`) that selects which slice of the run is returned
  inline; every response carries `{run_id, exit_code, report, artifacts}`
  so agents can open the heavy payloads back from disk instead of
  keeping them in context. Five new tools surface the prior work on the
  agent loop: `tarn_last_failures` (grouped failures JSON per NAZ-402),
  `tarn_get_run_artifacts` (paths + existence flags, no payload load),
  `tarn_rerun_failed` (wraps NAZ-403's `RerunSelection` and mints a
  fresh run id/archive), `tarn_report` (concise NAZ-404 view from disk),
  and `tarn_inspect` (NAZ-405 run/file/test/step views). Every handler
  now returns a structured `ToolError { code, message, data }` instead
  of a plain string — error codes live in the reserved `-32050..-32099`
  JSON-RPC server block and are surfaced both as an `isError: true`
  `tools/call` content block and as an embedded `error` object on the
  response envelope. The library helper `tarn::report::compute_exit_code`
  was promoted out of `main.rs` so the CLI and MCP agree on exit-code
  precedence without drift.
- **High-level MCP APIs for the agent inner loop (NAZ-416).** Five new
  tools wrap the prior library work so an agent can drive
  impact → scaffold → run → inspect → fix without shell fallbacks:
  `tarn_impact` (wraps `tarn::impact::analyze` with the same JSON shape
  `tarn impact --format json` emits, plus a structured error for
  missing inputs that carries a hint), `tarn_scaffold` (wraps
  `tarn::scaffold::generate` for all four input modes
  openapi/curl/explicit/recorded, optionally writing the rendered YAML
  to disk with an overwrite guard), `tarn_run_agent` (convenience
  surface over `tarn_run` with `report_mode: agent` pre-selected and
  the full selector grammar — `test_filter`, `step_filter`, `select`,
  `tag` — exposed), `tarn_last_root_causes` (failures-first read that
  returns only the fingerprinted groups from NAZ-402, no cascade noise),
  and `tarn_pack_context` (wraps NAZ-414's remediation bundle with both
  JSON and markdown render targets and the `max_chars` truncation
  budget). `tarn_rerun_failed` now echoes the caller's `env_name`/
  `vars` and the selection slice the runner executed so an agent can
  confirm its own intent without re-parsing. Every new response carries
  `schema_version: 1` — the same version the underlying CLI artifacts
  already emit so a consumer reading both surfaces sees consistent
  versioning. Four new error codes in the reserved `-32050..-32099`
  window (`ERR_IMPACT_INVALID_INPUT`, `ERR_IMPACT_PARSE_FAILED`,
  `ERR_SCAFFOLD_INVALID_INPUT`, `ERR_SCAFFOLD_FAILED`,
  `ERR_PACK_CONTEXT_INVALID_INPUT`) keep domain errors structured
  instead of stringified. The golden `tools-list.json.golden` is
  refreshed with descriptions ending in `equivalent to: tarn …` so
  agents can cross-check behaviour against the CLI.

## 0.9.0 — UUID version assertions & generators, basic faker with seeded RNG

### Runner + CLI (tarn)

- **UUID v4/v7 awareness (NAZ-366).** New body assertions `is_uuid_v4`
  and `is_uuid_v7` sit alongside the existing `is_uuid` (which still
  matches any version). Matching built-ins `$uuid_v4` and `$uuid_v7`
  complement the existing `$uuid` (now an alias for `$uuid_v4`), so
  tests can both generate and verify version-specific UUIDs.
- **Basic faker surface (NAZ-398).** New EN-locale interpolation
  built-ins for realistic payloads: `$email`, `$first_name`,
  `$last_name`, `$name`, `$username`, `$phone`, `$word`, `$words(n)`,
  `$sentence`, `$slug`, `$alpha(n)`, `$alnum(n)`,
  `$choice(a, b, …)`, `$bool`, `$ipv4`, `$ipv6`.
- **Reproducible runs via seeded RNG (NAZ-398).** Set
  `TARN_FAKER_SEED=<u64>` or `faker.seed: <u64>` in `tarn.config.yaml`
  to pin every RNG-backed built-in — including `$uuid`, `$uuid_v4`,
  `$uuid_v7`, `$random_hex`, `$random_int`, and the new faker
  generators — so the same test file produces byte-identical payloads
  across processes. Wall-clock values (`$timestamp`, `$now_iso`, and
  the timestamp prefix of `$uuid_v7`) stay real-time; only the RNG
  path is frozen. The environment variable wins over the config field
  when both are set.

### Editor integrations

- **tarn-lsp + VS Code extension.** Hover and completion surface every
  new built-in and every new assertion, including snippet placeholders
  for the parameterized forms (`$words(n)`, `$alpha(n)`, `$alnum(n)`,
  `$choice(...)`). JSON schema (`schemas/v1/testfile.json`) now
  documents `is_uuid_v4` / `is_uuid_v7`.

## 0.8.0 — Optional captures, conditional steps, LLM/compact output, fixture store, debug surface, parallel safety, and VS Code MCP backend

### Runner + CLI (tarn)

- **Optional / conditional captures (NAZ-242).** Captures now support
  `optional: true` (missing JSONPath → variable unset, not a failure),
  `default:` (numeric, string, or `null` fallback), and `when: { status: ... }`
  (only attempt capture when the response status matches). Step-level
  `if:` / `unless:` expressions skip the whole step when the template
  interpolates to falsy / truthy — truthy rules match empty / `"false"`
  / `"0"` / `"null"` and unresolved `{{ ... }}` placeholders as falsy.
  Optional-unset references produce a distinct "template variable
  'X' was declared optional and not set" error.
- **Step-level `description:` field (NAZ-243).** Optional
  human-readable description on any step (matches file/test-level
  semantics, supports multi-line `|` / `>` YAML). Included in the
  JSON report and rendered dimmed under the step name in human output.
- **LLM and compact output formats (NAZ-349, NAZ-240).** `--format llm`
  emits a grep-friendly verdict line followed by only failing blocks
  with request/response/assertion details — no boxed headers, stable
  ordering. `--format compact` is the middle ground: one-line header,
  per-file badges, inline failure expansion, grouped failure summary.
  When stdout is not a TTY and no `--format` is set, tarn now
  auto-selects `llm` so piping no longer dumps boxed human output. New
  `tarn summary <run.json>` subcommand re-renders a saved JSON report
  without re-running tests (accepts `-` for stdin).
- **Verbose response capture on passing steps (NAZ-244).**
  `--verbose-responses` embeds request/response bodies and resolved
  captures in the JSON report for every step, not just failed ones.
  Per-step `debug: true` opts individual steps in without a global
  flag. Bodies truncate to 8 KiB with a `"...<truncated: N bytes>"`
  marker; `--max-body <bytes>` overrides the cap. Replaces the
  `status: 999` workaround that everyone was using to see passing
  response bodies.
- **Parallel safety markers (NAZ-249).** `serial_only: true` on a file
  or a named test pins the whole file onto the serial worker under
  `--parallel` (file-level isolation remains the unit). `group:
  <name>` buckets files sharing a resource onto the same worker so
  Postgres-hitting tests run sequentially even when other buckets run
  in parallel. Running `--parallel` without `parallel_opt_in: true` in
  `tarn.config.yaml` now prints a one-line warning on stderr;
  `--no-parallel-warning` suppresses it for CI that has already opted
  in via flags.
- **Filter flags for the debug surface (NAZ-256).** `--test-filter
  <name>` and `--step-filter <name-or-index>` narrow a run to a single
  test or step without building a `--select` expression. Synthesizes a
  wildcard selector that applies across every discovered file.
- **Route-ordering diagnostic hint (NAZ-250).** When a status
  assertion fails with a 4xx response whose body carries a textual
  signal ("route not found", "invalid uuid", validation-param error,
  etc.), the report now includes a `note:` line pointing at the
  NestJS-style dynamic-route trap. Hint appears inline in human
  output and as a `hints: [...]` array on the failing status
  assertion in JSON output. New `docs/TROUBLESHOOTING.md` covers the
  pattern.
- **Fixture store writer (NAZ-252).** Every step now writes a fixture
  to `.tarn/fixtures/<file-hash>/<test-slug>/<step-index>/` (redacted
  same as the JSON report), retaining a rolling history (5 by default,
  `--fixture-retention N` overrides) plus a `latest-passed.json` copy
  for every successful run. `--no-fixtures` disables writes. Feeds
  the LSP hover/diff/JSONPath evaluator and the debug-surface `diff
  last passing` command. `.tarn/fixtures/` is gitignored by default.
- **`.tarn/state.json` sidecar (NAZ-257).** Human-readable state
  snapshot written atomically after every run — last-run summary,
  failure list, current debug session, env metadata. Schema-versioned
  so LLM tooling can tail it without breaking when fields evolve.
- **`.tarn/last-run.json` augmented (NAZ-256).** The always-on
  artifact now also records `args`, `env_name`, `working_directory`,
  `start_time`, and `end_time` so "rerun last failures" replays with
  the same env and flags even after the user has changed directories.

### Language server (tarn-lsp)

- **Fixture-driven inline JSONPath evaluator (NAZ-254).** The existing
  `tarn.evaluateJsonpath` custom command now returns a typed
  three-variant result: `{ result: "match", value }` on hit, `{ result:
  "no_match", available_top_keys }` on miss, or `{ result: "no_fixture",
  message }` when no recorded response exists for the step. Hover on a
  JSONPath literal inside `capture:` or `assert.body.*` shows the
  matched value inline against the latest fixture.
- **LLM command surface (NAZ-257).** `docs/commands.json` is the
  authoritative manifest for every stable `tarn.*` command the LSP
  exposes. All commands return `{ schema_version: 1, data: ... }`
  envelopes for forward compatibility. New commands:
  `tarn.explainFailure`, `tarn.getFixture`, `tarn.clearFixtures`.
  `tarn.explainFailure` returns a structured blob (expected vs actual,
  preceding step captures, root-cause hint heuristics for 5xx / auth /
  JSONPath-no-match / unresolved-capture) that agents can paste into a
  reasoning loop without further context.
- **Debug surface (NAZ-256).** New commands:
  `tarn.runFile`, `tarn.runTest`, `tarn.runStep`, `tarn.runLastFailures`
  stream `tarn/progress` notifications during execution.
  `tarn.debugTest` starts a step-through session that publishes
  `tarn/captureState` notifications between steps; agents drive it
  with `tarn.debugContinue`, `tarn.debugStepOver`,
  `tarn.debugRerunStep`, `tarn.debugRestart`, `tarn.debugStop`.
  `tarn.getCaptureState` polls the current snapshot.
  `tarn.diffLastPassing` returns a structured status / headers / body
  diff against the most recent passing fixture, or `{ error:
  "no_baseline" }` when none exists. A new `run_test_steps` callback
  API in the core runner drives the debugger without forking a child
  process.

### MCP server (tarn-mcp)

- **`cwd` parameter on every tool (NAZ-248).** `tarn_run`, `tarn_list`,
  `tarn_validate`, and `tarn_fix_plan` now accept an optional absolute
  `cwd` that drives `tarn.config.yaml`, `tarn.env*.yaml`, include
  paths, and multipart file paths. Defaults to the workspace root the
  MCP client announced during `initialize`, falling back to the server
  process `cwd`. An explicit `cwd` without a `tarn.config.yaml` now
  fails fast with the resolved path in the error message instead of
  silently defaulting — removes the `{{ env.base_url }}` resolution
  bug that forced the team to "always use the CLI" when running via
  Claude Code.

### VS Code extension

- **MCP backend (NAZ-279).** New `tarn.backend: "cli" | "mcp"`
  setting. When set to `mcp`, the extension spawns `tarn-mcp` once per
  workspace and dispatches `tarn_run` / `tarn_list` / `tarn_validate`
  / `tarn_fix_plan` as JSON-RPC calls over stdio, reducing per-run
  latency and sharing process state across commands. NDJSON streaming
  gracefully degrades to final-report polling (documented). When the
  MCP binary is missing, falls back to the CLI with a one-shot
  notification. New `tarn.mcpPath` override for non-standard
  installations. Test Explorer and every other existing feature runs
  unchanged against either backend.
- **Debug panel (NAZ-256).** New `Tarn: Debug Test` and `Tarn: Diff
  Last Passing` commands wired from code lens. A minimal HTML webview
  shows the current step, captures, last response, and assertion
  failures with Continue / Step Over / Rerun Step / Restart / Stop
  buttons. `Tarn: Diff Last Passing` opens a standard VS Code diff tab
  comparing the most recent passing fixture against the current one.

## 0.7.0 — Last-run JSON artifact, discovery excludes, capture cascade, `exists_where`, tarn-lsp YAML gating, and opencode support

### Runner + CLI (tarn)

- **Always-on `.tarn/last-run.json` artifact.** Every run now writes a
  machine-readable JSON report alongside whatever format the human
  asked for, so failed runs can be inspected after the fact without
  rerunning in `--format json`. New `--report-json PATH` override and
  `--no-last-run-json` opt-out. Human-mode runs announce the artifact
  path on stderr.
- **Default directory excludes during discovery.** Test walking now
  skips `.git`, `.worktrees`, `node_modules`, `.venv`, `venv`, `dist`,
  `build`, `target`, `tmp`, `.tarn` by default — no more stale
  worktree copies silently doubling the run. Human-mode prints a
  discovery summary (files found, excluded roots, duplicate `tests/`
  tree warnings). `--no-default-excludes` disables the gate when the
  user genuinely wants the old behavior. Subcommands `run`, `validate`,
  and `list` all accept the flag.
- **Cascading capture-failure skip (NAZ-342).** When a step's capture
  fails, every downstream step referencing `{{ capture.<name> }}` is
  now marked `failure_category: skipped_due_to_failed_capture` with
  `error_code: skipped_dependency`, instead of flooding the report
  with unresolved-template failures. Exit code stays at 3 (the root
  cause is still `capture_error`); the skips do not escalate it.
- **Identity-based array assertions (NAZ-341).** New `exists_where`,
  `not_exists_where`, and `contains_object` (alias) operators under
  `assert.body.<path>`. Use these instead of `$[0]` lookups and exact
  `length:` assertions on shared list endpoints so tests stay green
  when an unrelated writer appends a new row.
- **Capture `where:` predicate filter.** Select array elements by
  `{ field: value }` identity before the `first` transform, so
  captures survive list ordering changes the same way identity-based
  assertions do.
- **Richer poll-timeout diagnostics.** Timeouts now carry the final
  observed `response_status`, `response_summary`, and a `poll final:`
  assertion surfacing the last-seen value so operators can
  distinguish "stuck" from "progressing but never matched" without
  rerunning. Previous behavior left both fields `null` on timeout.
- **New `fail_fast_within_test` config option.**

### Language server (tarn-lsp)

- **New `is_tarn_file_uri` gate on every request handler.** Claude
  Code's and opencode's LSP plugin formats both register servers by
  bare extension (`.yaml` / `.yml`) with no compound-extension or
  glob support, so `tarn-lsp` ends up attached to every YAML buffer
  in any project where the plugin is installed — Kubernetes manifests,
  Compose files, CI configs. Diagnostics, hover, completion,
  definition, references, prepareRename, rename, codeLens, formatting,
  codeAction, and documentSymbol now short-circuit through the
  predicate and return LSP-appropriate empty results for
  non-`*.tarn.yaml` URIs, so `tarn-lsp` stays silent on foreign YAML
  instead of emitting bogus results. Full-lifecycle regression test
  at `tarn-lsp/tests/non_tarn_yaml_gating_test.rs`.

### MCP server (tarn-mcp)

- Tool-call surface extended with `fail_fast_within_test` so the new
  `RunOptions` field threads through MCP-initiated runs.

### Schema (v1)

- `capture.where` object for predicate filters on array results.
- `assert.body.<path>.{exists_where, not_exists_where, contains_object}`.
- Mirrored in `tarn-lsp/schemas/v1/testfile.json` with the existing
  sync-verification test from 0.6.2 keeping them from drifting.

### opencode integration

- **New first-class opencode support.** Tarn is now integrated into
  [opencode](https://opencode.ai) with the same MCP + LSP + skill
  surface Claude Code gets. Since opencode has no plugin installer or
  marketplace for Rust CLIs, integration is config-driven:
  - `opencode.jsonc` at the repo root registers `tarn-mcp` (as
    `mcp.tarn` with `type: "local"`) and `tarn-lsp` (as `lsp.tarn`
    with `extensions: [".yaml", ".yml"]`).
  - `.opencode/skills/tarn-api-testing/` is a relative symlink to the
    canonical `plugin/skills/tarn-api-testing/` — no content
    duplication. Agents running `opencode` inside this repo pick up
    the skill automatically.
  - `editors/opencode/README.md` + `editors/opencode/opencode.example.jsonc`
    document how to mirror the setup in a third-party repo.
- Compound-extension caveat documented throughout: opencode's LSP
  matcher uses `path.parse(file).ext`, so the `tarn` LSP entry claims
  every `.yaml` / `.yml` in the workspace (not just `.tarn.yaml`) —
  the new `is_tarn_file_uri` gate above keeps this from being noisy.
  Install the `lsp.tarn` entry at project level only, not in global
  `~/.config/opencode/config.json`.
- opencode threaded into `README.md`, `AGENTS.md`, `docs/TARN_LSP.md`,
  `docs/MCP_WORKFLOW.md`, `docs/INDEX.md`, `docs/LAUNCH_PLAYBOOK.md`,
  `docs/site/index.html`, `docs/site/mcp.html`, `docs/site/tarn-lsp.html`,
  `plugin/skills/tarn-api-testing/SKILL.md`, and
  `plugin/skills/tarn-api-testing/references/mcp-integration.md`.

### Claude Code marketplace consolidation

- The previously separate `editors/claude-code/.claude-plugin/`
  marketplace is merged into the repo-root
  `.claude-plugin/marketplace.json`, so both `tarn` (MCP + skill) and
  `tarn-lsp` (LSP) ship from a single marketplace. New install flow:
  ```
  /plugin marketplace add NazarKalytiuk/tarn
  /plugin install tarn@tarn
  /plugin install tarn-lsp@tarn --scope project
  ```
  **Breaking:** `tarn-lsp@tarn-lsp` and `tarn-lsp@tarn-plugins` (the
  pre-consolidation plugin identifiers) no longer resolve.
- `plugin/.claude-plugin/plugin.json` version field fixed — it had
  drifted to 0.2.0 while everything else was on 0.6.x; now re-aligned
  to 0.7.0 alongside the rest of the release.

### Housekeeping

- `.gitignore` gates `/.claude/` so Claude Code's session-private
  auto-memory and per-session settings never land in git.

## 0.6.2 — Fix crates.io publish blocker, configure release channels (NAZ-314)

- **Fix `cargo publish -p tarn-lsp`**: the compile-time `include_str!`
  for `testfile.json` reached outside the crate directory, which
  `cargo publish` rejects. Bundled a copy of the schema inside
  `tarn-lsp/schemas/v1/` with a sync-verification test to catch drift.
- **Simplified Dockerfile**: removed the separate `COPY schemas`
  directive now that the schema is embedded in the `tarn-lsp` crate.
- **Release secrets configured**: `CRATES_IO_TOKEN`, `VSCE_PAT`,
  `OVSX_PAT`, `HOMEBREW_TAP_TOKEN`/`HOMEBREW_TAP_REPO`, and
  `DOCKERHUB_USERNAME`/`DOCKERHUB_TOKEN` are now set under GitHub
  Actions repository secrets. First fully automated multi-channel
  release.

## 0.6.1 — Dockerfile hotfix: ship tarn-lsp in the image (NAZ-313)

Patch release. The v0.6.0 `Publish Docker image` release job failed
because the Dockerfile was still on the pre-tarn-lsp workspace shape
— it didn't copy `tarn-lsp/` or the workspace-level `schemas/`
directory that `tarn-lsp/src/schema.rs` includes at compile time,
and it didn't pass `-p tarn-lsp` to `cargo build`. The fix:

- Copy `tarn-lsp/` alongside `tarn/`, `tarn-mcp/`, `demo-server/`.
- Copy `schemas/` so the compile-time `include_str!("../../schemas/v1/testfile.json")` resolves.
- `cargo build --release -p tarn -p tarn-mcp -p tarn-lsp`.
- Final stage `COPY` includes `/usr/local/bin/tarn-lsp` so the
  runtime image ships all three binaries.

Also caught in the process: `tarn-lsp/src/schema.rs`'s
`include_str!` pattern reaches out of the crate directory, which
would also block `cargo publish -p tarn-lsp` if a `CRATES_IO_TOKEN`
were set. Documented in NAZ-313 as a latent follow-up to resolve
before the first crates.io publish. Not user-visible for this
release since the publish job silently skips without a token.

No other changes. Paired with **Tarn VS Code extension 0.6.1** —
version-only bump to stay aligned with the NAZ-288 policy that
requires identical tag, `tarn/Cargo.toml`, and
`editors/vscode/package.json` versions at release time.

## 0.6.0 — Phase L: tarn-lsp shipped + Claude Code plugin + VS Code LSP scaffolding

First coordinated release of the **tarn-lsp** language server, plus a
Claude Code plugin that registers it for `.tarn.yaml` files and the
first scaffolding step of the VS Code extension's migration to a
`vscode-languageclient` front-end.

Paired with **Tarn VS Code extension `0.6.0`** — see
[`editors/vscode/CHANGELOG.md`](editors/vscode/CHANGELOG.md) for the
matching extension release notes. Version alignment policy from
NAZ-288 still holds: `tarn` `0.6.x`, `tarn-mcp` `0.6.x`, `tarn-lsp`
`0.6.x`, and the extension `0.6.x` all ship from the same tag.

### New crate: `tarn-lsp`

A standalone LSP 3.17 stdio server that delivers the same
`.tarn.yaml` intelligence the VS Code extension ships — but to
every LSP client, including **Claude Code**, Neovim, Helix, Zed,
IntelliJ, and any other editor with an LSP bridge. Written in
Rust, zero runtime dependencies (sync `lsp-server` + `lsp-types`,
no tokio), and depends on the `tarn` crate directly — no
subprocess spawn, no IPC over stdout, in-process parser and
validator.

**Phase L1 — read surface (MVP)**

* **Diagnostics** (NAZ-291) — publishDiagnostics on open/save/debounced
  change via `tarn::validation::validate_document`, with ranges
  taken from the NAZ-260 location metadata.
* **Hover** (NAZ-292) — context-aware hovers for `{{ env.* }}`
  (with the full env resolution chain provenance),
  `{{ capture.* }}` (capturing step + JSONPath source),
  `{{ $builtin }}` (signature docs), and top-level schema keys.
* **Completion** (NAZ-293) — `.` / `$` trigger characters. Env
  keys sorted by resolution priority, captures-in-scope for the
  current step, builtin snippets with parameter placeholders,
  top-level YAML schema keys per scope (root/test/step). Graceful
  degradation when the buffer is mid-edit.
* **Document symbols** (NAZ-294) — hierarchical outline
  (file → setup/tests/teardown/top-level steps → step children).
  Ranges match diagnostics exactly, so "jump to symbol" and
  "jump to error" agree.

**Phase L2 — navigation**

* **Go-to-definition** (NAZ-297) — jump from a capture use to its
  declaring `capture:` block in the same test; jump from an env
  use to the key declaration in whichever file wins the
  resolution chain. Shell-expansion / CLI `--var` / named-profile
  vars return empty (no declaration site to jump to).
* **References** (NAZ-298) — same-file per-test for captures;
  workspace-wide for env keys via a new `WorkspaceIndex` with
  cached outlines. 5000-file safety cap + log warning; cache
  invalidated on didChange / didSave / didClose.
* **Rename** (NAZ-299) — `prepareRename` + `rename` for captures
  (per-test, single file) and env keys (every source file in the
  resolution chain + every `.tarn.yaml` use site workspace-wide).
  Identifier grammar `^[A-Za-z_][A-Za-z0-9_]*$` with unicode
  explicitly rejected. Collision detection against existing
  captures in the same test or env keys in the same source file.
* **Code lens** (NAZ-300) — `Run test` and `Run step` above every
  test and step. Stable command IDs `tarn.runTest` /
  `tarn.runStep`. Selector format `FILE::TEST::STEP_INDEX`
  (zero-based), matching Tarn's CLI parser. Extracted
  `tarn::selector` as a public module so the LSP and the VS Code
  extension compose selectors from one source of truth.

**Phase L3 — editing polish**

* **Formatting** (NAZ-302) — whole-document formatting via a new
  public `tarn::format::format_document` library surface. The
  `tarn fmt` CLI is now a one-line wrapper over the same
  function. Range formatting is deliberately not supported.
* **Code action framework + extract env var** (NAZ-303) —
  `textDocument/codeAction` dispatcher + the first concrete
  action, which takes a selected string literal inside a
  `.tarn.yaml` step and lifts it into an env key, creating the
  inline `env:` block if missing and counter-suffixing on
  collision. Shared `tarn-lsp::identifier` helper split out of
  `rename.rs` so both paths validate the same way.
* **Capture-this-field + scaffold-assert-from-response** (NAZ-304)
  — two more code actions plugged into the NAZ-303 dispatcher.
  `capture-this-field` inserts a `capture:` stub from the
  JSONPath literal under the cursor in an assert body, with
  leaf-name derivation (`$.data[0].id` → `id`) and counter
  suffixing on collision. `scaffold-assert-from-response` reads
  the last recorded response from a new sidecar convention
  (`<file>.tarn.yaml.last-run/<test-slug>/<step-slug>.response.json`)
  and generates a pre-typed `assert.body` block.
* **Quick fix via shared `tarn::fix_plan`** (NAZ-305) — surfaces
  `tarn-mcp`'s fix plan machinery as an LSP
  `CodeActionKind::QUICKFIX`. The library was lifted out of the
  MCP tool into `tarn::fix_plan::generate_fix_plan` so the LSP
  and MCP surface share one source of truth. Golden contract
  tests for `tarn_fix_plan` in the MCP tool pass byte-for-byte
  unchanged.
* **Nested schema completion** (NAZ-306) — the completion
  provider now offers schema-aware child keys for cursors nested
  below the top-level / step mapping. Schema walker supports
  `properties`, `items`, `additionalProperties`, local `$ref`,
  and `oneOf` / `anyOf` / `allOf` union descent.
  `patternProperties`, `if` / `then` / `else`, and external refs
  are deferred — the bundled Tarn schema does not use them.
* **JSONPath evaluator** (NAZ-307) — new public
  `tarn::jsonpath::evaluate_path` library function plus two LSP
  affordances. Hover over a JSONPath literal in an `assert.body.*`
  key evaluates the path against the step's last recorded
  response and appends the result inline to the hover markdown.
  `workspace/executeCommand` with command `tarn.evaluateJsonpath`
  lets any LSP client evaluate a JSONPath against either an
  inline `response` value or a step reference.

### Claude Code plugin (NAZ-310)

New `editors/claude-code/tarn-lsp-plugin/` ships a ready-to-use
Claude Code plugin that registers `tarn-lsp` for `.tarn.yaml` /
`.yaml` files via the Claude Code plugin system. A local marketplace
at `editors/claude-code/` lets users install via
`/plugin marketplace add` + `/plugin install`. Documented
compound-extension caveat: the plugin claims all `.yaml` files
(Claude Code's LSP plugin schema doesn't support compound
extensions like `.tarn.yaml`), so install at `--scope project`
in Tarn-focused repos only.

### VS Code extension — Phase V scaffolding (NAZ-309)

Adds `vscode-languageclient` 9.0.1 as a dependency and wires it
into `editors/vscode/src/extension.ts` behind a new
`tarn.experimentalLspClient` window-scoped setting. Default `false`.
When enabled, the extension spawns `tarn-lsp` side-by-side with
the existing in-process providers. **No feature has moved to the
LSP path in this release.** Phase V2 will migrate features one
ticket at a time while this flag soaks; Phase V3 will delete the
direct providers and the flag together. Tracked under Epic
NAZ-308.

### Public API growth (`tarn` crate)

Phase L grew several new public modules on the `tarn` crate that
downstream consumers can now depend on:

* `tarn::validation` — `validate_document(path, source)`.
* `tarn::outline` — `outline_document`,
  `find_capture_declarations`, `find_scalar_at_position`,
  `CaptureScope`, `PathSegment`, `ScalarAtPosition`, etc.
* `tarn::env::EnvEntry.declaration_range`,
  `resolve_env_with_sources`, `inline_env_locations_from_source`,
  `scan_top_level_key_locations`.
* `tarn::selector::format_*` — shared selector composer for
  `FILE::TEST::STEP_INDEX`.
* `tarn::format::format_document` — the formatter library surface
  that `tarn fmt` CLI and `tarn-lsp` both consume.
* `tarn::fix_plan::generate_fix_plan` — the quick-fix engine
  shared with `tarn-mcp`.
* `tarn::jsonpath::evaluate_path` — thin `serde_json_path`
  wrapper for the LSP's JSONPath features.

### Release pipeline (NAZ-311)

`.github/workflows/release.yml` now builds and publishes
`tarn-lsp` alongside `tarn` and `tarn-mcp` — tarball / Windows
zip / Homebrew formula all include the new binary. Fabricated
`documentation` URLs in all three Cargo manifests that pointed at
a non-existent `nazarkalytiuk.github.io/tarn/` path were
corrected to the real docs site at
`nazarkalytiuk.github.io/tarn/`.

### Bug fixes

* **NAZ-295** — `tarn/tests/integration_test.rs` `ProxyServer::start`
  flaked with `AddrInUse` roughly 10% of the time due to a
  classic TOCTOU race in `free_port`: the helper bound a listener
  to `127.0.0.1:0`, read the port, then dropped the listener and
  returned. A parallel test or the kernel's ephemeral pool could
  snatch the port in the gap. New `bind_ephemeral_listener` helper
  keeps the listener alive across the handoff. 0 failures across
  20 consecutive `cargo test --test integration_test` runs
  post-fix.
* **NAZ-312** — `apiSurface.test.ts` golden-snapshot test failed
  on `windows-latest` because Windows git checkouts rewrite text
  files to CRLF by default, and the test compared an LF-normalized
  `src/api.ts` against a raw (CRLF) golden read. Both sides now
  strip `\r\n` → `\n` before comparison.

### Test count

`cargo test` grew from **664** to **1156** tests across the
workspace (+492, ~74% growth). The extension test suites grew
from **233 unit + 81 integration** to **339 unit + 95 integration**.

## 0.5.0 — Phase 6: Coordinated release (NAZ-288)

First release of Tarn cut under the **coordinated-release** policy
introduced by NAZ-288: a single git tag (`v0.5.0`) now triggers both
the Rust binary pipeline (`.github/workflows/release.yml`) and the VS
Code extension publish pipeline (`.github/workflows/vscode-extension-release.yml`).
Both artifacts ship from the same commit, and both declare the same
version number.

Paired with **Tarn VS Code extension `0.5.0`** — see
[`editors/vscode/CHANGELOG.md`](editors/vscode/CHANGELOG.md) for the
matching extension release notes.

### Version alignment policy

Extension `X.Y.*` tracks Tarn `X.Y.*`: the minor number is always
identical, so a user on Tarn `0.5.x` knows any extension `0.5.x` is
tested against their CLI. Patch numbers may diverge — a hotfix to the
CLI can ship as Tarn `0.5.1` against extension `0.5.0` without a
matching extension bump, and vice versa. A new minor always bumps
both sides in lockstep.

The invariant is enforced by a unit test in the extension
(`editors/vscode/tests/unit/version.test.ts`) that cross-reads
`editors/vscode/package.json` and `tarn/Cargo.toml` on every CI pass
and fails the build if they drift. The extension also spawns
`tarn --version` at activation and warns the user if the installed
CLI is older than its declared `tarn.minVersion` field.

### Added

- **`tarn 0.5.0` is the first CLI release paired with a Marketplace
  extension drop.** All earlier CLI releases (`0.1.0 – 0.4.x`) shipped
  standalone with no Marketplace presence.
- **Phase 6 T-tickets bundled into 0.5.0** (shipped across prior
  commits, now cut as a coordinated release):
  - **T54** per-test cookie jar isolation (NAZ-259)
  - **T55** test-file location metadata on JSON report (NAZ-260)
  - **T57** scoped `tarn list --file` discovery (NAZ-261)
  - **T58** `--redact-header` flag (NAZ-262)
  See the `Unreleased` section below for the full per-ticket detail;
  that content has been promoted in this release.

### Changed

- **`tarn/Cargo.toml` version**: `0.4.4 → 0.5.0` (coordinated minor
  bump to join the extension alignment track).

## 0.1.0

- initial public Tarn release
- YAML-based API tests in `.tarn.yaml`
- structured JSON, JUnit, TAP, HTML, and human output
- setup/teardown, captures, cookies, includes, polling, retries, Lua scripting
- GraphQL support
- MCP server (`tarn-mcp`)
- benchmark mode (`tarn bench`)

## 0.4.0

### Bug Fixes

- **Unresolved template detection** (NAZ-233): steps using `{{ capture.x }}` or `{{ env.x }}` that failed to resolve now fail immediately with a clear error (`failure_category: "unresolved_template"`) instead of sending garbled requests with literal `%7B%7B` in URLs
- **Lua `json` global** (NAZ-231): `json.decode(string)` and `json.encode(value)` are now available in Lua scripts — previously `json` was nil at runtime
- **MCP env var resolution** (NAZ-232): `tarn_run` MCP tool now resolves `tarn.env.yaml` from the project root (matching CLI behavior) instead of only looking in the test file's directory

### Improvements

- **AI-optimized JSON output** (NAZ-235, NAZ-234):
  - `response_status` and `response_summary` fields on all steps (passed and failed) — AI agents can see what a passed step returned without forcing a failure
  - `captures_set` field on steps listing which capture variables were set
  - `captures` map on test groups showing all captured values at end of test
  - Response bodies truncated to ~200 chars in `--json-mode compact`
  - `response_summary` provides brief descriptions like `"200 OK: Array[20]"` or `"403 Forbidden: error message"`
- **JSONPath array search** (NAZ-230): documented and tested that wildcard paths (`$[*].field`) with `contains` and filter expressions (`$[?@.field == 'value']`) work in poll `until` assertions for searching object arrays

### Schema

- Added `unresolved_template` to `failureCategory` enum
- Added optional `response_status`, `response_summary`, `captures_set` to step results
- Added optional `captures` to test results

## Before 0.6.0 (shipped without a version heading)

- **Per-test cookie jar isolation** (NAZ-259): new `cookies: "per-test"` file-level mode and `--cookie-jar-per-test` CLI flag clear the default cookie jar between named tests within a file so IDE subset runs and flaky integration suites never see session state from a prior test. Setup and teardown still share the file-level jar. Named cookie jars (multi-user scenarios) are untouched. The CLI flag overrides whatever the file declares, except when the file sets `cookies: "off"` — that always wins. Unknown `cookies:` values now fail parsing with a clear error instead of silently falling back to auto.
- **`tarn validate --format json`**: structured validation output for editors and CI. Emits `{"files": [{"file", "valid", "errors": [{"message", "line", "column"}]}]}`. YAML syntax errors include precise `line` and `column` extracted from `serde_yaml`. Parser semantic errors fall back to `message`-only when no location is known (`line`/`column` are optional). Exit codes unchanged: `0` when every file is valid, `2` otherwise. Unknown format values are rejected with exit `2`. The human format (the default) is unchanged.
- **`tarn env --json` schema polish + redaction**: inline vars declared in `tarn.config.yaml` environments are now redacted when they match `redaction.env` (case-insensitive) so `tarn env --json` never prints literal secrets. Renamed the per-environment file field from `env_file` to `source_file` for consistency with the VS Code extension contract. Environments are sorted alphabetically. Exit code stays `0` on success, `2` on configuration error. Human output is unchanged.
- **`--ndjson` flag**: `tarn run --ndjson` streams machine-readable events to stdout, one JSON object per line. Events: `file_started`, `step_finished` (per step, with `phase` set to `setup` / `test` / `teardown`), `test_finished`, `file_finished`, and a final `done` event carrying the aggregated summary. Failing `step_finished` events include `failure_category`, `error_code`, and `assertion_failures`. Composes with `--format json=path` to write the final report to a file while streaming NDJSON on stdout. In parallel mode, each file's event stream is emitted atomically on `file_finished` to avoid interleaving across files. The default human format is silently suppressed on stdout when `--ndjson` is set; other stdout-bound formats raise an error. Primary consumer: the VS Code extension's live Test Explorer updates.
- **`--select` flag**: `tarn run --select FILE[::TEST[::STEP]]` narrows execution to specific files, tests, or steps. Repeatable (multiple selectors union). ANDs with `--tag`. STEP accepts either a name or a 0-based integer index. Step selection runs only that step with no prior steps — captures from earlier steps will be unset, so prefer test-level selectors for chained flows. Enables editor-driven "run test at cursor" and "rerun failed" workflows.
- **Streaming progress output**: `tarn run` now prints results as each test (sequential) or file (parallel) finishes instead of dumping everything at the end. When stdout is `--format human` the stream writes directly to stdout; when stdout is a structured format (`json`, `junit`, `tap`, etc.) the stream goes to stderr so stdout stays parseable. Parallel mode buffers per file and emits each file atomically to avoid interleaving. Add `--no-progress` to restore batch-only output.
- **`--only-failed` flag**: `tarn run --only-failed` hides passing tests and steps from human and JSON output, keeping only the failures. Summary counts still reflect the full run. Works with streaming too.
- transport and runtime parity work: proxy, TLS controls, redirects, HTTP version selection, richer cookies, form support, custom methods
- richer assertion/capture surface: whole-body diffs, more format/hash operators, status/url/header/cookie/body captures, transform-lite pipeline
- machine-oriented diagnostics: `error_code`, remediation hints, compact/verbose JSON, curl export, richer HTML, golden reporter coverage
- product DX: VS Code extension, `tarn fmt`, improved `tarn init`, docs site, Hurl migration guide, conservative Hurl importer
- project workflow: config defaults/redaction/environments, include params and overrides, auth helpers, impacted watch mode, public conformance suite
- benchmark upgrades: thresholds, exports, and timing breakdowns
