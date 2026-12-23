//! Parameterized tests: a named test with `cases:` (a list of parameter
//! rows, or a CSV or JSON file of them) or `matrix:` (lists whose every
//! combination is a row) becomes one test per row. `{{ params.NAME }}` in
//! the test is replaced with the row's value before the file is
//! deserialized, as for the `with:` of an `include:`: a template that is
//! the whole string takes the value with its type, one inside a longer
//! string its text. `{{ params.NAME | to_int }}` applies the transforms
//! of captures first, which gives the text of a CSV file a type.

use super::{mapping_value, yaml_key_as_string, Issue, Issues};
use crate::capture;
use crate::interpolation::split_pipeline;
use serde_yaml::{Mapping, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Keys of a test group that define its parameter rows.
pub(super) const CASE_KEYS: [&str; 2] = ["cases", "matrix"];

/// Keys of `cases:` when it names a file.
pub(super) const CASES_FILE_FIELDS: &[(&str, &str)] = &[("file", "file")];

/// One test a parameterized test expanded into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Expanded {
    /// The case's own name: `BASE [k=v, …]`.
    pub name: String,
    /// The name of the test it was written as.
    pub base: String,
}

/// Replace every parameterized test under `root.tests` with its cases.
/// Returns what each case was expanded from, or every problem found;
/// `root` is left unchanged on error. A file of cases is read relative
/// to `base_dir`, the directory of the test file.
pub(super) fn expand(root: &mut Value, base_dir: &Path) -> Result<Vec<Expanded>, Vec<Issue>> {
    let Some(tests) = root
        .as_mapping()
        .and_then(|root| mapping_value(root, "tests"))
        .and_then(Value::as_mapping)
    else {
        return Ok(Vec::new());
    };
    if !tests.values().any(is_parameterized) {
        return Ok(Vec::new());
    }

    let mut issues = Issues::default();
    let mut expanded_tests = Mapping::new();
    let mut expanded = Vec::new();
    let written: BTreeSet<&str> = tests.keys().filter_map(yaml_key_as_string).collect();
    for (key, group) in tests {
        let Some(base) = yaml_key_as_string(key).filter(|_| is_parameterized(group)) else {
            expanded_tests.insert(key.clone(), group.clone());
            continue;
        };
        let Some(rows) = rows(group, base, base_dir, &mut issues) else {
            continue;
        };
        let mut body = group.as_mapping().cloned().unwrap_or_default();
        for case_key in CASE_KEYS {
            body.remove(case_key);
        }
        let body = Value::Mapping(body);
        check_rows_set_every_param(&body, &rows, base, &mut issues);
        for row in &rows {
            let name = case_name(base, &row.params);
            if written.contains(name.as_str()) || expanded.iter().any(|e: &Expanded| e.name == name)
            {
                issues.push(
                    row.at.clone(),
                    format!(
                        "{} of test '{base}' is named `{name}`, like another test; give the cases different values",
                        row.label
                    ),
                );
                continue;
            }
            let mut case = body.clone();
            if let Err(problem) = substitute(&mut case, &row.params) {
                issues.push(
                    row.at.clone(),
                    format!("{} of test '{base}': {problem}", row.label),
                );
            }
            expanded_tests.insert(Value::String(name.clone()), case);
            expanded.push(Expanded {
                name,
                base: base.to_string(),
            });
        }
    }
    if !issues.found.is_empty() {
        return Err(issues.found);
    }
    if let Some(root) = root.as_mapping_mut() {
        root.insert(
            Value::String("tests".into()),
            Value::Mapping(expanded_tests),
        );
    }
    Ok(expanded)
}

/// The files the `cases:` of the tests under `root.tests` name, relative
/// to the test file.
pub(super) fn files(root: &Value) -> Vec<PathBuf> {
    let tests = root
        .as_mapping()
        .and_then(|root| mapping_value(root, "tests"))
        .and_then(Value::as_mapping);
    tests
        .into_iter()
        .flat_map(Mapping::values)
        .filter_map(|group| {
            let cases = mapping_value(group.as_mapping()?, "cases")?.as_mapping()?;
            mapping_value(cases, "file")?.as_str().map(PathBuf::from)
        })
        .collect()
}

