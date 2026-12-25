//! Checks `tarn validate` and editors run on a file that loads, for
//! mistakes a run only finds when it reaches the step: captures that no
//! step sets before they are used, JSONPath / regex syntax, and JSON
//! Schemas (`schema:` / `schema_file:`).

use super::{
    mapping_value, steps_with_paths, visit_step_templates, Issues, STEP_CONTAINER_KEYS,
    TEST_STEP_KEYS,
};
use crate::model::{Assertion, CaptureSpec, OpenApiAssertion, Step, TestFile};
use crate::openapi::contract::{document_path, request_problem};
use crate::openapi::Spec;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Step keys whose templates are not checked with the step's own:
/// `if:` / `unless:` may name a capture that is not set yet, as they
/// treat an unset value as false, and `defer:` is a step list of its own.
const SKIPPED_KEYS: &[&str] = &["if", "unless", "defer"];

/// A `{{ capture.name }}` reference, found by [`capture_references`].
pub(super) struct CaptureReference {
    /// The expression inside `{{ }}`, for locating the call.
    pub(super) expr: String,
    /// Logical path of the node it is in.
    pub(super) at: String,
    pub(super) message: String,
}

/// Capture names a step sets.
#[derive(Default, Clone)]
struct Captures {
    names: HashSet<String>,
    /// A script assigns captures under names computed at run time.
    any: bool,
}

impl Captures {
    fn sets(&self, name: &str) -> bool {
        self.any || self.names.contains(name)
    }

    fn extend(&mut self, other: &Captures) {
        self.names.extend(other.names.iter().cloned());
        self.any |= other.any;
    }
}

/// Every `{{ capture.x }}` in a step for which no step it can see sets
/// `x` (`root` is the file with includes expanded). Setup captures are
/// visible to every test, the flat steps and teardown; each test or the
/// flat steps add their own, in order, and a test's teardown sees its
/// test's. `after_each` runs after every test, so it sees what any of
/// them sets; a `defer:` sees what its step does. A step sees its own
/// captures, as assertions run after they are taken.
pub(super) fn undefined_captures(root: &serde_yaml::Value) -> Vec<CaptureReference> {
    let Some(map) = root.as_mapping() else {
        return Vec::new();
    };
    let lists = step_lists(map);
    let setters = capture_setters(&lists);
    let mut found = Vec::new();

    let setup = lists
        .iter()
        .find(|(at, _)| at == "root.setup")
        .map(|(_, steps)| {
            check_list(
                "root.setup",
                steps,
                &Captures::default(),
                &setters,
                &mut found,
            )
        })
        .unwrap_or_default();
    // A test's steps hand their captures to the test's teardown, which
    // follows them in `lists`.
    let mut test_captures: HashMap<&str, Captures> = HashMap::new();
    // `after_each` follows every test: it is checked last, against all.
    let mut any_test = setup.clone();
    for (at, steps) in &lists {
        if at == "root.setup" || at == "root.after_each" {
            continue;
        }
        let inherited = match at
            .strip_suffix(".teardown")
            .and_then(|test| test_captures.get(test))
        {
            Some(captures) if at.starts_with("root.tests.") => captures.clone(),
            _ => setup.clone(),
        };
        let visible = check_list(at, steps, &inherited, &setters, &mut found);
        if at != "root.teardown" {
            any_test.extend(&visible);
        }
        if let Some(test) = at
            .strip_suffix(".steps")
            .filter(|_| at.starts_with("root.tests."))
        {
            test_captures.insert(test, visible);
        }
    }
    if let Some((at, steps)) = lists.iter().find(|(at, _)| at == "root.after_each") {
        check_list(at, steps, &any_test, &setters, &mut found);
    }
    found
}

/// The step lists of the file, by logical path.
fn step_lists(root: &serde_yaml::Mapping) -> Vec<(String, &[serde_yaml::Value])> {
    let mut lists = Vec::new();
    for section in STEP_CONTAINER_KEYS {
        if let Some(steps) = mapping_value(root, section).and_then(|s| s.as_sequence()) {
            lists.push((format!("root.{section}"), steps.as_slice()));
        }
    }
    for (name, group) in mapping_value(root, "tests")
        .and_then(|t| t.as_mapping())
        .into_iter()
        .flatten()
    {
        for key in TEST_STEP_KEYS {
            let steps = group
                .as_mapping()
                .and_then(|g| mapping_value(g, key))
                .and_then(|s| s.as_sequence());
            if let (Some(name), Some(steps)) = (name.as_str(), steps) {
                lists.push((format!("root.tests.{name}.{key}"), steps.as_slice()));
            }
        }
    }
    lists
}

