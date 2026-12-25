use crate::assert::body::ASSERTION_OPERATORS;
use crate::error::TarnError;
use crate::model::{CaptureSpec, Location, Step, TestFile};
use crate::openapi::{contract::document_path, Spec};
use crate::parser_locations::{self, FileLocations, StepLocations};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

mod cases;
mod static_checks;

const TOP_LEVEL_FIELDS: &[(&str, &str)] = &[
    ("version", "version"),
    ("name", "name"),
    ("description", "description"),
    ("tags", "tags"),
    ("openapi", "openapi"),
    ("openapi_operation_ids", "openapi_operation_ids"),
    ("env", "env"),
    ("redaction", "redaction"),
    ("redact", "redaction"),
    ("defaults", "defaults"),
    ("setup", "setup"),
    ("teardown", "teardown"),
    ("after_each", "after_each"),
    ("tests", "tests"),
    ("steps", "steps"),
    ("cookies", "cookies"),
    ("serial_only", "serial_only"),
    ("group", "group"),
];
const REDACTION_FIELDS: &[(&str, &str)] = &[
    ("headers", "headers"),
    ("replacement", "replacement"),
    ("env", "env"),
    ("captures", "captures"),
];
const DEFAULT_FIELDS: &[(&str, &str)] = &[
    ("headers", "headers"),
    ("auth", "auth"),
    ("timeout", "timeout"),
    ("connect_timeout", "connect_timeout"),
    ("connect-timeout", "connect_timeout"),
    ("follow_redirects", "follow_redirects"),
    ("follow-redirects", "follow_redirects"),
    ("max_redirs", "max_redirs"),
    ("max-redirs", "max_redirs"),
    ("retries", "retries"),
    ("retry_delay", "retry_delay"),
    ("retry_backoff", "retry_backoff"),
    ("delay", "delay"),
    ("compressed", "compressed"),
    ("openapi", "openapi"),
    ("bench", "bench"),
];
/// A `bench:` block. Mirrors `model::BenchSettings`.
const BENCH_FIELDS: &[(&str, &str)] = &[
    ("requests", "requests"),
    ("duration", "duration"),
    ("concurrency", "concurrency"),
    ("rate", "rate"),
    ("ramp_up", "ramp_up"),
    ("stages", "stages"),
    ("warmup", "warmup"),
    ("repeat", "repeat"),
    ("bail", "bail"),
    ("p50", "p50"),
    ("p90", "p90"),
    ("p95", "p95"),
    ("p99", "p99"),
    ("error_rate", "error_rate"),
    ("rps", "rps"),
    ("server_timing", "server_timing"),
    ("data", "data"),
    ("mix", "mix"),
];
const BENCH_STAGE_FIELDS: &[(&str, &str)] = &[("rate", "rate"), ("for", "for")];
/// Limits of one `Server-Timing` metric. Mirrors `model::LatencyLimits`.
const LATENCY_LIMIT_FIELDS: &[(&str, &str)] = &[
    ("p50", "p50"),
    ("p90", "p90"),
    ("p95", "p95"),
    ("p99", "p99"),
];
const BENCH_DATA_FIELDS: &[(&str, &str)] = &[("file", "file"), ("order", "order")];
const TEST_GROUP_FIELDS: &[(&str, &str)] = &[
    ("description", "description"),
    ("tags", "tags"),
    ("steps", "steps"),
    ("teardown", "teardown"),
    ("skip", "skip"),
    ("only", "only"),
    ("cases", "cases"),
    ("matrix", "matrix"),
    ("serial_only", "serial_only"),
];
const STEP_FIELDS: &[(&str, &str)] = &[
    ("name", "name"),
    ("description", "description"),
    ("request", "request"),
    ("command", "command"),
    ("capture", "capture"),
    ("assert", "assert"),
    ("if", "if"),
    ("unless", "unless"),
    ("retries", "retries"),
    ("retry_delay", "retry_delay"),
    ("retry_backoff", "retry_backoff"),
    ("timeout", "timeout"),
    ("connect_timeout", "connect_timeout"),
    ("connect-timeout", "connect_timeout"),
    ("follow_redirects", "follow_redirects"),
    ("follow-redirects", "follow_redirects"),
    ("max_redirs", "max_redirs"),
    ("max-redirs", "max_redirs"),
    ("delay", "delay"),
    ("poll", "poll"),
    ("script", "script"),
    ("cookies", "cookies"),
    ("defer", "defer"),
    ("compressed", "compressed"),
    ("bench", "bench"),
    // NAZ-244: per-step debug opt-in — records response_info even when
    // the step passes so operators can tail a single hot step without
    // turning on `--verbose-responses` globally.
    ("debug", "debug"),
];
const INCLUDE_FIELDS: &[(&str, &str)] = &[
    ("include", "include"),
    ("with", "with"),
    ("override", "override"),
    ("overrides", "override"),
];
const REQUEST_FIELDS: &[(&str, &str)] = &[
    ("method", "method"),
    ("url", "url"),
    ("headers", "headers"),
    ("auth", "auth"),
    ("body", "body"),
    ("body_file", "body_file"),
    ("body-file", "body_file"),
    ("form", "form"),
    ("graphql", "graphql"),
    ("multipart", "multipart"),
    ("query", "query"),
];
const GRAPHQL_FIELDS: &[(&str, &str)] = &[
    ("query", "query"),
    ("variables", "variables"),
    ("operation_name", "operation_name"),
];
const AUTH_FIELDS: &[(&str, &str)] = &[
    ("bearer", "bearer"),
    ("basic", "basic"),
    ("api_key", "api_key"),
    ("oauth2", "oauth2"),
];
const BASIC_AUTH_FIELDS: &[(&str, &str)] = &[("username", "username"), ("password", "password")];
const API_KEY_AUTH_FIELDS: &[(&str, &str)] =
    &[("header", "header"), ("query", "query"), ("value", "value")];
/// Mirrors `model::OAuth2Config`.
const OAUTH2_AUTH_FIELDS: &[(&str, &str)] = &[
    ("token_url", "token_url"),
    ("grant_type", "grant_type"),
    ("client_id", "client_id"),
    ("client_secret", "client_secret"),
    ("client_auth", "client_auth"),
    ("username", "username"),
    ("password", "password"),
    ("refresh_token", "refresh_token"),
    ("scope", "scope"),
    ("audience", "audience"),
    ("params", "params"),
];
const MULTIPART_FIELDS: &[(&str, &str)] = &[("fields", "fields"), ("files", "files")];
const FORM_FIELD_FIELDS: &[(&str, &str)] = &[("name", "name"), ("value", "value")];
const FILE_FIELD_FIELDS: &[(&str, &str)] = &[
    ("name", "name"),
    ("path", "path"),
    ("content_type", "content_type"),
    ("filename", "filename"),
];
const POLL_FIELDS: &[(&str, &str)] = &[
    ("until", "until"),
    ("fail_when", "fail_when"),
    ("interval", "interval"),
    ("max_attempts", "max_attempts"),
    ("timeout", "timeout"),
];
const ASSERT_FIELDS: &[(&str, &str)] = &[
    ("status", "status"),
    ("duration", "duration"),
    ("ttfb", "ttfb"),
    ("redirect", "redirect"),
    ("certificate", "certificate"),
    ("openapi", "openapi"),
    ("headers", "headers"),
    ("body", "body"),
];
const REDIRECT_ASSERT_FIELDS: &[(&str, &str)] = &[("url", "url"), ("count", "count")];
const CERTIFICATE_ASSERT_FIELDS: &[(&str, &str)] = &[
    ("expires_in", "expires_in"),
    ("subject", "subject"),
    ("issuer", "issuer"),
    ("dns_name", "dns_name"),
];
const STATUS_ASSERT_FIELDS: &[(&str, &str)] = &[
    ("in", "in"),
    ("gte", "gte"),
    ("gt", "gt"),
    ("lte", "lte"),
    ("lt", "lt"),
];
// NAZ-464: shell-command step keys. Mirror `model::CommandStep`.
const COMMAND_FIELDS: &[(&str, &str)] = &[
    ("run", "run"),
    ("pass_env", "pass_env"),
    ("pass-env", "pass_env"),
    ("workdir", "workdir"),
    ("capture", "capture"),
];
const COMMAND_CAPTURE_FIELDS: &[(&str, &str)] = &[
    ("stdout_regex", "stdout_regex"),
    ("stdout-regex", "stdout_regex"),
    ("exit_code", "exit_code"),
    ("exit-code", "exit_code"),
    ("optional", "optional"),
];

// Extending this list? Also extend `CAPTURE_EXT_FIELDS` above so
// capture-side validation stays in lockstep with assertion-side.
const CAPTURE_EXT_FIELDS: &[(&str, &str)] = &[
    ("header", "header"),
    ("cookie", "cookie"),
    ("jsonpath", "jsonpath"),
    ("body", "body"),
    ("status", "status"),
    ("url", "url"),
    ("regex", "regex"),
    ("where", "where"),
    ("optional", "optional"),
    ("default", "default"),
    ("when", "when"),
];
/// Valid keys inside a `capture.when:` gate. Kept narrow so a typo
/// like `statuus: 201` fails validation with a fuzzy hint instead of
/// silently letting every response pass the gate.
const CAPTURE_WHEN_FIELDS: &[(&str, &str)] = &[("status", "status")];

/// Load a .tarn.yaml file to run or validate it: [`parse_source`] on
/// the file's text.
pub fn parse_file(path: &Path) -> Result<TestFile, TarnError> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| TarnError::Parse(format!("Failed to read {}: {}", path.display(), e)))?;
    parse_source(&content, path)
}

/// Load `content`, the text of the test file at `path` (an editor's
/// unsaved buffer, say), to run it: [`parse_str`] plus
/// [`check_builtin_calls`]. Includes are read from disk, relative to
/// `path`.
pub fn parse_source(content: &str, path: &Path) -> Result<TestFile, TarnError> {
    let test_file = parse_str(content, path)?;
    check_builtin_calls(content, path)?;
    Ok(test_file)
}

/// Reject `{{ $name }}` calls that no built-in answers (a typo such as
/// `{{ $uuidd }}`, with a "did you mean", or bad arguments), in the
/// file and everything it includes. Fails with the first; see
/// [`builtin_call_problems`] for all of them.
///
/// Kept out of [`parse_str`] on purpose: editors load the model from
/// half-typed documents (`{{ $` while completing a built-in) and must
/// still get completion, hover and navigation. Diagnostics
/// (`validation::validate_document`) and [`parse_file`] apply it.
pub fn check_builtin_calls(content: &str, path: &Path) -> Result<(), TarnError> {
    let mut value: serde_yaml::Value = serde_yaml::from_str(content)
        .map_err(|e| TarnError::Parse(enhance_parse_error(content, &e, path)))?;
    let source = SourceMap::new(content, &value);
    expand_includes(&mut value, content, path)?;
    match bad_builtin_calls(&value).into_iter().next() {
        Some(bad) => {
            let message = format!("{} at {}", bad.problem, bad.context);
            Err(
                template_problem(content, &source, &bad.expr, &bad.context, message)
                    .into_error(path),
            )
        }
        None => Ok(()),
    }
}

/// Mistakes a run would only hit at the step, for `tarn validate` and
/// editors: `{{ $name }}` calls no built-in answers, `{{ capture.x }}`
/// that no step the reference can see sets, and invalid JSONPath or
/// regex. Each is located at its node (a template at the call). Empty
/// when the YAML does not parse or an include does not resolve:
/// [`load_str`] reports that.
pub fn static_problems(content: &str, path: &Path) -> Vec<Problem> {
    let Ok(mut value) = serde_yaml::from_str::<serde_yaml::Value>(content) else {
        return Vec::new();
    };
    let mut source = SourceMap::new(content, &value);
    if expand_includes(&mut value, content, path).is_err() {
        return Vec::new();
    }
    // Cases are checked as written, before expansion, so a mistake is
    // reported once rather than once per case. A file whose cases do
    // not expand is reported by `load_str`.
    let mut problems: Vec<Problem> = bad_builtin_calls(&value)
        .into_iter()
        .map(|bad| {
            let message = format!("{} at {}", bad.problem, bad.context);
            template_problem(content, &source, &bad.expr, &bad.context, message)
        })
        .collect();
    problems.extend(
        static_checks::undefined_captures(&value)
            .into_iter()
            .map(|r| template_problem(content, &source, &r.expr, &r.at, r.message)),
    );
    if let Ok(expanded) = cases::expand(&mut value, base_dir_of(path)) {
        source.alias_cases(&expanded);
        if let Ok(test_file) = serde_yaml::from_value::<TestFile>(value) {
            let mut issues = static_checks::pattern_issues(&test_file, base_dir_of(path));
            // A pattern written once in a parameterized test is reported once.
            let mut seen = HashSet::new();
            issues.retain(|issue| seen.insert((source.locate(&issue.at), issue.message.clone())));
            problems.extend(source.problems(issues));
        }
    }
    problems
}

fn bad_builtin_calls(value: &serde_yaml::Value) -> Vec<BadBuiltinCall> {
    let mut found = Vec::new();
    visit_templates(value, &mut |expr, at| {
        if let Some(problem) =
            crate::builtin::diagnose(&crate::interpolation::pipeline_source(expr))
        {
            found.push(BadBuiltinCall {
                expr: expr.to_string(),
                problem,
                context: at.to_string(),
            });
        }
    });
    found
}

/// Every `{{ env.NAME }}` in `content` (and what it includes) for which
/// `is_defined(NAME)` is false, located at the reference. Empty when the
/// document does not load far enough to tell.
pub fn undefined_env_problems(
    content: &str,
    path: &Path,
    is_defined: impl Fn(&str) -> bool,
) -> Vec<Problem> {
    let Ok(mut value) = serde_yaml::from_str::<serde_yaml::Value>(content) else {
        return Vec::new();
    };
    let source = SourceMap::new(content, &value);
    if expand_includes(&mut value, content, path).is_err() {
        return Vec::new();
    }
    let mut problems = Vec::new();
    visit_templates(&value, &mut |expr, at| {
        let Some(name) = expr.strip_prefix("env.").map(str::trim) else {
            return;
        };
        if !is_defined(name) {
            let message = format!(
                "`{{{{ {expr} }}}}` is not defined by the inline `env:`, the env files, the selected `--env` or `--var`"
            );
            problems.push(template_problem(content, &source, expr, at, message));
        }
    });
    problems
}

/// A problem with the template `{{ expr }}` in the node at `at`, located
/// at the first such template from the start of that node. One in an
/// included step is located at its step list.
fn template_problem(
    content: &str,
    source: &SourceMap,
    expr: &str,
    at: &str,
    message: String,
) -> Problem {
    let node = source.locate(at);
    let call = node
        .and_then(|position| offset_of(content, position))
        .and_then(|start| {
            crate::interpolation::find_template(&content[start..], expr)
                .map(|offset| position_at(content, start + offset))
        });
    Problem {
        kind: ProblemKind::Validation,
        message,
        position: call.or(node),
    }
}

/// Byte offset of the 1-based `(line, column)` (column in characters).
fn offset_of(content: &str, (line, column): (usize, usize)) -> Option<usize> {
    let line_start = if line <= 1 {
        0
    } else {
        content.match_indices('\n').nth(line - 2)?.0 + 1
    };
    let rest = &content[line_start..];
    let within = rest
        .char_indices()
        .nth(column.saturating_sub(1))
        .map(|(offset, _)| offset)
        .unwrap_or(rest.len());
    Some(line_start + within)
}

/// 1-based `(line, column)` of a byte offset (column in characters).
fn position_at(content: &str, offset: usize) -> (usize, usize) {
    let before = &content[..offset];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
    (line, column)
}

/// Replace `include:` directives in `value` (parsed from `content`,
/// read from `path`) with the included steps.
fn expand_includes(
    value: &mut serde_yaml::Value,
    content: &str,
    path: &Path,
) -> Result<(), TarnError> {
    if !content.contains("include:") {
        return Ok(());
    }
    let mut visited = HashSet::new();
    visited.insert(std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()));
    resolve_includes(value, path, &mut visited)
}

/// The directory of the test file at `path`, which the paths in the file
/// are relative to.
fn base_dir_of(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new("."))
}

/// The files read to load a Tarn file: its transitive `include:` files
/// the files of its `cases:` and its OpenAPI document. The file itself
/// need not load, so a watch still sees the edit of a data file that
/// fixes it.
pub fn load_dependencies(path: &Path) -> Result<Vec<PathBuf>, TarnError> {
    let canonical = std::fs::canonicalize(path)
        .map_err(|e| TarnError::Parse(format!("Failed to read {}: {}", path.display(), e)))?;
    let base_dir = base_dir_of(&canonical);
    let root: serde_yaml::Value = std::fs::read_to_string(&canonical)
        .ok()
        .and_then(|content| serde_yaml::from_str(&content).ok())
        .unwrap_or_default();
    let mut files: Vec<PathBuf> = cases::files(&root)
        .into_iter()
        .map(|file| base_dir.join(file))
        .collect();
    let named = root.get("openapi").and_then(serde_yaml::Value::as_str);
    if let Some(document) = document_path(named, base_dir) {
        if let Ok(spec) = Spec::load(&document) {
            files.extend(spec.files().map(Path::to_path_buf));
        }
        files.push(document);
    }
    let mut dependencies: BTreeSet<PathBuf> = files
        .into_iter()
        .map(|file| std::fs::canonicalize(&file).unwrap_or(file))
        .collect();
    let mut visiting = HashSet::from([canonical.clone()]);
    collect_include_dependencies(&canonical, &mut dependencies, &mut visiting)?;
    Ok(dependencies.into_iter().collect())
}

/// Parse YAML content string into a TestFile struct. Fails with the
/// first problem [`load_str`] finds.
pub fn parse_str(content: &str, path: &Path) -> Result<TestFile, TarnError> {
    load_str(content, path).map_err(|failure| failure.into_error(path))
}

/// Load a test file from `content`, or report every problem that stops
/// it loading, each with its position. Problems are found in stages
/// (YAML syntax, includes, shape, types, semantics); a stage runs only
/// when the earlier ones found nothing, since its findings would be
/// noise otherwise.
pub fn load_str(content: &str, path: &Path) -> Result<TestFile, LoadFailure> {
    let mut raw_value: serde_yaml::Value = serde_yaml::from_str(content)
        .map_err(|e| LoadFailure::Problems(vec![syntax_problem(content, &e)]))?;
    let source = SourceMap::new(content, &raw_value);

    // Extract source locations from the ORIGINAL content (before
    // include expansion), keyed by the display path we will put on
    // every `Location.file` for this file. Sections an include changed
    // keep `None` locations (T55 / NAZ-260).
    let location_file = location_file_display(path);
    let pre_include_locations = parser_locations::extract(content, &location_file);

    expand_includes(&mut raw_value, content, path).map_err(LoadFailure::Include)?;

    let issues = shape_issues(&raw_value);
    if !issues.is_empty() {
        return Err(LoadFailure::Problems(source.problems(issues)));
    }

    let mut source = source;
    let expanded = cases::expand(&mut raw_value, base_dir_of(path))
        .map_err(|issues| LoadFailure::Problems(source.problems(issues)))?;
    source.alias_cases(&expanded);

    let mut test_file: TestFile = serde_path_to_error::deserialize(raw_value)
        .map_err(|e| LoadFailure::Problems(vec![type_problem(&source, &e)]))?;
    for case in expanded {
        if let Some(group) = test_file.tests.get_mut(&case.name) {
            group.case_of = Some(case.base);
        }
    }

    let issues = test_file_issues(&test_file);
    if !issues.is_empty() {
        return Err(LoadFailure::Problems(source.problems(issues)));
    }

    if let Some(locations) = pre_include_locations {
        attach_locations(&mut test_file, &locations);
    }
    Ok(test_file)
}