/// One set of parameter values of a parameterized test.
struct Row {
    params: Mapping,
    /// Logical path problems about the row are located at.
    at: String,
    /// How messages name it: `case 2`, `row 2 of users.csv`, `a matrix
    /// combination`.
    label: String,
}

fn is_parameterized(group: &Value) -> bool {
    group
        .as_mapping()
        .is_some_and(|g| CASE_KEYS.iter().any(|key| mapping_value(g, key).is_some()))
}

/// The rows of the parameterized test `test`, or `None` when they are
/// not well formed (the problems are in `issues`).
fn rows(group: &Value, test: &str, base_dir: &Path, issues: &mut Issues) -> Option<Vec<Row>> {
    let group = group.as_mapping()?;
    let context = format!("root.tests.{test}");
    let found = issues.found.len();
    let rows = match (
        mapping_value(group, "cases"),
        mapping_value(group, "matrix"),
    ) {
        (Some(_), Some(_)) => {
            issues.push(
                format!("{context}.matrix"),
                format!("test '{test}' has both `cases` and `matrix`; use one of them"),
            );
            return None;
        }
        (Some(cases), None) if cases.is_mapping() => {
            file_rows(cases, test, &format!("{context}.cases"), base_dir, issues)
        }
        (Some(cases), None) => case_rows(cases, test, &format!("{context}.cases"), issues),
        (None, Some(matrix)) => matrix_rows(matrix, test, &format!("{context}.matrix"), issues),
        (None, None) => return None,
    };
    (issues.found.len() == found).then_some(rows)
}

fn case_rows(cases: &Value, test: &str, context: &str, issues: &mut Issues) -> Vec<Row> {
    let Some(cases) = issues.sequence(cases, context) else {
        return Vec::new();
    };
    if cases.is_empty() {
        issues.push(
            context,
            format!("`cases` of test '{test}' needs at least one case"),
        );
    }
    let mut rows = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let at = format!("{context}[{index}]");
        let label = format!("case {}", index + 1);
        let Some(params) = issues.mapping(case, &at) else {
            continue;
        };
        if params.is_empty() {
            issues.push(
                at.clone(),
                format!("{label} of test '{test}' sets no parameter"),
            );
        }
        check_param_names(params, test, &at, issues);
        rows.push(Row {
            params: params.clone(),
            at,
            label,
        });
    }
    rows
}

/// The rows of `cases: { file: PATH }`.
fn file_rows(
    cases: &Value,
    test: &str,
    context: &str,
    base_dir: &Path,
    issues: &mut Issues,
) -> Vec<Row> {
    let Some(cases) = issues.known_mapping(cases, CASES_FILE_FIELDS, context) else {
        return Vec::new();
    };
    let at = format!("{context}.file");
    let Some(file) = mapping_value(cases, "file").and_then(Value::as_str) else {
        issues.push(
            at,
            format!("`cases` of test '{test}' must be a list of cases or name a `file` of them, such as {{ file: cases.csv }}"),
        );
        return Vec::new();
    };
    if file.contains("{{") {
        issues.push(
            at,
            format!("the cases file '{file}' of test '{test}' is a template; it must be a plain path, relative to the test file"),
        );
        return Vec::new();
    }
    let rows = match crate::data_file::load(&base_dir.join(file)) {
        Ok(rows) => rows,
        Err(problem) => {
            issues.push(
                at,
                format!("the cases file '{file}' of test '{test}': {problem}"),
            );
            return Vec::new();
        }
    };
    let mut found = Vec::new();
    for (index, row) in rows.into_iter().enumerate() {
        let label = format!("row {} of {file}", index + 1);
        let params: Mapping = row
            .into_iter()
            .map(|(column, value)| (Value::String(column), yaml_value(value)))
            .collect();
        if params.is_empty() {
            issues.push(
                at.clone(),
                format!("{label} of test '{test}' sets no parameter"),
            );
        }
        // Every row of a CSV file has the same columns.
        if index == 0
            || found
                .last()
                .is_some_and(|last: &Row| !last.params.keys().eq(params.keys()))
        {
            check_param_names(&params, test, &at, issues);
        }
        found.push(Row {
            params,
            at: at.clone(),
            label,
        });
    }
    found
}

