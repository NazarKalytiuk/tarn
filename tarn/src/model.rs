use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Source location pointing at a YAML node (a step's `name:` key or an
/// assertion operator key). All fields are 1-based so they line up with
/// what editors and JSON reports already use elsewhere.
///
/// The field name and shape are fixed by the public JSON report schema and
/// consumed by the VS Code extension via `schemaGuards.ts`; do not rename.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Location {
    /// Absolute path of the source file (matches `FileResult.file`).
    pub file: String,
    /// 1-based line number.
    pub line: usize,
    /// 1-based column number.
    pub column: usize,
}

/// Runtime HTTP transport settings shared by run and bench commands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HttpTransportConfig {
    pub proxy: Option<String>,
    pub no_proxy: Option<String>,
    pub cacert: Option<String>,
    pub cert: Option<String>,
    pub key: Option<String>,
    pub insecure: bool,
    pub http_version: Option<HttpVersionPreference>,
    /// Ask for compressed responses (`--compressed`) where neither the
    /// step nor the defaults say.
    pub compressed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpVersionPreference {
    Http1_1,
    Http2,
}

impl HttpTransportConfig {
    /// Merge project defaults with CLI overrides. CLI wins when provided.
    pub fn merge(project: &Self, cli: &Self) -> Self {
        Self {
            proxy: cli.proxy.clone().or_else(|| project.proxy.clone()),
            no_proxy: cli.no_proxy.clone().or_else(|| project.no_proxy.clone()),
            cacert: cli.cacert.clone().or_else(|| project.cacert.clone()),
            cert: cli.cert.clone().or_else(|| project.cert.clone()),
            key: cli.key.clone().or_else(|| project.key.clone()),
            insecure: cli.insecure || project.insecure,
            http_version: cli.http_version.or(project.http_version),
            compressed: cli.compressed || project.compressed,
        }
    }

    pub fn has_custom_transport(&self) -> bool {
        self.proxy.is_some()
            || self.no_proxy.is_some()
            || self.cacert.is_some()
            || self.cert.is_some()
            || self.key.is_some()
            || self.insecure
            || self.http_version.is_some()
    }
}

#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
pub struct RedactionConfig {
    #[serde(default = "default_redacted_headers")]
    pub headers: Vec<String>,
    #[serde(default = "default_redaction_replacement")]
    pub replacement: String,
    #[serde(default, rename = "env")]
    pub env_vars: Vec<String>,
    #[serde(default)]
    pub captures: Vec<String>,
}

impl Default for RedactionConfig {
    fn default() -> Self {
        Self {
            headers: default_redacted_headers(),
            replacement: default_redaction_replacement(),
            env_vars: Vec::new(),
            captures: Vec::new(),
        }
    }
}

impl RedactionConfig {
    /// Whether the value of the header `name` is masked: an entry of
    /// `headers` names it, or matches it with `*` (see
    /// [`header_matches`]).
    pub fn redacts_header(&self, name: &str) -> bool {
        self.headers
            .iter()
            .any(|pattern| header_matches(pattern, name))
    }

    /// Append extra header names to the effective redaction list without
    /// removing any existing entries. All names are normalized to lowercase
    /// so header matching stays case-insensitive, and duplicates (by
    /// lowercase comparison) are skipped so the list stays tidy.
    ///
    /// This is the single merge point used by the `--redact-header` CLI
    /// flag: callers can widen an already-resolved `RedactionConfig`
    /// (from defaults + `tarn.config.yaml` + test file) without mutating
    /// any persisted configuration.
    pub fn merge_headers<I, S>(&mut self, extra: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for name in extra {
            let trimmed = name.as_ref().trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = trimmed.to_ascii_lowercase();
            if !self
                .headers
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&normalized))
            {
                self.headers.push(normalized);
            }
        }
    }
}

/// Headers masked when no `redaction.headers` is set. `*-token` covers
/// `x-auth-token`, `x-access-token`, `x-csrf-token`, `x-refresh-token`
/// and the like.
pub const DEFAULT_REDACTED_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "ocp-apim-subscription-key",
    "*-token",
];

fn default_redacted_headers() -> Vec<String> {
    DEFAULT_REDACTED_HEADERS
        .iter()
        .map(|name| name.to_string())
        .collect()
}

/// Whether the header `name` matches `pattern`, ignoring case. A `*` in
/// the pattern stands for any run of characters, an empty one included.
pub fn header_matches(pattern: &str, name: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    let name = name.to_ascii_lowercase();
    let Some((prefix, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let Some(mut remaining) = name.strip_prefix(prefix) else {
        return false;
    };
    let mut parts: Vec<&str> = rest.split('*').collect();
    let suffix = parts.pop().unwrap_or_default();
    for part in parts {
        match remaining.find(part) {
            Some(at) => remaining = &remaining[at + part.len()..],
            None => return false,
        }
    }
    remaining.ends_with(suffix)
}

fn default_redaction_replacement() -> String {
    "***".into()
}

/// Top-level test file structure matching .tarn.yaml format.
///
/// Supports two modes:
/// 1. Simple (flat steps): `steps:` at the top level
/// 2. Full (named tests): `tests:` map with named test groups
#[derive(Debug, Deserialize, Clone)]
pub struct TestFile {
    /// Schema version (optional, defaults to "1")
    pub version: Option<String>,

    /// Human-readable name for this test file
    pub name: String,

    /// Optional description
    pub description: Option<String>,

    /// Tags for filtering
    #[serde(default)]
    pub tags: Vec<String>,

    /// Optional OpenAPI operation ids this file exercises. Consumed by
    /// `tarn impact` to map changed operations to tests; absent by default
    /// so adopting the field is additive and never required.
    #[serde(default)]
    pub openapi_operation_ids: Option<Vec<String>>,

    /// The API's OpenAPI 3 document, relative to this file
    #[serde(default)]
    pub openapi: Option<String>,

    /// Inline environment variables with defaults
    #[serde(default)]
    pub env: HashMap<String, String>,

    /// Report-time redaction settings for sensitive headers
    #[serde(alias = "redact")]
    pub redaction: Option<RedactionConfig>,

    /// Default headers/settings applied to every request
    pub defaults: Option<Defaults>,

    /// Setup steps run once before all tests
    #[serde(default)]
    pub setup: Vec<Step>,

    /// Teardown steps run once after all tests (even on failure)
    #[serde(default)]
    pub teardown: Vec<Step>,

    /// Steps run after every test (the flat `steps:` included), with
    /// that test's captures, after the test's own `teardown:`.
    #[serde(default)]
    pub after_each: Vec<Step>,

    /// Named test groups (full format)
    #[serde(default)]
    pub tests: IndexMap<String, TestGroup>,

    /// Flat steps (simple format — mutually exclusive with `tests`)
    #[serde(default)]
    pub steps: Vec<Step>,

    /// Cookie handling mode: "auto" (default), "off", or "per-test"
    #[serde(default)]
    pub cookies: Option<CookieMode>,

    /// When `true`, this file must never run concurrently with other work
    /// under `--parallel`. Used for suites that share mutable state (DB
    /// fixtures, global counters, singletons). The scheduler partitions
    /// serial-only files onto a single worker so they run sequentially
    /// after the parallel-safe set completes.
    #[serde(default)]
    pub serial_only: bool,

    /// Optional resource group name. Files sharing the same group run on
    /// the same worker (serialized within the group, parallelized across
    /// groups). Useful for "all the postgres tests" or "all the S3 tests"
    /// where a shared external resource forces serial ordering per
    /// resource but allows resource groups to run in parallel with each
    /// other.
    #[serde(default)]
    pub group: Option<String>,
}

/// File-level cookie handling mode.
///
/// - `Auto` (default) — single file-scoped jar shared across setup, tests, teardown.
/// - `Off` — cookies disabled entirely for the file.
/// - `PerTest` — the default jar is cleared between named tests so subset runs
///   and flaky suites never see session state from a prior test. Setup and
///   teardown still share the file-level jar. Named jars are unaffected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CookieMode {
    #[default]
    Auto,
    Off,
    PerTest,
}

impl<'de> Deserialize<'de> for CookieMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        match value.as_str() {
            "auto" => Ok(CookieMode::Auto),
            "off" => Ok(CookieMode::Off),
            "per-test" => Ok(CookieMode::PerTest),
            other => Err(serde::de::Error::custom(format!(
                "cookies must be \"auto\", \"off\", or \"per-test\" (got \"{}\")",
                other
            ))),
        }
    }
}

/// A named group of test steps.
#[derive(Debug, Deserialize, Clone)]
pub struct TestGroup {
    pub description: Option<String>,

    #[serde(default)]
    pub tags: Vec<String>,

    #[serde(default)]
    pub steps: Vec<Step>,

    /// Steps that run after the test's own, whether they passed, failed
    /// or were cut short by `fail_fast_within_test`. They see the setup
    /// captures and the captures the test's steps set. Every teardown
    /// step runs, even after one of them fails.
    #[serde(default)]
    pub teardown: Vec<Step>,