/// `content` is not YAML.
fn syntax_problem(content: &str, err: &serde_yaml::Error) -> Problem {
    Problem {
        kind: ProblemKind::Syntax,
        message: format!("{}{}", err, parse_error_hint(content)),
        position: err.location().map(|l| (l.line(), l.column())),
    }
}

/// The YAML has the right keys but a value of the wrong type, at the
/// node serde was reading (`steps[0].retries: invalid type: ...`).
fn type_problem(
    source: &SourceMap,
    err: &serde_path_to_error::Error<serde_yaml::Error>,
) -> Problem {
    let node = err.path().to_string();
    let (message, position) = if node == "." {
        (err.inner().to_string(), None)
    } else {
        (
            format!("{node}: {}", err.inner()),
            source.locate(&format!("root.{node}")),
        )
    };
    Problem {
        kind: ProblemKind::Parse,
        message,
        position,
    }
}

/// Resolve the path we surface on `Location.file` for a freshly
/// parsed test file. We canonicalize when possible so downstream
/// consumers (VS Code, CI) can anchor results unambiguously, but we
/// fall back to the original display path when canonicalization fails
/// (e.g. when the file only lives in memory during tests).
fn location_file_display(path: &Path) -> String {
    std::fs::canonicalize(path)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.display().to_string())
}

/// Copy step locations gathered from the pre-include YAML text onto
/// each parsed `Step`. Sections whose length no longer matches the
/// deserialized `TestFile` (because an `include:` directive expanded
/// into additional steps) are skipped; the `location` field on each
/// `StepResult` is documented as optional for exactly this reason.
fn attach_locations(test_file: &mut TestFile, locations: &FileLocations) {
    attach_section_locations(&mut test_file.setup, &locations.setup);
    attach_section_locations(&mut test_file.teardown, &locations.teardown);
    attach_section_locations(&mut test_file.after_each, &locations.after_each);
    attach_section_locations(&mut test_file.steps, &locations.flat_steps);
    for (name, group) in test_file.tests.iter_mut() {
        let written = group.case_of.as_ref().unwrap_or(name);
        if let Some(group_locations) = locations.tests.get(written) {
            attach_section_locations(&mut group.steps, &group_locations.steps);
            attach_section_locations(&mut group.teardown, &group_locations.teardown);
        }
    }
}

fn attach_section_locations(steps: &mut [Step], locations: &[StepLocations]) {
    if steps.len() != locations.len() {
        // Include expansion (or some other transformation) changed
        // the step count — leave locations as None rather than
        // guessing at a misalignment.
        return;
    }
    for (step, loc) in steps.iter_mut().zip(locations.iter()) {
        if let Some(name_location) = &loc.name {
            step.location = Some(name_location.clone());
        }
        if !loc.assertions.is_empty() {
            step.assertion_locations = loc.assertions.clone();
        }
        attach_section_locations(&mut step.defer, &loc.deferred);
    }
}

/// Resolve a `Location` for any assertion whose label matches one in
/// the step's `assertion_locations` map. Used by the runner to stamp
/// every `AssertionResult` with its source range.
pub(crate) fn assertion_location(step: &Step, label: &str) -> Option<Location> {
    step.assertion_locations.get(label).cloned()
}

/// Format Tarn YAML into a normalized, canonical layout without expanding include directives.
pub fn format_str(content: &str, path: &Path) -> Result<String, TarnError> {
    let mut raw_value: serde_yaml::Value = serde_yaml::from_str(content)
        .map_err(|e| TarnError::Parse(enhance_parse_error(content, &e, path)))?;
    validate_yaml_shape(&raw_value, path)?;
    validate_formattable_test_file(content, &raw_value, path)?;
    normalize_root_value(&mut raw_value);

    let mut formatted = match crate::format::emit::to_yaml(&raw_value) {
        Some(formatted) => formatted,
        // A collection used as a mapping key: only `serde_yaml` writes it.
        None => serde_yaml::to_string(&raw_value).map_err(|e| {
            TarnError::Parse(format!("{}: Failed to render YAML: {}", path.display(), e))
        })?,
    };
    if let Some(schema_directive) = extract_schema_directive(content) {
        formatted = format!("{schema_directive}\n{formatted}");
    }
    if uses_crlf(content) {
        formatted = formatted.replace('\n', "\r\n");
    }
    Ok(formatted)
}

/// Whether a file's lines end in CRLF, judged by its first line break as
/// rustfmt's `newline_style = "Auto"` does. The formatter writes the
/// file's own line endings back, so a CRLF file (as Git for Windows
/// checks files out) is not reported as unformatted for them alone. A
/// line break in the written YAML is always a line break: line breaks
/// inside values are escaped or are lines of a `|` block.
fn uses_crlf(content: &str) -> bool {
    content
        .find('\n')
        .is_some_and(|end| content[..end].ends_with('\r'))
}

fn validate_formattable_test_file(
    content: &str,
    raw_value: &serde_yaml::Value,
    path: &Path,
) -> Result<(), TarnError> {
    let mut validation_value = raw_value.clone();
    expand_includes(&mut validation_value, content, path)?;
    if let Err(issues) = cases::expand(&mut validation_value, base_dir_of(path)) {
        if let Some(issue) = issues.into_iter().next() {
            return Err(issue.into_error(path));
        }
    }

    let test_file: TestFile = serde_yaml::from_value(validation_value)
        .map_err(|e| TarnError::Parse(format!("{}: {}", path.display(), e)))?;
    match test_file_issues(&test_file).into_iter().next() {
        Some(issue) => Err(issue.into_error(path)),
        None => Ok(()),
    }
}

fn extract_schema_directive(content: &str) -> Option<&str> {
    content.lines().find_map(|line| {
        let trimmed = line.trim();
        if trimmed.starts_with("# yaml-language-server: $schema=") {
            Some(trimmed)
        } else {
            None
        }
    })
}

fn normalize_root_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Mapping(map) = value {
        normalize_known_mapping_in_place(map, TOP_LEVEL_FIELDS, |key, value| match key {
            "defaults" => normalize_defaults_value(value),
            "redaction" => normalize_redaction_value(value),
            "setup" | "teardown" | "after_each" | "steps" => normalize_steps_value(value),
            "tests" => normalize_tests_value(value),
            _ => {}
        });
    }
}

fn normalize_defaults_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Mapping(map) = value {
        normalize_known_mapping_in_place(map, DEFAULT_FIELDS, |key, value| match key {
            "auth" => normalize_auth_value(value),
            "bench" => normalize_bench_value(value),
            _ => {}
        });
    }
}

fn normalize_bench_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Mapping(map) = value {
        normalize_known_mapping_in_place(map, BENCH_FIELDS, |key, value| {
            if let ("data", serde_yaml::Value::Mapping(data)) = (key, value) {
                normalize_known_mapping_in_place(data, BENCH_DATA_FIELDS, |_key, _value| {});
            }
        });
    }
}

fn normalize_redaction_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Mapping(map) = value {
        normalize_known_mapping_in_place(map, REDACTION_FIELDS, |_key, _value| {});
    }
}

fn normalize_tests_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Mapping(tests) = value {
        for (_, group_value) in tests.iter_mut() {
            normalize_test_group_value(group_value);
        }
    }
}

fn normalize_test_group_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Mapping(map) = value {
        normalize_known_mapping_in_place(map, TEST_GROUP_FIELDS, |key, value| {
            if TEST_STEP_KEYS.contains(&key) {
                normalize_steps_value(value);
            } else if key == "cases" {
                if let serde_yaml::Value::Mapping(map) = value {
                    normalize_known_mapping_in_place(map, cases::CASES_FILE_FIELDS, |_, _| {});
                }
            }
        });
    }
}

fn normalize_steps_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Sequence(steps) = value {
        for step_value in steps {
            normalize_step_value(step_value);
        }
    }
}

fn normalize_step_value(value: &mut serde_yaml::Value) {
    let Some(map) = value.as_mapping_mut() else {
        return;
    };
    if map.contains_key(serde_yaml::Value::String("include".into())) {
        normalize_known_mapping_in_place(map, INCLUDE_FIELDS, |key, value| {
            if key == "override" {
                normalize_include_override_value(value);
            }
        });
        return;
    }
    normalize_step_fields(map);
}

fn normalize_step_fields(map: &mut serde_yaml::Mapping) {
    normalize_known_mapping_in_place(map, STEP_FIELDS, |key, value| match key {
        "request" => normalize_request_value(value),
        "command" => normalize_command_value(value),
        "capture" => normalize_capture_map_value(value),
        "assert" => normalize_assertion_value(value),
        "poll" => normalize_poll_value(value),
        "defer" => normalize_steps_value(value),
        "bench" => normalize_bench_value(value),
        _ => {}
    });
}

fn normalize_include_override_value(value: &mut serde_yaml::Value) {
    let Some(map) = value.as_mapping_mut() else {
        return;
    };
    normalize_step_fields(map);
}

fn normalize_command_value(value: &mut serde_yaml::Value) {
    let Some(map) = value.as_mapping_mut() else {
        return;
    };
    normalize_known_mapping_in_place(map, COMMAND_FIELDS, |key, value| {
        if key == "capture" {
            if let serde_yaml::Value::Mapping(capture_map) = value {
                for (_, capture_value) in capture_map.iter_mut() {
                    if let serde_yaml::Value::Mapping(spec_map) = capture_value {
                        normalize_known_mapping_in_place(
                            spec_map,
                            COMMAND_CAPTURE_FIELDS,
                            |_key, _value| {},
                        );
                    }
                }
            }
        }
    });
}

fn normalize_request_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Mapping(map) = value {
        normalize_known_mapping_in_place(map, REQUEST_FIELDS, |key, value| match key {
            "auth" => normalize_auth_value(value),
            "graphql" => normalize_graphql_value(value),
            "multipart" => normalize_multipart_value(value),
            _ => {}
        });
    }
}

fn normalize_auth_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Mapping(map) = value {
        normalize_known_mapping_in_place(map, AUTH_FIELDS, |key, value| {
            let fields = match key {
                "basic" => BASIC_AUTH_FIELDS,
                "api_key" => API_KEY_AUTH_FIELDS,
                "oauth2" => OAUTH2_AUTH_FIELDS,
                _ => return,
            };
            if let serde_yaml::Value::Mapping(map) = value {
                normalize_known_mapping_in_place(map, fields, |_key, _value| {});
            }
        });
    }
}

fn normalize_graphql_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Mapping(map) = value {
        normalize_known_mapping_in_place(map, GRAPHQL_FIELDS, |_key, _value| {});
    }
}

fn normalize_multipart_value(value: &mut serde_yaml::Value) {
    let Some(map) = value.as_mapping_mut() else {
        return;
    };
    normalize_known_mapping_in_place(map, MULTIPART_FIELDS, |key, value| match key {
        "fields" => normalize_mapping_sequence(value, FORM_FIELD_FIELDS),
        "files" => normalize_mapping_sequence(value, FILE_FIELD_FIELDS),
        _ => {}
    });
}

fn normalize_mapping_sequence(value: &mut serde_yaml::Value, fields: &[(&str, &str)]) {
    if let serde_yaml::Value::Sequence(items) = value {
        for item in items {
            if let serde_yaml::Value::Mapping(map) = item {
                normalize_known_mapping_in_place(map, fields, |_key, _value| {});
            }
        }
    }
}

fn normalize_capture_map_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Mapping(map) = value {
        for (_, capture_value) in map.iter_mut() {
            if let serde_yaml::Value::Mapping(capture_map) = capture_value {
                normalize_known_mapping_in_place(
                    capture_map,
                    CAPTURE_EXT_FIELDS,
                    |_key, _value| {},
                );
            }
        }
    }
}

fn normalize_poll_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Mapping(map) = value {
        normalize_known_mapping_in_place(map, POLL_FIELDS, |key, value| {
            if matches!(key, "until" | "fail_when") {
                normalize_assertion_value(value);
            }
        });
    }
}

fn normalize_assertion_value(value: &mut serde_yaml::Value) {
    let Some(map) = value.as_mapping_mut() else {
        return;
    };
    normalize_known_mapping_in_place(map, ASSERT_FIELDS, |key, value| match key {
        "redirect" => normalize_redirect_assertion_value(value),
        "certificate" => {
            if let serde_yaml::Value::Mapping(map) = value {
                normalize_known_mapping_in_place(map, CERTIFICATE_ASSERT_FIELDS, |_, _| {});
            }
        }
        "body" => normalize_body_assertions_value(value),
        _ => {}
    });
}

fn normalize_redirect_assertion_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Mapping(map) = value {
        normalize_known_mapping_in_place(map, REDIRECT_ASSERT_FIELDS, |_key, _value| {});
    }
}

fn normalize_body_assertions_value(value: &mut serde_yaml::Value) {
    if let serde_yaml::Value::Mapping(assertions) = value {
        for (_, body_assertion) in assertions.iter_mut() {
            if let serde_yaml::Value::Mapping(map) = body_assertion {
                normalize_assertion_operator_map(map);
            }
        }
    }
}

fn normalize_assertion_operator_map(map: &mut serde_yaml::Mapping) {
    let allowed: Vec<(&str, &str)> = ASSERTION_OPERATORS.iter().map(|op| (*op, *op)).collect();
    normalize_known_mapping_in_place(map, &allowed, |_key, _value| {});
}

fn normalize_known_mapping_in_place<F>(
    map: &mut serde_yaml::Mapping,
    fields: &[(&str, &str)],
    mut normalize_value: F,
) where
    F: FnMut(&str, &mut serde_yaml::Value),
{
    let original = std::mem::take(map);
    let mut ordered = serde_yaml::Mapping::new();
    let mut leftovers = Vec::new();

    for (key, mut value) in original {
        let Some(key_name) = yaml_key_as_string(&key).map(|s| s.to_string()) else {
            leftovers.push((key, value));
            continue;
        };

        let canonical = canonical_key(&key_name, fields).unwrap_or(key_name.as_str());
        normalize_value(canonical, &mut value);

        if canonical_key(&key_name, fields).is_some() {
            ordered.insert(serde_yaml::Value::String(canonical.to_string()), value);
        } else {
            leftovers.push((serde_yaml::Value::String(key_name), value));
        }
    }

    let mut normalized = serde_yaml::Mapping::new();
    for (_, canonical) in fields {
        let key = serde_yaml::Value::String((*canonical).to_string());
        if let Some(value) = ordered.remove(&key) {
            normalized.insert(key, value);
        }
    }
    for (key, value) in leftovers {
        normalized.insert(key, value);
    }
    *map = normalized;
}

fn canonical_key<'a>(key: &str, fields: &'a [(&str, &str)]) -> Option<&'a str> {
    fields.iter().find_map(|(alias, canonical)| {
        if *alias == key {
            Some(*canonical)
        } else {
            None
        }
    })
}

/// Keys of a step whose values Tarn never interpolates, so `{{ $x }}`
/// in them is plain text, not a call.
const UNINTERPOLATED_KEYS: &[&str] = &["name", "description", "tags", "script", "bench"];

/// Keys of the file that hold steps.
const STEP_CONTAINER_KEYS: &[&str] = &["setup", "teardown", "after_each", "steps"];

/// Keys of a named test that hold steps: its own, then its teardown.
const TEST_STEP_KEYS: &[&str] = &["steps", "teardown"];

/// A `{{ $… }}` call no built-in answers, found by
/// [`check_builtin_calls`].
struct BadBuiltinCall {
    /// The expression inside `{{ }}`.
    expr: String,
    /// What is wrong, from [`crate::builtin::diagnose`].
    problem: String,
    /// Where in the document, e.g. `root.steps[0].request.url`.
    context: String,
}

/// Call `visit(expr, at)` for every `{{ expr }}` Tarn interpolates in a
/// test file: in `defaults` and in every step, but not in the names,
/// descriptions, tags, scripts or the `env:` block, which are used as
/// written.
fn visit_templates(root: &serde_yaml::Value, visit: &mut dyn FnMut(&str, &str)) {
    let Some(map) = root.as_mapping() else {
        return;
    };
    if let Some(defaults) = mapping_value(map, "defaults") {
        visit_data_templates(defaults, "root.defaults", visit);
    }
    for section in STEP_CONTAINER_KEYS {
        visit_step_list_templates(
            mapping_value(map, section),
            &format!("root.{section}"),
            visit,
        );
    }
    for (name, group) in mapping_value(map, "tests")
        .and_then(|t| t.as_mapping())
        .into_iter()
        .flatten()
    {
        let Some(name) = name.as_str() else {
            continue;
        };
        for key in TEST_STEP_KEYS {
            let steps = group.as_mapping().and_then(|g| mapping_value(g, key));
            visit_step_list_templates(steps, &format!("root.tests.{name}.{key}"), visit);
        }
    }
}

fn visit_step_list_templates(
    steps: Option<&serde_yaml::Value>,
    at: &str,
    visit: &mut dyn FnMut(&str, &str),
) {
    for (index, step) in steps
        .and_then(|s| s.as_sequence())
        .into_iter()
        .flatten()
        .enumerate()
    {
        visit_step_templates(step, &format!("{at}[{index}]"), &[], visit);
    }
}

/// The templates of one step, except under its keys in `skip` and
/// those Tarn never interpolates.
fn visit_step_templates(
    step: &serde_yaml::Value,
    at: &str,
    skip: &[&str],
    visit: &mut dyn FnMut(&str, &str),
) {
    for (key, value) in step.as_mapping().into_iter().flatten() {
        let Some(key) = key.as_str() else {
            continue;
        };
        if key == "defer" && !skip.contains(&key) {
            visit_step_list_templates(Some(value), &format!("{at}.defer"), visit);
        } else if !UNINTERPOLATED_KEYS.contains(&key) && !skip.contains(&key) {
            visit_data_templates(value, &format!("{at}.{key}"), visit);
        }
    }
}

/// Every string in `value`, keys included; a templated key is reported
/// at its mapping.
fn visit_data_templates(value: &serde_yaml::Value, at: &str, visit: &mut dyn FnMut(&str, &str)) {
    match value {
        serde_yaml::Value::String(text) => {
            for expr in crate::interpolation::find_unresolved(text) {
                visit(&expr, at);
            }
        }
        serde_yaml::Value::Sequence(items) => {
            for (index, item) in items.iter().enumerate() {
                visit_data_templates(item, &format!("{at}[{index}]"), visit);
            }
        }
        serde_yaml::Value::Mapping(map) => {
            for (key, item) in map {
                visit_data_templates(key, at, visit);
                let here = match key.as_str() {
                    Some(k) => format!("{at}.{k}"),
                    None => at.to_string(),
                };
                visit_data_templates(item, &here, visit);
            }
        }
        serde_yaml::Value::Tagged(tagged) => visit_data_templates(&tagged.value, at, visit),
        _ => {}
    }
}

