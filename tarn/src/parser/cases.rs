//! Parameterized tests: a named test with `cases:` (a list of parameter
//! rows) or `matrix:` (lists whose every combination is a row) becomes
//! one test per row. `{{ params.NAME }}` in the test is replaced with the
//! row's value before the file is deserialized, as for the `with:` of an
//! `include:`: a template that is the whole string takes the value with
//! its type, one inside a longer string its text.

use super::{mapping_value, yaml_key_as_string, Issue, Issues};
use serde_yaml::{Mapping, Value};
use std::collections::BTreeSet;

/// Keys of a test group that define its parameter rows.
pub(super) const CASE_KEYS: [&str; 2] = ["cases", "matrix"];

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
/// `root` is left unchanged on error.
pub(super) fn expand(root: &mut Value) -> Result<Vec<Expanded>, Vec<Issue>> {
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
        let Some(rows) = rows(group, base, &mut issues) else {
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
            substitute(&mut case, &row.params);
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

/// One set of parameter values of a parameterized test.
struct Row {
    params: Mapping,
    /// Logical path problems about the row are located at.
    at: String,
    /// How messages name it: `case 2`, `a matrix combination`.
    label: String,
}

fn is_parameterized(group: &Value) -> bool {
    group
        .as_mapping()
        .is_some_and(|g| CASE_KEYS.iter().any(|key| mapping_value(g, key).is_some()))
}

/// The rows of the parameterized test `test`, or `None` when they are
/// not well formed (the problems are in `issues`).
fn rows(group: &Value, test: &str, issues: &mut Issues) -> Option<Vec<Row>> {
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

/// Each `{{ params.NAME }}` in `text`: its byte range and `NAME`.
fn param_refs(text: &str) -> Vec<(std::ops::Range<usize>, &str)> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(open) = text[from..].find("{{").map(|i| from + i) {
        let Some(close) = text[open + 2..].find("}}").map(|i| open + 2 + i) else {
            break;
        };
        let expr = text[open + 2..close].trim();
        if let Some(name) = expr.strip_prefix("params.").filter(|n| is_param_name(n)) {
            found.push((open..close + 2, name));
        }
        from = close + 2;
    }
    found
}

/// Names `NAME` of every `{{ params.NAME }}` in the strings of `value`.
fn collect_param_refs(value: &Value, used: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => {
            used.extend(
                param_refs(text)
                    .into_iter()
                    .map(|(_, name)| name.to_string()),
            );
        }
        Value::Sequence(items) => items.iter().for_each(|item| collect_param_refs(item, used)),
        Value::Mapping(map) => map.values().for_each(|item| collect_param_refs(item, used)),
        Value::Tagged(tagged) => collect_param_refs(&tagged.value, used),
        _ => {}
    }
}

/// Replace the row's parameters in every string of `value`.
fn substitute(value: &mut Value, row: &Mapping) {
    match value {
        Value::String(text) => {
            if let Some(replaced) = substitute_text(text, row) {
                *value = replaced;
            }
        }
        Value::Sequence(items) => items.iter_mut().for_each(|item| substitute(item, row)),
        Value::Mapping(map) => map.values_mut().for_each(|item| substitute(item, row)),
        Value::Tagged(tagged) => substitute(&mut tagged.value, row),
        _ => {}
    }
}

/// `text` with the row's parameters in it, or `None` when it has none.
/// A template that is all of `text` becomes the value itself.
fn substitute_text(text: &str, row: &Mapping) -> Option<Value> {
    let lookup = |name: &str| {
        row.iter()
            .find(|(key, _)| yaml_key_as_string(key) == Some(name))
            .map(|(_, value)| value)
    };
    let refs = param_refs(text);
    if let [(range, name)] = refs.as_slice() {
        if *range == (0..text.len()) {
            return lookup(name).cloned();
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut changed = false;
    for (range, name) in refs {
        if let Some(value) = lookup(name) {
            out.push_str(&text[last..range.start]);
            out.push_str(&match value {
                Value::Null => String::new(),
                other => display(other),
            });
            last = range.end;
            changed = true;
        }
    }
    out.push_str(&text[last..]);
    changed.then_some(Value::String(out))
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
        let mut root = yaml(text);
        let result = expand(&mut root).map_err(|issues| {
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
  not_a_list: { cases: { a: 1 }, steps: [] }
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
                "root.tests.bad_name.cases[0].a-b: parameter `a-b` of test 'bad_name': a name may use only letters, digits and `_`",
                "root.tests.empty_matrix.matrix: `matrix` of test 'empty_matrix' needs at least one parameter",
                "root.tests.empty_values.matrix.a: `matrix.a` of test 'empty_values' needs at least one value",
                "root.tests.scalar_values.matrix.a: Expected root.tests.scalar_values.matrix.a to be a YAML list/sequence",
                "root.tests.dup.cases[1]: case 2 of test 'dup' is named `dup [a=1]`, like another test; give the cases different values",
                "root.tests.named.cases[0]: case 1 of test 'named' is named `named [a=2]`, like another test; give the cases different values",
            ]
        );
    }
}