    /// `skip: true` or `skip: "reason"`: the test is not run and each of
    /// its steps is reported skipped. `Some("")` for `skip: true`.
    #[serde(default, deserialize_with = "deserialize_skip")]
    pub skip: Option<String>,

    /// `only: true`: of this file's named tests, only those marked
    /// `only` run; the others are reported skipped.
    #[serde(default)]
    pub only: bool,

    /// For a case of a parameterized test (`cases:` / `matrix:`), the
    /// name the test is written under; set by the parser.
    #[serde(skip)]
    pub case_of: Option<String>,

    /// When `true`, this named test must never run concurrently with other
    /// work under `--parallel`. Since Tarn's parallelism unit is the file,
    /// a single `serial_only` test effectively pins the containing file
    /// to the serial bucket — this preserves the existing per-file
    /// isolation invariant (setup/teardown, cookie jars, captures are
    /// file-scoped).
    #[serde(default)]
    pub serial_only: bool,
}

/// `skip:` is `true`, `false` or the reason the test is skipped.
fn deserialize_skip<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match serde_yaml::Value::deserialize(deserializer)? {
        serde_yaml::Value::Bool(true) => Ok(Some(String::new())),
        serde_yaml::Value::Bool(false) => Ok(None),
        serde_yaml::Value::String(reason) => Ok(Some(reason)),
        _ => Err(serde::de::Error::custom(
            "skip must be true, false or the reason the test is skipped",
        )),
    }
}

/// A single test step: one HTTP request + optional capture + assertions.
#[derive(Debug, Deserialize, Clone)]
pub struct Step {
    pub name: String,

    /// Optional human-readable description for this step.
    /// Supports multi-line values via YAML block scalars (`|`, `>`).
    /// Rendered below the step name in human output and included in
    /// the JSON report under the step node.
    pub description: Option<String>,

    /// HTTP request to execute. Mutually exclusive with `command`; the
    /// parser rejects steps that set both, and steps with neither field
    /// fail validation. Optional at the type level so command-only
    /// steps can deserialize through the same `Step` shape.
    #[serde(default)]
    pub request: Option<Request>,

    /// Shell command step (NAZ-464). When present, this step runs a
    /// child process via `sh -c` (Unix) / `cmd /C` (Windows) instead
    /// of issuing an HTTP request. Inert unless the runner was given
    /// `--allow-exec` (CLI) or `allow_exec: true` in `tarn.config.yaml`.
    /// Mutually exclusive with `request`.
    #[serde(default)]
    pub command: Option<CommandStep>,

    /// Captures from the response (JSONPath or header with optional regex)
    /// In the order written: captures are taken, and their failures
    /// reported, in this order.
    #[serde(default)]
    pub capture: IndexMap<String, CaptureSpec>,

    /// Assertions on the response
    #[serde(rename = "assert")]
    pub assertions: Option<Assertion>,

    /// Conditionally run this step only when the interpolated expression is
    /// truthy. Empty / unset / `"false"` / `"0"` / `"null"` are falsy; any
    /// other non-empty value is truthy. Mutually exclusive with `unless`.
    #[serde(default, rename = "if")]
    pub run_if: Option<String>,

    /// Conditionally run this step only when the interpolated expression is
    /// falsy (inverse of `if`). Mutually exclusive with `if`.
    pub unless: Option<String>,

    /// Number of retries on failure (0 = no retries)
    #[serde(default)]
    pub retries: Option<u32>,

    /// Wait before the first retry (e.g. "500ms"; default 100ms). Later
    /// retries wait longer as `retry_backoff` says.
    pub retry_delay: Option<String>,

    /// How the wait between retries grows (default `linear`).
    pub retry_backoff: Option<RetryBackoff>,

    /// Step-level timeout in milliseconds (overrides defaults). On a
    /// `command:` step it limits the child process, which is killed with
    /// everything it started; `defaults.timeout` does not apply there.
    pub timeout: Option<u64>,

    /// Step-level connect timeout in milliseconds (overrides defaults)
    #[serde(alias = "connect-timeout")]
    pub connect_timeout: Option<u64>,

    /// Whether this step should follow redirects (overrides defaults)
    #[serde(alias = "follow-redirects")]
    pub follow_redirects: Option<bool>,

    /// Maximum redirects to follow for this step (overrides defaults)
    #[serde(alias = "max-redirs")]
    pub max_redirs: Option<u32>,

    /// Delay before executing this step (e.g., "500ms", "2s")
    pub delay: Option<String>,

    /// Polling configuration: re-execute until condition is met
    pub poll: Option<PollConfig>,

    /// Lua script to run after HTTP response for custom validation
    pub script: Option<String>,

    /// Per-step cookie control:
    /// - omitted or `true`: use the default cookie jar
    /// - `false`: skip cookies entirely for this step
    /// - `"jar-name"`: use a named cookie jar (for multi-user scenarios)
    pub cookies: Option<StepCookies>,

    /// Clean-up registered when this step has run and set its captures.
    /// It runs when the test ends (for a setup step, when the file does),
    /// the last registered first, before the `teardown:`, and sees the
    /// captures as they stood when it was registered.
    #[serde(default)]
    pub defer: Vec<Step>,

    /// Ask for a compressed response and decode it (overrides defaults).
    pub compressed: Option<bool>,

    /// Load and limits `tarn bench` uses for this step.
    pub bench: Option<BenchSettings>,

    /// When true, record request/response details for this step in the
    /// report even when the step passes. This is a per-step opt-in
    /// equivalent of the global `--verbose-responses` CLI flag, useful
    /// for keeping one hot debugging step loud without enabling verbose
    /// capture across the whole file.
    #[serde(default)]
    pub debug: bool,

    /// Source location of the step's `name:` node in the original YAML.
    /// Populated by `parser::parse_str` after deserialization so downstream
    /// consumers can anchor runtime results on the exact source range.
    #[serde(skip)]
    pub location: Option<Location>,

    /// Source locations of individual assertion keys, indexed by the same
    /// string used in `AssertionResult::assertion` (e.g. `"status"`,
    /// `"duration"`, `"headers.content-type"`, `"body $.name"`).
    /// Populated by `parser::parse_str` after deserialization.
    #[serde(skip)]
    pub assertion_locations: HashMap<String, Location>,
}

impl Step {
    /// Whether this step is a shell-command step (NAZ-464). Mutually
    /// exclusive with `is_request()`; the parser enforces exactly one.
    pub fn is_command(&self) -> bool {
        self.command.is_some()
    }

    /// Whether this step is an HTTP-request step. Mutually exclusive
    /// with `is_command()`.
    pub fn is_request(&self) -> bool {
        self.request.is_some()
    }

    /// Borrow the request payload. Panics for non-request (command)
    /// steps — call sites under the HTTP dispatch path can rely on the
    /// runner having already routed the step.
    pub fn request(&self) -> &Request {
        self.request
            .as_ref()
            .expect("Step::request() called on non-request step")
    }

    /// Borrow the command payload. Panics for non-command steps.
    pub fn command(&self) -> &CommandStep {
        self.command
            .as_ref()
            .expect("Step::command() called on non-command step")
    }
}

/// Step-level cookie control.
#[derive(Debug, Clone, PartialEq)]
pub enum StepCookies {
    /// Enable (true) or disable (false) the default cookie jar.
    Enabled(bool),
    /// Use a named cookie jar.
    Named(String),
}

impl<'de> Deserialize<'de> for StepCookies {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_yaml::Value::deserialize(deserializer)?;
        match value {
            serde_yaml::Value::Bool(b) => Ok(StepCookies::Enabled(b)),
            serde_yaml::Value::String(s) => Ok(StepCookies::Named(s)),
            _ => Err(serde::de::Error::custom(
                "cookies must be true, false, or a jar name string",
            )),
        }
    }
}

/// Capture specification: either a simple JSONPath string or an extended capture.
///
/// The extended variant is boxed so [`CaptureSpec`] itself stays
/// pointer-sized. Without the box, clippy's `large_enum_variant`
/// check fires because every `JsonPath(String)` value would reserve
/// space for the much larger [`ExtendedCapture`] struct. Boxing
/// keeps the discriminant slot small and leaves extension room for
/// future capture fields without every simple capture paying the
/// price in memory.
#[derive(Debug, Deserialize, Clone)]
#[serde(untagged)]
pub enum CaptureSpec {
    /// Simple JSONPath: "$.token"
    JsonPath(String),
    /// Extended capture: from header or JSONPath with optional regex
    Extended(Box<ExtendedCapture>),
}