/// For each capture name, the first step (path and name) that sets it.
fn capture_setters(lists: &[(String, &[serde_yaml::Value])]) -> HashMap<String, (String, String)> {
    let mut setters = HashMap::new();
    for (list, steps) in lists {
        for (index, step) in steps.iter().enumerate() {
            let step_name = step
                .as_mapping()
                .and_then(|m| mapping_value(m, "name"))
                .and_then(|n| n.as_str())
                .unwrap_or("?");
            for name in step_captures(step).names {
                setters
                    .entry(name)
                    .or_insert_with(|| (format!("{list}[{index}]"), step_name.to_string()));
            }
        }
    }
    setters
}

fn check_list(
    list: &str,
    steps: &[serde_yaml::Value],
    inherited: &Captures,
    setters: &HashMap<String, (String, String)>,
    found: &mut Vec<CaptureReference>,
) -> Captures {
    let mut visible = inherited.clone();
    for (index, step) in steps.iter().enumerate() {
        let at = format!("{list}[{index}]");
        visible.extend(&step_captures(step));
        let mut references = Vec::new();
        if let Some(deferred) = step
            .as_mapping()
            .and_then(|step| mapping_value(step, "defer"))
            .and_then(|steps| steps.as_sequence())
        {
            check_list(&format!("{at}.defer"), deferred, &visible, setters, found);
        }
        visit_step_templates(step, &at, SKIPPED_KEYS, &mut |expr, node| {
            // The name precedes any `| transform`.
            let name = expr
                .strip_prefix("capture.")
                .map(|rest| rest.split('|').next().unwrap_or("").trim());
            if let Some(name) = name.filter(|n| !n.is_empty()) {
                references.push((expr.to_string(), name.to_string(), node.to_string()));
            }
        });
        for (expr, name, node) in references {
            if visible.sets(&name) {
                continue;
            }
            let message = match setters.get(&name) {
                Some((setter_at, setter)) if setter_at.starts_with(&format!("{list}[")) => format!(
                    "`{{{{ {expr} }}}}` is used before step '{setter}' ({setter_at}) captures `{name}`"
                ),
                Some((setter_at, setter)) => format!(
                    "`{{{{ {expr} }}}}` uses `{name}`, which step '{setter}' ({setter_at}) captures, but this step cannot see it: each test, the flat steps and the file's teardown see only the setup captures and their own (a test's teardown also sees its test's)"
                ),
                None => format!("`{{{{ {expr} }}}}` uses `{name}`, which no step captures"),
            };
            found.push(CaptureReference {
                expr,
                at: node,
                message,
            });
        }
    }
    visible
}

/// Names a step sets: its `capture:` keys, its command's, and those its
/// script assigns.
fn step_captures(step: &serde_yaml::Value) -> Captures {
    let mut captures = Captures::default();
    let Some(map) = step.as_mapping() else {
        return captures;
    };
    let command_captures = mapping_value(map, "command")
        .and_then(|c| c.as_mapping())
        .and_then(|c| mapping_value(c, "capture"));
    for block in [mapping_value(map, "capture"), command_captures]
        .into_iter()
        .flatten()
    {
        for key in block.as_mapping().into_iter().flatten().map(|(k, _)| k) {
            if let Some(name) = key.as_str() {
                captures.names.insert(name.to_string());
            }
        }
    }
    if let Some(script) = mapping_value(map, "script").and_then(|s| s.as_str()) {
        let assigned = script_captures(script);
        captures.names.extend(assigned.names);
        captures.any |= assigned.any;
    }
    captures
}