fn yaml_value(value: serde_json::Value) -> Value {
    serde_yaml::to_value(value).unwrap_or(Value::Null)
}

/// Every combination of the matrix's values, the first key varying
/// slowest.
fn matrix_rows(matrix: &Value, test: &str, context: &str, issues: &mut Issues) -> Vec<Row> {
    let Some(matrix) = issues.mapping(matrix, context) else {
        return Vec::new();
    };
    if matrix.is_empty() {
        issues.push(
            context,
            format!("`matrix` of test '{test}' needs at least one parameter"),
        );
    }
    check_param_names(matrix, test, context, issues);
    let mut combinations = vec![Mapping::new()];
    for (key, values) in matrix {
        let name = yaml_key_as_string(key).unwrap_or("?");
        let at = format!("{context}.{name}");
        let Some(values) = issues.sequence(values, &at) else {
            continue;
        };
        if values.is_empty() {
            issues.push(
                at.clone(),
                format!("`matrix.{name}` of test '{test}' needs at least one value"),
            );
        }
        combinations = combinations
            .into_iter()
            .flat_map(|row| {
                values.iter().map(move |value| {
                    let mut row = row.clone();
                    row.insert(key.clone(), value.clone());
                    row
                })
            })
            .collect();
    }
    combinations
        .into_iter()
        .map(|params| Row {
            params,
            at: context.to_string(),
            label: "a matrix combination".to_string(),
        })
        .collect()
}

/// A parameter is referenced as `{{ params.NAME }}`, so its name must be
/// a plain identifier.
fn check_param_names(params: &Mapping, test: &str, at: &str, issues: &mut Issues) {
    for key in params.keys() {
        match yaml_key_as_string(key) {
            Some(name) if is_param_name(name) => {}
            Some(name) => issues.push(
                format!("{at}.{name}"),
                format!("parameter `{name}` of test '{test}': a name may use only letters, digits and `_`"),
            ),
            None => issues.push(at, format!("parameter names of test '{test}' must be strings")),
        }
    }
}

fn is_param_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Each `{{ params.NAME }}` the test uses must be set by every row, or
/// the case would run with the template text in its request.
fn check_rows_set_every_param(body: &Value, rows: &[Row], test: &str, issues: &mut Issues) {
    let mut used = BTreeSet::new();
    collect_param_refs(body, &mut used);
    for row in rows {
        let missing = used.iter().find(|name| {
            !row.params
                .keys()
                .any(|key| yaml_key_as_string(key) == Some(name.as_str()))
        });
        if let Some(name) = missing {
            issues.push(
                row.at.clone(),
                format!(
                    "{} of test '{test}' does not set `{name}`, which the test uses as `{{{{ params.{name} }}}}`",
                    row.label
                ),
            );
        }
    }
}

/// A `{{ params.NAME }}` or `{{ params.NAME | transform | ... }}`.
struct ParamRef {
    /// Its bytes in the text.
    range: std::ops::Range<usize>,
    name: String,
    transforms: Vec<String>,
}

/// Each parameter reference in `text`.
fn param_refs(text: &str) -> Vec<ParamRef> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(open) = text[from..].find("{{").map(|i| from + i) {
        let Some(close) = text[open + 2..].find("}}").map(|i| open + 2 + i) else {
            break;
        };
        let mut stages = split_pipeline(&text[open + 2..close]).into_iter();
        let source = stages.next().unwrap_or_default();
        if let Some(name) = source.strip_prefix("params.").filter(|n| is_param_name(n)) {
            found.push(ParamRef {
                range: open..close + 2,
                name: name.to_string(),
                transforms: stages.collect(),
            });
        }
        from = close + 2;
    }
    found
}