/// Extended capture specification supporting multiple response sources with optional regex extraction.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct ExtendedCapture {
    /// Capture from a response header (case-insensitive lookup)
    pub header: Option<String>,
    /// Capture from a response cookie by cookie name
    pub cookie: Option<String>,
    /// Capture from body via JSONPath (explicit form)
    pub jsonpath: Option<String>,
    /// Capture from the whole response body string
    pub body: Option<bool>,
    /// Capture from the HTTP response status code
    pub status: Option<bool>,
    /// Capture from the final response URL after redirects
    pub url: Option<bool>,
    /// Optional regex to extract a sub-match (capture group 1)
    pub regex: Option<String>,
    /// Predicate filter for arrays: when `jsonpath` yields an array,
    /// keep only elements whose every field equals (or satisfies the
    /// nested operator map for) the corresponding entry in this
    /// mapping. Combined with `first`/`last`/`count` transforms this
    /// replaces brittle `$[0]` captures from shared list endpoints with
    /// identity-based selection (NAZ-341).
    #[serde(default, rename = "where")]
    pub where_predicate: Option<serde_yaml::Value>,
    /// When true, a missing source (JSONPath with no match, header not
    /// present, regex with no match, etc.) leaves the capture explicitly
    /// unset instead of failing the step. Downstream interpolation of
    /// `{{ capture.X }}` where X was optional-and-unset produces a
    /// distinct "declared optional and not set" error instead of the
    /// generic unresolved-template error.
    #[serde(default)]
    pub optional: Option<bool>,
    /// Default value used when the source yields no match. Implies
    /// `optional: true` — if a default is supplied, missing values never
    /// fail the step.
    ///
    /// Deserialized through [`deserialize_default_value`] so that
    /// `default: null` in YAML becomes `Some(DefaultValue(Null))` —
    /// a bare `Option<serde_yaml::Value>` would treat YAML null the
    /// same way it treats "field absent" and silently drop the user's
    /// "I want a literal null fallback" intent.
    #[serde(default, deserialize_with = "deserialize_default_value")]
    pub default: Option<DefaultValue>,
    /// Only attempt the capture when the response matches this gate.
    /// When present and unmet, the capture is skipped the same way an
    /// optional-unset capture would be (variable unset, no error).
    #[serde(default)]
    pub when: Option<CaptureWhen>,
}

/// Response-shape predicate used by `capture.when` to decide whether a
/// capture should attempt extraction. Today this only gates on status
/// code (reusing the existing `StatusAssertion`), but the struct shape
/// leaves room for future dimensions (e.g. header matchers) without a
/// breaking YAML change.
#[derive(Debug, Deserialize, Clone)]
pub struct CaptureWhen {
    /// Status matcher identical in shape to the assertion `status:`
    /// field — exact code (`201`), shorthand range (`"2xx"`), or
    /// complex spec (`{ in: [200, 201] }`, `{ gte: 400, lt: 500 }`).
    pub status: Option<StatusAssertion>,
}

/// Transparent wrapper around the raw `serde_yaml::Value` a user
/// supplies for a `default:`. The wrapper exists so that `default:
/// null` deserializes to `Some(DefaultValue(Null))` — a bare
/// `Option<serde_yaml::Value>` field collapses the YAML null into
/// serde's `None`, which would silently drop the user's intent.
#[derive(Debug, Clone, PartialEq)]
pub struct DefaultValue(pub serde_yaml::Value);

impl<'de> Deserialize<'de> for DefaultValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_yaml::Value::deserialize(deserializer)?;
        Ok(DefaultValue(value))
    }
}

impl DefaultValue {
    /// Borrow the inner YAML value. Runtime code converts it to a
    /// JSON value via the capture module's `yaml_to_json` helper.
    pub fn as_value(&self) -> &serde_yaml::Value {
        &self.0
    }
}

/// Custom deserializer for `default:` that treats a literal YAML null
/// as `Some(DefaultValue(Null))` rather than `None`. Without this,
/// `Option::deserialize` would collapse both "field absent" and
/// "field present but null" into the same `None`, silently dropping
/// the user's "I want a literal null fallback" intent.
fn deserialize_default_value<'de, D>(deserializer: D) -> Result<Option<DefaultValue>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // When a `default:` key appears, always return `Some(...)`.
    // `#[serde(default)]` on the field still covers the "key absent"
    // path, so this deserializer only ever runs when the user wrote
    // `default: <anything>` in their YAML.
    let value = serde_yaml::Value::deserialize(deserializer)?;
    Ok(Some(DefaultValue(value)))
}

/// Polling configuration: re-execute step until a condition is met.
/// At least one of `max_attempts` and `timeout` bounds it.
#[derive(Debug, Deserialize, Clone)]
pub struct PollConfig {
    /// Assertions that must pass for polling to stop
    pub until: Assertion,
    /// Assertions that end the polling and fail the step as soon as all
    /// of them pass: a state `until` cannot be reached from any more.
    pub fail_when: Option<Assertion>,
    /// Time between attempts (e.g., "2s", "500ms")
    pub interval: String,
    /// Maximum number of polling attempts
    pub max_attempts: Option<u32>,
    /// Longest the polling may take in all (e.g. "30s"): no attempt
    /// starts after it would be exceeded.
    pub timeout: Option<String>,
}

impl PollConfig {
    /// `until` and `fail_when`, if it is set, each with its key.
    pub fn conditions(&self) -> impl Iterator<Item = (&'static str, &Assertion)> {
        let fail_when = self.fail_when.as_ref().map(|c| ("fail_when", c));
        std::iter::once(("until", &self.until)).chain(fail_when)
    }
}

/// How the wait between retries grows, from `retry_delay`.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum RetryBackoff {
    /// delay, 2 × delay, 3 × delay, ...
    #[default]
    Linear,
    /// delay, 2 × delay, 4 × delay, ...
    Exponential,
    /// delay every time
    Constant,
}

impl RetryBackoff {
    /// Milliseconds to wait before retry number `retry` (1 for the first).
    pub fn wait_ms(self, delay_ms: u64, retry: u32) -> u64 {
        let retry = retry.max(1);
        match self {
            RetryBackoff::Linear => delay_ms.saturating_mul(u64::from(retry)),
            RetryBackoff::Exponential => {
                delay_ms.saturating_mul(1u64.checked_shl(retry - 1).unwrap_or(u64::MAX))
            }
            RetryBackoff::Constant => delay_ms,
        }
    }
}

/// Shell-command step (NAZ-464). Executes a child process via the
/// platform shell so users can run arbitrary fixture-prep / version-
/// stamping helpers in setup/teardown without a separate wrapper
/// script. Disabled by default — see `RunOptions::allow_exec`.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
pub struct CommandStep {
    /// Shell command string. Interpreted by `sh -c` on Unix and
    /// `cmd /C` on Windows. Templates (`{{ env.x }}`, `{{ capture.x }}`,
    /// `{{ $timestamp }}`) are interpolated before the shell sees the
    /// string. Required.
    pub run: String,

    /// Allowlist of environment variable names forwarded to the child
    /// process. The default child env is intentionally minimal
    /// (`PATH`, `HOME`/`USERPROFILE`, `TMPDIR`/`TEMP`/`TMP`); any
    /// additional variable from the parent process is forwarded only
    /// when listed here. Tarn's own env chain (`{{ env.x }}` /
    /// `{{ capture.x }}`) is *never* implicitly mapped to shell env —
    /// secrets in `tarn.env.local.yaml` stay scoped to template
    /// interpolation.
    #[serde(default, alias = "pass-env")]
    pub pass_env: Vec<String>,

    /// Working directory for the child process, relative to the project
    /// root (or absolute). Defaults to the project root (nearest directory
    /// with `tarn.config.yaml` / `tarn.env.yaml`, else the test file's
    /// directory) so `python3 bin/...` resolves the same way as for a
    /// manual invocation from the repo root.
    pub workdir: Option<String>,

    /// Capture spec extracting values from the child process result.
    /// Captures behave like the existing HTTP-step capture map: the
    /// extracted value lands under `capture.<name>` for downstream
    /// templates.
    #[serde(default)]
    pub capture: indexmap::IndexMap<String, CommandCaptureSpec>,
}

/// Capture spec for command-step results. Either pull capture group 1
/// out of stdout via regex, or capture the literal exit code.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
pub struct CommandCaptureSpec {
    /// Regex applied to stdout. The first capture group is captured;
    /// when no group is declared the full match is captured. A miss
    /// fails the step under `failure_category: command_failed` unless
    /// `optional: true` is set.
    #[serde(alias = "stdout-regex")]
    pub stdout_regex: Option<String>,

    /// Capture the child process exit code (i32). Mutually exclusive
    /// with `stdout_regex`.
    #[serde(default, alias = "exit-code")]
    pub exit_code: bool,

    /// When true, a missing source (regex with no match) leaves the
    /// capture explicitly unset instead of failing the step. Mirrors
    /// the HTTP capture semantics — downstream `{{ capture.x }}`
    /// references resolve to the optional-unset error rather than a
    /// generic interpolation failure.
    #[serde(default)]
    pub optional: bool,
}

/// HTTP request definition.
#[derive(Debug, Deserialize, Clone)]
pub struct Request {
    pub method: String,
    pub url: String,

    #[serde(default)]
    pub headers: HashMap<String, String>,

    /// Optional auth helper. Explicit Authorization headers still win.
    pub auth: Option<AuthConfig>,

    /// Request body — can be any JSON-compatible value
    pub body: Option<serde_json::Value>,