/// Names a Lua script assigns with `captures.name = ...` or
/// `captures["name"] = ...`. Any other write to `captures` (a computed
/// key, a new table) makes every name possible.
fn script_captures(script: &str) -> Captures {
    static NAMED: OnceLock<regex::Regex> = OnceLock::new();
    static ANY_WRITE: OnceLock<regex::Regex> = OnceLock::new();
    let named = NAMED.get_or_init(|| {
        regex::Regex::new(
            r#"\bcaptures\s*(?:\.\s*([A-Za-z_][A-Za-z0-9_]*)|\[\s*["']([^"']+)["']\s*\])\s*=[^=]"#,
        )
        .expect("valid capture assignment regex")
    });
    let any_write = ANY_WRITE.get_or_init(|| {
        regex::Regex::new(r"\bcaptures\s*(?:\[[^\]]*\]|\.\s*[A-Za-z_][A-Za-z0-9_]*)?\s*=[^=]")
            .expect("valid capture write regex")
    });
    let mut captures = Captures::default();
    for caps in named.captures_iter(script) {
        if let Some(name) = caps.get(1).or_else(|| caps.get(2)) {
            captures.names.insert(name.as_str().to_string());
        }
    }
    captures.any = any_write.find_iter(script).count() > named.find_iter(script).count();
    captures
}

/// JSONPath and regex syntax in assertions and captures. Templated
/// expressions are skipped: they are only known at run time.
/// `base_dir` is the test file's directory, which a `schema_file` is
/// read relative to.
pub(super) fn pattern_issues(tf: &TestFile, base_dir: &Path) -> Vec<super::Issue> {
    let mut issues = Issues::default();
    let spec = check_openapi_document(tf, base_dir, &mut issues);
    for (at, step) in steps_with_paths(tf) {
        check_step_patterns(step, &at, base_dir, &mut issues);
        if let Ok(spec) = &spec {
            check_openapi_requests(step, &at, spec.as_deref(), &mut issues);
        }
        if let Some(bench) = &step.bench {
            check_bench_data(bench, &format!("{at}.bench"), base_dir, &mut issues);
        }
    }
    if let Some(bench) = tf.defaults.as_ref().and_then(|d| d.bench.as_ref()) {
        check_bench_data(bench, "root.defaults.bench", base_dir, &mut issues);
    }
    issues.found
}

/// The OpenAPI document of the file, if it has one. One that cannot be
/// used is reported, and what steps ask of it is then not checked.
fn check_openapi_document(
    tf: &TestFile,
    base_dir: &Path,
    issues: &mut Issues,
) -> Result<Option<Arc<Spec>>, ()> {
    let spec = document_path(tf.openapi.as_deref(), base_dir)
        .map(|path| Spec::load(&path))
        .transpose();
    let by_default = tf.defaults.as_ref().and_then(|d| d.openapi);
    match spec {
        Ok(spec) => {
            let asked = by_default.map(OpenApiAssertion::Check);
            if let Some(problem) = request_problem(asked.as_ref(), spec.as_deref()) {
                let at = "root.defaults.openapi";
                issues.push(at, format!("{at} {problem}"));
            }
            Ok(spec)
        }
        Err(error) => {
            issues.push("root.openapi", error.to_string());
            Err(())
        }
    }
}

fn check_openapi_requests(step: &Step, at: &str, spec: Option<&Spec>, issues: &mut Issues) {
    let own = step.assertions.iter().map(|a| ("assert".to_string(), a));
    let polled = step.poll.iter().flat_map(|poll| poll.conditions());
    let polled = polled.map(|(key, condition)| (format!("poll.{key}"), condition));
    for (block, assertion) in own.chain(polled) {
        if let Some(problem) = request_problem(assertion.openapi.as_ref(), spec) {
            let at = format!("{at}.{block}.openapi");
            issues.push(&at, format!("{at} {problem}"));
        }
    }
}

/// The data file of a `bench:` block loads and has rows.
fn check_bench_data(
    bench: &crate::model::BenchSettings,
    at: &str,
    base_dir: &Path,
    issues: &mut Issues,
) {
    if let Some(data) = &bench.data {
        if let Err(problem) = crate::bench::data::DataSet::load(data, base_dir) {
            issues.push(format!("{at}.data.file"), problem.to_string());
        }
    }
}