/// Names `NAME` of every `{{ params.NAME }}` in the strings of `value`.
fn collect_param_refs(value: &Value, used: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => {
            used.extend(param_refs(text).into_iter().map(|found| found.name));
        }
        Value::Sequence(items) => items.iter().for_each(|item| collect_param_refs(item, used)),
        Value::Mapping(map) => map.values().for_each(|item| collect_param_refs(item, used)),
        Value::Tagged(tagged) => collect_param_refs(&tagged.value, used),
        _ => {}
    }
}

/// Replace the row's parameters in every string of `value`. Fails with
/// the first transform that a value does not take.
fn substitute(value: &mut Value, row: &Mapping) -> Result<(), String> {
    match value {
        Value::String(text) => {
            if let Some(replaced) = substitute_text(text, row)? {
                *value = replaced;
            }
            Ok(())
        }
        Value::Sequence(items) => items.iter_mut().try_for_each(|item| substitute(item, row)),
        Value::Mapping(map) => map.values_mut().try_for_each(|item| substitute(item, row)),
        Value::Tagged(tagged) => substitute(&mut tagged.value, row),
        _ => Ok(()),
    }
}

/// `text` with the row's parameters in it, or `None` when it has none.
/// A template that is all of `text` becomes the value itself.
fn substitute_text(text: &str, row: &Mapping) -> Result<Option<Value>, String> {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut changed = false;
    for param in param_refs(text) {
        let Some(value) = param_value(&param, row)? else {
            continue;
        };
        if param.range == (0..text.len()) {
            return Ok(Some(value));
        }
        out.push_str(&text[last..param.range.start]);
        out.push_str(&match value {
            Value::Null => String::new(),
            other => display(&other),
        });
        last = param.range.end;
        changed = true;
    }
    out.push_str(&text[last..]);
    Ok(changed.then_some(Value::String(out)))
}

/// The row's value for `param` after its transforms; `None` when the row
/// does not set it.
fn param_value(param: &ParamRef, row: &Mapping) -> Result<Option<Value>, String> {
    let Some(value) = row
        .iter()
        .find(|(key, _)| yaml_key_as_string(key) == Some(param.name.as_str()))
        .map(|(_, value)| value)
    else {
        return Ok(None);
    };
    if param.transforms.is_empty() {
        return Ok(Some(value.clone()));
    }
    let apply = || {
        let transforms = param
            .transforms
            .iter()
            .map(|stage| capture::parse_transform(stage))
            .collect::<Result<Vec<_>, _>>()?;
        let value = serde_json::to_value(value).map_err(|e| e.to_string())?;
        capture::apply_transforms(&value, &transforms)
    };
    apply()
        .map(|value| Some(yaml_value(value)))
        .map_err(|problem| {
            format!(
                "`{{{{ params.{} | {} }}}}`: {problem}",
                param.name,
                param.transforms.join(" | ")
            )
        })
}

/// `BASE [k=v, k2=v2]`, values as written (a list or mapping as JSON).
fn case_name(base: &str, row: &Mapping) -> String {
    let params: Vec<String> = row
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                yaml_key_as_string(key).unwrap_or("?"),
                display(value)
            )
        })
        .collect();
    format!("{base} [{}]", params.join(", "))
}