    /// Request body loaded from an external file, resolved relative to the
    /// test file's directory. The file is parsed as JSON and interpolated
    /// exactly like an inline `body` (`{{ env.x }}`, `{{ capture.x }}`,
    /// builtins, type-preserving). Mutually exclusive with `body`.
    #[serde(alias = "body-file")]
    pub body_file: Option<String>,

    /// URL-encoded form body sent as application/x-www-form-urlencoded
    #[serde(default)]
    pub form: Option<IndexMap<String, String>>,

    /// GraphQL query (syntactic sugar; translates to JSON POST body)
    pub graphql: Option<GraphqlRequest>,

    /// Multipart form data for file uploads
    pub multipart: Option<MultipartBody>,

    /// Query parameters appended to `url`, templates resolved and then
    /// percent-encoded. A list repeats the key once per item.
    #[serde(default)]
    pub query: IndexMap<String, QueryValues>,
}

/// The values of one `query:` parameter: one for a string, number or
/// boolean, one per item for a list of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryValues(pub Vec<String>);

impl<'de> Deserialize<'de> for QueryValues {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        fn scalar(value: &serde_yaml::Value) -> Option<String> {
            match value {
                serde_yaml::Value::String(s) => Some(s.clone()),
                serde_yaml::Value::Number(n) => Some(n.to_string()),
                serde_yaml::Value::Bool(b) => Some(b.to_string()),
                _ => None,
            }
        }
        let value = serde_yaml::Value::deserialize(deserializer)?;
        let values = match &value {
            serde_yaml::Value::Sequence(items) => items.iter().map(scalar).collect(),
            other => scalar(other).map(|one| vec![one]),
        };
        values.map(QueryValues).ok_or_else(|| {
            serde::de::Error::custom(
                "a query value must be a string, number or boolean, or a list of them",
            )
        })
    }
}

/// First-class auth helper: one of bearer, basic, an API key or OAuth2.
#[derive(Debug, Deserialize, Clone)]
pub struct AuthConfig {
    /// Bearer token value (without the `Bearer ` prefix)
    pub bearer: Option<String>,
    /// Basic auth credentials
    pub basic: Option<BasicAuthConfig>,
    /// An API key sent in a header or a query parameter
    pub api_key: Option<ApiKeyAuthConfig>,
    /// A bearer token obtained from an OAuth2 token endpoint
    pub oauth2: Option<OAuth2Config>,
}

/// How to get an access token from an OAuth2 token endpoint. Every value
/// may hold templates.
#[derive(Debug, Deserialize, Clone)]
pub struct OAuth2Config {
    pub token_url: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    /// `client_credentials` (default), `password`, `refresh_token`, or
    /// the URI of an extension grant with its fields in `params`
    #[serde(default = "OAuth2Config::default_grant_type")]
    pub grant_type: String,
    pub scope: Option<String>,
    pub audience: Option<String>,
    /// For the `password` grant
    pub username: Option<String>,
    /// For the `password` grant
    pub password: Option<String>,
    /// For the `refresh_token` grant
    pub refresh_token: Option<String>,
    /// More form fields of the token request
    #[serde(default)]
    pub params: IndexMap<String, String>,
    #[serde(default)]
    pub client_auth: OAuth2ClientAuth,
}

impl OAuth2Config {
    fn default_grant_type() -> String {
        "client_credentials".into()
    }
}

/// How the client shows its credentials to the token endpoint.
#[derive(Debug, Deserialize, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum OAuth2ClientAuth {
    /// In an `Authorization: Basic` header.
    #[default]
    Basic,
    /// As the form fields `client_id` and `client_secret`.
    Body,
}

/// An API key, sent in the header or the query parameter it names.
#[derive(Debug, Deserialize, Clone)]
pub struct ApiKeyAuthConfig {
    /// Header that carries the key, e.g. `X-API-Key`
    pub header: Option<String>,
    /// Query parameter that carries the key, e.g. `api_key`
    pub query: Option<String>,
    /// The key
    pub value: String,
}

/// Basic auth credentials.
#[derive(Debug, Deserialize, Clone)]
pub struct BasicAuthConfig {
    pub username: String,
    pub password: String,
}

/// GraphQL query definition.
#[derive(Debug, Deserialize, Clone)]
pub struct GraphqlRequest {
    /// The GraphQL query or mutation string
    pub query: String,
    /// Variables to pass to the query
    #[serde(default)]
    pub variables: Option<serde_json::Value>,
    /// Operation name (when query contains multiple operations)
    pub operation_name: Option<String>,
}

/// Multipart form data body for file uploads.
#[derive(Debug, Deserialize, Clone)]
pub struct MultipartBody {
    /// Text form fields
    #[serde(default)]
    pub fields: Vec<FormField>,
    /// File upload fields
    #[serde(default)]
    pub files: Vec<FileField>,
}

/// A text field in a multipart form.
#[derive(Debug, Deserialize, Clone)]
pub struct FormField {
    pub name: String,
    pub value: String,
}

/// A file field in a multipart form.
#[derive(Debug, Deserialize, Clone)]
pub struct FileField {
    /// Form field name
    pub name: String,
    /// Path to the file (relative to test file)
    pub path: String,
    /// MIME content type (e.g., "image/jpeg")
    pub content_type: Option<String>,
    /// Override filename sent in the form
    pub filename: Option<String>,
}

/// Default settings applied to every request in a file.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct Defaults {
    #[serde(default)]
    pub headers: HashMap<String, String>,

    /// Default auth helper applied when a step does not set request.auth.
    pub auth: Option<AuthConfig>,

    /// Default timeout in milliseconds
    pub timeout: Option<u64>,

    /// Default connect timeout in milliseconds
    #[serde(alias = "connect-timeout")]
    pub connect_timeout: Option<u64>,

    /// Default redirect-following behavior
    #[serde(alias = "follow-redirects")]
    pub follow_redirects: Option<bool>,

    /// Default maximum redirects to follow
    #[serde(alias = "max-redirs")]
    pub max_redirs: Option<u32>,

    /// Default retries for all steps
    pub retries: Option<u32>,

    /// Default wait before a step's first retry.
    pub retry_delay: Option<String>,

    /// Default growth of the wait between retries.
    pub retry_backoff: Option<RetryBackoff>,

    /// Default delay before each request (e.g., "100ms", "1s")
    pub delay: Option<String>,

    /// Ask for compressed responses (`Accept-Encoding: gzip, br`) and
    /// decode them before assertions and captures.
    pub compressed: Option<bool>,

    /// Load and limits `tarn bench` uses for every step.
    pub bench: Option<BenchSettings>,

    /// Check every response against the OpenAPI document
    pub openapi: Option<bool>,
}

/// `steps`, each followed by the ones it defers.
pub fn with_deferred(steps: &[Step]) -> impl Iterator<Item = &Step> {
    steps
        .iter()
        .flat_map(|step| std::iter::once(step).chain(&step.defer))
}

/// A `bench:` block, on a step or in `defaults:`. `tarn run` uses only
/// its `data`. Limits are written like `"< 800ms"`; see
/// [`crate::bench::settings`] for how they are read.
#[derive(Debug, Deserialize, Clone, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BenchSettings {
    /// How many requests to send. Exclusive with `duration`.
    pub requests: Option<u64>,
    /// How long to send requests for (`30s`, `5m`).
    pub duration: Option<String>,
    /// Requests in flight at a time.
    pub concurrency: Option<u64>,
    /// Start requests on a fixed schedule (`20/s`). Exclusive with
    /// `ramp_up`.
    pub rate: Option<String>,
    /// Start the workers over this time.
    pub ramp_up: Option<String>,
    /// Fixed rates one after another. Exclusive with `requests`,
    /// `duration`, `rate` and `ramp_up`.
    pub stages: Option<Vec<BenchStage>>,
    /// Requests sent before the measurement: a number or a duration.
    pub warmup: Option<serde_yaml::Value>,
    /// Measure this many times; the medians of the runs count.
    pub repeat: Option<u64>,
    /// Stop as soon as a limit is broken.
    pub bail: Option<bool>,
    /// Limit of the median latency.
    pub p50: Option<String>,
    pub p90: Option<String>,
    pub p95: Option<String>,
    pub p99: Option<String>,
    /// Limit of the share of failed requests, e.g. `"< 1%"`.
    pub error_rate: Option<String>,
    /// Limit of the throughput in requests per second, e.g. `"> 50"`.
    pub rps: Option<String>,
    /// Limits of the metrics in the `Server-Timing` header, by name.
    pub server_timing: Option<IndexMap<String, LatencyLimits>>,
    /// Rows that requests take `{{ data.COLUMN }}` from.
    pub data: Option<BenchData>,
    /// Weight of each named test in a `--mix` run. Only in the
    /// `defaults:` of a test file.
    pub mix: Option<IndexMap<String, u64>>,
}

