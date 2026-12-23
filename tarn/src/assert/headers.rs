use crate::assert::types::AssertionResult;
use crate::model::HeaderAssertion;
use crate::regex_cache;
use indexmap::IndexMap;
use std::collections::HashMap;

/// Assert response headers, each by name (case-insensitive). An
/// expectation is a string spec (exact value, `contains "substring"`,
/// `matches "regex"`) or `{ exists: bool }`.
pub fn assert_headers(
    expected: &IndexMap<String, HeaderAssertion>,
    actual: &HashMap<String, String>,
) -> Vec<AssertionResult> {
    let mut results = Vec::new();

    for (name, expectation) in expected {
        let label = format!("header {}", name);
        let header_name_lower = name.to_lowercase();

        // Look up header case-insensitively
        let actual_value = actual
            .iter()
            .find(|(k, _)| k.to_lowercase() == header_name_lower)
            .map(|(_, v)| v.as_str());

        let spec = match expectation {
            HeaderAssertion::Exists(should_exist) => {
                results.push(assert_presence(&label, name, *should_exist, actual_value));
                continue;
            }
            HeaderAssertion::Value(spec) => spec,
        };
        match actual_value {
            None => {
                results.push(AssertionResult::fail(
                    &label,
                    spec,
                    "<not present>",
                    format!("Header '{}' not found in response", name),
                ));
            }
            Some(actual_val) => {
                let result = evaluate_text_spec(&label, spec, actual_val);
                results.push(result);
            }
        }
    }

    results
}

/// `{ exists: bool }`: the header is present (any value) or absent.
fn assert_presence(
    label: &str,
    name: &str,
    should_exist: bool,
    actual: Option<&str>,
) -> AssertionResult {
    let expected = format!("exists: {should_exist}");
    match (should_exist, actual) {
        (true, Some(value)) => AssertionResult::pass(label, expected, value),
        (false, None) => AssertionResult::pass(label, expected, "<not present>"),
        (true, None) => AssertionResult::fail(
            label,
            expected,
            "<not present>",
            format!("Header '{name}' not found in response"),
        ),
        (false, Some(value)) => AssertionResult::fail(
            label,
            expected,
            value,
            format!("Header '{name}' is present (\"{value}\"); expected it to be absent"),
        ),
    }
}