fn display(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_else(|_| "?".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yaml(text: &str) -> Value {
        serde_yaml::from_str(text).unwrap()
    }

    fn expand_yaml(text: &str) -> (Value, Result<Vec<Expanded>, Vec<String>>) {
        expand_in(text, Path::new("."))
    }

    fn expand_in(text: &str, base_dir: &Path) -> (Value, Result<Vec<Expanded>, Vec<String>>) {
        let mut root = yaml(text);
        let result = expand(&mut root, base_dir).map_err(|issues| {
            issues
                .into_iter()
                .map(|i| format!("{}: {}", i.at, i.message))
                .collect()
        });
        (root, result)
    }

    fn test<'a>(root: &'a Value, name: &str) -> &'a Value {
        &root["tests"][name]
    }

    #[test]
    fn cases_become_tests_with_their_values_in_place() {
        let (root, result) = expand_yaml(
            r#"
tests:
  before: { steps: [] }
  create:
    description: "as {{ params.role }}"
    cases:
      - { role: admin, code: 201, extra: null }
      - { role: guest, code: 403, extra: null }
    steps:
      - name: "POST as {{params.role}}"
        request:
          method: POST
          url: "http://x/users?role={{ params.role }}&n={{ params.extra }}"
          body: { role: "{{ params.role }}", tags: "{{ params.code }}" }
        assert: { status: "{{ params.code }}" }
  after: { steps: [] }
"#,
        );
        let expanded = result.unwrap();
        assert_eq!(
            expanded,
            vec![
                Expanded {
                    name: "create [role=admin, code=201, extra=null]".into(),
                    base: "create".into()
                },
                Expanded {
                    name: "create [role=guest, code=403, extra=null]".into(),
                    base: "create".into()
                },
            ]
        );
        let names: Vec<&str> = root["tests"]
            .as_mapping()
            .unwrap()
            .keys()
            .map(|k| k.as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "before",
                "create [role=admin, code=201, extra=null]",
                "create [role=guest, code=403, extra=null]",
                "after"
            ]
        );
        let guest = test(&root, "create [role=guest, code=403, extra=null]");
        assert_eq!(guest.get("cases"), None);
        assert_eq!(guest["description"], yaml("as guest"));
        let step = &guest["steps"][0];
        // `{{params.role}}` without spaces is replaced too.
        assert_eq!(step["name"], yaml("POST as guest"));
        assert_eq!(step["request"]["url"], yaml("http://x/users?role=guest&n="));
        // A template that is the whole string keeps the value's type.
        assert_eq!(step["assert"]["status"], yaml("403"));
        assert!(step["assert"]["status"].is_number());
        assert_eq!(step["request"]["body"]["role"], yaml("guest"));
    }

    #[test]
    fn a_matrix_runs_every_combination_first_key_slowest() {
        let (root, result) = expand_yaml(
            r#"
tests:
  t:
    matrix:
      method: [GET, HEAD]
      path: [a, b]
    steps:
      - name: "{{ params.method }} /{{ params.path }}"
        request: { method: "{{ params.method }}", url: "http://x/{{ params.path }}" }
"#,
        );
        let names: Vec<String> = result.unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(
            names,
            [
                "t [method=GET, path=a]",
                "t [method=GET, path=b]",
                "t [method=HEAD, path=a]",
                "t [method=HEAD, path=b]"
            ]
        );
        assert_eq!(
            test(&root, "t [method=HEAD, path=b]")["steps"][0]["request"]["url"],
            yaml("http://x/b")
        );
    }

    #[test]
    fn list_and_mapping_values_keep_their_shape_or_read_as_json() {
        let (root, result) = expand_yaml(
            r#"
tests:
  t:
    cases:
      - { body: { a: [1, 2] } }
    steps:
      - name: "sends {{ params.body }}"
        request: { method: POST, url: "http://x", body: "{{ params.body }}" }
"#,
        );
        let name = r#"t [body={"a":[1,2]}]"#;
        assert_eq!(result.unwrap()[0].name, name);
        let step = &test(&root, name)["steps"][0];
        assert_eq!(step["request"]["body"], yaml("{ a: [1, 2] }"));
        assert_eq!(step["name"], yaml(r#"sends {"a":[1,2]}"#));
    }

    #[test]
    fn a_file_without_cases_is_left_as_it_is() {
        let text = "tests:\n  t: { steps: [] }\n";
        let (root, result) = expand_yaml(text);
        assert_eq!(result.unwrap(), Vec::new());
        assert_eq!(root, yaml(text));
        let (root, result) = expand_yaml("steps: []\n");
        assert_eq!(result.unwrap(), Vec::new());
        assert_eq!(root, yaml("steps: []\n"));
    }

    #[test]
    fn every_mistake_is_reported_at_its_node_and_nothing_is_expanded() {
        let text = r#"
tests:
  missing:
    cases: [{ a: 1 }, { b: 2 }]
    steps: [{ name: "{{ params.a }}" }]
  both:
    cases: [{ a: 1 }]
    matrix: { a: [1] }
    steps: []
  empty_cases: { cases: [], steps: [] }
  empty_case: { cases: [{}], steps: [] }
  not_a_case: { cases: [3], steps: [] }
  not_a_list: { cases: 5, steps: [] }
  no_file: { cases: { a: 1 }, steps: [] }
  bad_name: { cases: [{ "a-b": 1 }], steps: [] }
  empty_matrix: { matrix: {}, steps: [] }
  empty_values: { matrix: { a: [] }, steps: [] }
  scalar_values: { matrix: { a: 1 }, steps: [] }
  dup: { cases: [{ a: 1 }, { a: 1 }], steps: [] }
  "named [a=2]": { steps: [] }
  named: { cases: [{ a: 2 }], steps: [] }
"#;
        let (root, result) = expand_yaml(text);
        assert_eq!(root, yaml(text));
        assert_eq!(
            result.unwrap_err(),
            [
                "root.tests.missing.cases[1]: case 2 of test 'missing' does not set `a`, which the test uses as `{{ params.a }}`",
                "root.tests.both.matrix: test 'both' has both `cases` and `matrix`; use one of them",
                "root.tests.empty_cases.cases: `cases` of test 'empty_cases' needs at least one case",
                "root.tests.empty_case.cases[0]: case 1 of test 'empty_case' sets no parameter",
                "root.tests.not_a_case.cases[0]: Expected root.tests.not_a_case.cases[0] to be a YAML mapping/object",
                "root.tests.not_a_list.cases: Expected root.tests.not_a_list.cases to be a YAML list/sequence",
                "root.tests.no_file.cases.a: Unknown field 'a' at root.tests.no_file.cases",
                "root.tests.no_file.cases.file: `cases` of test 'no_file' must be a list of cases or name a `file` of them, such as { file: cases.csv }",
                "root.tests.bad_name.cases[0].a-b: parameter `a-b` of test 'bad_name': a name may use only letters, digits and `_`",
                "root.tests.empty_matrix.matrix: `matrix` of test 'empty_matrix' needs at least one parameter",
                "root.tests.empty_values.matrix.a: `matrix.a` of test 'empty_values' needs at least one value",
                "root.tests.scalar_values.matrix.a: Expected root.tests.scalar_values.matrix.a to be a YAML list/sequence",
                "root.tests.dup.cases[1]: case 2 of test 'dup' is named `dup [a=1]`, like another test; give the cases different values",
                "root.tests.named.cases[0]: case 1 of test 'named' is named `named [a=2]`, like another test; give the cases different values",
            ]
        );
    }
    /// Expand `text` next to the data file `name`.
    fn expand_with_file(
        name: &str,
        content: &str,
        text: &str,
    ) -> (Value, Result<Vec<Expanded>, Vec<String>>) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(name), content).unwrap();
        expand_in(text, dir.path())
    }

    #[test]
    fn a_csv_file_gives_text_that_transforms_turn_into_other_types() {
        let (root, result) = expand_with_file(
            "logins.csv",
            "user,code,active\nann,200,true\nbob,401,false\n",
            r#"
tests:
  login:
    cases: { file: ./logins.csv }
    steps:
      - name: "{{ params.user }} gets {{ params.code | to_int }}"
        request: { body: { active: "{{ params.active | to_bool }}", raw: "{{ params.code }}" } }
        assert: { status: "{{ params.code | to_int }}" }
"#,
        );
        let names: Vec<String> = result.unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(
            names,
            [
                "login [user=ann, code=200, active=true]",
                "login [user=bob, code=401, active=false]"
            ]
        );
        let step = &test(&root, &names[1])["steps"][0];
        assert_eq!(step["name"], yaml("bob gets 401"));
        assert_eq!(step["assert"]["status"], yaml("401"));
        assert_eq!(step["request"]["body"]["active"], Value::Bool(false));
        assert_eq!(step["request"]["body"]["raw"], yaml("\"401\""));
    }

    #[test]
    fn a_json_file_gives_values_with_their_types() {
        let (root, result) = expand_with_file(
            "users.json",
            r#"[{"id": 7, "body": {"tags": ["a", null]}, "ratio": 0.5}]"#,
            r#"
tests:
  t:
    cases: { file: users.json }
    steps: [{ name: s, id: "{{ params.id }}", body: "{{ params.body }}", ratio: "{{ params.ratio }}" }]
"#,
        );
        let name = &result.unwrap()[0].name;
        let step = &test(&root, name)["steps"][0];
        assert_eq!(step["id"], yaml("7"));
        assert_eq!(step["body"], yaml("{ tags: [a, null] }"));
        assert_eq!(step["ratio"], yaml("0.5"));
    }

    #[test]
    fn transforms_work_on_inline_cases_and_matrix_values() {
        let (root, result) = expand_yaml(
            r#"
tests:
  t:
    cases: [{ ids: "1,2" }]
    steps: [{ name: s, last: "{{ params.ids | split(',') | last | to_int }}" }]
  m:
    matrix: { path: ["a b"] }
    steps: [{ name: "x/{{ params.path | urlencode }}" }]
"#,
        );
        result.unwrap();
        assert_eq!(test(&root, "t [ids=1,2]")["steps"][0]["last"], yaml("2"));
        assert_eq!(
            test(&root, "m [path=a b]")["steps"][0]["name"],
            yaml("x/a%20b")
        );
    }

    #[test]
    fn mistakes_in_a_cases_file_name_the_row() {
        for (name, content, text, problem) in [
            (
                "c.csv",
                "code\n200\nsoon\n",
                "{ cases: { file: c.csv }, steps: [{ status: \"{{ params.code | to_int }}\" }] }",
                "root.tests.t.cases.file: row 2 of c.csv of test 't': `{{ params.code | to_int }}`: ",
            ),
            (
                "c.csv",
                "code\n200\n",
                "{ cases: { file: c.csv }, steps: [{ status: \"{{ params.code | to_number }}\" }] }",
                "root.tests.t.cases.file: row 1 of c.csv of test 't': `{{ params.code | to_number }}`: ",
            ),
            (
                "c.json",
                r#"[{"a": 1}, {"b": 2}]"#,
                "{ cases: { file: c.json }, steps: [{ name: \"{{ params.a }}\" }] }",
                "root.tests.t.cases.file: row 2 of c.json of test 't' does not set `a`",
            ),
            (
                "c.json",
                "[{}]",
                "{ cases: { file: c.json }, steps: [] }",
                "root.tests.t.cases.file: row 1 of c.json of test 't' sets no parameter",
            ),
            (
                "c.csv",
                "first name\nann\n",
                "{ cases: { file: c.csv }, steps: [] }",
                "root.tests.t.cases.file.first name: parameter `first name` of test 't'",
            ),
            (
                "c.csv",
                "a\n1\n1\n",
                "{ cases: { file: c.csv }, steps: [] }",
                "root.tests.t.cases.file: row 2 of c.csv of test 't' is named `t [a=1]`, like another test",
            ),
            (
                "c.csv",
                "a\n",
                "{ cases: { file: c.csv }, steps: [] }",
                "root.tests.t.cases.file: the cases file 'c.csv' of test 't': has no rows",
            ),
            (
                "c.csv",
                "a\n1\n",
                "{ cases: { file: \"{{ env.f }}\" }, steps: [] }",
                "root.tests.t.cases.file: the cases file '{{ env.f }}' of test 't' is a template",
            ),
        ] {
            let text = format!("tests:\n  t: {text}\n");
            let (root, result) = expand_with_file(name, content, &text);
            let problems = result.unwrap_err();
            assert_eq!(problems.len(), 1, "{problems:?}");
            assert!(problems[0].starts_with(problem), "{problems:?}");
            assert_eq!(root, yaml(&text));
        }
    }

    #[test]
    fn files_lists_the_data_files_of_all_tests() {
        let root = yaml(
            "tests:\n  a: { cases: { file: a.csv } }\n  b: { cases: [{ x: 1 }] }\n  c: { cases: { file: ../c.json } }\n",
        );
        assert_eq!(
            files(&root),
            [PathBuf::from("a.csv"), PathBuf::from("../c.json")]
        );
        assert!(files(&yaml("steps: []")).is_empty());
    }
}