/// One of the `stages:` of a `bench:` block.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BenchStage {
    /// Requests started per second (`50/s`) or minute.
    pub rate: String,
    /// How long the stage lasts (`1m`).
    #[serde(rename = "for")]
    pub lasts: String,
}

/// Limits of the percentiles of one time, each like `"< 500ms"`.
#[derive(Debug, Deserialize, Clone, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LatencyLimits {
    pub p50: Option<String>,
    pub p90: Option<String>,
    pub p95: Option<String>,
    pub p99: Option<String>,
}

/// The `data:` of a `bench:` block.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BenchData {
    /// A `.csv` file with a header row, or a `.json` file with a list of
    /// objects, relative to the test file.
    pub file: String,
    #[serde(default)]
    pub order: DataOrder,
}

/// Which row a request takes.
#[derive(Debug, Deserialize, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DataOrder {
    /// The rows in order, from the first again after the last.
    #[default]
    Sequential,
    /// A random row each time.
    Random,
}

/// Assertion block for a step.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct Assertion {
    /// Expected HTTP status code (exact, shorthand range, or complex)
    pub status: Option<StatusAssertion>,

    /// Response time assertion (e.g., "< 500ms")
    pub duration: Option<String>,

    /// Time to first byte assertion (e.g., "< 200ms")
    pub ttfb: Option<String>,

    /// Redirect assertions against the final response URL and redirect count
    pub redirect: Option<RedirectAssertion>,

    /// Assertions on the certificate the server presented
    pub certificate: Option<CertificateAssertion>,

    /// Whether the response is what the file's OpenAPI document says
    pub openapi: Option<OpenApiAssertion>,

    /// Header assertions, by header name (case-insensitive), in the
    /// order written.
    pub headers: Option<IndexMap<String, HeaderAssertion>>,

    /// Body assertions via JSONPath
    pub body: Option<IndexMap<String, serde_yaml::Value>>,
}

impl Assertion {
    /// Whether it says nothing about the response, so that any response
    /// passes: `{}`, `{ body: {} }`, `{ openapi: false }`.
    pub fn checks_nothing(&self) -> bool {
        let Assertion {
            status,
            duration,
            ttfb,
            redirect,
            certificate,
            openapi,
            headers,
            body,
        } = self;
        status.is_none()
            && duration.is_none()
            && ttfb.is_none()
            && redirect
                .as_ref()
                .is_none_or(|r| r.url.is_none() && r.count.is_none())
            && certificate.is_none()
            && matches!(openapi, None | Some(OpenApiAssertion::Check(false)))
            && headers.as_ref().is_none_or(|h| h.is_empty())
            && body.as_ref().is_none_or(|b| b.is_empty())
    }
}

/// What a response header must be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeaderAssertion {
    /// `"value"` (exact), `contains "text"` or `matches "regex"`. A
    /// number or boolean is read as its text.
    Value(String),
    /// `{ exists: true }` (present, any value) or `{ exists: false }`
    /// (absent).
    Exists(bool),
}

impl HeaderAssertion {
    /// The string spec, for a value assertion.
    pub fn spec(&self) -> Option<&str> {
        match self {
            HeaderAssertion::Value(spec) => Some(spec),
            HeaderAssertion::Exists(_) => None,
        }
    }
}

impl<'de> Deserialize<'de> for HeaderAssertion {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        const EXPECTED: &str = "a header assertion is a value, `contains \"text\"`, `matches \"regex\"`, or `{ exists: true }` / `{ exists: false }`";
        match serde_yaml::Value::deserialize(deserializer)? {
            serde_yaml::Value::String(spec) => Ok(HeaderAssertion::Value(spec)),
            serde_yaml::Value::Number(n) => Ok(HeaderAssertion::Value(n.to_string())),
            serde_yaml::Value::Bool(b) => Ok(HeaderAssertion::Value(b.to_string())),
            serde_yaml::Value::Mapping(map) => {
                let exists = map.get("exists").and_then(serde_yaml::Value::as_bool);
                match exists {
                    Some(exists) if map.len() == 1 => Ok(HeaderAssertion::Exists(exists)),
                    _ => Err(serde::de::Error::custom(EXPECTED)),
                }
            }
            _ => Err(serde::de::Error::custom(EXPECTED)),
        }
    }
}

/// Redirect assertions for a followed response chain.
#[derive(Debug, Deserialize, Clone)]
pub struct RedirectAssertion {
    /// Expected final URL after redirects
    pub url: Option<String>,
    /// Expected number of followed redirects
    pub count: Option<u32>,
}

/// `openapi:` of a step.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
#[serde(untagged, expecting = "openapi must be true, false or an operationId")]
pub enum OpenApiAssertion {
    /// `true` checks the response of the operation the URL belongs to;
    /// `false` leaves the step out of `defaults: { openapi: true }`.
    Check(bool),
    /// The operationId, for a URL that does not show the operation.
    Operation(String),
}

/// Assertions on the server's TLS certificate.
#[derive(Debug, Deserialize, Clone, Default)]
pub struct CertificateAssertion {
    /// Time left until it expires: `">= 30d"`, `"> 12h"`
    pub expires_in: Option<String>,
    /// Its subject, `CN=example.com, O=Example`: a string spec like a
    /// header's (exact, `contains "text"`, `matches "regex"`)
    pub subject: Option<String>,
    /// Who issued it, as `subject`
    pub issuer: Option<String>,
    /// A host name or IP address its alternative names must cover
    pub dns_name: Option<String>,
}

/// Status code assertion: exact match, shorthand range, or complex spec.
#[derive(Debug, Deserialize, Clone)]
#[serde(untagged)]
pub enum StatusAssertion {
    /// Exact match: `status: 200`
    Exact(u16),
    /// Shorthand range: `status: "2xx"`, `status: "4xx"`
    Shorthand(String),
    /// Complex: `status: { in: [200, 201] }` or `status: { gte: 400, lt: 500 }`
    Complex(StatusSpec),
}

/// Complex status code specification with ranges and sets.
#[derive(Debug, Deserialize, Clone)]
pub struct StatusSpec {
    /// Set of allowed status codes
    #[serde(rename = "in")]
    pub in_set: Option<Vec<u16>>,
    /// Greater than or equal
    pub gte: Option<u16>,
    /// Greater than
    pub gt: Option<u16>,
    /// Less than or equal
    pub lte: Option<u16>,
    /// Less than
    pub lt: Option<u16>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_backoff_grows_the_wait_from_the_delay() {
        let waits = |backoff: RetryBackoff| -> Vec<u64> {
            (1..=4).map(|retry| backoff.wait_ms(100, retry)).collect()
        };
        assert_eq!(waits(RetryBackoff::Linear), [100, 200, 300, 400]);
        assert_eq!(waits(RetryBackoff::Exponential), [100, 200, 400, 800]);
        assert_eq!(waits(RetryBackoff::Constant), [100, 100, 100, 100]);
        assert_eq!(RetryBackoff::default(), RetryBackoff::Linear);
        // Never overflows, whatever the retry count.
        assert_eq!(RetryBackoff::Exponential.wait_ms(100, 200), u64::MAX);
        assert_eq!(RetryBackoff::Linear.wait_ms(u64::MAX, 3), u64::MAX);
        assert_eq!(RetryBackoff::Exponential.wait_ms(0, 50), 0);
    }