fn check_step_patterns(step: &Step, at: &str, base_dir: &Path, issues: &mut Issues) {
    if let Some(assertions) = &step.assertions {
        check_assertion_patterns(assertions, &format!("{at}.assert"), base_dir, issues);
    }
    if let Some(poll) = &step.poll {
        for (key, condition) in poll.conditions() {
            check_assertion_patterns(condition, &format!("{at}.poll.{key}"), base_dir, issues);
        }
    }
    for (name, spec) in &step.capture {
        let capture_at = format!("{at}.capture.{name}");
        match spec {
            CaptureSpec::JsonPath(path) => check_jsonpath(path, &capture_at, issues),
            CaptureSpec::Extended(ext) => {
                if let Some(path) = &ext.jsonpath {
                    check_jsonpath(path, &format!("{capture_at}.jsonpath"), issues);
                }
                if let Some(pattern) = &ext.regex {
                    check_regex(pattern, &format!("{capture_at}.regex"), issues);
                }
            }
        }
    }
    if let Some(command) = &step.command {
        for (name, spec) in &command.capture {
            if let Some(pattern) = &spec.stdout_regex {
                check_regex(
                    pattern,
                    &format!("{at}.command.capture.{name}.stdout_regex"),
                    issues,
                );
            }
        }
    }
}

/// The specs an assertion would fail on whatever the response.
fn check_assertion_specs(assertion: &Assertion, at: &str, issues: &mut Issues) {
    use crate::assert::{certificate, duration};

    let certificate = assertion.certificate.as_ref();
    let expires_in = certificate.and_then(|c| c.expires_in.as_ref());
    for (key, spec, problem) in [
        (
            "duration",
            assertion.duration.as_ref(),
            duration::spec_problem as fn(&str) -> Option<String>,
        ),
        ("ttfb", assertion.ttfb.as_ref(), duration::spec_problem),
        (
            "certificate.expires_in",
            expires_in,
            certificate::expires_in_problem,
        ),
    ] {
        let Some(spec) = spec.filter(|spec| !spec.contains("{{")) else {
            continue;
        };
        if let Some(problem) = problem(spec) {
            issues.push(
                format!("{at}.{key}"),
                format!("invalid {key} '{spec}': {problem}"),
            );
        }
    }
    for (key, spec) in [
        ("subject", certificate.and_then(|c| c.subject.as_ref())),
        ("issuer", certificate.and_then(|c| c.issuer.as_ref())),
    ] {
        if let Some(pattern) = spec.and_then(|spec| spec.strip_prefix("matches ")) {
            check_regex(
                pattern.trim_matches('"'),
                &format!("{at}.certificate.{key}"),
                issues,
            );
        }
    }
}

fn check_assertion_patterns(assertion: &Assertion, at: &str, base_dir: &Path, issues: &mut Issues) {
    check_assertion_specs(assertion, at, issues);
    for (path, expected) in assertion.body.iter().flatten() {
        let path_at = format!("{at}.body.{path}");
        check_jsonpath(path, &path_at, issues);
        let operators = expected.as_mapping();
        let pattern = operators
            .and_then(|m| mapping_value(m, "matches"))
            .and_then(|p| p.as_str());
        if let Some(pattern) = pattern {
            check_regex(pattern, &format!("{path_at}.matches"), issues);
        }
        if let Some(schema) = operators.and_then(|m| mapping_value(m, "schema")) {
            check_schema(schema, "the schema", &format!("{path_at}.schema"), issues);
        }
        let schema_file = operators
            .and_then(|m| mapping_value(m, "schema_file"))
            .and_then(|p| p.as_str());
        if let Some(file) = schema_file {
            check_schema_file(file, base_dir, &format!("{path_at}.schema_file"), issues);
        }
    }
    for (header, expected) in assertion.headers.iter().flatten() {
        if let Some(pattern) = expected
            .spec()
            .and_then(|spec| spec.strip_prefix("matches "))
        {
            check_regex(
                pattern.trim_matches('"'),
                &format!("{at}.headers.{header}"),
                issues,
            );
        }
    }
}

fn check_jsonpath(path: &str, at: &str, issues: &mut Issues) {
    if path.contains("{{") {
        return;
    }
    if let Err(e) = serde_json_path::JsonPath::parse(path) {
        issues.push(at, format!("invalid JSONPath '{path}': {e}"));
    }
}