/// Compare `actual` with a string spec: exact, `contains "text"` or
/// `matches "regex"`.
pub(super) fn evaluate_text_spec(label: &str, spec: &str, actual: &str) -> AssertionResult {
    // Check for "contains" prefix
    if let Some(rest) = spec.strip_prefix("contains ") {
        let needle = rest.trim_matches('"');
        if actual.contains(needle) {
            AssertionResult::pass(label, format!("contains \"{}\"", needle), actual)
        } else {
            AssertionResult::fail(
                label,
                format!("contains \"{}\"", needle),
                actual,
                format!(
                    "{}: expected to contain \"{}\", got \"{}\"",
                    label, needle, actual
                ),
            )
        }
    }
    // Check for "matches" prefix
    else if let Some(rest) = spec.strip_prefix("matches ") {
        let pattern = rest.trim_matches('"');
        match regex_cache::get(pattern) {
            Ok(re) => {
                if re.is_match(actual) {
                    AssertionResult::pass(label, format!("matches \"{}\"", pattern), actual)
                } else {
                    AssertionResult::fail(
                        label,
                        format!("matches \"{}\"", pattern),
                        actual,
                        format!(
                            "{}: \"{}\" does not match regex \"{}\"",
                            label, actual, pattern
                        ),
                    )
                }
            }
            Err(e) => AssertionResult::fail(
                label,
                format!("matches \"{}\"", pattern),
                actual,
                format!("Invalid regex \"{}\": {}", pattern, e),
            ),
        }
    }
    // Exact match
    else if actual == spec {
        AssertionResult::pass(label, spec, actual)
    } else {
        AssertionResult::fail(
            label,
            spec,
            actual,
            format!("{}: expected \"{}\", got \"{}\"", label, spec, actual),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_headers(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn expect(pairs: &[(&str, &str)]) -> IndexMap<String, HeaderAssertion> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), HeaderAssertion::Value(v.to_string())))
            .collect()
    }

    #[test]
    fn exists_false_passes_only_when_the_header_is_absent() {
        let expected: IndexMap<String, HeaderAssertion> =
            [("X-Powered-By".to_string(), HeaderAssertion::Exists(false))].into();
        let results = assert_headers(&expected, &make_headers(&[("server", "x")]));
        assert!(results[0].passed, "{results:?}");
        assert_eq!(results[0].actual, "<not present>");

        let results = assert_headers(&expected, &make_headers(&[("x-powered-by", "PHP/8")]));
        assert!(!results[0].passed);
        assert_eq!(results[0].expected, "exists: false");
        assert_eq!(
            results[0].message,
            "Header 'X-Powered-By' is present (\"PHP/8\"); expected it to be absent"
        );
    }

    #[test]
    fn exists_true_passes_with_any_value() {
        let expected: IndexMap<String, HeaderAssertion> =
            [("etag".to_string(), HeaderAssertion::Exists(true))].into();
        let results = assert_headers(&expected, &make_headers(&[("ETag", "\"abc\"")]));
        assert!(results[0].passed);
        assert_eq!(results[0].actual, "\"abc\"");
        let results = assert_headers(&expected, &make_headers(&[]));
        assert!(!results[0].passed);
        assert_eq!(results[0].message, "Header 'etag' not found in response");
    }

    #[test]
    fn results_follow_the_order_written() {
        let expected = expect(&[("b", "2"), ("a", "1"), ("c", "3")]);
        let actual = make_headers(&[("a", "1"), ("b", "2"), ("c", "3")]);
        let labels: Vec<String> = assert_headers(&expected, &actual)
            .into_iter()
            .map(|r| r.assertion)
            .collect();
        assert_eq!(labels, ["header b", "header a", "header c"]);
    }

    // --- Exact match ---

    #[test]
    fn exact_match_pass() {
        let expected = expect(&[("content-type", "application/json")]);
        let actual = make_headers(&[("content-type", "application/json")]);
        let results = assert_headers(&expected, &actual);
        assert_eq!(results.len(), 1);
        assert!(results[0].passed);
    }

    #[test]
    fn exact_match_fail() {
        let expected = expect(&[("content-type", "application/json")]);
        let actual = make_headers(&[("content-type", "text/html")]);
        let results = assert_headers(&expected, &actual);
        assert!(!results[0].passed);
    }

    // --- Case-insensitive lookup ---

    #[test]
    fn case_insensitive_header_name() {
        let expected = expect(&[("Content-Type", "application/json")]);
        let actual = make_headers(&[("content-type", "application/json")]);
        let results = assert_headers(&expected, &actual);
        assert!(results[0].passed);
    }

    // --- Missing header ---

    #[test]
    fn missing_header() {
        let expected = expect(&[("x-custom", "value")]);
        let actual = make_headers(&[("content-type", "application/json")]);
        let results = assert_headers(&expected, &actual);
        assert!(!results[0].passed);
        assert!(results[0].message.contains("not found"));
    }

    // --- Contains ---

    #[test]
    fn contains_pass() {
        let expected = expect(&[("content-type", "contains \"application/json\"")]);
        let actual = make_headers(&[("content-type", "application/json; charset=utf-8")]);
        let results = assert_headers(&expected, &actual);
        assert!(results[0].passed);
    }

    #[test]
    fn contains_fail() {
        let expected = expect(&[("content-type", "contains \"xml\"")]);
        let actual = make_headers(&[("content-type", "application/json")]);
        let results = assert_headers(&expected, &actual);
        assert!(!results[0].passed);
    }

    // --- Matches (regex) ---

    #[test]
    fn matches_pass() {
        let expected = expect(&[("x-request-id", "matches \"^[a-f0-9-]{36}$\"")]);
        let actual = make_headers(&[("x-request-id", "550e8400-e29b-41d4-a716-446655440000")]);
        let results = assert_headers(&expected, &actual);
        assert!(results[0].passed);
    }

    #[test]
    fn matches_fail() {
        let expected = expect(&[("x-request-id", "matches \"^[a-f0-9-]{36}$\"")]);
        let actual = make_headers(&[("x-request-id", "not-a-uuid")]);
        let results = assert_headers(&expected, &actual);
        assert!(!results[0].passed);
    }

    #[test]
    fn matches_invalid_regex() {
        let expected = expect(&[("x-header", "matches \"[invalid\"")]);
        let actual = make_headers(&[("x-header", "test")]);
        let results = assert_headers(&expected, &actual);
        assert!(!results[0].passed);
        assert!(results[0].message.contains("Invalid regex"));
    }

    // --- Multiple headers ---

    #[test]
    fn multiple_headers() {
        let expected = expect(&[
            ("content-type", "contains \"json\""),
            ("x-request-id", "matches \"^[a-f0-9-]+$\""),
        ]);
        let actual = make_headers(&[
            ("content-type", "application/json"),
            ("x-request-id", "abc-123-def"),
        ]);
        let results = assert_headers(&expected, &actual);
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(|r| r.passed));
    }
}