/// What kind of problem a [`Problem`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemKind {
    /// The text is not valid YAML.
    Syntax,
    /// The YAML is not a test file (a wrong type, a missing field, an
    /// empty name).
    Parse,
    /// The test file is well-formed but contradicts itself (unknown
    /// field, two body sources, a bad duration).
    Validation,
}

/// A problem that stops a test file from loading, with the 1-based
/// `(line, column)` of the node it is about when that is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub kind: ProblemKind,
    /// What is wrong, without the file name or position.
    pub message: String,
    pub position: Option<(usize, usize)>,
}

impl Problem {
    /// The error `parse_str` returns for this problem:
    /// `path:line:column: message`, or `path: message`.
    pub fn into_error(self, path: &Path) -> TarnError {
        let text = match self.position {
            Some((line, column)) => format!("{}:{line}:{column}: {}", path.display(), self.message),
            None => format!("{}: {}", path.display(), self.message),
        };
        match self.kind {
            ProblemKind::Syntax | ProblemKind::Parse => TarnError::Parse(text),
            ProblemKind::Validation => TarnError::Validation(text),
        }
    }
}

/// Why [`load_str`] could not load a document.
#[derive(Debug)]
pub enum LoadFailure {
    /// Located problems in the document, at least one, in the order found.
    Problems(Vec<Problem>),
    /// An `include:` could not be resolved; the error names the file.
    Include(TarnError),
}

impl LoadFailure {
    /// The first problem as an error: what `parse_str` reports.
    pub fn into_error(self, path: &Path) -> TarnError {
        match self {
            LoadFailure::Include(error) => error,
            LoadFailure::Problems(problems) => match problems.into_iter().next() {
                Some(problem) => problem.into_error(path),
                None => TarnError::Parse(format!("{}: invalid test file", path.display())),
            },
        }
    }
}

/// A problem in a test document, located by the logical path of the
/// node it is about (`root.steps[0].request.url`, `root.defaults.timeuot`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Issue {
    kind: ProblemKind,
    /// Logical path of the offending node.
    at: String,
    /// What is wrong, without the file name.
    message: String,
}

impl Issue {
    fn into_error(self, path: &Path) -> TarnError {
        Problem {
            kind: self.kind,
            message: self.message,
            position: None,
        }
        .into_error(path)
    }
}

/// Positions of the nodes of one document, for turning the logical
/// path of an [`Issue`] into a line and column.
struct SourceMap {
    positions: HashMap<String, (usize, usize)>,
    /// Step lists whose items from this index on were replaced by
    /// `include:` expansion, so an expanded index no longer names the
    /// same item in the source.
    shifted: Vec<(String, usize)>,
    /// `(root.tests.CASE, root.tests.BASE)` for each case of a
    /// parameterized test: a node of a case is located in its test.
    cases: Vec<(String, String)>,
}

impl SourceMap {
    /// `value` is `content` parsed, before includes are expanded.
    fn new(content: &str, value: &serde_yaml::Value) -> Self {
        let positions = parser_locations::node_positions(content).unwrap_or_default();
        let mut shifted = Vec::new();
        let mut note =
            |at: String, steps: &serde_yaml::Value| note_includes(at, steps, &mut shifted);
        if let Some(root) = value.as_mapping() {
            for section in STEP_CONTAINER_KEYS {
                if let Some(steps) = mapping_value(root, section) {
                    note(format!("root.{section}"), steps);
                }
            }
            for (name, group) in mapping_value(root, "tests")
                .and_then(|tests| tests.as_mapping())
                .into_iter()
                .flatten()
            {
                for key in TEST_STEP_KEYS {
                    if let (Some(name), Some(steps)) = (
                        name.as_str(),
                        group.as_mapping().and_then(|g| mapping_value(g, key)),
                    ) {
                        note(format!("root.tests.{name}.{key}"), steps);
                    }
                }
            }
        }
        SourceMap {
            positions,
            shifted,
            cases: Vec::new(),
        }
    }

    fn alias_cases(&mut self, expanded: &[cases::Expanded]) {
        self.cases.extend(expanded.iter().map(|case| {
            (
                format!("root.tests.{}", case.name),
                format!("root.tests.{}", case.base),
            )
        }));
    }

    /// Position of the node at `at`, or of its nearest ancestor that
    /// exists in the source.
    fn locate(&self, at: &str) -> Option<(usize, usize)> {
        for (case, base) in &self.cases {
            if let Some(rest) = at.strip_prefix(case.as_str()) {
                if rest.is_empty() || rest.starts_with(['.', '[']) {
                    return self.locate(&format!("{base}{rest}"));
                }
            }
        }
        for (list, first_include) in &self.shifted {
            let index = at
                .strip_prefix(list.as_str())
                .and_then(|rest| rest.strip_prefix('['))
                .and_then(|rest| rest.split(']').next())
                .and_then(|index| index.parse::<usize>().ok());
            if index.is_some_and(|index| index >= *first_include) {
                return self.positions.get(list).copied();
            }
        }
        let mut candidate = at;
        loop {
            if let Some(position) = self.positions.get(candidate) {
                return Some(*position);
            }
            candidate = &candidate[..candidate.rfind(['.', '['])?];
        }
    }

    fn problems(&self, issues: Vec<Issue>) -> Vec<Problem> {
        issues
            .into_iter()
            .map(|issue| Problem {
                kind: issue.kind,
                position: self.locate(&issue.at),
                message: issue.message,
            })
            .collect()
    }
}

/// Record in `shifted` where the step list at `at` (and the `defer:`
/// lists of its steps) starts to differ from the source once includes
/// are expanded.
fn note_includes(at: String, steps: &serde_yaml::Value, shifted: &mut Vec<(String, usize)>) {
    let steps: Vec<&serde_yaml::Mapping> = steps
        .as_sequence()
        .into_iter()
        .flatten()
        .filter_map(|step| step.as_mapping())
        .collect();
    for (index, step) in steps.iter().enumerate() {
        if let Some(deferred) = mapping_value(step, "defer") {
            note_includes(format!("{at}[{index}].defer"), deferred, shifted);
        }
    }
    let first_include = steps
        .iter()
        .position(|step| mapping_value(step, "include").is_some());
    if let Some(index) = first_include {
        shifted.push((at, index));
    }
}

/// Collects every [`Issue`] of a validation pass instead of stopping at
/// the first, so `tarn validate` reports all of them in one run.
#[derive(Debug, Default)]
struct Issues {
    found: Vec<Issue>,
}

impl Issues {
    fn push(&mut self, at: impl Into<String>, message: impl Into<String>) {
        self.found.push(Issue {
            kind: ProblemKind::Validation,
            at: at.into(),
            message: message.into(),
        });
    }

    fn push_parse(&mut self, at: impl Into<String>, message: impl Into<String>) {
        self.found.push(Issue {
            kind: ProblemKind::Parse,
            at: at.into(),
            message: message.into(),
        });
    }

    fn mapping<'v>(
        &mut self,
        value: &'v serde_yaml::Value,
        context: &str,
    ) -> Option<&'v serde_yaml::Mapping> {
        let map = value.as_mapping();
        if map.is_none() {
            self.push(
                context,
                format!("Expected {context} to be a YAML mapping/object"),
            );
        }
        map
    }

    fn sequence<'v>(
        &mut self,
        value: &'v serde_yaml::Value,
        context: &str,
    ) -> Option<&'v Vec<serde_yaml::Value>> {
        let sequence = value.as_sequence();
        if sequence.is_none() {
            self.push(
                context,
                format!("Expected {context} to be a YAML list/sequence"),
            );
        }
        sequence
    }

    /// Report every key of `map` that `allowed` does not list.
    fn known_keys(&mut self, map: &serde_yaml::Mapping, allowed: &[(&str, &str)], context: &str) {
        for key in map.keys() {
            let Some(key) = yaml_key_as_string(key) else {
                continue;
            };
            if !allowed.iter().any(|(accepted, _)| *accepted == key) {
                self.push(
                    format!("{context}.{key}"),
                    unknown_field_message(context, key, allowed),
                );
            }
        }
    }

    fn known_mapping<'v>(
        &mut self,
        value: &'v serde_yaml::Value,
        allowed: &[(&str, &str)],
        context: &str,
    ) -> Option<&'v serde_yaml::Mapping> {
        let map = self.mapping(value, context)?;
        self.known_keys(map, allowed, context);
        Some(map)
    }

    fn into_result(self, path: &Path) -> Result<(), TarnError> {
        match self.found.into_iter().next() {
            Some(first) => Err(first.into_error(path)),
            None => Ok(()),
        }
    }
}

/// Every unknown field, misplaced block and wrong YAML type in `value`.
fn shape_issues(value: &serde_yaml::Value) -> Vec<Issue> {
    let mut issues = Issues::default();
    check_shape(value, &mut issues);
    issues.found
}

fn validate_yaml_shape(value: &serde_yaml::Value, path: &Path) -> Result<(), TarnError> {
    let mut issues = Issues::default();
    check_shape(value, &mut issues);
    issues.into_result(path)
}

fn check_shape(value: &serde_yaml::Value, issues: &mut Issues) {
    let Some(root) = issues.known_mapping(value, TOP_LEVEL_FIELDS, "root") else {
        return;
    };

    for key in ["redaction", "redact"] {
        if let Some(value) = mapping_value(root, key) {
            issues.known_mapping(value, REDACTION_FIELDS, &format!("root.{key}"));
        }
    }
    if let Some(value) = mapping_value(root, "defaults") {
        if let Some(defaults) = issues.known_mapping(value, DEFAULT_FIELDS, "root.defaults") {
            if let Some(auth) = mapping_value(defaults, "auth") {
                check_auth(auth, "root.defaults.auth", issues);
            }
            if let Some(bench) = mapping_value(defaults, "bench") {
                check_bench(bench, "root.defaults.bench", issues);
            }
        }
    }
    for section in STEP_CONTAINER_KEYS {
        if let Some(value) = mapping_value(root, section) {
            check_steps_sequence(value, &format!("root.{section}"), issues);
        }
    }
    if let Some(value) = mapping_value(root, "tests") {
        if let Some(tests) = issues.mapping(value, "root.tests") {
            for (name, test_group) in tests {
                match yaml_key_as_string(name) {
                    Some(test_name) => {
                        check_test_group(test_group, &format!("root.tests.{test_name}"), issues)
                    }
                    None => issues.push(
                        "root.tests",
                        "Test group name at root.tests must be a string",
                    ),
                }
            }
        }
    }
}

fn check_test_group(value: &serde_yaml::Value, context: &str, issues: &mut Issues) {
    let Some(group) = issues.known_mapping(value, TEST_GROUP_FIELDS, context) else {
        return;
    };
    for key in TEST_STEP_KEYS {
        if let Some(steps) = mapping_value(group, key) {
            check_steps_sequence(steps, &format!("{context}.{key}"), issues);
        }
    }
}

fn check_steps_sequence(value: &serde_yaml::Value, context: &str, issues: &mut Issues) {
    let Some(steps) = issues.sequence(value, context) else {
        return;
    };
    for (index, step) in steps.iter().enumerate() {
        check_step(step, &format!("{context}[{index}]"), issues);
    }
}

fn check_step(value: &serde_yaml::Value, context: &str, issues: &mut Issues) {
    let Some(step) = issues.mapping(value, context) else {
        return;
    };

    if mapping_value(step, "include").is_some() {
        issues.known_keys(step, INCLUDE_FIELDS, context);
        return;
    }

    let before = issues.found.len();
    issues.known_keys(step, STEP_FIELDS, context);
    let has_unknown_key = issues.found.len() > before;

    let has_request = mapping_value(step, "request").is_some();
    let has_command = mapping_value(step, "command").is_some();
    match (has_request, has_command) {
        (true, true) => issues.push(
            context,
            format!("{context} sets both `request:` and `command:` — a step is either an HTTP request or a shell command, not both"),
        ),
        // A misspelled `request:` is already reported as unknown.
        (false, false) if !has_unknown_key => issues.push(
            context,
            format!("{context} must define either a `request:` (HTTP) or `command:` (shell) block"),
        ),
        _ => {}
    }

    if let Some(request) = mapping_value(step, "request") {
        check_request(request, &format!("{context}.request"), issues);
    }
    if let Some(deferred) = mapping_value(step, "defer") {
        let list = context.rfind('[').map_or(context, |at| &context[..at]);
        if is_cleanup_list(list) {
            issues.push(
                format!("{context}.defer"),
                format!(
                    "{context} has `defer:`, but {list} is clean-up itself; list the steps there"
                ),
            );
        }
        check_steps_sequence(deferred, &format!("{context}.defer"), issues);
    }
    if let Some(bench) = mapping_value(step, "bench") {
        check_bench(bench, &format!("{context}.bench"), issues);
    }
    if let Some(command) = mapping_value(step, "command") {
        check_command(command, &format!("{context}.command"), issues);
        // Command steps cannot share request-only sub-blocks. The
        // capture map shape is also different (regex/exit_code rather
        // than JSONPath/header), and `assert:` / `poll:` only make sense
        // for HTTP responses — flag them early so users do not silently
        // get ignored fields.
        for forbidden in ["assert", "poll", "bench", "compressed"] {
            if mapping_value(step, forbidden).is_some() {
                issues.push(
                    format!("{context}.{forbidden}"),
                    format!("{context} sets `{forbidden}:` on a `command:` step, but it is only valid on `request:` steps"),
                );
            }
        }
    } else {
        if let Some(capture) = mapping_value(step, "capture") {
            check_capture_map(capture, &format!("{context}.capture"), issues);
        }
        if let Some(assertion) = mapping_value(step, "assert") {
            check_assertion(assertion, &format!("{context}.assert"), issues);
        }
        if let Some(poll) = mapping_value(step, "poll") {
            check_poll(poll, &format!("{context}.poll"), issues);
        }
    }
}

/// Whether the step list at `context` is clean-up already, where a
/// `defer:` would have nothing to wait for.
fn is_cleanup_list(context: &str) -> bool {
    [".teardown", ".after_each", ".defer"]
        .iter()
        .any(|list| context.ends_with(list))
}

fn check_bench(value: &serde_yaml::Value, context: &str, issues: &mut Issues) {
    let Some(bench) = issues.known_mapping(value, BENCH_FIELDS, context) else {
        return;
    };
    if let Some(data) = mapping_value(bench, "data") {
        issues.known_mapping(data, BENCH_DATA_FIELDS, &format!("{context}.data"));
    }
    if let Some(serde_yaml::Value::Sequence(stages)) = mapping_value(bench, "stages") {
        for (index, stage) in stages.iter().enumerate() {
            let at = format!("{context}.stages[{index}]");
            issues.known_mapping(stage, BENCH_STAGE_FIELDS, &at);
        }
    }
    if let Some(serde_yaml::Value::Mapping(metrics)) = mapping_value(bench, "server_timing") {
        for (name, limits) in metrics {
            let name = name.as_str().unwrap_or_default();
            let at = format!("{context}.server_timing.{name}");
            issues.known_mapping(limits, LATENCY_LIMIT_FIELDS, &at);
        }
    }
}

fn check_command(value: &serde_yaml::Value, context: &str, issues: &mut Issues) {
    let Some(command) = issues.known_mapping(value, COMMAND_FIELDS, context) else {
        return;
    };

    match mapping_value(command, "run") {
        None => issues.push(
            context,
            format!("{context} is missing the required `run:` field"),
        ),
        Some(run) if !run.is_string() => issues.push(
            format!("{context}.run"),
            format!("{context}.run must be a string"),
        ),
        Some(run) if run.as_str().is_some_and(|s| s.trim().is_empty()) => issues.push(
            format!("{context}.run"),
            format!("{context}.run must not be empty"),
        ),
        Some(_) => {}
    }

    if let Some(pass_env) = field_value(command, "pass_env") {
        if let Some(names) = issues.sequence(pass_env, &format!("{context}.pass_env")) {
            for (i, name) in names.iter().enumerate() {
                if !name.is_string() {
                    issues.push(
                        format!("{context}.pass_env[{i}]"),
                        format!("{context}.pass_env[{i}] must be a string"),
                    );
                }
            }
        }
    }

    let Some(captures) = mapping_value(command, "capture") else {
        return;
    };
    let Some(map) = issues.mapping(captures, &format!("{context}.capture")) else {
        return;
    };
    for (capture_name, capture_spec) in map {
        let name = yaml_key_as_string(capture_name).unwrap_or("<capture>");
        let spec_context = format!("{context}.capture.{name}");
        let Some(spec) = issues.known_mapping(capture_spec, COMMAND_CAPTURE_FIELDS, &spec_context)
        else {
            continue;
        };
        let has_regex = field_value(spec, "stdout_regex").is_some();
        let exit_code = field_value(spec, "exit_code")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if has_regex && exit_code {
            issues.push(
                &spec_context,
                format!("{spec_context} sets both `stdout_regex` and `exit_code: true` — pick one source per capture"),
            );
        }
        if !has_regex && !exit_code {
            issues.push(
                &spec_context,
                format!("{spec_context} must set one of `stdout_regex:` or `exit_code: true`"),
            );
        }
    }
}

/// Request body sources; at most one may be set.
const BODY_SOURCES: &[&str] = &["body", "body_file", "form", "graphql", "multipart"];

fn check_request(value: &serde_yaml::Value, context: &str, issues: &mut Issues) {
    let Some(request) = issues.known_mapping(value, REQUEST_FIELDS, context) else {
        return;
    };

    // Each source fills the one request body; with two, one would be
    // silently dropped.
    let sources: Vec<&str> = BODY_SOURCES
        .iter()
        .copied()
        .filter(|source| field_value(request, source).is_some())
        .collect();
    if let [first, second, ..] = sources[..] {
        issues.push(
            format!("{context}.{second}"),
            format!("{context} sets both `{first}` and `{second}` — use only one"),
        );
    }

    if let Some(auth) = mapping_value(request, "auth") {
        check_auth(auth, &format!("{context}.auth"), issues);
    }
    if let Some(graphql) = mapping_value(request, "graphql") {
        issues.known_mapping(graphql, GRAPHQL_FIELDS, &format!("{context}.graphql"));
    }
    if let Some(multipart) = mapping_value(request, "multipart") {
        check_multipart(multipart, &format!("{context}.multipart"), issues);
    }
}

fn check_auth(value: &serde_yaml::Value, context: &str, issues: &mut Issues) {
    let Some(auth) = issues.known_mapping(value, AUTH_FIELDS, context) else {
        return;
    };
    if let Some(basic) = mapping_value(auth, "basic") {
        issues.known_mapping(basic, BASIC_AUTH_FIELDS, &format!("{context}.basic"));
    }
    if let Some(api_key) = mapping_value(auth, "api_key") {
        let at = format!("{context}.api_key");
        if let Some(api_key) = issues.known_mapping(api_key, API_KEY_AUTH_FIELDS, &at) {
            let places = ["header", "query"]
                .into_iter()
                .filter(|place| mapping_value(api_key, place).is_some())
                .count();
            if places != 1 {
                issues.push(
                    &at,
                    format!("{at} must name exactly one place for the key: header or query"),
                );
            }
        }
    }
    if let Some(oauth2) = mapping_value(auth, "oauth2") {
        check_oauth2(oauth2, &format!("{context}.oauth2"), issues);
    }
    let source_count = ["bearer", "basic", "api_key", "oauth2"]
        .into_iter()
        .filter(|helper| mapping_value(auth, helper).is_some())
        .count();
    if source_count != 1 {
        issues.push(
            context,
            format!(
                "{context} must specify exactly one auth helper: bearer, basic, api_key or oauth2"
            ),
        );
    }
}