fn check_regex(pattern: &str, at: &str, issues: &mut Issues) {
    if pattern.contains("{{") {
        return;
    }
    if let Err(e) = crate::regex_cache::get(pattern) {
        issues.push(at, format!("invalid regex '{pattern}': {e}"));
    }
}

/// A `schema_file` must be readable, JSON or YAML, and a valid schema.
/// It is read as written: templates are not resolved in its path.
fn check_schema_file(file: &str, base_dir: &Path, at: &str, issues: &mut Issues) {
    if file.contains("{{") {
        issues.push(
            at,
            format!("schema_file '{file}' is a template; it must be a plain path, relative to the test file"),
        );
        return;
    }
    let full_path = base_dir.join(file);
    let text = match std::fs::read_to_string(&full_path) {
        Ok(text) => text,
        Err(e) => {
            issues.push(at, format!("schema_file '{file}' cannot be read: {e}"));
            return;
        }
    };
    match serde_yaml::from_str::<serde_yaml::Value>(&text) {
        Ok(schema) => check_schema(&schema, &format!("schema_file '{file}'"), at, issues),
        Err(e) => issues.push(at, format!("schema_file '{file}' is not JSON or YAML: {e}")),
    }
}

fn check_schema(schema: &serde_yaml::Value, what: &str, at: &str, issues: &mut Issues) {
    let schema = match serde_json::to_value(schema) {
        Ok(schema) => schema,
        Err(e) => {
            issues.push(at, format!("{what} is not a JSON Schema: {e}"));
            return;
        }
    };
    if let Err(e) = jsonschema::validator_for(&schema) {
        issues.push(at, format!("{what} is not a valid JSON Schema: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use crate::parser::{static_problems, Problem};
    use std::path::Path;

    #[test]
    fn specs_no_response_can_satisfy_are_reported_at_their_key() {
        let source = r#"
name: f
steps:
  - name: s
    request: { method: GET, url: https://x }
    assert:
      duration: 500ms
      ttfb: "< soon"
      certificate:
        expires_in: ">= 30"
        subject: 'matches "("'
        issuer: 'matches "ok"'
  - name: templated
    request: { method: GET, url: https://x }
    assert:
      ttfb: "< {{ env.budget }}"
      certificate: { expires_in: "{{ env.left }}" }
"#;
        let problems = static_problems(source, Path::new("t.tarn.yaml"));
        let found: Vec<(usize, &str)> = problems
            .iter()
            .map(|p| (p.position.unwrap().0, p.message.as_str()))
            .collect();
        assert_eq!(found.len(), 4, "{found:?}");
        for ((line, message), (expected_line, expected)) in found.iter().zip([
            (7, "invalid duration '500ms': Must start with"),
            (8, "invalid ttfb '< soon': "),
            (10, "invalid certificate.expires_in '>= 30': "),
            (11, "invalid regex '(': "),
        ]) {
            assert_eq!(*line, expected_line, "{message}");
            assert!(message.starts_with(expected), "{message}");
        }
    }

    fn problems(yaml: &str) -> Vec<Problem> {
        static_problems(yaml, Path::new("test.tarn.yaml"))
    }

    /// `(line, column, message)` of each problem, in source order.
    fn located(yaml: &str) -> Vec<(usize, usize, String)> {
        let mut found: Vec<_> = problems(yaml)
            .into_iter()
            .map(|p| {
                let (line, column) = p.position.expect("located");
                (line, column, p.message)
            })
            .collect();
        found.sort();
        found
    }

    #[test]
    fn a_capture_used_before_the_step_that_sets_it_is_reported_at_the_use() {
        let yaml = "\
name: order
steps:
  - name: use
    request:
      method: GET
      url: \"http://x/{{ capture.id }}\"
  - name: set
    request: { method: POST, url: http://x }
    capture:
      id: $.id
";
        let found = located(yaml);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].0, found[0].1), (6, 22));
        assert_eq!(
            found[0].2,
            "`{{ capture.id }}` is used before step 'set' (root.steps[1]) captures `id`"
        );
    }

    #[test]
    fn a_bad_pattern_in_a_parameterized_test_is_reported_once_at_the_test() {
        let yaml = "\
name: cases
tests:
  t:
    cases: [{ a: 1 }, { a: 2 }, { a: 3 }]
    steps:
      - name: s
        request: { method: GET, url: \"http://x/{{ params.a }}\" }
        assert:
          body:
            \"$.[\": { eq: 1 }
";
        let found = located(yaml);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!((found[0].0, found[0].1), (10, 13));
        assert!(found[0].2.contains("invalid JSONPath"), "{found:?}");
    }

    #[test]
    fn schemas_are_checked_inline_and_in_their_files() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::create_dir(dir.path().join("schemas")).unwrap();
        std::fs::write(dir.path().join("schemas/ok.json"), r#"{"type": "object"}"#).unwrap();
        std::fs::write(dir.path().join("schemas/ok.yaml"), "type: object\n").unwrap();
        std::fs::write(dir.path().join("schemas/bad.yaml"), "type: 12\n").unwrap();
        std::fs::write(dir.path().join("schemas/broken.json"), "{ type: [").unwrap();
        let yaml = "\
name: schemas
steps:
  - name: s
    request: { method: GET, url: http://x }
    assert:
      body:
        \"$.a\": { schema: { type: object } }
        \"$.b\": { schema: { type: 12 } }
        \"$.c\": { schema_file: ./schemas/ok.json }
        \"$.d\": { schema_file: schemas/ok.yaml }
        \"$.e\": { schema_file: ./schemas/bad.yaml }
        \"$.f\": { schema_file: ./schemas/missing.json }
        \"$.g\": { schema_file: ./schemas/broken.json }
        \"$.h\": { schema_file: \"{{ env.dir }}/ok.json\" }
";
        let mut found: Vec<(usize, String)> =
            static_problems(yaml, &dir.path().join("t.tarn.yaml"))
                .into_iter()
                .map(|p| (p.position.expect("located").0, p.message))
                .collect();
        found.sort();
        let lines: Vec<usize> = found.iter().map(|(line, _)| *line).collect();
        assert_eq!(lines, [8, 11, 12, 13, 14], "{found:?}");
        assert!(
            found[0]
                .1
                .starts_with("the schema is not a valid JSON Schema:"),
            "{found:?}"
        );
        assert!(
            found[1]
                .1
                .starts_with("schema_file './schemas/bad.yaml' is not a valid JSON Schema:"),
            "{found:?}"
        );
        assert!(
            found[2]
                .1
                .starts_with("schema_file './schemas/missing.json' cannot be read:"),
            "{found:?}"
        );
        assert!(
            found[3]
                .1
                .starts_with("schema_file './schemas/broken.json' is not JSON or YAML:"),
            "{found:?}"
        );
        assert_eq!(
            found[4].1,
            "schema_file '{{ env.dir }}/ok.json' is a template; it must be a plain path, relative to the test file"
        );
    }

    #[test]
    fn a_capture_no_step_sets_is_reported() {
        let found = located("name: t\nsteps:\n  - name: a\n    request: { method: GET, url: \"http://x/{{ capture.tokn | upper }}\" }\n");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            found[0].2,
            "`{{ capture.tokn | upper }}` uses `tokn`, which no step captures"
        );
    }

    #[test]
    fn captures_follow_the_runner_scopes() {
        let yaml = "\
name: scopes
setup:
  - name: login
    request: { method: POST, url: http://x }
    capture: { token: $.token }
tests:
  first:
    steps:
      - name: create
        request: { method: POST, url: \"http://x?t={{ capture.token }}\" }
        capture: { id: $.id }
        assert:
          body:
            \"$.id\": \"{{ capture.id }}\"
  second:
    steps:
      - name: read
        request: { method: GET, url: \"http://x/{{ capture.id }}\" }
teardown:
  - name: cleanup
    request: { method: DELETE, url: \"http://x/{{ capture.id }}?t={{ capture.token }}\" }
";
        let found = located(yaml);
        // Setup's token is visible everywhere and a step sees its own
        // capture; `id` from test `first` is visible neither to test
        // `second` nor to teardown.
        let lines: Vec<usize> = found.iter().map(|f| f.0).collect();
        assert_eq!(lines, vec![18, 21], "{found:?}");
        for (_, _, message) in &found {
            assert!(
                message.contains("which step 'create' (root.tests.first.steps[0]) captures, but this step cannot see it"),
                "{message}"
            );
        }
    }

    #[test]
    fn a_test_teardown_sees_its_test_captures_and_no_other() {
        let yaml = "\
name: cleanup
tests:
  first:
    steps:
      - name: create
        request: { method: POST, url: http://x }
        capture: { id: $.id }
    teardown:
      - name: delete
        request: { method: DELETE, url: \"http://x/{{ capture.id }}\" }
        capture: { gone: $.ok }
      - name: check
        request: { method: GET, url: \"http://x/{{ capture.id }}?g={{ capture.gone }}\" }
  second:
    steps:
      - name: other
        request: { method: GET, url: http://x }
    teardown:
      - name: wrong test
        request: { method: DELETE, url: \"http://x/{{ capture.id }}\" }
      - name: too early
        request: { method: DELETE, url: \"http://x/{{ capture.later }}\" }
      - name: sets later
        request: { method: GET, url: http://x }
        capture: { later: $.x }
";
        let found = located(yaml);
        let lines: Vec<usize> = found.iter().map(|f| f.0).collect();
        assert_eq!(lines, vec![20, 22], "{found:?}");
        assert!(
            found[0]
                .2
                .contains("(root.tests.first.steps[0]) captures, but this step cannot see it"),
            "{}",
            found[0].2
        );
        assert!(
            found[1]
                .2
                .contains("is used before step 'sets later' (root.tests.second.teardown[2])"),
            "{}",
            found[1].2
        );
    }

    #[test]
    fn script_assignments_and_conditions_count_as_known() {
        let yaml = "\
name: scripts
steps:
  - name: a
    request: { method: GET, url: http://x }
    script: |
      captures.user_id = response.body.id
      captures[\"org\"] = response.body.org
      assert(captures.user_id == 1)
  - name: b
    if: \"{{ capture.maybe }}\"
    request: { method: GET, url: \"http://x/{{ capture.user_id }}/{{ capture.org }}\" }
";
        assert!(problems(yaml).is_empty(), "{:?}", problems(yaml));
    }

    #[test]
    fn a_script_writing_computed_names_silences_later_reports() {
        let yaml = "\
name: dynamic
steps:
  - name: a
    request: { method: GET, url: http://x }
    script: |
      for k, v in pairs(response.body) do captures[k] = v end
  - name: b
    request: { method: GET, url: \"http://x/{{ capture.anything }}\" }
";
        assert!(problems(yaml).is_empty(), "{:?}", problems(yaml));
    }

    #[test]
    fn command_captures_are_known() {
        let yaml = "\
name: cmd
steps:
  - name: seed
    command:
      run: echo id=7
      capture:
        seeded: { stdout_regex: \"id=(\\\\d+)\" }
  - name: use
    request: { method: GET, url: \"http://x/{{ capture.seeded }}\" }
";
        assert!(problems(yaml).is_empty(), "{:?}", problems(yaml));
    }

    #[test]
    fn invalid_jsonpaths_and_regexes_are_reported_at_their_node() {
        let yaml = "\
name: patterns
steps:
  - name: a
    request: { method: GET, url: http://x }
    capture:
      short: $.a-b
      long: { jsonpath: \"$[\", regex: \"(\" }
    assert:
      headers:
        content-type: \"matches [\"
      body:
        \"$.x-y\": { matches: \"*\" }
        \"$.items[?(@.id == '{{ capture.short }}')]\": { exists: true }
  - name: c
    command:
      run: echo
      capture:
        v: { stdout_regex: \"(\" }
";
        let found = located(yaml);
        let summary: Vec<(usize, usize)> = found.iter().map(|f| (f.0, f.1)).collect();
        assert_eq!(
            summary,
            vec![
                (6, 7),
                (7, 15),
                (7, 31),
                (10, 9),
                (12, 9),
                (12, 20),
                (18, 14)
            ],
            "{found:?}"
        );
        let expected = [
            "invalid JSONPath '$.a-b'",
            "invalid JSONPath '$['",
            "invalid regex '('",
            "invalid regex '['",
            "invalid JSONPath '$.x-y'",
            "invalid regex '*'",
            "invalid regex '('",
        ];
        for ((_, _, message), start) in found.iter().zip(expected) {
            assert!(message.starts_with(start), "{message}");
        }
    }
}