    #[test]
    fn deserialize_minimal_test_file() {
        let yaml = r#"
name: Health check
steps:
  - name: GET /health
    request:
      method: GET
      url: "http://localhost:3000/health"
    assert:
      status: 200
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.name, "Health check");
        assert_eq!(tf.steps.len(), 1);
        assert_eq!(tf.steps[0].name, "GET /health");
        assert_eq!(tf.steps[0].request().method, "GET");
        assert_eq!(tf.steps[0].request().url, "http://localhost:3000/health");
        assert!(matches!(
            tf.steps[0].assertions.as_ref().unwrap().status,
            Some(StatusAssertion::Exact(200))
        ));
    }

    #[test]
    fn deserialize_full_test_file() {
        let yaml = r#"
version: "1"
name: "User CRUD"
description: "Tests CRUD lifecycle"
tags: [crud, users]
env:
  base_url: "http://localhost:3000"
defaults:
  headers:
    Content-Type: "application/json"
  timeout: 5000
setup:
  - name: Auth
    request:
      method: POST
      url: "http://localhost:3000/auth"
      body:
        email: "admin@test.com"
    capture:
      token: "$.token"
    assert:
      status: 200
teardown:
  - name: Cleanup
    request:
      method: POST
      url: "http://localhost:3000/cleanup"
tests:
  create_user:
    description: "Create a user"
    tags: [smoke]
    steps:
      - name: Create
        request:
          method: POST
          url: "http://localhost:3000/users"
          headers:
            Authorization: "Bearer token"
          body:
            name: "Jane"
        capture:
          user_id: "$.id"
        assert:
          status: 201
          duration: "< 500ms"
          headers:
            content-type: contains "application/json"
          body:
            "$.name": "Jane"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.version, Some("1".into()));
        assert_eq!(tf.name, "User CRUD");
        assert_eq!(tf.description, Some("Tests CRUD lifecycle".into()));
        assert_eq!(tf.tags, vec!["crud", "users"]);
        assert_eq!(tf.env.get("base_url").unwrap(), "http://localhost:3000");

        // Defaults
        let defaults = tf.defaults.as_ref().unwrap();
        assert_eq!(
            defaults.headers.get("Content-Type").unwrap(),
            "application/json"
        );
        assert_eq!(defaults.timeout, Some(5000));

        // Setup
        assert_eq!(tf.setup.len(), 1);
        assert_eq!(tf.setup[0].name, "Auth");
        assert!(matches!(
            tf.setup[0].capture.get("token"),
            Some(CaptureSpec::JsonPath(p)) if p == "$.token"
        ));

        // Teardown
        assert_eq!(tf.teardown.len(), 1);

        // Tests
        assert_eq!(tf.tests.len(), 1);
        let test = tf.tests.get("create_user").unwrap();
        assert_eq!(test.description, Some("Create a user".into()));
        assert_eq!(test.tags, vec!["smoke"]);
        assert_eq!(test.steps.len(), 1);

        let step = &test.steps[0];
        assert_eq!(step.name, "Create");
        assert_eq!(step.request().method, "POST");
        assert!(step.request().body.is_some());
        assert!(matches!(
            step.capture.get("user_id"),
            Some(CaptureSpec::JsonPath(p)) if p == "$.id"
        ));

        let assertions = step.assertions.as_ref().unwrap();
        assert!(matches!(
            assertions.status,
            Some(StatusAssertion::Exact(201))
        ));
        assert_eq!(assertions.duration, Some("< 500ms".into()));
        assert!(assertions.headers.is_some());
        assert!(assertions.body.is_some());
    }

    #[test]
    fn deserialize_step_without_assertions() {
        let yaml = r#"
name: Fire and forget
steps:
  - name: Trigger webhook
    request:
      method: POST
      url: "http://localhost:3000/webhook"
      body:
        event: "deploy"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.steps.len(), 1);
        assert!(tf.steps[0].assertions.is_none());
    }

    #[test]
    fn deserialize_redirect_assertion() {
        let yaml = r#"
name: Redirect assertions
steps:
  - name: Follow chain
    request:
      method: GET
      url: "http://localhost:3000/redirect"
    assert:
      redirect:
        url: "http://localhost:3000/final"
        count: 2
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let redirect = tf.steps[0]
            .assertions
            .as_ref()
            .and_then(|a| a.redirect.as_ref())
            .unwrap();
        assert_eq!(redirect.url.as_deref(), Some("http://localhost:3000/final"));
        assert_eq!(redirect.count, Some(2));
    }

    #[test]
    fn deserialize_empty_optional_fields() {
        let yaml = r#"
name: Minimal
steps:
  - name: Simple GET
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert!(tf.version.is_none());
        assert!(tf.description.is_none());
        assert!(tf.tags.is_empty());
        assert!(tf.env.is_empty());
        assert!(tf.defaults.is_none());
        assert!(tf.setup.is_empty());
        assert!(tf.teardown.is_empty());
        assert!(tf.tests.is_empty());
    }

    #[test]
    fn deserialize_request_with_headers_and_body() {
        let yaml = r#"
name: test
steps:
  - name: POST with JSON body
    request:
      method: POST
      url: "http://localhost:3000/users"
      headers:
        Authorization: "Bearer xyz"
        X-Custom: "hello"
      body:
        name: "Alice"
        tags: ["a", "b"]
        nested:
          key: "value"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let req = tf.steps[0].request();
        assert_eq!(req.headers.get("Authorization").unwrap(), "Bearer xyz");
        assert_eq!(req.headers.get("X-Custom").unwrap(), "hello");

        let body = req.body.as_ref().unwrap();
        assert_eq!(body["name"], "Alice");
        assert_eq!(body["tags"][0], "a");
        assert_eq!(body["nested"]["key"], "value");
    }

    #[test]
    fn deserialize_request_with_auth_helper() {
        let yaml = r#"
name: auth
steps:
  - name: GET
    request:
      method: GET
      url: "http://localhost:3000/me"
      auth:
        bearer: "{{ env.token }}"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let auth = tf.steps[0].request().auth.as_ref().unwrap();
        assert_eq!(auth.bearer.as_deref(), Some("{{ env.token }}"));
        assert!(auth.basic.is_none());
    }

    #[test]
    fn deserialize_defaults_with_basic_auth_helper() {
        let yaml = r#"
name: auth
defaults:
  auth:
    basic:
      username: "demo"
      password: "{{ env.password }}"
steps:
  - name: GET
    request:
      method: GET
      url: "http://localhost:3000/me"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let auth = tf.defaults.as_ref().unwrap().auth.as_ref().unwrap();
        let basic = auth.basic.as_ref().unwrap();
        assert_eq!(basic.username, "demo");
        assert_eq!(basic.password, "{{ env.password }}");
    }

    #[test]
    fn tests_preserve_insertion_order() {
        let yaml = r#"
name: Order test
tests:
  third_test:
    steps:
      - name: step
        request:
          method: GET
          url: "http://localhost:3000"
  first_test:
    steps:
      - name: step
        request:
          method: GET
          url: "http://localhost:3000"
  second_test:
    steps:
      - name: step
        request:
          method: GET
          url: "http://localhost:3000"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let keys: Vec<&String> = tf.tests.keys().collect();
        assert_eq!(keys, vec!["third_test", "first_test", "second_test"]);
    }

    #[test]
    fn deserialize_body_assertions_with_various_types() {
        let yaml = r#"
name: Assertion types
steps:
  - name: Check types
    request:
      method: GET
      url: "http://localhost:3000"
    assert:
      status: 200
      body:
        "$.string": "hello"
        "$.number": 42
        "$.bool": true
        "$.null_field": null
        "$.complex":
          type: string
          contains: "sub"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let body = tf.steps[0]
            .assertions
            .as_ref()
            .unwrap()
            .body
            .as_ref()
            .unwrap();
        assert_eq!(body.len(), 5);
        assert!(body.contains_key("$.string"));
        assert!(body.contains_key("$.number"));
        assert!(body.contains_key("$.bool"));
        assert!(body.contains_key("$.null_field"));
        assert!(body.contains_key("$.complex"));
    }

    // --- New tests for extended captures ---

    #[test]
    fn deserialize_header_capture() {
        let yaml = r#"
name: Header capture test
steps:
  - name: Login
    request:
      method: POST
      url: "http://localhost:3000/login"
    capture:
      session_token:
        header: "set-cookie"
        regex: "session_token=([^;]+)"
      user_id: "$.id"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let cap = &tf.steps[0].capture;
        assert!(matches!(cap.get("user_id"), Some(CaptureSpec::JsonPath(p)) if p == "$.id"));
        match cap.get("session_token") {
            Some(CaptureSpec::Extended(ext)) => {
                assert_eq!(ext.header.as_deref(), Some("set-cookie"));
                assert_eq!(ext.cookie, None);
                assert_eq!(ext.body, None);
                assert_eq!(ext.status, None);
                assert_eq!(ext.url, None);
                assert_eq!(ext.regex.as_deref(), Some("session_token=([^;]+)"));
            }
            other => panic!("Expected Extended capture, got {:?}", other),
        }
    }

    #[test]
    fn deserialize_status_capture() {
        let yaml = r#"
name: Status capture test
steps:
  - name: Health
    request:
      method: GET
      url: "http://localhost:3000/health"
    capture:
      status_code:
        status: true
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let cap = &tf.steps[0].capture;
        match cap.get("status_code") {
            Some(CaptureSpec::Extended(ext)) => {
                assert_eq!(ext.header, None);
                assert_eq!(ext.cookie, None);
                assert_eq!(ext.jsonpath, None);
                assert_eq!(ext.body, None);
                assert_eq!(ext.status, Some(true));
                assert_eq!(ext.url, None);
                assert_eq!(ext.regex, None);
            }
            other => panic!("Expected Extended capture, got {:?}", other),
        }
    }

    #[test]
    fn deserialize_url_capture() {
        let yaml = r#"
name: URL capture test
steps:
  - name: Follow redirect
    request:
      method: GET
      url: "http://localhost:3000/redirect"
    capture:
      final_url:
        url: true
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let cap = &tf.steps[0].capture;
        match cap.get("final_url") {
            Some(CaptureSpec::Extended(ext)) => {
                assert_eq!(ext.header, None);
                assert_eq!(ext.cookie, None);
                assert_eq!(ext.jsonpath, None);
                assert_eq!(ext.body, None);
                assert_eq!(ext.status, None);
                assert_eq!(ext.url, Some(true));
                assert_eq!(ext.regex, None);
            }
            other => panic!("Expected Extended capture, got {:?}", other),
        }
    }

    #[test]
    fn deserialize_cookie_and_body_capture() {
        let yaml = r#"
name: Cookie capture test
steps:
  - name: Cookies
    request:
      method: GET
      url: "http://localhost:3000/cookies"
    capture:
      session_cookie:
        cookie: "session"
      body_word:
        body: true
        regex: "plain (text)"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let cap = &tf.steps[0].capture;
        match cap.get("session_cookie") {
            Some(CaptureSpec::Extended(ext)) => {
                assert_eq!(ext.header, None);
                assert_eq!(ext.cookie.as_deref(), Some("session"));
                assert_eq!(ext.jsonpath, None);
                assert_eq!(ext.body, None);
                assert_eq!(ext.status, None);
                assert_eq!(ext.url, None);
                assert_eq!(ext.regex, None);
            }
            other => panic!("Expected cookie Extended capture, got {:?}", other),
        }
        match cap.get("body_word") {
            Some(CaptureSpec::Extended(ext)) => {
                assert_eq!(ext.header, None);
                assert_eq!(ext.cookie, None);
                assert_eq!(ext.jsonpath, None);
                assert_eq!(ext.body, Some(true));
                assert_eq!(ext.status, None);
                assert_eq!(ext.url, None);
                assert_eq!(ext.regex.as_deref(), Some("plain (text)"));
            }
            other => panic!("Expected body Extended capture, got {:?}", other),
        }
    }

    // --- New tests for status assertion variants ---

    #[test]
    fn deserialize_status_shorthand() {
        let yaml = r#"
name: Status range
steps:
  - name: Check 2xx
    request:
      method: GET
      url: "http://localhost:3000"
    assert:
      status: "2xx"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert!(matches!(
            tf.steps[0].assertions.as_ref().unwrap().status,
            Some(StatusAssertion::Shorthand(ref s)) if s == "2xx"
        ));
    }

    #[test]
    fn deserialize_status_complex_in() {
        let yaml = r#"
name: Status set
steps:
  - name: Check set
    request:
      method: GET
      url: "http://localhost:3000"
    assert:
      status:
        in: [200, 201, 204]
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        match &tf.steps[0].assertions.as_ref().unwrap().status {
            Some(StatusAssertion::Complex(spec)) => {
                assert_eq!(spec.in_set.as_ref().unwrap(), &vec![200, 201, 204]);
            }
            other => panic!("Expected Complex status, got {:?}", other),
        }
    }

    #[test]
    fn deserialize_status_complex_range() {
        let yaml = r#"
name: Status range
steps:
  - name: Check 4xx range
    request:
      method: GET
      url: "http://localhost:3000"
    assert:
      status:
        gte: 400
        lt: 500
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        match &tf.steps[0].assertions.as_ref().unwrap().status {
            Some(StatusAssertion::Complex(spec)) => {
                assert_eq!(spec.gte, Some(400));
                assert_eq!(spec.lt, Some(500));
            }
            other => panic!("Expected Complex status, got {:?}", other),
        }
    }

    // --- Multipart ---

    #[test]
    fn deserialize_multipart_request() {
        let yaml = r#"
name: Upload test
steps:
  - name: Upload photo
    request:
      method: POST
      url: "http://localhost:3000/upload"
      multipart:
        fields:
          - name: "title"
            value: "My Photo"
        files:
          - name: "photo"
            path: "./fixtures/test.jpg"
            content_type: "image/jpeg"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let mp = tf.steps[0].request().multipart.as_ref().unwrap();
        assert_eq!(mp.fields.len(), 1);
        assert_eq!(mp.fields[0].name, "title");
        assert_eq!(mp.fields[0].value, "My Photo");
        assert_eq!(mp.files.len(), 1);
        assert_eq!(mp.files[0].name, "photo");
        assert_eq!(mp.files[0].path, "./fixtures/test.jpg");
        assert_eq!(mp.files[0].content_type.as_deref(), Some("image/jpeg"));
    }

    #[test]
    fn deserialize_form_request() {
        let yaml = r#"
name: Form test
steps:
  - name: Submit form
    request:
      method: POST
      url: "http://localhost:3000/login"
      form:
        email: "user@example.com"
        password: "secret"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let form = tf.steps[0].request().form.as_ref().unwrap();
        assert_eq!(
            form.get("email").map(String::as_str),
            Some("user@example.com")
        );
        assert_eq!(form.get("password").map(String::as_str), Some("secret"));
    }

    // --- Default delay ---

    #[test]
    fn deserialize_defaults_with_delay() {
        let yaml = r#"
name: Delay test
defaults:
  delay: "100ms"
  timeout: 5000
steps:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            tf.defaults.as_ref().unwrap().delay.as_deref(),
            Some("100ms")
        );
    }

    // --- Cookies ---

    #[test]
    fn deserialize_step_cookies_false() {
        let yaml = r#"
name: Step cookies test
steps:
  - name: No cookies step
    cookies: false
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.steps[0].cookies, Some(StepCookies::Enabled(false)));
    }

    #[test]
    fn deserialize_step_cookies_true() {
        let yaml = r#"
name: Step cookies test
steps:
  - name: With cookies
    cookies: true
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.steps[0].cookies, Some(StepCookies::Enabled(true)));
    }

    #[test]
    fn deserialize_step_cookies_named_jar() {
        let yaml = r#"
name: Step cookies test
steps:
  - name: Admin step
    cookies: "admin"
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            tf.steps[0].cookies,
            Some(StepCookies::Named("admin".to_string()))
        );
    }

    #[test]
    fn deserialize_step_cookies_default_none() {
        let yaml = r#"
name: Step cookies test
steps:
  - name: Default step
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.steps[0].cookies, None);
    }

    #[test]
    fn deserialize_cookies_off() {
        let yaml = r#"
name: No cookies
cookies: "off"
steps:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.cookies, Some(CookieMode::Off));
    }

    #[test]
    fn deserialize_cookies_auto() {
        let yaml = r#"
name: Auto cookies
cookies: "auto"
steps:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.cookies, Some(CookieMode::Auto));
    }

    #[test]
    fn deserialize_cookies_per_test() {
        let yaml = r#"
name: Per-test cookies
cookies: "per-test"
tests:
  login:
    steps:
      - name: test
        request:
          method: GET
          url: "http://localhost:3000"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.cookies, Some(CookieMode::PerTest));
    }

    #[test]
    fn deserialize_cookies_invalid_value_is_rejected() {
        let yaml = r#"
name: Bad cookies
cookies: "sometimes"
steps:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let err = serde_yaml::from_str::<TestFile>(yaml).unwrap_err();
        assert!(
            err.to_string().contains("per-test"),
            "error should mention the valid options, got: {err}"
        );
    }

    #[test]
    fn deserialize_cookies_default_is_none() {
        let yaml = r#"
name: Default cookies
steps:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.cookies, None);
    }

    #[test]
    fn deserialize_redaction_config() {
        let yaml = r#"
name: Redaction config
redaction:
  headers:
    - authorization
    - x-session-token
  env:
    - api_token
  captures:
    - session
  replacement: "[redacted]"
steps:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
"#;

        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let redaction = tf.redaction.unwrap();
        assert_eq!(redaction.headers, vec!["authorization", "x-session-token"]);
        assert_eq!(redaction.env_vars, vec!["api_token"]);
        assert_eq!(redaction.captures, vec!["session"]);
        assert_eq!(redaction.replacement, "[redacted]");
    }

    #[test]
    fn merge_headers_widens_list_case_insensitively() {
        let mut redaction = RedactionConfig {
            headers: vec!["authorization".into()],
            ..RedactionConfig::default()
        };
        redaction.merge_headers(["X-Custom-Token", "x-debug"]);
        assert_eq!(
            redaction.headers,
            vec!["authorization", "x-custom-token", "x-debug"]
        );
    }

    #[test]
    fn merge_headers_skips_duplicates_ignoring_case() {
        let mut redaction = RedactionConfig {
            headers: vec!["authorization".into(), "x-api-key".into()],
            ..RedactionConfig::default()
        };
        redaction.merge_headers(["Authorization", "X-API-KEY", "x-new"]);
        assert_eq!(
            redaction.headers,
            vec!["authorization", "x-api-key", "x-new"]
        );
    }

    #[test]
    fn merge_headers_trims_and_drops_empty_entries() {
        let mut redaction = RedactionConfig::default();
        let baseline_len = redaction.headers.len();
        redaction.merge_headers(["", "   ", "  X-Trim  "]);
        assert_eq!(redaction.headers.len(), baseline_len + 1);
        assert!(redaction.headers.iter().any(|h| h == "x-trim"));
    }

    #[test]
    fn merge_headers_never_narrows_existing_list() {
        let mut redaction = RedactionConfig {
            headers: vec!["authorization".into(), "cookie".into()],
            ..RedactionConfig::default()
        };
        // Empty merge must not drop anything.
        redaction.merge_headers(std::iter::empty::<String>());
        assert_eq!(redaction.headers, vec!["authorization", "cookie"]);
    }

    // --- Step-level descriptions (NAZ-243) ---

    #[test]
    fn deserialize_step_with_description() {
        let yaml = r#"
name: Step description
steps:
  - name: GET /health
    description: "Verifies the health endpoint stays reachable"
    request:
      method: GET
      url: "http://localhost:3000/health"
    assert:
      status: 200
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.steps.len(), 1);
        assert_eq!(
            tf.steps[0].description.as_deref(),
            Some("Verifies the health endpoint stays reachable")
        );
    }

    #[test]
    fn deserialize_step_description_missing_defaults_to_none() {
        let yaml = r#"
name: No description
steps:
  - name: GET /health
    request:
      method: GET
      url: "http://localhost:3000/health"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.steps.len(), 1);
        assert!(tf.steps[0].description.is_none());
    }

    #[test]
    fn deserialize_step_with_folded_multiline_description() {
        let yaml = r#"
name: Multi-line step description
steps:
  - name: GET /health
    description: |
      This step hits the health endpoint.
      It verifies the service is reachable.
    request:
      method: GET
      url: "http://localhost:3000/health"
  - name: GET /status
    description: >
      Folded description
      on two lines.
    request:
      method: GET
      url: "http://localhost:3000/status"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.steps.len(), 2);
        let literal = tf.steps[0].description.as_deref().unwrap();
        assert!(
            literal.contains("This step hits the health endpoint.")
                && literal.contains("It verifies the service is reachable."),
            "literal block should preserve both lines, got: {:?}",
            literal
        );
        assert!(
            literal.contains('\n'),
            "literal block `|` must keep the newline between lines, got: {:?}",
            literal
        );
        let folded = tf.steps[1].description.as_deref().unwrap();
        assert_eq!(folded.trim_end(), "Folded description on two lines.");
    }

    #[test]
    fn deserialize_step_description_inside_named_test() {
        let yaml = r#"
name: Named tests
tests:
  smoke:
    description: "Smoke tests"
    steps:
      - name: ping
        description: "Ping the service"
        request:
          method: GET
          url: "http://localhost:3000/ping"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let test = tf.tests.get("smoke").expect("smoke test group");
        assert_eq!(test.description.as_deref(), Some("Smoke tests"));
        assert_eq!(test.steps.len(), 1);
        assert_eq!(
            test.steps[0].description.as_deref(),
            Some("Ping the service")
        );
    }

    #[test]
    fn file_and_test_level_descriptions_still_deserialize() {
        let yaml = r#"
name: Suite
description: "File-level description"
tests:
  t1:
    description: "Group description"
    steps:
      - name: step
        description: "Step description"
        request:
          method: GET
          url: "http://localhost:3000"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(tf.description.as_deref(), Some("File-level description"));
        let group = tf.tests.get("t1").unwrap();
        assert_eq!(group.description.as_deref(), Some("Group description"));
        assert_eq!(
            group.steps[0].description.as_deref(),
            Some("Step description")
        );
    }

    // --- NAZ-242: optional / default / when on captures, if / unless on steps ---

    #[test]
    fn deserialize_capture_with_optional_flag() {
        let yaml = r#"
name: Optional capture
steps:
  - name: maybe capture
    request:
      method: GET
      url: "http://localhost:3000/users/1"
    capture:
      middle_name:
        jsonpath: "$.middle_name"
        optional: true
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        match tf.steps[0].capture.get("middle_name") {
            Some(CaptureSpec::Extended(ext)) => {
                assert_eq!(ext.optional, Some(true));
                assert_eq!(ext.default, None);
                assert!(ext.when.is_none());
            }
            other => panic!("expected Extended capture, got {:?}", other),
        }
    }

    #[test]
    fn deserialize_capture_with_default_value_of_various_types() {
        let yaml = r#"
name: Default capture
steps:
  - name: step
    request:
      method: GET
      url: "http://localhost:3000"
    capture:
      count:
        jsonpath: "$.count"
        default: 0
      label:
        jsonpath: "$.label"
        default: "unnamed"
      deleted:
        jsonpath: "$.deleted"
        default: null
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let caps = &tf.steps[0].capture;

        let count = match caps.get("count") {
            Some(CaptureSpec::Extended(ext)) => ext,
            other => panic!("expected Extended, got {:?}", other),
        };
        assert_eq!(
            count.default.as_ref().and_then(|v| v.as_value().as_i64()),
            Some(0),
            "numeric default preserved"
        );

        let label = match caps.get("label") {
            Some(CaptureSpec::Extended(ext)) => ext,
            other => panic!("expected Extended, got {:?}", other),
        };
        assert_eq!(
            label.default.as_ref().and_then(|v| v.as_value().as_str()),
            Some("unnamed"),
            "string default preserved"
        );

        let deleted = match caps.get("deleted") {
            Some(CaptureSpec::Extended(ext)) => ext,
            other => panic!("expected Extended, got {:?}", other),
        };
        assert!(
            deleted
                .default
                .as_ref()
                .map(|v| v.as_value().is_null())
                .unwrap_or(false),
            "null default preserved (got {:?})",
            deleted.default
        );
    }

    #[test]
    fn deserialize_capture_with_when_status_exact() {
        let yaml = r#"
name: Conditional capture
steps:
  - name: create if missing
    request:
      method: PUT
      url: "http://localhost:3000/widgets/1"
    capture:
      created_id:
        jsonpath: "$.id"
        when:
          status: 201
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let ext = match tf.steps[0].capture.get("created_id") {
            Some(CaptureSpec::Extended(e)) => e,
            other => panic!("expected Extended, got {:?}", other),
        };
        let when = ext.when.as_ref().expect("when present");
        match when.status.as_ref().unwrap() {
            StatusAssertion::Exact(201) => {}
            other => panic!("expected Exact(201), got {:?}", other),
        }
    }

    #[test]
    fn deserialize_capture_with_when_status_set_and_range() {
        let yaml = r#"
name: Conditional capture sets
steps:
  - name: pick
    request:
      method: GET
      url: "http://localhost:3000/x"
    capture:
      ok_id:
        jsonpath: "$.id"
        when:
          status:
            in: [200, 201]
      err_code:
        jsonpath: "$.error.code"
        when:
          status:
            gte: 400
            lt: 500
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        let caps = &tf.steps[0].capture;

        let ok = match caps.get("ok_id") {
            Some(CaptureSpec::Extended(e)) => e,
            other => panic!("expected Extended, got {:?}", other),
        };
        match ok.when.as_ref().unwrap().status.as_ref().unwrap() {
            StatusAssertion::Complex(spec) => {
                assert_eq!(spec.in_set.as_ref().unwrap(), &vec![200, 201]);
            }
            other => panic!("expected Complex in, got {:?}", other),
        }

        let err = match caps.get("err_code") {
            Some(CaptureSpec::Extended(e)) => e,
            other => panic!("expected Extended, got {:?}", other),
        };
        match err.when.as_ref().unwrap().status.as_ref().unwrap() {
            StatusAssertion::Complex(spec) => {
                assert_eq!(spec.gte, Some(400));
                assert_eq!(spec.lt, Some(500));
            }
            other => panic!("expected Complex range, got {:?}", other),
        }
    }

    #[test]
    fn deserialize_step_with_if_and_unless_fields() {
        let yaml = r#"
name: Conditional steps
steps:
  - name: run only if set
    if: "{{ capture.request_uuid }}"
    request:
      method: GET
      url: "http://localhost:3000/a"
  - name: run only if unset
    unless: "{{ capture.request_uuid }}"
    request:
      method: GET
      url: "http://localhost:3000/b"
"#;
        let tf: TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            tf.steps[0].run_if.as_deref(),
            Some("{{ capture.request_uuid }}")
        );
        assert!(tf.steps[0].unless.is_none());
        assert!(tf.steps[1].run_if.is_none());
        assert_eq!(
            tf.steps[1].unless.as_deref(),
            Some("{{ capture.request_uuid }}")
        );
    }

    #[test]
    fn token_headers_are_redacted_by_default() {
        // Regression for issue #67.
        let redaction = RedactionConfig::default();
        for name in [
            "X-Access-Token",
            "x-auth-token",
            "X-CSRF-Token",
            "Proxy-Authorization",
            "Ocp-Apim-Subscription-Key",
            "Set-Cookie",
        ] {
            assert!(redaction.redacts_header(name), "{name}");
        }
        for name in ["X-Tokenized", "Token-Count", "Content-Type", "X-Request-Id"] {
            assert!(!redaction.redacts_header(name), "{name}");
        }
    }

    #[test]
    fn a_header_pattern_matches_with_stars_ignoring_case() {
        for (pattern, name, matches) in [
            ("x-id", "X-Id", true),
            ("x-id", "x-ids", false),
            ("*-token", "-token", true),
            ("*-token", "token", false),
            ("x-*-key", "X-Api-Key", true),
            ("x-*-key", "x-key", false),
            ("x-*secret*", "X-My-Secret-2", true),
            ("x-*secret*", "my-secret", false),
            ("*a*b*c", "xaybzc", true),
            ("*a*b*c", "xbyazc", false),
            ("*", "anything", true),
        ] {
            assert_eq!(header_matches(pattern, name), matches, "{pattern} {name}");
        }
    }
}