/// Each grant has the credentials it needs. (That `token_url` and
/// `client_id` are there is a matter of types.)
fn check_oauth2(value: &serde_yaml::Value, context: &str, issues: &mut Issues) {
    let Some(oauth2) = issues.known_mapping(value, OAUTH2_AUTH_FIELDS, context) else {
        return;
    };
    let grant = mapping_value(oauth2, "grant_type").and_then(|grant| grant.as_str());
    let needs: &[&str] = match grant.unwrap_or("client_credentials") {
        // The client may prove who it is with a certificate instead of a
        // secret, so nothing more is needed.
        "client_credentials" => &[],
        "password" => &["username", "password"],
        "refresh_token" => &["refresh_token"],
        // An extension grant is named by a URI and has fields of its own.
        uri if uri.contains(':') => &[],
        other => {
            issues.push(
                format!("{context}.grant_type"),
                format!("{context}.grant_type '{other}' is not client_credentials, password, refresh_token or the URI of an extension grant"),
            );
            return;
        }
    };
    for field in needs {
        if mapping_value(oauth2, field).is_none() {
            issues.push(
                context,
                format!(
                    "{context} needs `{field}` for the {} grant",
                    grant.unwrap_or("client_credentials")
                ),
            );
        }
    }
}

fn check_multipart(value: &serde_yaml::Value, context: &str, issues: &mut Issues) {
    let Some(multipart) = issues.known_mapping(value, MULTIPART_FIELDS, context) else {
        return;
    };
    for (key, allowed) in [("fields", FORM_FIELD_FIELDS), ("files", FILE_FIELD_FIELDS)] {
        let Some(list) = mapping_value(multipart, key) else {
            continue;
        };
        let list_context = format!("{context}.{key}");
        let Some(items) = issues.sequence(list, &list_context) else {
            continue;
        };
        for (index, item) in items.iter().enumerate() {
            issues.known_mapping(item, allowed, &format!("{list_context}[{index}]"));
        }
    }
}

fn check_capture_map(value: &serde_yaml::Value, context: &str, issues: &mut Issues) {
    let Some(captures) = issues.mapping(value, context) else {
        return;
    };
    for (capture_name, capture_spec) in captures {
        let capture_name = yaml_key_as_string(capture_name).unwrap_or("<capture>");
        if !capture_spec.is_mapping() {
            continue;
        }
        let cap_context = format!("{context}.{capture_name}");
        let Some(spec) = issues.known_mapping(capture_spec, CAPTURE_EXT_FIELDS, &cap_context)
        else {
            continue;
        };
        let Some(when) = mapping_value(spec, "when") else {
            continue;
        };
        let when_context = format!("{cap_context}.when");
        let Some(when) = issues.known_mapping(when, CAPTURE_WHEN_FIELDS, &when_context) else {
            continue;
        };
        if let Some(status) = mapping_value(when, "status").filter(|s| s.is_mapping()) {
            issues.known_mapping(
                status,
                STATUS_ASSERT_FIELDS,
                &format!("{when_context}.status"),
            );
        }
    }
}

fn check_poll(value: &serde_yaml::Value, context: &str, issues: &mut Issues) {
    let Some(poll) = issues.known_mapping(value, POLL_FIELDS, context) else {
        return;
    };
    for key in ["until", "fail_when"] {
        if let Some(condition) = mapping_value(poll, key) {
            check_assertion(condition, &format!("{context}.{key}"), issues);
        }
    }
}

fn check_assertion(value: &serde_yaml::Value, context: &str, issues: &mut Issues) {
    let Some(assertion) = issues.known_mapping(value, ASSERT_FIELDS, context) else {
        return;
    };
    if let Some(status) = mapping_value(assertion, "status").filter(|s| s.is_mapping()) {
        issues.known_mapping(status, STATUS_ASSERT_FIELDS, &format!("{context}.status"));
    }
    if let Some(redirect) = mapping_value(assertion, "redirect") {
        issues.known_mapping(
            redirect,
            REDIRECT_ASSERT_FIELDS,
            &format!("{context}.redirect"),
        );
    }
    if let Some(certificate) = mapping_value(assertion, "certificate") {
        let at = format!("{context}.certificate");
        if let Some(certificate) = issues.known_mapping(certificate, CERTIFICATE_ASSERT_FIELDS, &at)
        {
            if certificate.is_empty() {
                issues.push(
                    &at,
                    format!("{at} checks nothing; set expires_in, subject, issuer or dns_name"),
                );
            }
        }
    }
    if let Some(body) = mapping_value(assertion, "body") {
        check_body_assertions(body, &format!("{context}.body"), issues);
    }
}

fn check_body_assertions(value: &serde_yaml::Value, context: &str, issues: &mut Issues) {
    if value.is_sequence() {
        issues.push(
            context,
            "Body assertions use map format, not a list.\n  Use:\n    body:\n      \"$.field\": \"value\"\n  Not:\n    body:\n      - path: \"$.field\"\n        eq: \"value\"",
        );
        return;
    }
    let Some(body) = issues.mapping(value, context) else {
        return;
    };
    let operator_fields: Vec<(&str, &str)> = crate::assert::body::ASSERTION_OPERATORS
        .iter()
        .map(|operator| (*operator, *operator))
        .collect();

    for (jsonpath, assertion) in body {
        let Some(jsonpath) = yaml_key_as_string(jsonpath) else {
            continue;
        };
        let Some(map) = assertion.as_mapping() else {
            continue;
        };
        let is_operator_map = jsonpath != "$"
            || map.keys().any(|key| {
                yaml_key_as_string(key)
                    .map(|key| crate::assert::body::ASSERTION_OPERATORS.contains(&key))
                    .unwrap_or(false)
            });
        if is_operator_map {
            let at = format!("{context}.{jsonpath}");
            issues.known_keys(map, &operator_fields, &at);
            if mapping_value(map, "schema").is_some() && mapping_value(map, "schema_file").is_some()
            {
                issues.push(
                    format!("{at}.schema_file"),
                    format!("body assertion `{jsonpath}` sets both `schema` and `schema_file`; use one of them"),
                );
            }
            if mapping_value(map, "schema_file").is_some_and(|path| !path.is_string()) {
                issues.push(
                    format!("{at}.schema_file"),
                    format!("`schema_file` of body assertion `{jsonpath}` must be the path of a JSON or YAML file"),
                );
            }
        }
    }
}

fn mapping_value<'a>(map: &'a serde_yaml::Mapping, key: &str) -> Option<&'a serde_yaml::Value> {
    map.get(serde_yaml::Value::String(key.to_string()))
}

/// Value of the field `snake_name` under either spelling the parser
/// accepts: `pass_env` or its kebab-case alias `pass-env`.
fn field_value<'a>(
    map: &'a serde_yaml::Mapping,
    snake_name: &str,
) -> Option<&'a serde_yaml::Value> {
    mapping_value(map, snake_name).or_else(|| mapping_value(map, &snake_name.replace('_', "-")))
}

fn yaml_key_as_string(value: &serde_yaml::Value) -> Option<&str> {
    match value {
        serde_yaml::Value::String(s) => Some(s.as_str()),
        _ => None,
    }
}

/// Operator names people reach for that Tarn spells differently; edit
/// distance alone would not suggest these.
const FIELD_SYNONYMS: &[(&str, &str)] = &[
    ("equals", "eq"),
    ("equal", "eq"),
    ("is", "eq"),
    ("not_equals", "not_eq"),
    ("not_equal", "not_eq"),
    ("ne", "not_eq"),
    ("neq", "not_eq"),
    ("regex", "matches"),
    ("pattern", "matches"),
    ("match", "matches"),
    ("exist", "exists"),
    ("include", "contains"),
    ("includes", "contains"),
    ("greater_than", "gt"),
    ("less_than", "lt"),
    ("min_length", "length_gte"),
    ("max_length", "length_lte"),
    ("headers_contain", "headers"),
];

fn unknown_field_message(context: &str, unknown: &str, allowed: &[(&str, &str)]) -> String {
    let mut message = format!("Unknown field '{}' at {}", unknown, context);
    let synonym = FIELD_SYNONYMS
        .iter()
        .find(|(alias, _)| *alias == normalize_key(unknown))
        .and_then(|(_, target)| allowed.iter().find(|(name, _)| name == target))
        .map(|(_, display)| *display);
    if let Some(suggestion) = synonym.or_else(|| nearest_suggestion(unknown, allowed)) {
        message.push_str(&format!(". Did you mean '{}'?", suggestion));
    }
    message
}

fn nearest_suggestion<'a>(unknown: &str, allowed: &'a [(&str, &'a str)]) -> Option<&'a str> {
    let unknown = normalize_key(unknown);
    let (distance, suggestion) = allowed
        .iter()
        .map(|(candidate, display)| {
            (
                crate::suggest::levenshtein(&unknown, &normalize_key(candidate)),
                *display,
            )
        })
        .min_by_key(|(distance, display)| (*distance, *display))?;
    (distance <= crate::suggest::max_distance(&unknown)).then_some(suggestion)
}

fn normalize_key(key: &str) -> String {
    key.to_ascii_lowercase().replace('-', "_")
}

/// Resolve `include:` directives in step arrays at the YAML value level.
/// Replaces `{ include: "./path.tarn.yaml" }` entries with the steps from the included file.
/// `file` is the file `value` was read from: include paths resolve from
/// its directory and errors name it.
fn resolve_includes(
    value: &mut serde_yaml::Value,
    file: &Path,
    visited: &mut HashSet<PathBuf>,
) -> Result<(), TarnError> {
    // Process the file's step arrays
    for key in STEP_CONTAINER_KEYS {
        if let Some(steps) = value.get_mut(*key) {
            resolve_step_includes(steps, file, visited)?;
        }
    }

    // Process tests.*.steps and tests.*.teardown arrays
    if let Some(serde_yaml::Value::Mapping(tests)) = value.get_mut("tests") {
        let keys: Vec<serde_yaml::Value> = tests.keys().cloned().collect();
        for key in keys {
            if let Some(test_group) = tests.get_mut(&key) {
                for step_key in TEST_STEP_KEYS {
                    if let Some(steps) = test_group.get_mut(*step_key) {
                        resolve_step_includes(steps, file, visited)?;
                    }
                }
            }
        }
    }

    Ok(())
}

/// Resolve include directives within a step array (YAML sequence).
fn resolve_step_includes(
    steps: &mut serde_yaml::Value,
    file: &Path,
    visited: &mut HashSet<PathBuf>,
) -> Result<(), TarnError> {
    let base_dir = file.parent().unwrap_or(Path::new("."));
    if let serde_yaml::Value::Sequence(seq) = steps {
        let mut new_seq = Vec::new();

        for item in seq.iter() {
            if let Some(include_path) = item
                .as_mapping()
                .and_then(|m| m.get(serde_yaml::Value::String("include".to_string())))
                .and_then(|v| v.as_str())
            {
                let include_map = item.as_mapping().expect("include directive is a mapping");
                let include_params =
                    mapping_value(include_map, "with").and_then(|value| value.as_mapping());
                let include_override = mapping_value(include_map, "override")
                    .or_else(|| mapping_value(include_map, "overrides"));
                // This is an include directive
                let full_path = base_dir.join(include_path);
                let canonical = std::fs::canonicalize(&full_path).map_err(|e| {
                    TarnError::Parse(format!(
                        "{}: Include file not found: {} (resolved to {}): {}",
                        file.display(),
                        include_path,
                        full_path.display(),
                        e
                    ))
                })?;

                if !visited.insert(canonical.clone()) {
                    return Err(TarnError::Parse(format!(
                        "{}: Circular include detected: {}",
                        file.display(),
                        canonical.display()
                    )));
                }

                let content = std::fs::read_to_string(&canonical).map_err(|e| {
                    TarnError::Parse(format!(
                        "{}: Failed to read include file {}: {}",
                        file.display(),
                        canonical.display(),
                        e
                    ))
                })?;

                let mut included: serde_yaml::Value = serde_yaml::from_str(&content)
                    .map_err(|e| TarnError::Parse(enhance_parse_error(&content, &e, &canonical)))?;

                // Recursively resolve includes in the included file
                resolve_includes(&mut included, &canonical, visited)?;
                apply_include_params(&mut included, include_params);

                // Extract steps from the included file: setup + steps
                if let Some(serde_yaml::Value::Sequence(setup_steps)) = included.get("setup") {
                    new_seq.extend(setup_steps.iter().cloned().map(|mut step| {
                        if let Some(override_value) = include_override {
                            merge_yaml(&mut step, override_value);
                        }
                        step
                    }));
                }
                if let Some(serde_yaml::Value::Sequence(main_steps)) = included.get("steps") {
                    new_seq.extend(main_steps.iter().cloned().map(|mut step| {
                        if let Some(override_value) = include_override {
                            merge_yaml(&mut step, override_value);
                        }
                        step
                    }));
                }

                // Remove from visited to allow re-inclusion in sibling arrays
                visited.remove(&canonical);
            } else {
                // Regular step — keep it, with its own `defer:` resolved
                let mut step = item.clone();
                if let Some(deferred) = step.get_mut("defer") {
                    resolve_step_includes(deferred, file, visited)?;
                }
                new_seq.push(step);
            }
        }

        *seq = new_seq;
    }

    Ok(())
}

fn collect_include_dependencies(
    path: &Path,
    dependencies: &mut BTreeSet<PathBuf>,
    visiting: &mut HashSet<PathBuf>,
) -> Result<(), TarnError> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| TarnError::Parse(format!("Failed to read {}: {}", path.display(), e)))?;
    let value: serde_yaml::Value = serde_yaml::from_str(&content)
        .map_err(|e| TarnError::Parse(enhance_parse_error(&content, &e, path)))?;
    let base_dir = path.parent().unwrap_or(Path::new("."));
    collect_include_dependencies_from_value(&value, base_dir, dependencies, visiting)
}

fn collect_include_dependencies_from_value(
    value: &serde_yaml::Value,
    base_dir: &Path,
    dependencies: &mut BTreeSet<PathBuf>,
    visiting: &mut HashSet<PathBuf>,
) -> Result<(), TarnError> {
    for key in STEP_CONTAINER_KEYS {
        if let Some(steps) = value.get(*key) {
            collect_include_dependencies_from_steps(steps, base_dir, dependencies, visiting)?;
        }
    }

    if let Some(serde_yaml::Value::Mapping(tests)) = value.get("tests") {
        for (_, group) in tests {
            for key in TEST_STEP_KEYS {
                if let Some(steps) = group.get(*key) {
                    collect_include_dependencies_from_steps(
                        steps,
                        base_dir,
                        dependencies,
                        visiting,
                    )?;
                }
            }
        }
    }

    Ok(())
}

fn collect_include_dependencies_from_steps(
    steps: &serde_yaml::Value,
    base_dir: &Path,
    dependencies: &mut BTreeSet<PathBuf>,
    visiting: &mut HashSet<PathBuf>,
) -> Result<(), TarnError> {
    let Some(sequence) = steps.as_sequence() else {
        return Ok(());
    };

    for item in sequence {
        if let Some(deferred) = item.get("defer") {
            collect_include_dependencies_from_steps(deferred, base_dir, dependencies, visiting)?;
        }
        let Some(include_path) = item
            .as_mapping()
            .and_then(|map| map.get(serde_yaml::Value::String("include".into())))
            .and_then(|value| value.as_str())
        else {
            continue;
        };

        let canonical = std::fs::canonicalize(base_dir.join(include_path)).map_err(|e| {
            TarnError::Parse(format!(
                "Include file not found: {} (resolved to {}): {}",
                include_path,
                base_dir.join(include_path).display(),
                e
            ))
        })?;
        dependencies.insert(canonical.clone());
        if visiting.insert(canonical.clone()) {
            collect_include_dependencies(&canonical, dependencies, visiting)?;
            visiting.remove(&canonical);
        }
    }

    Ok(())
}

fn apply_include_params(value: &mut serde_yaml::Value, params: Option<&serde_yaml::Mapping>) {
    let Some(params) = params else {
        return;
    };

    match value {
        serde_yaml::Value::String(text) => {
            if let Some(replaced) = replace_param_placeholders(text, params) {
                *value = replaced;
            }
        }
        serde_yaml::Value::Sequence(items) => {
            for item in items {
                apply_include_params(item, Some(params));
            }
        }
        serde_yaml::Value::Mapping(map) => {
            for (_, item) in map.iter_mut() {
                apply_include_params(item, Some(params));
            }
        }
        _ => {}
    }
}

fn replace_param_placeholders(
    text: &str,
    params: &serde_yaml::Mapping,
) -> Option<serde_yaml::Value> {
    for (key, value) in params {
        let Some(name) = yaml_key_as_string(key) else {
            continue;
        };
        if param_tokens(name).iter().any(|token| token == text) {
            return Some(value.clone());
        }
    }

    let mut replaced = text.to_string();
    let mut changed = false;
    for (key, value) in params {
        let Some(name) = yaml_key_as_string(key) else {
            continue;
        };
        let Some(string_value) = yaml_scalar_to_string(value) else {
            continue;
        };
        for token in param_tokens(name) {
            if replaced.contains(&token) {
                replaced = replaced.replace(&token, &string_value);
                changed = true;
            }
        }
    }

    changed.then_some(serde_yaml::Value::String(replaced))
}

fn param_tokens(name: &str) -> [String; 3] {
    [
        format!("{{{{ params.{name} }}}}"),
        format!("{{{{ param.{name} }}}}"),
        format!("{{{{ include.{name} }}}}"),
    ]
}

fn yaml_scalar_to_string(value: &serde_yaml::Value) -> Option<String> {
    match value {
        serde_yaml::Value::String(value) => Some(value.clone()),
        serde_yaml::Value::Bool(value) => Some(value.to_string()),
        serde_yaml::Value::Number(value) => Some(value.to_string()),
        serde_yaml::Value::Null => Some(String::new()),
        _ => None,
    }
}

fn merge_yaml(target: &mut serde_yaml::Value, patch: &serde_yaml::Value) {
    match (target, patch) {
        (serde_yaml::Value::Mapping(target_map), serde_yaml::Value::Mapping(patch_map)) => {
            for (key, value) in patch_map {
                if let Some(existing) = target_map.get_mut(key) {
                    merge_yaml(existing, value);
                } else {
                    target_map.insert(key.clone(), value.clone());
                }
            }
        }
        (target, patch) => *target = patch.clone(),
    }
}

/// Produce enhanced parse error messages with suggestions.
fn enhance_parse_error(raw: &str, err: &serde_yaml::Error, path: &Path) -> String {
    let location = err
        .location()
        .map(|loc| format!("{}:{}:{}", path.display(), loc.line(), loc.column()))
        .unwrap_or_else(|| path.display().to_string());
    format!("{}: {}{}", location, err, parse_error_hint(raw))
}

/// A hint for a common cause of a YAML syntax error, starting with a
/// newline, or "". (Misspelled fields and a list of body assertions are
/// valid YAML; the shape check reports those.)
fn parse_error_hint(raw: &str) -> String {
    match raw.lines().position(|line| line.contains('\t')) {
        Some(index) => format!(
            "\n  hint: YAML does not allow tabs for indentation. Found tab at line {}. Use spaces instead.",
            index + 1
        ),
        None => String::new(),
    }
}

/// Every step of the file with the logical path it is reported at.
fn steps_with_paths(tf: &TestFile) -> Vec<(String, &Step)> {
    fn collect<'a>(list: &str, steps: &'a [Step], out: &mut Vec<(String, &'a Step)>) {
        for (index, step) in steps.iter().enumerate() {
            let at = format!("{list}[{index}]");
            let deferred = format!("{at}.defer");
            out.push((at, step));
            collect(&deferred, &step.defer, out);
        }
    }
    let mut out = Vec::new();
    collect("root.setup", &tf.setup, &mut out);
    collect("root.steps", &tf.steps, &mut out);
    collect("root.after_each", &tf.after_each, &mut out);
    collect("root.teardown", &tf.teardown, &mut out);
    for (test, group) in &tf.tests {
        collect(&format!("root.tests.{test}.steps"), &group.steps, &mut out);
        collect(
            &format!("root.tests.{test}.teardown"),
            &group.teardown,
            &mut out,
        );
    }
    out
}

/// Values of a `bench:` block a benchmark would only reject when it runs.
fn check_bench_values(
    bench: &crate::model::BenchSettings,
    field: &str,
    at: &str,
    issues: &mut Issues,
) {
    for (key, problem) in bench.problems() {
        issues.push(format!("{at}.{key}"), format!("{field}.{key}: {problem}"));
    }
}

/// Values the runner would only reject (or silently replace) mid-run:
/// durations and status shorthands.
fn check_step_values(step: &Step, at: &str, issues: &mut Issues) {
    let field = |name: &str| format!("step '{}' {}", step.name, name);
    if let Some(delay) = step.delay.as_deref() {
        check_duration(delay, &field("delay"), &format!("{at}.delay"), issues);
    }
    if let Some(retry_delay) = step.retry_delay.as_deref() {
        check_duration(
            retry_delay,
            &field("retry_delay"),
            &format!("{at}.retry_delay"),
            issues,
        );
    }
    if let Some(bench) = &step.bench {
        let at = format!("{at}.bench");
        check_bench_values(bench, &field("bench"), &at, issues);
        if bench.mix.is_some() {
            issues.push(
                format!("{at}.mix"),
                format!(
                    "{} is about the tests of the file; set it in `defaults:`",
                    field("bench.mix")
                ),
            );
        }
    }
    if let Some(poll) = &step.poll {
        check_duration(
            &poll.interval,
            &field("poll.interval"),
            &format!("{at}.poll.interval"),
            issues,
        );
        if let Some(timeout) = poll.timeout.as_deref() {
            check_duration(
                timeout,
                &field("poll.timeout"),
                &format!("{at}.poll.timeout"),
                issues,
            );
        }
        if poll.max_attempts.is_none() && poll.timeout.is_none() {
            issues.push(
                format!("{at}.poll"),
                format!(
                    "{} needs `max_attempts`, `timeout` or both, so polling ends",
                    field("poll")
                ),
            );
        }
        if poll.fail_when.as_ref().is_some_and(|c| c.checks_nothing()) {
            issues.push(
                format!("{at}.poll.fail_when"),
                format!(
                    "{} checks nothing, so every response would fail the step",
                    field("poll.fail_when")
                ),
            );
        }
        for (key, condition) in poll.conditions() {
            check_status(
                condition.status.as_ref(),
                &field(&format!("poll.{key}.status")),
                &format!("{at}.poll.{key}.status"),
                issues,
            );
        }
    }
    if let Some(assertions) = &step.assertions {
        check_status(
            assertions.status.as_ref(),
            &field("assert.status"),
            &format!("{at}.assert.status"),
            issues,
        );
    }
    for (name, capture) in &step.capture {
        if let CaptureSpec::Extended(extended) = capture {
            let status = extended.when.as_ref().and_then(|w| w.status.as_ref());
            check_status(
                status,
                &field(&format!("capture.{name}.when.status")),
                &format!("{at}.capture.{name}.when.status"),
                issues,
            );
        }
    }
}

fn check_duration(spec: &str, field: &str, at: &str, issues: &mut Issues) {
    if let Err(e) = crate::duration::parse_duration_ms(spec) {
        issues.push(at, format!("{field}: {e}"));
    }
}

/// A status shorthand is a class `1xx`–`5xx` (`x` in either case).
fn check_status(
    status: Option<&crate::model::StatusAssertion>,
    field: &str,
    at: &str,
    issues: &mut Issues,
) {
    let Some(crate::model::StatusAssertion::Shorthand(shorthand)) = status else {
        return;
    };
    let bytes = shorthand.as_bytes();
    let valid = bytes.len() == 3
        && (b'1'..=b'5').contains(&bytes[0])
        && bytes[1..].eq_ignore_ascii_case(b"xx");
    if valid {
        return;
    }
    let message = if shorthand.trim().parse::<u16>().is_ok() {
        format!(
            "{field}: status \"{shorthand}\" is a string, which never equals a status code; write the number: {}",
            shorthand.trim()
        )
    } else {
        format!("{field}: invalid status shorthand '{shorthand}': use a class from 1xx to 5xx, e.g. \"2xx\", or a number")
    };
    issues.push(at, message);
}

/// Semantic constraints on a parsed [`TestFile`] that its shape cannot
/// express. Which of `request:` / `command:` a step has, and which body
/// source a request uses, are shape checks ([`check_request`]).
fn test_file_issues(tf: &TestFile) -> Vec<Issue> {
    let mut issues = Issues::default();
    // Must have either steps or tests (or both for setup+tests pattern)
    if tf.steps.is_empty() && tf.tests.is_empty() {
        issues.push_parse("root", "Test file must have either 'steps' or 'tests'");
    }
    if let Some(delay) = tf.defaults.as_ref().and_then(|d| d.delay.as_deref()) {
        check_duration(delay, "defaults.delay", "root.defaults.delay", &mut issues);
    }
    if let Some(retry_delay) = tf.defaults.as_ref().and_then(|d| d.retry_delay.as_deref()) {
        check_duration(
            retry_delay,
            "defaults.retry_delay",
            "root.defaults.retry_delay",
            &mut issues,
        );
    }
    if let Some(bench) = tf.defaults.as_ref().and_then(|d| d.bench.as_ref()) {
        check_bench_values(bench, "defaults.bench", "root.defaults.bench", &mut issues);
        for test in bench.mix.iter().flat_map(|mix| mix.keys()) {
            let known = tf
                .tests
                .iter()
                .any(|(name, group)| name == test || group.case_of.as_ref() == Some(test));
            if !known {
                issues.push(
                    format!("root.defaults.bench.mix.{test}"),
                    format!("defaults.bench.mix: the file has no test '{test}'"),
                );
            }
        }
    }
    for (at, step) in steps_with_paths(tf) {
        check_step_semantics(step, &at, &mut issues);
    }
    issues.found
}

fn check_step_semantics(step: &Step, at: &str, issues: &mut Issues) {
    if step.name.trim().is_empty() {
        issues.push_parse(format!("{at}.name"), "Step name cannot be empty");
    }
    check_step_values(step, at, issues);
    // `poll` repeats the request until a condition holds; `retries`
    // repeats it on failure. Together their meaning is ambiguous.
    if step.poll.is_some() && step.retries.is_some_and(|retries| retries > 0) {
        issues.push(
            format!("{at}.retries"),
            format!("Step '{}' cannot have both 'poll' and 'retries'", step.name),
        );
    }

    if let Some(request) = step.request.as_ref() {
        if request.method.trim().is_empty() {
            issues.push_parse(
                format!("{at}.request.method"),
                format!("Step '{}' has empty HTTP method", step.name),
            );
        }
        if request.url.trim().is_empty() {
            issues.push_parse(
                format!("{at}.request.url"),
                format!("Step '{}' has empty URL", step.name),
            );
        }
        if request.graphql.is_some() && !request.method.eq_ignore_ascii_case("POST") {
            issues.push(
                format!("{at}.request.method"),
                format!(
                    "Step '{}' has 'graphql' but method is '{}' (must be POST)",
                    step.name, request.method
                ),
            );
        }
    }

    // `if:` and `unless:` are exact inverses, so mixing them is always a
    // typo or copy-paste bug.
    if step.run_if.is_some() && step.unless.is_some() {
        issues.push(
            format!("{at}.unless"),
            format!(
                "Step '{}' cannot have both 'if' and 'unless' — use one (they are exact inverses)",
                step.name
            ),
        );
    }

    for (capture_name, spec) in &step.capture {
        let CaptureSpec::Extended(ext) = spec else {
            continue;
        };
        let capture_at = format!("{at}.capture.{capture_name}");

        let source_count = usize::from(ext.header.is_some())
            + usize::from(ext.cookie.is_some())
            + usize::from(ext.jsonpath.is_some())
            + usize::from(ext.body.unwrap_or(false))
            + usize::from(ext.status.unwrap_or(false))
            + usize::from(ext.url.unwrap_or(false));
        if source_count != 1 {
            issues.push(
                &capture_at,
                format!(
                    "Step '{}' capture '{}' must specify exactly one source: header, cookie, jsonpath, body, status, or url",
                    step.name, capture_name
                ),
            );
        }

        // `default:` and `when:` both make a missing value legal, which
        // `optional: false` explicitly forbids.
        if matches!(ext.optional, Some(false)) && (ext.default.is_some() || ext.when.is_some()) {
            issues.push(
                format!("{capture_at}.optional"),
                format!(
                    "Step '{}' capture '{}' has 'optional: false' but also 'default:' or 'when:' — \
                     those fields imply optional capture; either drop 'optional: false' or remove 'default:'/'when:'",
                    step.name, capture_name
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn parse_yaml(yaml: &str) -> Result<TestFile, TarnError> {
        parse_str(yaml, Path::new("test.tarn.yaml"))
    }

    /// What `tarn run` / `tarn validate` load: the model plus the
    /// built-in call check.
    fn parse_checked(yaml: &str) -> Result<TestFile, TarnError> {
        let path = Path::new("test.tarn.yaml");
        let test_file = parse_str(yaml, path)?;
        check_builtin_calls(yaml, path)?;
        Ok(test_file)
    }

    fn format_yaml(yaml: &str) -> Result<String, TarnError> {
        format_str(yaml, Path::new("test.tarn.yaml"))
    }

    #[test]
    fn kebab_case_command_fields_reach_the_model() {
        let tf = parse_yaml(
            r#"
name: kebab
steps:
  - name: c
    command:
      run: "echo v=1"
      pass-env: [HOME]
      capture:
        v:
          stdout-regex: "v=(\\d)"
        code:
          exit-code: true
"#,
        )
        .unwrap();
        let command = tf.steps[0].command.as_ref().unwrap();
        assert_eq!(command.pass_env, vec!["HOME".to_string()]);
        assert_eq!(
            command.capture["v"].stdout_regex.as_deref(),
            Some("v=(\\d)")
        );
        assert!(command.capture["code"].exit_code);
    }

    #[test]
    fn body_with_kebab_body_file_is_rejected() {
        let err = parse_yaml(
            "name: f\nsteps:\n  - name: s\n    request:\n      method: POST\n      url: http://x\n      body: {a: 1}\n      body-file: ./b.json\n",
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("sets both `body` and `body_file`"), "{err}");
    }

    #[test]
    fn malformed_durations_and_status_shorthands_fail_validation() {
        let step = |extra: &str| {
            format!(
                "name: f\nsteps:\n  - name: s\n    request: {{ method: GET, url: http://x }}\n{extra}"
            )
        };
        for (yaml, expected) in [
            (step("    delay: abc\n"), "step 's' delay: invalid duration 'abc'"),
            (
                step("    poll:\n      until: { status: 200 }\n      interval: 2h\n      max_attempts: 2\n"),
                "step 's' poll.interval: invalid duration '2h'",
            ),
            (
                step("    assert:\n      status: \"2x\"\n"),
                "step 's' assert.status: invalid status shorthand '2x'",
            ),
            (
                step("    assert:\n      status: \"6xx\"\n"),
                "invalid status shorthand '6xx'",
            ),
            (
                step("    assert:\n      status: \"200\"\n"),
                "step 's' assert.status: status \"200\" is a string, which never equals a status code; write the number: 200",
            ),
            (
                step("    poll:\n      until: { status: ok }\n      interval: 1s\n      max_attempts: 2\n"),
                "step 's' poll.until.status: invalid status shorthand 'ok'",
            ),
            (
                step("    capture:\n      id:\n        jsonpath: $.id\n        when: { status: abc }\n"),
                "step 's' capture.id.when.status: invalid status shorthand 'abc'",
            ),
            (
                "name: f\ndefaults:\n  delay: soon\nsteps:\n  - name: s\n    request: { method: GET, url: http://x }\n".to_string(),
                "defaults.delay: invalid duration 'soon'",
            ),
        ] {
            let err = parse_yaml(&yaml).unwrap_err().to_string();
            assert!(err.contains(expected), "{expected}: {err}");
        }
    }

    #[test]
    fn every_accepted_duration_and_status_form_validates() {
        for (delay, status) in [
            ("500", "2xx"),
            ("500ms", "2XX"),
            ("1.5s", "4xx"),
            ("1m", "5Xx"),
        ] {
            let yaml = format!(
                "name: f\nsteps:\n  - name: s\n    delay: \"{delay}\"\n    request: {{ method: GET, url: http://x }}\n    assert:\n      status: \"{status}\"\n"
            );
            parse_yaml(&yaml).unwrap_or_else(|e| panic!("{delay} / {status}: {e}"));
        }
    }

    #[test]
    fn unknown_builtin_is_rejected_with_a_suggestion_and_its_location() {
        let err = parse_checked(
            r#"
name: Builtins
tests:
  signup:
    steps:
      - name: create
        request:
          method: POST
          url: "http://localhost/users"
          body:
            name: "{{ $first_nam }}"
"#,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            err,
            "Validation error: test.tarn.yaml:11:20: unknown built-in function `$first_nam`; \
             did you mean `$first_name`? at root.tests.signup.steps[0].request.body.name"
        );
    }

    #[test]
    fn builtin_with_bad_arguments_is_rejected() {
        let err = parse_checked(
            r#"
name: Builtins
steps:
  - name: s
    request:
      method: GET
      url: "http://localhost/?n={{ $random_int(5) }}"
"#,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("invalid arguments in `$random_int(5)`")
                && err.contains("root.steps[0].request.url"),
            "{err}"
        );
    }

    #[test]
    fn builtin_check_covers_setup_teardown_defaults_and_keys() {
        for (yaml, location) in [
            (
                "setup:\n  - name: s\n    request: { method: GET, url: \"http://x/{{ $nope }}\" }\nsteps:\n  - name: ok\n    request: { method: GET, url: \"http://x\" }",
                "root.setup[0].request.url",
            ),
            (
                "teardown:\n  - name: s\n    request: { method: GET, url: \"http://x/{{ $nope }}\" }\nsteps:\n  - name: ok\n    request: { method: GET, url: \"http://x\" }",
                "root.teardown[0].request.url",
            ),
            (
                "defaults:\n  headers:\n    X-Id: \"{{ $nope }}\"\nsteps:\n  - name: ok\n    request: { method: GET, url: \"http://x\" }",
                "root.defaults.headers.X-Id",
            ),
            (
                "steps:\n  - name: s\n    request:\n      method: GET\n      url: http://x\n      headers:\n        \"{{ $nope }}\": v",
                "root.steps[0].request.headers",
            ),
        ] {
            let err = parse_checked(&format!("name: f\n{yaml}\n")).unwrap_err().to_string();
            assert!(
                err.contains("unknown built-in function `$nope`") && err.ends_with(location),
                "{location}: {err}"
            );
        }
    }

    #[test]
    fn model_loads_while_a_builtin_is_half_typed() {
        // Editors load the model mid-edit; only the check rejects it.
        let yaml = "name: f\nsteps:\n  - name: s\n    request:\n      method: GET\n      url: \"http://x/{{ $ }}\"\n";
        assert!(parse_yaml(yaml).is_ok());
        assert!(parse_checked(yaml)
            .unwrap_err()
            .to_string()
            .contains("unknown built-in function `$`"));
    }

    #[test]
    fn builtin_check_follows_includes() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("shared.tarn.yaml"),
            "name: shared\nsteps:\n  - name: login\n    request:\n      method: POST\n      url: \"http://x/{{ $uuidd }}\"\n",
        )
        .unwrap();
        let main = dir.path().join("main.tarn.yaml");
        std::fs::write(
            &main,
            "name: main\nsteps:\n  - include: ./shared.tarn.yaml\n",
        )
        .unwrap();
        let err = parse_file(&main).unwrap_err().to_string();
        assert!(err.contains("did you mean `$uuid`?"), "{err}");
    }

    #[test]
    fn builtin_check_skips_text_that_is_never_interpolated() {
        parse_checked(
            r#"
name: "Docs mention {{ $not_a_builtin }}"
description: "{{ $also_text }}"
tags: ["{{ $tag_text }}"]
tests:
  t:
    description: "{{ $text }}"
    steps:
      - name: "Step {{ $literal }}"
        description: "{{ $literal }}"
        script: "-- {{ $lua_comment }}"
        request:
          method: GET
          url: "http://localhost/{{ $uuid }}/{{ env.id }}/{{ capture.x }}"
"#,
        )
        .unwrap();
    }

    #[test]
    fn auth_takes_exactly_one_helper_and_an_api_key_one_place() {
        let check = |auth: &str| {
            parse_yaml(&format!(
                "name: a\nsteps:\n  - name: s\n    request:\n      method: GET\n      url: http://x\n      auth: {auth}\n"
            ))
        };
        let tf = check("{ api_key: { header: X-Key, value: k } }").unwrap();
        let api_key = tf.steps[0]
            .request()
            .auth
            .as_ref()
            .unwrap()
            .api_key
            .as_ref()
            .unwrap();
        assert_eq!(
            (
                api_key.header.as_deref(),
                api_key.query.as_deref(),
                api_key.value.as_str()
            ),
            (Some("X-Key"), None, "k")
        );
        check("{ api_key: { query: key, value: k } }").unwrap();

        for (auth, message) in [
            (
                "{ bearer: t, api_key: { header: X, value: k } }",
                "root.steps[0].request.auth must specify exactly one auth helper: bearer, basic, api_key or oauth2",
            ),
            (
                "{}",
                "root.steps[0].request.auth must specify exactly one auth helper: bearer, basic, api_key or oauth2",
            ),
            (
                "{ api_key: { header: X, query: q, value: k } }",
                "root.steps[0].request.auth.api_key must name exactly one place for the key: header or query",
            ),
            (
                "{ api_key: { value: k } }",
                "root.steps[0].request.auth.api_key must name exactly one place for the key: header or query",
            ),
            ("{ api_key: { header: X, valu: k } }", "valu"),
        ] {
            let err = check(auth).unwrap_err().to_string();
            assert!(err.contains(message), "{auth}: {err}");
        }
    }

    #[test]
    fn oauth2_needs_what_its_grant_needs() {
        let step = |oauth2: &str| {
            format!(
                "name: f\nsteps:\n  - name: s\n    request:\n      method: GET\n      url: http://x\n      auth: {{ oauth2: {oauth2} }}\n"
            )
        };
        for accepted in [
            "{ token_url: t, client_id: c, client_secret: s }",
            "{ token_url: t, client_id: c }",
            "{ token_url: t, client_id: c, grant_type: password, username: u, password: p, client_auth: body }",
            "{ token_url: t, client_id: c, grant_type: refresh_token, refresh_token: r }",
            "{ token_url: t, client_id: c, grant_type: \"urn:ietf:params:oauth:grant-type:jwt-bearer\", params: { assertion: a } }",
        ] {
            parse_yaml(&step(accepted)).unwrap_or_else(|e| panic!("{accepted}: {e}"));
        }
        for (rejected, expected) in [
            (
                "{ token_url: t, client_id: c, grant_type: password, username: u }",
                "needs `password` for the password grant",
            ),
            (
                "{ token_url: t, client_id: c, grant_type: refresh_token }",
                "needs `refresh_token` for the refresh_token grant",
            ),
            (
                "{ token_url: t, client_id: c, grant_type: implicit }",
                "grant_type 'implicit' is not client_credentials",
            ),
            ("{ client_id: c }", "missing field `token_url`"),
            ("{ token_url: t }", "missing field `client_id`"),
            (
                "{ token_url: t, client_id: c, client_auth: header }",
                "unknown variant `header`",
            ),
            (
                "{ token_url: t, client_id: c, scopes: a }",
                "Unknown field 'scopes'",
            ),
        ] {
            let error = parse_yaml(&step(rejected)).unwrap_err().to_string();
            assert!(error.contains(expected), "{rejected}: {error}");
        }
    }

    #[test]
    fn a_certificate_assertion_must_check_something() {
        let step = |certificate: &str| {
            format!("name: f\nsteps:\n  - name: s\n    request: {{ method: GET, url: https://x }}\n    assert: {{ ttfb: \"< 1s\", certificate: {certificate} }}\n")
        };
        let file = parse_yaml(&step("{ expires_in: \">= 30d\", dns_name: x }")).unwrap();
        let assertion = file.steps[0].assertions.as_ref().unwrap();
        assert_eq!(assertion.ttfb.as_deref(), Some("< 1s"));
        let certificate = assertion.certificate.as_ref().unwrap();
        assert_eq!(certificate.expires_in.as_deref(), Some(">= 30d"));
        assert_eq!(certificate.dns_name.as_deref(), Some("x"));
        for (rejected, expected) in [
            ("{}", "certificate checks nothing"),
            ("{ expires: 1d }", "Unknown field 'expires'"),
            ("30d", "to be a YAML mapping/object"),
        ] {
            let error = parse_yaml(&step(rejected)).unwrap_err().to_string();
            assert!(error.contains(expected), "{rejected}: {error}");
        }
    }

    #[test]
    fn format_orders_the_keys_of_auth_certificate_and_cases() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("c.csv"), "id\n1\n").unwrap();
        let path = dir.path().join("t.tarn.yaml");
        let formatted = format_str(
            r#"
name: f
tests:
  t:
    steps:
      - name: s
        request:
          url: https://x/{{ params.id }}
          method: GET
          auth:
            oauth2: { scope: a, client_id: c, token_url: t }
        assert:
          certificate: { subject: a, expires_in: ">= 1d" }
          ttfb: "< 1s"
    cases: { file: c.csv }
"#,
            &path,
        )
        .unwrap();
        let positions: Vec<usize> = [
            "steps:",
            "method:",
            "token_url:",
            "client_id:",
            "scope:",
            "ttfb:",
            "certificate:",
            "expires_in:",
            "subject:",
            "cases:",
            "file: c.csv",
        ]
        .iter()
        .map(|key| {
            formatted
                .find(key)
                .unwrap_or_else(|| panic!("no {key} in {formatted}"))
        })
        .collect();
        assert!(positions.is_sorted(), "{formatted}");
    }

    #[test]
    fn builtin_check_reads_the_call_before_its_transforms() {
        parse_checked(
            r#"
name: piped
steps:
  - name: s
    request:
      method: POST
      url: "http://localhost/{{ $random_int(1, 9) | to_int }}"
      body:
        flag: "{{ $bool | to_bool }}"
"#,
        )
        .unwrap();
        let err = parse_checked(
            r#"
name: piped
steps:
  - name: s
    request:
      method: GET
      url: "http://localhost/{{ $uuidd | urlencode }}"
"#,
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("unknown built-in function `$uuidd`; did you mean `$uuid`?"),
            "{err}"
        );
    }

    #[test]
    fn parse_minimal_yaml() {
        let tf = parse_yaml(
            r#"
name: Health check
steps:
  - name: GET /health
    request:
      method: GET
      url: "http://localhost:3000/health"
    assert:
      status: 200
"#,
        )
        .unwrap();
        assert_eq!(tf.name, "Health check");
        assert_eq!(tf.steps.len(), 1);
    }

    #[test]
    fn parse_accepts_body_file_alone() {
        let tf = parse_yaml(
            r#"
name: body file
steps:
  - name: create
    request:
      method: POST
      url: "http://localhost:3000/items"
      body_file: "./payloads/item.json"
    assert:
      status: 201
"#,
        )
        .unwrap();
        assert_eq!(
            tf.steps[0].request().body_file.as_deref(),
            Some("./payloads/item.json")
        );
        assert!(tf.steps[0].request().body.is_none());
    }

    #[test]
    fn parse_accepts_body_file_kebab_alias() {
        let tf = parse_yaml(
            r#"
name: body file
steps:
  - name: create
    request:
      method: POST
      url: "http://localhost:3000/items"
      body-file: "./payloads/item.json"
    assert:
      status: 201
"#,
        )
        .unwrap();
        assert_eq!(
            tf.steps[0].request().body_file.as_deref(),
            Some("./payloads/item.json")
        );
    }

    #[test]
    fn parse_rejects_body_and_body_file_together() {
        let err = parse_yaml(
            r#"
name: body file
steps:
  - name: create
    request:
      method: POST
      url: "http://localhost:3000/items"
      body:
        name: "inline"
      body_file: "./payloads/item.json"
    assert:
      status: 201
"#,
        )
        .unwrap_err();
        assert!(matches!(err, TarnError::Validation(_)));
        assert!(err.to_string().contains("body_file"));
    }

    #[test]
    fn skip_takes_a_flag_or_a_reason_and_only_a_flag() {
        let tf = parse_yaml(
            r#"
name: marks
tests:
  a:
    skip: true
    steps: [{ name: s, request: { method: GET, url: "http://x" } }]
  b:
    skip: "flaky upstream"
    steps: [{ name: s, request: { method: GET, url: "http://x" } }]
  c:
    skip: false
    only: true
    steps: [{ name: s, request: { method: GET, url: "http://x" } }]
"#,
        )
        .unwrap();
        assert_eq!(tf.tests["a"].skip.as_deref(), Some(""));
        assert_eq!(tf.tests["b"].skip.as_deref(), Some("flaky upstream"));
        assert_eq!(tf.tests["c"].skip, None);
        assert!(tf.tests["c"].only && !tf.tests["a"].only);

        let err = parse_yaml(
            "name: m\ntests:\n  a:\n    skip: 3\n    steps: [{ name: s, request: { method: GET, url: \"http://x\" } }]\n",
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("skip must be true, false or the reason the test is skipped"),
            "{err}"
        );
    }

    #[test]
    fn query_takes_scalars_and_lists_of_them() {
        let tf = parse_yaml(
            r#"
name: query
steps:
  - name: search
    request:
      method: GET
      url: "http://localhost:3000/items"
      query:
        q: "{{ capture.name }}"
        page: 2
        ratio: 1.5
        exact: true
        tag: [new, 3, false]
"#,
        )
        .unwrap();
        let query = &tf.steps[0].request().query;
        let get = |key: &str| query.get(key).map(|v| v.0.clone()).unwrap();
        assert_eq!(get("q"), vec!["{{ capture.name }}"]);
        assert_eq!(get("page"), vec!["2"]);
        assert_eq!(get("ratio"), vec!["1.5"]);
        assert_eq!(get("exact"), vec!["true"]);
        assert_eq!(get("tag"), vec!["new", "3", "false"]);
        // Written order is kept.
        assert_eq!(
            query.keys().collect::<Vec<_>>(),
            ["q", "page", "ratio", "exact", "tag"]
        );
    }

    #[test]
    fn query_rejects_null_and_nested_values_at_their_position() {
        for value in ["~", "{ a: 1 }", "[a, [b]]"] {
            let err = parse_yaml(&format!(
                "name: q\nsteps:\n  - name: s\n    request:\n      method: GET\n      url: http://x\n      query:\n        q: {value}\n"
            ))
            .unwrap_err()
            .to_string();
            assert!(
                err.contains(
                    "a query value must be a string, number or boolean, or a list of them"
                ),
                "{value}: {err}"
            );
            assert!(err.contains("query"), "{value}: {err}");
        }
    }

    #[test]
    fn format_normalizes_body_file_kebab_alias() {
        let formatted = format_yaml(
            r#"
name: body file
steps:
  - name: create
    request:
      method: POST
      url: "http://localhost:3000/items"
      body-file: "./payloads/item.json"
    assert:
      status: 201
"#,
        )
        .unwrap();
        assert!(formatted.contains("body_file: ./payloads/item.json"));
        assert!(!formatted.contains("body-file:"));
    }

    #[test]
    fn parse_file_from_disk() {
        let mut file = NamedTempFile::new().unwrap();
        write!(
            file,
            r#"
name: Disk test
steps:
  - name: Check
    request:
      method: GET
      url: "http://localhost:3000"
    assert:
      status: 200
"#
        )
        .unwrap();

        let tf = parse_file(file.path()).unwrap();
        assert_eq!(tf.name, "Disk test");
    }

    #[test]
    fn format_normalizes_aliases_and_field_order() {
        let formatted = format_yaml(
            r#"
name: Format me
redact:
  replacement: "[redacted]"
  headers: [authorization]
defaults:
  retries: 1
  follow-redirects: true
steps:
  - request:
      url: "http://localhost:3000"
      method: GET
    name: Example
    assert:
      body:
        "$.email":
          not_empty: true
          type: string
          contains: "@"
      status: 200
"#,
        )
        .unwrap();

        assert!(formatted.contains("redaction:\n"));
        assert!(formatted.contains("follow_redirects: true\n"));
        assert!(formatted.contains(
            "  - name: Example\n    request:\n      method: GET\n      url: http://localhost:3000\n"
        ));

        let type_index = formatted.find("type: string").unwrap();
        let contains_index = formatted.find("contains: \"@\"").unwrap();
        let not_empty_index = formatted.find("not_empty: true").unwrap();
        assert!(type_index < contains_index);
        assert!(contains_index < not_empty_index);
    }

    #[test]
    fn format_preserves_schema_directive_and_include_directives() {
        let dir = tempfile::tempdir().unwrap();
        let include_path = dir.path().join("auth.tarn.yaml");
        std::fs::write(
            &include_path,
            "name: Auth\nsteps:\n  - name: Login\n    request:\n      method: POST\n      url: http://localhost:3000/auth\n",
        )
        .unwrap();
        let test_path = dir.path().join("suite.tarn.yaml");
        let formatted = format_str(
            r#"# yaml-language-server: $schema=https://raw.githubusercontent.com/NazarKalytiuk/tarn/main/schemas/v1/testfile.json
name: With include
steps:
  - include: "./auth.tarn.yaml"
    with:
      tenant: acme
    override:
      request:
        headers:
          X-Tenant: acme
"#,
            &test_path,
        )
        .unwrap();

        assert!(formatted.starts_with(
            "# yaml-language-server: $schema=https://raw.githubusercontent.com/NazarKalytiuk/tarn/main/schemas/v1/testfile.json\n"
        ));
        assert!(formatted.contains("  - include: ./auth.tarn.yaml"));
        assert!(formatted.contains("    with:\n      tenant: acme"));
        assert!(formatted.contains("    override:\n      request:\n        headers:"));
        assert!(!formatted.contains("name: Login"));
    }

    #[test]
    fn error_on_missing_file() {
        let result = parse_file(Path::new("/nonexistent/test.tarn.yaml"));
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(matches!(err, TarnError::Parse(_)));
        assert!(err.to_string().contains("Failed to read"));
    }

    #[test]
    fn error_on_invalid_yaml() {
        let result = parse_yaml("not: [valid: yaml: content");
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("test.tarn.yaml"),
            "Expected file path in error, got: {}",
            msg
        );
    }

    #[test]
    fn error_on_missing_name_field() {
        let result = parse_yaml(
            r#"
steps:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
"#,
        );
        assert!(result.is_err());
    }

    #[test]
    fn error_on_no_steps_or_tests() {
        let result = parse_yaml(
            r#"
name: Empty test
"#,
        );
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("must have either 'steps' or 'tests'"));
    }

    #[test]
    fn error_on_empty_step_name() {
        let result = parse_yaml(
            r#"
name: Bad step
steps:
  - name: ""
    request:
      method: GET
      url: "http://localhost:3000"
"#,
        );
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Step name cannot be empty"));
    }

    #[test]
    fn error_on_empty_method() {
        let result = parse_yaml(
            r#"
name: Bad method
steps:
  - name: test
    request:
      method: ""
      url: "http://localhost:3000"
"#,
        );
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("empty HTTP method"));
    }

    #[test]
    fn error_on_empty_url() {
        let result = parse_yaml(
            r#"
name: Bad url
steps:
  - name: test
    request:
      method: GET
      url: ""
"#,
        );
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("empty URL"));
    }

    #[test]
    fn parse_file_with_tests_map() {
        let tf = parse_yaml(
            r#"
name: Test map
tests:
  login:
    description: "Login test"
    steps:
      - name: Login
        request:
          method: POST
          url: "http://localhost:3000/login"
"#,
        )
        .unwrap();
        assert_eq!(tf.tests.len(), 1);
        assert!(tf.tests.contains_key("login"));
    }

    #[test]
    fn validates_setup_and_teardown_steps() {
        let result = parse_yaml(
            r#"
name: Bad setup
setup:
  - name: ""
    request:
      method: GET
      url: "http://localhost:3000"
steps:
  - name: OK step
    request:
      method: GET
      url: "http://localhost:3000"
"#,
        );
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Step name cannot be empty"));
    }

    #[test]
    fn schema_validates_all_examples() {
        let schema_str =
            std::fs::read_to_string("../schemas/v1/testfile.json").expect("Schema file not found");
        let schema_value: serde_json::Value =
            serde_json::from_str(&schema_str).expect("Schema is not valid JSON");
        let schema = jsonschema::validator_for(&schema_value).expect("Invalid JSON Schema");

        let examples = glob::glob("../examples/*.tarn.yaml")
            .expect("Failed to glob examples")
            .chain(
                glob::glob("../examples/**/*.tarn.yaml").expect("Failed to glob nested examples"),
            );

        let mut count = 0;
        for entry in examples {
            let path = entry.expect("Failed to read glob entry");
            let yaml_str = std::fs::read_to_string(&path)
                .unwrap_or_else(|_| panic!("Failed to read {}", path.display()));
            let yaml_value: serde_json::Value = serde_yaml::from_str(&yaml_str)
                .unwrap_or_else(|_| panic!("Failed to parse YAML {}", path.display()));

            if let Err(err) = schema.validate(&yaml_value) {
                panic!(
                    "Schema validation failed for {}:\n  - {}",
                    path.display(),
                    err
                );
            }
            count += 1;
        }
        assert!(
            count >= 18,
            "Expected at least 18 example files, found {count}"
        );
    }

    /// Every spelling the parser accepts must also pass the published
    /// schema, or editors flag valid files.
    #[test]
    fn schema_accepts_everything_the_parser_accepts() {
        let schema_path = concat!(env!("CARGO_MANIFEST_DIR"), "/../schemas/v1/testfile.json");
        let schema_value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(schema_path).unwrap()).unwrap();
        let schema = jsonschema::validator_for(&schema_value).expect("Invalid JSON Schema");

        let documents = [
            (
                "kebab-case transport fields",
                r#"
name: kebab
defaults:
  connect-timeout: 500
  follow-redirects: false
  max-redirs: 3
  delay: "1.5s"
steps:
  - name: s
    connect-timeout: 500
    follow-redirects: true
    max-redirs: 2
    delay: "500"
    request:
      method: POST
      url: http://x
      body-file: ./body.json
"#,
            ),
            (
                "root redact alias",
                "name: r\nredact:\n  headers: [x-token]\nsteps:\n  - name: s\n    request: { method: GET, url: http://x }\n",
            ),
            (
                "kebab-case command fields",
                r#"
name: c
steps:
  - name: c
    command:
      run: "echo v=1"
      pass-env: [HOME]
      capture:
        v:
          stdout-regex: "v=(\\d)"
        code:
          exit-code: true
"#,
            ),
            (
                "steps and tests together",
                r#"
name: both
steps:
  - name: flat
    request: { method: GET, url: http://x }
tests:
  t:
    steps:
      - name: grouped
        request: { method: GET, url: http://x }
"#,
            ),
            (
                "duration and status forms",
                r#"
name: forms
steps:
  - name: s
    delay: "1m"
    request: { method: GET, url: http://x }
    capture:
      id:
        jsonpath: $.id
        when: { status: "2XX" }
    poll:
      until: { status: "2Xx" }
      interval: "250"
      max_attempts: 3
    assert:
      status: "4XX"
"#,
            ),
        ];
        let mut failures = Vec::new();
        for (label, yaml) in documents {
            parse_yaml(yaml).unwrap_or_else(|e| panic!("{label}: parser rejects it: {e}"));
            let value: serde_json::Value = serde_yaml::from_str(yaml).unwrap();
            let errors: Vec<String> = schema
                .iter_errors(&value)
                .map(|e| format!("{} at {}", e, e.instance_path()))
                .collect();
            if !errors.is_empty() {
                failures.push(format!("{label}:\n  {}", errors.join("\n  ")));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn schema_accepts_serial_only_and_group_markers() {
        // Guardrail: `serial_only:` (file + test level) and `group:`
        // must validate against the published JSON Schema so editor
        // integrations with schemaStore configuration accept them
        // without false "unknown property" diagnostics.
        let schema_str =
            std::fs::read_to_string("../schemas/v1/testfile.json").expect("Schema file not found");
        let schema_value: serde_json::Value =
            serde_json::from_str(&schema_str).expect("Schema is not valid JSON");
        let schema = jsonschema::validator_for(&schema_value).expect("Invalid JSON Schema");

        let yaml = r#"
name: Parallel safety demo
serial_only: true
group: postgres
tests:
  smoke:
    serial_only: true
    steps:
      - name: health
        request:
          method: GET
          url: http://localhost/health
"#;
        let yaml_value: serde_json::Value =
            serde_yaml::from_str(yaml).expect("YAML must parse as JSON-compatible");
        schema
            .validate(&yaml_value)
            .expect("serial_only/group must pass schema validation");
    }

    #[test]
    fn parser_accepts_serial_only_and_group() {
        // Round-trip through the actual parser: parse_str must keep
        // the markers intact on both file and per-test levels.
        let tf = parse_yaml(
            r#"
name: Parallel safety demo
serial_only: true
group: postgres
tests:
  smoke:
    serial_only: true
    steps:
      - name: health
        request:
          method: GET
          url: http://localhost/health
"#,
        )
        .unwrap();
        assert!(tf.serial_only);
        assert_eq!(tf.group.as_deref(), Some("postgres"));
        let smoke = tf.tests.get("smoke").unwrap();
        assert!(smoke.serial_only);
    }

    #[test]
    fn parser_defaults_serial_only_and_group_to_off() {
        let tf = parse_yaml(
            r#"
name: Default
steps:
  - name: s
    request:
      method: GET
      url: http://localhost
"#,
        )
        .unwrap();
        assert!(!tf.serial_only);
        assert_eq!(tf.group, None);
    }

    #[test]
    fn tarn_parser_accepts_all_examples() {
        let examples = glob::glob("../examples/*.tarn.yaml")
            .expect("Failed to glob examples")
            .chain(
                glob::glob("../examples/**/*.tarn.yaml").expect("Failed to glob nested examples"),
            );

        let mut count = 0;
        for entry in examples {
            let path = entry.expect("Failed to read glob entry");
            parse_file(&path)
                .unwrap_or_else(|err| panic!("Failed to parse {}: {}", path.display(), err));
            count += 1;
        }

        assert!(
            count >= 18,
            "Expected at least 18 example files, found {count}"
        );
    }

    #[test]
    fn parse_error_includes_location() {
        let result = parse_yaml("name: test\nsteps: not_a_list\n");
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        // Should contain file:line:col format
        assert!(
            msg.contains("test.tarn.yaml:"),
            "Expected location in error, got: {}",
            msg
        );
    }

    #[test]
    fn parse_error_detects_tabs() {
        let result = parse_yaml("name: test\nsteps:\n\t- name: step\n\t  request:\n\t    method: GET\n\t    url: http://x\n");
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("tab"),
            "Expected tab hint in error, got: {}",
            msg
        );
    }

    #[test]
    fn parse_error_body_assertion_list_format_hint() {
        let result = parse_yaml(
            r#"
name: Bad body
steps:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
    assert:
      status: 200
      body:
        - path: "$.name"
          eq: "Alice"
"#,
        );
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("map format"),
            "Expected body format hint, got: {}",
            msg
        );
    }

    #[test]
    fn fuzzy_validation_suggests_top_level_field() {
        let result = parse_yaml(
            r#"
name: Typo
step:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
"#,
        );
        let message = result.unwrap_err().to_string();
        assert!(message.contains("Unknown field 'step'"));
        assert!(message.contains("Did you mean 'steps'"));
    }

    #[test]
    fn fuzzy_validation_suggests_nested_request_field() {
        let result = parse_yaml(
            r#"
name: Typo
steps:
  - name: test
    request:
      method: GET
      uri: "http://localhost:3000"
"#,
        );
        let message = result.unwrap_err().to_string();
        assert!(message.contains("root.steps[0].request"));
        assert!(message.contains("Did you mean 'url'"));
    }

    #[test]
    fn fuzzy_validation_suggests_body_operator() {
        let result = parse_yaml(
            r#"
name: Typo
steps:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
    assert:
      body:
        "$.email":
          contians: "@example.com"
"#,
        );
        let message = result.unwrap_err().to_string();
        assert!(message.contains("root.steps[0].assert.body.$.email"));
        assert!(message.contains("Did you mean 'contains'"));
    }

    #[test]
    fn fuzzy_validation_suggests_capture_source_field() {
        let result = parse_yaml(
            r#"
name: Typo
steps:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
    capture:
      token:
        json_path: "$.token"
"#,
        );
        let message = result.unwrap_err().to_string();
        assert!(message.contains("root.steps[0].capture.token"));
        assert!(message.contains("Did you mean 'jsonpath'"));
    }

    /// Positions of every problem `load_str` reports for `yaml` read from `path`.
    fn problem_positions(yaml: &str, path: &Path) -> Vec<(Option<(usize, usize)>, String)> {
        match load_str(yaml, path) {
            Err(LoadFailure::Problems(problems)) => problems
                .into_iter()
                .map(|p| (p.position, p.message))
                .collect(),
            other => panic!("expected located problems, got {other:?}"),
        }
    }

    #[test]
    fn cases_load_as_tests_of_their_own_located_in_the_written_test() {
        let yaml = "\
name: cases
tests:
  create:
    cases:
      - { code: 201 }
      - { code: \"two\" }
    steps:
      - name: s
        request: { method: GET, url: http://x }
        retries: \"{{ params.code }}\"
";
        let found = problem_positions(yaml, Path::new("test.tarn.yaml"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, Some((10, 9)), "{found:?}");
        assert!(
            found[0]
                .1
                .contains("tests.create [code=two].steps[0].retries"),
            "{found:?}"
        );

        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("cases.tarn.yaml");
        let yaml = yaml.replace("\"two\"", "3");
        std::fs::write(&path, &yaml).unwrap();
        let tf = parse_file(&path).unwrap();
        let cases: Vec<(&str, Option<&str>, u32)> = tf
            .tests
            .iter()
            .map(|(name, group)| {
                (
                    name.as_str(),
                    group.case_of.as_deref(),
                    group.steps[0].retries.unwrap(),
                )
            })
            .collect();
        assert_eq!(
            cases,
            [
                ("create [code=201]", Some("create"), 201),
                ("create [code=3]", Some("create"), 3)
            ]
        );
        // Each case carries the step locations of the written test.
        let location = tf.tests["create [code=3]"].steps[0]
            .location
            .clone()
            .unwrap();
        assert_eq!(location.line, 8);

        let problems = load_str(
            "name: c\ntests:\n  t:\n    cases: [{ a: 1 }]\n    matrix: { a: [1] }\n    steps: [{ name: s, request: { method: GET, url: http://x } }]\n",
            Path::new("test.tarn.yaml"),
        );
        match problems {
            Err(LoadFailure::Problems(problems)) => {
                assert_eq!(problems[0].position, Some((5, 5)));
                assert_eq!(
                    problems[0].message,
                    "test 't' has both `cases` and `matrix`; use one of them"
                );
            }
            other => panic!("expected a located problem, got {other:?}"),
        }
    }

    #[test]
    fn fmt_keeps_cases_as_written() {
        let yaml = "name: c\ntests:\n  t:\n    cases:\n    - code: 201\n    steps:\n    - name: s\n      request:\n        method: GET\n        url: http://x\n      assert:\n        status: '{{ params.code }}'\n";
        let formatted = format_str(yaml, Path::new("test.tarn.yaml")).unwrap();
        assert!(
            formatted.contains("    cases:\n      - code: 201\n"),
            "{formatted}"
        );
        assert!(
            formatted.contains("status: \"{{ params.code }}\""),
            "{formatted}"
        );
        let err = format_str(
            &yaml.replace("cases:\n    - code: 201", "cases: []"),
            Path::new("test.tarn.yaml"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("needs at least one case"), "{err}");
    }

    #[test]
    fn poll_needs_a_bound_and_durations_must_parse() {
        let load = |step: &str| {
            parse_yaml(&format!(
                "name: p\ndefaults:\n  retry_delay: soon\nsteps:\n  - name: s\n    request: {{ method: GET, url: http://x }}\n{step}"
            ))
            .unwrap_err()
            .to_string()
        };
        let err = load("    poll:\n      until: { status: 200 }\n      interval: 1s\n");
        assert!(
            err.contains("defaults.retry_delay: invalid duration 'soon'"),
            "{err}"
        );

        let file = |step: &str| {
            parse_yaml(&format!(
                "name: p\nsteps:\n  - name: s\n    request: {{ method: GET, url: http://x }}\n{step}"
            ))
        };
        let err = file("    poll:\n      until: { status: 200 }\n      interval: 1s\n")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("step 's' poll needs `max_attempts`, `timeout` or both, so polling ends"),
            "{err}"
        );
        let err = file(
            "    poll:\n      until: { status: 200 }\n      interval: 1s\n      timeout: never\n",
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("step 's' poll.timeout: invalid duration 'never'"),
            "{err}"
        );
        let err = file("    retries: 2\n    retry_delay: x\n")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("step 's' retry_delay: invalid duration 'x'"),
            "{err}"
        );
        let err = file("    retry_backoff: random\n").unwrap_err().to_string();
        assert!(err.contains("unknown variant `random`"), "{err}");

        let tf =
            file("    retries: 2\n    retry_delay: 1s\n    retry_backoff: exponential\n").unwrap();
        assert_eq!(
            tf.steps[0].retry_backoff,
            Some(crate::model::RetryBackoff::Exponential)
        );
        let tf = file(
            "    poll:\n      until: { status: 200 }\n      interval: 1s\n      timeout: 30s\n",
        )
        .unwrap();
        let poll = tf.steps[0].poll.as_ref().unwrap();
        assert_eq!(
            (poll.max_attempts, poll.timeout.as_deref()),
            (None, Some("30s"))
        );
    }

    #[test]
    fn poll_fail_when_is_an_assertion_that_has_to_check_something() {
        let file = |fail_when: &str| {
            parse_yaml(&format!(
                "name: p\nsteps:\n  - name: s\n    request: {{ method: GET, url: http://x }}\n    poll:\n      until: {{ status: 200 }}\n      interval: 1s\n      timeout: 30s\n      fail_when: {fail_when}\n"
            ))
        };
        let tf = file("{ body: { $.state: failed } }").unwrap();
        let conditions: Vec<_> = tf.steps[0].poll.as_ref().unwrap().conditions().collect();
        assert_eq!(conditions.len(), 2);
        assert_eq!((conditions[0].0, conditions[1].0), ("until", "fail_when"));
        assert_eq!(conditions[1].1.body.as_ref().unwrap()["$.state"], "failed");

        for nothing in [
            "{}",
            "{ body: {} }",
            "{ headers: {} }",
            "{ redirect: {} }",
            "{ openapi: false }",
        ] {
            let err = file(nothing).unwrap_err().to_string();
            assert!(
                err.contains("step 's' poll.fail_when checks nothing"),
                "{nothing}: {err}"
            );
        }
        for (wrong, expected) in [
            ("", "fail_when"),
            ("{ status: ok }", "poll.fail_when.status"),
            ("{ body: { $.a: { equals: 1 } } }", "Did you mean 'eq'?"),
            ("{ boddy: { $.a: 1 } }", "Did you mean 'body'?"),
        ] {
            let err = file(wrong).unwrap_err().to_string();
            assert!(err.contains(expected), "{wrong}: {err}");
        }
    }

    #[test]
    fn header_assertions_take_values_and_exists_in_written_order() {
        use crate::model::HeaderAssertion;
        let tf = parse_yaml(
            "name: h\nsteps:\n  - name: a\n    request: { method: GET, url: http://x }\n    assert:\n      headers:\n        x-powered-by: { exists: false }\n        etag: { exists: true }\n        content-length: 15\n        content-type: contains \"json\"\n",
        )
        .unwrap();
        let headers = tf.steps[0]
            .assertions
            .as_ref()
            .unwrap()
            .headers
            .clone()
            .unwrap();
        let headers: Vec<(&str, &HeaderAssertion)> =
            headers.iter().map(|(k, v)| (k.as_str(), v)).collect();
        assert_eq!(
            headers,
            [
                ("x-powered-by", &HeaderAssertion::Exists(false)),
                ("etag", &HeaderAssertion::Exists(true)),
                ("content-length", &HeaderAssertion::Value("15".into())),
                (
                    "content-type",
                    &HeaderAssertion::Value("contains \"json\"".into())
                ),
            ]
        );
        for bad in ["{ exists: maybe }", "{ exists: false, eq: 1 }", "[a]"] {
            let err = parse_yaml(&format!(
                "name: h\nsteps:\n  - name: a\n    request: {{ method: GET, url: http://x }}\n    assert:\n      headers:\n        x: {bad}\n"
            ))
            .unwrap_err()
            .to_string();
            assert!(
                err.contains("a header assertion is a value, `contains \"text\"`, `matches \"regex\"`, or `{ exists: true }` / `{ exists: false }`"),
                "{bad}: {err}"
            );
        }
    }

    #[test]
    fn a_body_assertion_takes_schema_or_schema_file_not_both() {
        let found = problem_positions(
            "name: s\nsteps:\n  - name: a\n    request: { method: GET, url: http://x }\n    assert:\n      body:\n        \"$\": { schema: { type: object }, schema_file: ./s.json }\n        \"$.x\": { schema_file: 3 }\n",
            Path::new("test.tarn.yaml"),
        );
        let messages: Vec<&str> = found.iter().map(|(_, m)| m.as_str()).collect();
        assert_eq!(
            messages,
            [
                "body assertion `$` sets both `schema` and `schema_file`; use one of them",
                "`schema_file` of body assertion `$.x` must be the path of a JSON or YAML file"
            ]
        );
        assert!(
            found.iter().all(|(position, _)| position.is_some()),
            "{found:?}"
        );
    }

    #[test]
    fn steps_after_an_include_are_located_at_their_list() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("shared.tarn.yaml"),
            "name: shared\nsteps:\n  - name: one\n    request: { method: GET, url: http://x }\n  - name: two\n    request: { method: GET, url: http://x }\n",
        )
        .unwrap();
        let path = dir.path().join("main.tarn.yaml");
        let yaml = "\
name: main
steps:
  - name: before
    request: { method: GET, url: http://x }
    delay: bad1
  - include: ./shared.tarn.yaml
  - name: after
    request: { method: GET, url: http://x }
    delay: bad2
";
        let found = problem_positions(yaml, &path);
        assert_eq!(found.len(), 2, "{found:?}");
        // Before the include the index is the source's: exact.
        assert_eq!(found[0].0, Some((5, 5)));
        assert!(found[0].1.contains("'bad1'"));
        // After it, expanded index 3 is source index 2: the list is
        // the nearest position that is not a guess.
        assert_eq!(found[1].0, Some((2, 1)));
        assert!(found[1].1.contains("'bad2'"));
    }

    #[test]
    fn a_problem_without_its_own_node_is_located_at_the_nearest_ancestor() {
        // `pass_env` is reported under its snake_case name; the file
        // spells it in kebab-case, so the command block is the anchor.
        let yaml =
            "name: t\nsteps:\n  - name: c\n    command:\n      run: echo\n      pass-env: [1]\n";
        let found = problem_positions(yaml, Path::new("test.tarn.yaml"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, Some((4, 5)));
        assert!(
            found[0].1.contains("pass_env[0] must be a string"),
            "{}",
            found[0].1
        );
    }

    #[test]
    fn familiar_operator_names_suggest_the_tarn_spelling() {
        for (written, suggested) in [
            ("equals", "eq"),
            ("not_equals", "not_eq"),
            ("regex", "matches"),
            ("includes", "contains"),
            ("min_length", "length_gte"),
        ] {
            let yaml = format!(
                "name: t\nsteps:\n  - name: a\n    request: {{ method: GET, url: http://x }}\n    assert:\n      body:\n        \"$.a\": {{ {written}: 1 }}\n"
            );
            let err = parse_yaml(&yaml).unwrap_err().to_string();
            assert!(
                err.contains(&format!("Unknown field '{written}'"))
                    && err.contains(&format!("Did you mean '{suggested}'?")),
                "{written}: {err}"
            );
        }
        // A synonym only applies where its target is a valid field.
        let err = parse_yaml("name: t\nequals: 1\nsteps:\n  - name: a\n    request: { method: GET, url: http://x }\n")
            .unwrap_err()
            .to_string();
        assert!(!err.contains("'eq'"), "{err}");
    }

    #[test]
    fn two_body_sources_on_one_request_are_rejected_at_the_second() {
        let source = |name: &str| match name {
            "body" => "      body: { name: test }\n",
            "body_file" => "      body_file: ./b.json\n",
            "form" => "      form: { email: a@b.c }\n",
            "graphql" => "      graphql: { query: \"{ a }\" }\n",
            "multipart" => "      multipart: { fields: [{ name: t, value: v }] }\n",
            other => panic!("no fixture for {other}"),
        };
        for (i, first) in BODY_SOURCES.iter().enumerate() {
            for second in &BODY_SOURCES[i + 1..] {
                let yaml = format!(
                    "name: c\nsteps:\n  - name: s\n    request:\n      method: POST\n      url: http://x\n{}{}",
                    source(first),
                    source(second)
                );
                let err = parse_yaml(&yaml).unwrap_err().to_string();
                assert!(
                    err.contains(&format!(
                        "test.tarn.yaml:8:7: root.steps[0].request sets both `{first}` and `{second}` — use only one"
                    )),
                    "{first} + {second}: {err}"
                );
            }
        }
    }

    #[test]
    fn extended_capture_requires_exactly_one_source() {
        let result = parse_yaml(
            r#"
name: Invalid capture
steps:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
    capture:
      bad_capture:
        header: "x-request-id"
        cookie: "session"
"#,
        );

        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("must specify exactly one source"));
    }

    #[test]
    fn graphql_accepts_lowercase_post_method() {
        let result = parse_yaml(
            r#"
name: GraphQL
steps:
  - name: query
    request:
      method: post
      url: "http://localhost:3000/graphql"
      graphql:
        query: "{ health }"
"#,
        );

        assert!(result.is_ok());
    }

    // --- Include tests ---

    #[test]
    fn resolve_includes_from_disk() {
        let dir = tempfile::tempdir().unwrap();

        // Create shared setup file
        let shared_content = r#"
name: Shared auth
steps:
  - name: Login
    request:
      method: POST
      url: "http://localhost:3000/login"
"#;
        std::fs::write(dir.path().join("shared.tarn.yaml"), shared_content).unwrap();

        // Create main test file with include
        let main_content = r#"
name: Main test
setup:
  - include: ./shared.tarn.yaml
steps:
  - name: Check
    request:
      method: GET
      url: "http://localhost:3000/check"
"#;
        let main_path = dir.path().join("main.tarn.yaml");
        std::fs::write(&main_path, main_content).unwrap();

        let tf = parse_file(&main_path).unwrap();
        assert_eq!(tf.name, "Main test");
        // The include should have resolved — setup should contain the Login step
        assert_eq!(tf.setup.len(), 1);
        assert_eq!(tf.setup[0].name, "Login");
    }

    #[test]
    fn resolve_includes_circular_detection() {
        let dir = tempfile::tempdir().unwrap();

        // a.tarn.yaml includes b.tarn.yaml
        let a_content = r#"
name: A
setup:
  - include: ./b.tarn.yaml
steps:
  - name: step
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        std::fs::write(dir.path().join("a.tarn.yaml"), a_content).unwrap();

        // b.tarn.yaml includes a.tarn.yaml (circular!)
        let b_content = r#"
name: B
steps:
  - include: ./a.tarn.yaml
"#;
        std::fs::write(dir.path().join("b.tarn.yaml"), b_content).unwrap();

        let result = parse_file(&dir.path().join("a.tarn.yaml"));
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Circular include"));
    }

    #[test]
    fn resolve_includes_in_teardown() {
        let dir = tempfile::tempdir().unwrap();

        let shared_content = r#"
name: Shared cleanup
steps:
  - name: Cleanup DB
    request:
      method: POST
      url: "http://localhost:3000/cleanup"
"#;
        std::fs::write(dir.path().join("cleanup.tarn.yaml"), shared_content).unwrap();

        let main_content = r#"
name: Main test
teardown:
  - include: ./cleanup.tarn.yaml
steps:
  - name: Check
    request:
      method: GET
      url: "http://localhost:3000/check"
"#;
        let main_path = dir.path().join("main.tarn.yaml");
        std::fs::write(&main_path, main_content).unwrap();

        let tf = parse_file(&main_path).unwrap();
        assert_eq!(tf.teardown.len(), 1);
        assert_eq!(tf.teardown[0].name, "Cleanup DB");
    }

    #[test]
    fn resolve_includes_in_test_group_steps() {
        let dir = tempfile::tempdir().unwrap();

        let shared_content = r#"
name: Shared steps
steps:
  - name: Shared step A
    request:
      method: GET
      url: "http://localhost:3000/a"
"#;
        std::fs::write(dir.path().join("shared.tarn.yaml"), shared_content).unwrap();

        let main_content = r#"
name: Test groups with includes
tests:
  group_one:
    steps:
      - include: ./shared.tarn.yaml
      - name: Group-specific step
        request:
          method: GET
          url: "http://localhost:3000/b"
"#;
        let main_path = dir.path().join("main.tarn.yaml");
        std::fs::write(&main_path, main_content).unwrap();

        let tf = parse_file(&main_path).unwrap();
        let group = tf.tests.get("group_one").unwrap();
        assert_eq!(group.steps.len(), 2);
        assert_eq!(group.steps[0].name, "Shared step A");
        assert_eq!(group.steps[1].name, "Group-specific step");
    }

    #[test]
    fn a_test_teardown_parses_with_includes_locations_and_its_own_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("delete.tarn.yaml"),
            "name: Shared delete\nsteps:\n  - name: Delete user\n    request:\n      method: DELETE\n      url: \"http://localhost:3000/users/{{ capture.user_id }}\"\n",
        )
        .unwrap();
        let main_path = dir.path().join("main.tarn.yaml");
        let main = "\
name: Cleanup
tests:
  lifecycle:
    steps:
      - name: Create user
        request:
          method: POST
          url: http://localhost:3000/users
        capture:
          user_id: $.id
    teardown:
      - include: ./delete.tarn.yaml
      - name: Confirm
        request:
          method: GET
          url: \"http://localhost:3000/users/{{ capture.user_id }}\"
";
        std::fs::write(&main_path, main).unwrap();

        let tf = parse_file(&main_path).unwrap();
        let group = &tf.tests["lifecycle"];
        let names: Vec<&str> = group.teardown.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Delete user", "Confirm"]);
        assert_eq!(group.steps.len(), 1);
        assert!(load_dependencies(&main_path)
            .unwrap()
            .iter()
            .any(|p| p.ends_with("delete.tarn.yaml")));

        // Without includes, each teardown step knows its line.
        let plain = main.replace("      - include: ./delete.tarn.yaml\n", "");
        let tf = parse_str(&plain, &main_path).unwrap();
        let confirm = &tf.tests["lifecycle"].teardown[0];
        assert_eq!(confirm.location.as_ref().map(|l| l.line), Some(12));

        // A mistake in a teardown step names the teardown.
        let typo = plain.replace("method: GET", "methd: GET");
        let err = parse_str(&typo, &main_path).unwrap_err().to_string();
        assert!(
            err.contains("root.tests.lifecycle.teardown[0].request"),
            "{err}"
        );
    }

    #[test]
    fn resolve_includes_in_steps_array() {
        let dir = tempfile::tempdir().unwrap();

        let shared_content = r#"
name: Shared check
steps:
  - name: Health check
    request:
      method: GET
      url: "http://localhost:3000/health"
"#;
        std::fs::write(dir.path().join("health.tarn.yaml"), shared_content).unwrap();

        let main_content = r#"
name: Main with included steps
steps:
  - include: ./health.tarn.yaml
  - name: Custom step
    request:
      method: GET
      url: "http://localhost:3000/custom"
"#;
        let main_path = dir.path().join("main.tarn.yaml");
        std::fs::write(&main_path, main_content).unwrap();

        let tf = parse_file(&main_path).unwrap();
        assert_eq!(tf.steps.len(), 2);
        assert_eq!(tf.steps[0].name, "Health check");
        assert_eq!(tf.steps[1].name, "Custom step");
    }

    #[test]
    fn resolve_includes_extracts_setup_and_steps() {
        let dir = tempfile::tempdir().unwrap();

        // Included file has both setup and steps
        let shared_content = r#"
name: Shared auth
setup:
  - name: Pre-auth
    request:
      method: POST
      url: "http://localhost:3000/pre"
steps:
  - name: Login
    request:
      method: POST
      url: "http://localhost:3000/login"
"#;
        std::fs::write(dir.path().join("auth.tarn.yaml"), shared_content).unwrap();

        let main_content = r#"
name: Main test
setup:
  - include: ./auth.tarn.yaml
steps:
  - name: Check
    request:
      method: GET
      url: "http://localhost:3000/check"
"#;
        let main_path = dir.path().join("main.tarn.yaml");
        std::fs::write(&main_path, main_content).unwrap();

        let tf = parse_file(&main_path).unwrap();
        // Both setup and steps from the included file should be inlined
        assert_eq!(tf.setup.len(), 2);
        assert_eq!(tf.setup[0].name, "Pre-auth");
        assert_eq!(tf.setup[1].name, "Login");
    }

    #[test]
    fn resolve_includes_nested() {
        let dir = tempfile::tempdir().unwrap();

        // Level 2: deepest include
        let deep_content = r#"
name: Deep shared
steps:
  - name: Deep step
    request:
      method: GET
      url: "http://localhost:3000/deep"
"#;
        std::fs::write(dir.path().join("deep.tarn.yaml"), deep_content).unwrap();

        // Level 1: includes the deep file
        let mid_content = r#"
name: Mid shared
steps:
  - include: ./deep.tarn.yaml
  - name: Mid step
    request:
      method: GET
      url: "http://localhost:3000/mid"
"#;
        std::fs::write(dir.path().join("mid.tarn.yaml"), mid_content).unwrap();

        // Level 0: includes the mid file
        let main_content = r#"
name: Main test
setup:
  - include: ./mid.tarn.yaml
steps:
  - name: Main step
    request:
      method: GET
      url: "http://localhost:3000/main"
"#;
        let main_path = dir.path().join("main.tarn.yaml");
        std::fs::write(&main_path, main_content).unwrap();

        let tf = parse_file(&main_path).unwrap();
        // mid includes deep, so setup should have: Deep step, Mid step
        assert_eq!(tf.setup.len(), 2);
        assert_eq!(tf.setup[0].name, "Deep step");
        assert_eq!(tf.setup[1].name, "Mid step");
    }

    #[test]
    fn resolve_includes_apply_params_and_overrides() {
        let dir = tempfile::tempdir().unwrap();

        let shared_content = r#"
name: Shared
steps:
  - name: Tenant request
    request:
      method: GET
      url: "http://localhost:3000/{{ params.tenant }}/users/{{ params.user_id }}"
      headers:
        X-Base: "base"
"#;
        std::fs::write(dir.path().join("shared.tarn.yaml"), shared_content).unwrap();

        let main_content = r#"
name: Main
steps:
  - include: ./shared.tarn.yaml
    with:
      tenant: acme
      user_id: 42
    override:
      request:
        headers:
          X-Trace: "trace-1"
"#;
        let main_path = dir.path().join("main.tarn.yaml");
        std::fs::write(&main_path, main_content).unwrap();

        let tf = parse_file(&main_path).unwrap();
        assert_eq!(tf.steps.len(), 1);
        let step = &tf.steps[0];
        assert_eq!(step.request().url, "http://localhost:3000/acme/users/42");
        assert_eq!(
            step.request().headers.get("X-Base").map(String::as_str),
            Some("base")
        );
        assert_eq!(
            step.request().headers.get("X-Trace").map(String::as_str),
            Some("trace-1")
        );
    }

    #[test]
    fn resolve_includes_can_replace_exact_value_with_object_param() {
        let dir = tempfile::tempdir().unwrap();

        let shared_content = r#"
name: Shared
steps:
  - name: Create
    request:
      method: POST
      url: "http://localhost:3000/users"
      body: "{{ params.payload }}"
"#;
        std::fs::write(dir.path().join("shared.tarn.yaml"), shared_content).unwrap();

        let main_content = r#"
name: Main
steps:
  - include: ./shared.tarn.yaml
    with:
      payload:
        name: "Jane"
        role: "admin"
"#;
        let main_path = dir.path().join("main.tarn.yaml");
        std::fs::write(&main_path, main_content).unwrap();

        let tf = parse_file(&main_path).unwrap();
        assert_eq!(tf.steps.len(), 1);
        let body = tf.steps[0].request().body.as_ref().unwrap();
        assert_eq!(body["name"], "Jane");
        assert_eq!(body["role"], "admin");
    }

    #[test]
    fn resolve_includes_missing_file() {
        let dir = tempfile::tempdir().unwrap();

        let content = r#"
name: Missing include
setup:
  - include: ./nonexistent.tarn.yaml
steps:
  - name: step
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let path = dir.path().join("test.tarn.yaml");
        std::fs::write(&path, content).unwrap();

        let result = parse_file(&path);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Include file not found"));
    }

    // --- NAZ-242: parser validation for new fields ---

    #[test]
    fn parser_rejects_if_plus_unless_on_same_step() {
        // Exact inverses — accepting both is always a user mistake
        // with undefined semantics. Validation must stop the run at
        // parse time rather than silently running or silently
        // skipping.
        let yaml = r#"
name: Conflict
steps:
  - name: confused
    if: "{{ capture.a }}"
    unless: "{{ capture.b }}"
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let err = parse_yaml(yaml).unwrap_err().to_string();
        assert!(
            err.contains("cannot have both 'if' and 'unless'"),
            "got: {err}"
        );
    }

    #[test]
    fn parser_rejects_optional_false_plus_default() {
        // `optional: false` contradicts `default:` — either drop one
        // or the user intent is ambiguous. Validation catches it.
        let yaml = r#"
name: Contradiction
steps:
  - name: step
    request:
      method: GET
      url: "http://localhost:3000"
    capture:
      x:
        jsonpath: "$.x"
        optional: false
        default: 0
"#;
        let err = parse_yaml(yaml).unwrap_err().to_string();
        assert!(
            err.contains("optional: false") && err.contains("default"),
            "got: {err}"
        );
    }

    #[test]
    fn parser_rejects_optional_false_plus_when() {
        // Same class of contradiction as optional+default.
        let yaml = r#"
name: Contradiction
steps:
  - name: step
    request:
      method: GET
      url: "http://localhost:3000"
    capture:
      x:
        jsonpath: "$.x"
        optional: false
        when:
          status: 200
"#;
        let err = parse_yaml(yaml).unwrap_err().to_string();
        assert!(
            err.contains("optional: false") && err.contains("when"),
            "got: {err}"
        );
    }

    #[test]
    fn parser_rejects_unknown_field_under_capture_when() {
        // Guard against typos silently making the gate pass on every
        // response. `statuus:` (typo) must fail validation.
        let yaml = r#"
name: Typo
steps:
  - name: step
    request:
      method: GET
      url: "http://localhost:3000"
    capture:
      x:
        jsonpath: "$.x"
        when:
          statuus: 200
"#;
        let err = parse_yaml(yaml).unwrap_err().to_string();
        assert!(
            err.contains("statuus") || err.contains("unknown"),
            "got: {err}"
        );
    }

    #[test]
    fn parser_accepts_where_inside_extended_capture() {
        // `where:` was previously missing from the parser's allowed
        // keys for extended captures (pre-existing gap surfaced by
        // NAZ-242). Locking in the fix so future field-list edits
        // don't regress array-filter captures.
        let yaml = r#"
name: Where
steps:
  - name: step
    request:
      method: GET
      url: "http://localhost:3000"
    capture:
      admins:
        jsonpath: "$.users"
        where:
          role: admin
"#;
        assert!(parse_yaml(yaml).is_ok());
    }

    #[test]
    fn parser_accepts_full_feature_combination() {
        // Whole-stack smoke test: optional + default + when on a
        // capture plus if: on a step must all parse together.
        let yaml = r#"
name: Combined
steps:
  - name: conditional
    if: "{{ capture.do_it }}"
    request:
      method: GET
      url: "http://localhost:3000"
    capture:
      id:
        jsonpath: "$.id"
        optional: true
        default: ""
        when:
          status:
            in: [200, 201]
"#;
        let tf = parse_yaml(yaml).expect("should parse");
        assert!(tf.steps[0].run_if.is_some());
        let spec = tf.steps[0].capture.get("id").unwrap();
        match spec {
            CaptureSpec::Extended(ext) => {
                assert_eq!(ext.optional, Some(true));
                assert!(ext.default.is_some());
                assert!(ext.when.is_some());
            }
            other => panic!("expected Extended, got {:?}", other),
        }
    }

    const CLEANUP_YAML: &str = "\
name: Cleanup
after_each:
  - name: Sweep
    request: { method: POST, url: \"http://x/{{ capture.user_id }}\" }
tests:
  lifecycle:
    steps:
      - name: Create user
        request: { method: POST, url: http://x/users }
        capture: { user_id: $.id }
        defer:
          - include: ./delete.tarn.yaml
          - name: Confirm
            request: { method: GET, url: \"http://x/{{ capture.user_id }}\" }
";

    #[test]
    fn deferred_steps_and_after_each_parse_with_includes_and_locations() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("delete.tarn.yaml"),
            "name: d\nsteps:\n  - name: Delete user\n    request: { method: DELETE, url: \"http://x/{{ capture.user_id }}\" }\n",
        )
        .unwrap();
        let path = dir.path().join("main.tarn.yaml");
        std::fs::write(&path, CLEANUP_YAML).unwrap();
        let file = parse_file(&path).unwrap();
        let deferred = &file.tests["lifecycle"].steps[0].defer;
        let names: Vec<&str> = deferred.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Delete user", "Confirm"]);
        assert!(load_dependencies(&path)
            .unwrap()
            .iter()
            .any(|p| p.ends_with("delete.tarn.yaml")));

        let plain = CLEANUP_YAML.replace("          - include: ./delete.tarn.yaml\n", "");
        let file = parse_str(&plain, &path).unwrap();
        let line = |step: &Step| step.location.as_ref().map(|l| l.line);
        assert_eq!(line(&file.after_each[0]), Some(3));
        assert_eq!(line(&file.tests["lifecycle"].steps[0].defer[0]), Some(12));
    }

    #[test]
    fn mistakes_in_deferred_steps_and_after_each_name_their_place() {
        let plain = CLEANUP_YAML.replace("          - include: ./delete.tarn.yaml\n", "");
        let error = |yaml: &str| {
            parse_str(yaml, Path::new("a.tarn.yaml"))
                .unwrap_err()
                .to_string()
        };
        let typo = error(&plain.replace("method: GET", "methd: GET"));
        assert!(
            typo.contains("root.tests.lifecycle.steps[0].defer[0].request"),
            "{typo}"
        );
        let typo = error(&plain.replacen("method: POST", "methd: POST", 1));
        assert!(typo.contains("root.after_each[0].request"), "{typo}");
        let nested = error(&plain.replace(
            "          - name: Confirm\n",
            "          - name: Confirm\n            defer: [{ name: n, request: { method: GET, url: http://x } }]\n",
        ));
        assert!(nested.contains("is clean-up itself"), "{nested}");
        let bench = error(&plain.replace(
            "        capture: {",
            "        bench: { data: { file: x.csv, sort: up } }\n        capture: {",
        ));
        assert!(bench.contains("steps[0].bench.data"), "{bench}");
    }

    #[test]
    fn captures_are_checked_against_what_the_clean_up_can_see() {
        let undefined = |yaml: &str| {
            let problems = static_problems(yaml, Path::new("a.tarn.yaml"));
            let messages: Vec<String> = problems.into_iter().map(|p| p.message).collect();
            messages.join("; ")
        };
        let plain = CLEANUP_YAML.replace("          - include: ./delete.tarn.yaml\n", "");
        // What the test captured is visible in both lists.
        assert_eq!(undefined(&plain), "");
        let typo = undefined(&plain.replace(
            "GET, url: \"http://x/{{ capture.user_id",
            "GET, url: \"http://x/{{ capture.usr",
        ));
        assert!(typo.contains("capture.usr"), "{typo}");
        let typo = undefined(&plain.replacen("capture.user_id", "capture.nope", 1));
        assert!(typo.contains("capture.nope"), "{typo}");
    }

    #[test]
    fn schema_knows_clean_up_compression_and_bench_settings() {
        let text = std::fs::read_to_string("../schemas/v1/testfile.json").unwrap();
        let schema: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            schema["$defs"]["RedactionConfig"]["properties"]["headers"]["default"],
            serde_json::json!(crate::model::DEFAULT_REDACTED_HEADERS)
        );
        let schema = jsonschema::validator_for(&schema).unwrap();
        let step = |more: &str| {
            format!("name: x\nsteps:\n  - name: s\n    request: {{ method: GET, url: http://x }}\n    {more}\n")
        };
        let both = |yaml: &str| {
            let value: serde_json::Value = serde_yaml::from_str(yaml).unwrap();
            let parsed = parse_str(yaml, Path::new("a.tarn.yaml"));
            (schema.is_valid(&value), parsed.is_ok())
        };
        for good in [
            step("defer: [{ name: d, request: { method: GET, url: http://x } }]"),
            step("compressed: true"),
            step("bench: { requests: 5, concurrency: 2, ramp_up: 5s, warmup: 10, error_rate: '< 1%' }"),
            step("bench: { duration: 5m, rate: 20/s, warmup: 5s, p50: '<200', p99: '<= 1.5s', rps: '> 50' }"),
            step("bench: { stages: [{ rate: 50/s, for: 1m }, { rate: 90/m, for: 500ms }], repeat: 3, bail: true, p95: '< 0.5ms' }"),
            step("bench: { server_timing: { db: { p95: '< 500ms' }, app: { p50: '< 1s', p99: '< 2s' } } }"),
            "name: x\ndefaults: { compressed: true, bench: { p90: '< 1s', mix: { t: 1 } } }\nafter_each: [{ name: a, request: { method: GET, url: http://x } }]\ntests: { t: { steps: [{ name: s, request: { method: GET, url: http://x } }] } }".to_string(),
        ] {
            assert_eq!(both(&good), (true, true), "{good}");
        }
        for bad in [
            "bench: { requests: 0 }",
            "bench: { requests: 5, duration: 5s }",
            "bench: { rate: 5/s, ramp_up: 5s }",
            "bench: { p95: 800ms }",
            "bench: { rps: fast }",
            "bench: { mix: { t: 1 } }",
            "bench: { data: { order: random } }",
            "bench: { data: { file: x.csv, order: up } }",
            "bench: { stages: [] }",
            "bench: { stages: [{ rate: 50/s }] }",
            "bench: { stages: [{ rate: 50/s, for: soon }] }",
            "bench: { stages: [{ rate: 50/s, for: 1s }], requests: 5 }",
            "bench: { stages: [{ rate: 50/s, for: 1s }], rate: 5/s }",
            "bench: { repeat: 0 }",
            "bench: { bail: 5 }",
            "bench: { server_timing: { db: {} } }",
            "bench: { server_timing: { db: { p95: 500ms } } }",
            "bench: { server_timing: { db: { max: '< 5ms' } } }",
            "bench: { nope: 1 }",
            "compressed: 5",
            "defer: 5",
        ] {
            assert_eq!(both(&step(bad)), (false, false), "{bad}");
        }
    }
}
