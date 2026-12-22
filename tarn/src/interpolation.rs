use crate::builtin;
use crate::capture;
use indexmap::IndexMap;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

fn interpolation_regex() -> &'static regex::Regex {
    static REGEX: OnceLock<regex::Regex> = OnceLock::new();
    REGEX.get_or_init(|| regex::Regex::new(r"\{\{\s*(.+?)\s*\}\}").unwrap())
}

/// Interpolation context holding all available variables.
///
/// `optional_unset` tracks capture names that were declared with
/// `optional: true` (or a `when:` gate that did not match, or a missing
/// source without a `default:`) and therefore intentionally have no
/// value. Distinguishing this from "never declared" lets downstream
/// interpolation surface a precise
/// `"template variable 'X' was declared optional and not set"` error
/// instead of the generic unresolved-template fallback — which would
/// hide a real typo behind an already-handled optional miss.
#[derive(Default)]
pub struct Context {
    pub env: HashMap<String, String>,
    pub captures: HashMap<String, serde_json::Value>,
    pub optional_unset: HashSet<String>,
    /// The row `{{ data.COLUMN }}` reads from; empty for a step without
    /// `bench.data`.
    pub data: serde_json::Map<String, serde_json::Value>,
    /// What `{{ $run_id }}` is in this run of the file.
    pub run_id: RunId,
    /// While [`Context::collect_unresolved`] runs: the expressions that
    /// could not be resolved, in the order met.
    unresolved: RefCell<Option<Vec<String>>>,
}

/// The value of `{{ $run_id }}`, shared by every clone: made when it is
/// first read, so a file that does not use it draws nothing from a
/// seeded generator.
#[derive(Debug, Clone, Default)]
pub struct RunId(Arc<OnceLock<String>>);

impl RunId {
    pub fn get(&self) -> &str {
        self.0.get_or_init(builtin::new_run_id)
    }
}

impl Context {
    pub fn new() -> Self {
        Self::default()
    }

    /// A context with these variables.
    pub fn with_values(
        env: HashMap<String, String>,
        captures: HashMap<String, serde_json::Value>,
        optional_unset: HashSet<String>,
    ) -> Self {
        Context {
            env,
            captures,
            optional_unset,
            ..Context::default()
        }
    }

    /// The same context, in the run of a file whose `{{ $run_id }}` is
    /// `run_id`.
    pub fn with_run_id(mut self, run_id: &RunId) -> Self {
        self.run_id = run_id.clone();
        self
    }

    /// Run `interpolate` and return its result with every `{{ expr }}` it
    /// met and could not resolve (`expr` as written, trimmed). The text
    /// a template produced is never searched for templates again, so a
    /// value that contains `{{` and the escape `{{ "{{" }}` are not
    /// mistaken for unresolved templates.
    pub fn collect_unresolved<T>(&self, interpolate: impl FnOnce() -> T) -> (T, Vec<String>) {
        let outer = self.unresolved.replace(Some(Vec::new()));
        let value = interpolate();
        let found = self.unresolved.replace(outer).unwrap_or_default();
        if let Some(outer) = self.unresolved.borrow_mut().as_mut() {
            outer.extend(found.iter().cloned());
        }
        (value, found)
    }

    /// Note that `expr` could not be resolved; it stays in the text as
    /// `{{ expr }}`.
    fn unresolved(&self, expr: &str) -> String {
        if let Some(found) = self.unresolved.borrow_mut().as_mut() {
            found.push(expr.to_string());
        }
        format!("{{{{ {} }}}}", expr)
    }
}

/// Interpolate all `{{ ... }}` expressions in a string.
/// Supports:
///   - `{{ env.var_name }}` — environment variables
///   - `{{ capture.var_name }}` — captured values from previous steps
///   - `{{ data.column }}` — the request's row of `bench.data`
///   - `{{ $builtin }}` — built-in functions ($uuid, $random_hex, etc.)
///   - `{{ $run_id }}` — one id for the whole run of the file
///   - `{{ "text" }}` / `{{ 'text' }}` — the text as it is, so
///     `{{ "{{" }}` writes a literal `{{`
///
/// An expression that cannot be resolved stays as written; see
/// [`Context::collect_unresolved`].
pub fn interpolate(template: &str, ctx: &Context) -> String {
    interpolation_regex()
        .replace_all(template, |caps: &regex::Captures| {
            let expr = caps[1].trim();
            resolve_expression(expr, ctx)
        })
        .into_owned()
}

/// Interpolate all string values in a JSON value recursively.
/// Preserves types when a JSON string value is a single capture expression.
pub fn interpolate_json(value: &serde_json::Value, ctx: &Context) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => {
            // If the entire string is a single capture expression, preserve its type
            if let Some(typed_value) = try_resolve_typed(s.trim(), ctx) {
                return typed_value;
            }
            serde_json::Value::String(interpolate(s, ctx))
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.iter().map(|v| interpolate_json(v, ctx)).collect())
        }
        serde_json::Value::Object(obj) => {
            let new_obj: serde_json::Map<String, serde_json::Value> = obj
                .iter()
                .map(|(k, v)| (interpolate(k, ctx), interpolate_json(v, ctx)))
                .collect();
            serde_json::Value::Object(new_obj)
        }
        other => other.clone(),
    }
}

/// Interpolate every string in a YAML value (assertion expectations).
/// A string that is exactly one `{{ capture.* }}` expression keeps the
/// captured JSON type, the same rule request bodies follow, so
/// `"$.id": "{{ capture.user_id }}"` compares a numeric id as a number.
pub fn interpolate_yaml(value: &serde_yaml::Value, ctx: &Context) -> serde_yaml::Value {
    match value {
        serde_yaml::Value::String(s) => {
            if let Some(typed) = try_resolve_typed(s.trim(), ctx) {
                if let Ok(yaml) = serde_yaml::to_value(&typed) {
                    return yaml;
                }
            }
            serde_yaml::Value::String(interpolate(s, ctx))
        }
        serde_yaml::Value::Mapping(map) => serde_yaml::Value::Mapping(
            map.iter()
                .map(|(k, v)| (k.clone(), interpolate_yaml(v, ctx)))
                .collect(),
        ),
        serde_yaml::Value::Sequence(seq) => {
            serde_yaml::Value::Sequence(seq.iter().map(|v| interpolate_yaml(v, ctx)).collect())
        }
        other => other.clone(),
    }
}

/// Interpolate all string values in a HashMap.
pub fn interpolate_headers(
    headers: &HashMap<String, String>,
    ctx: &Context,
) -> HashMap<String, String> {
    headers
        .iter()
        .map(|(k, v)| (k.clone(), interpolate(v, ctx)))
        .collect()
}

/// Byte offset in `source` of the first `{{ expr }}` template whose
/// expression is `expr`.
pub fn find_template(source: &str, expr: &str) -> Option<usize> {
    interpolation_regex()
        .captures_iter(source)
        .find(|caps| caps[1].trim() == expr)
        .and_then(|caps| caps.get(0))
        .map(|whole| whole.start())
}

/// Find unresolved template expressions remaining in a string after interpolation.
/// Returns the expression names (e.g., "capture.package_id", "env.base_url").
pub fn find_unresolved(s: &str) -> Vec<String> {
    interpolation_regex()
        .captures_iter(s)
        .map(|caps| caps[1].trim().to_string())
        .collect()
}

/// What to do about unresolved `{{ … }}` expressions (as returned by
/// [`find_unresolved`]): a built-in typo or bad arguments get their own
/// diagnosis ("did you mean `$uuid`?"); `env.` / `capture.` references
/// get the advice to check captures and env vars.
pub fn unresolved_hint(names: &[String]) -> String {
    let mut sentences: Vec<String> = names
        .iter()
        .filter_map(|name| builtin::diagnose(&pipeline_source(name)))
        .map(|problem| {
            let mut chars = problem.chars();
            let first = chars.next().map(|c| c.to_ascii_uppercase());
            let mut sentence: String = first.into_iter().chain(chars).collect();
            if !sentence.ends_with(['.', '?']) {
                sentence.push('.');
            }
            sentence
        })
        .collect();
    let is_data = |name: &str| name.trim().starts_with("data.");
    if names.iter().any(|name| is_data(name)) {
        sentences.push(
            "`data.*` is a column of the `bench: { data: ... }` file of the step or of `defaults:`."
                .to_string(),
        );
    }
    if sentences.is_empty()
        || names
            .iter()
            .any(|name| !name.trim().starts_with('$') && !is_data(name))
    {
        sentences.push("Check that prior captures succeeded and env vars are set.".to_string());
    }
    sentences.join(" ")
}

/// Find unresolved template expressions in all string values of a JSON value (recursive).
pub fn find_unresolved_in_json(value: &serde_json::Value) -> Vec<String> {
    match value {
        serde_json::Value::String(s) => find_unresolved(s),
        serde_json::Value::Array(arr) => arr.iter().flat_map(find_unresolved_in_json).collect(),
        serde_json::Value::Object(obj) => obj.values().flat_map(find_unresolved_in_json).collect(),
        _ => vec![],
    }
}

/// Partition a raw list of unresolved `{{ expr }}` names into two
/// categories against a live [`Context`]:
///
/// * `optional_unset_refs`: `capture.X` references where X was declared
///   with `optional: true` (or a `when:` that did not match) earlier in
///   the run. Surfacing these separately lets the runner emit a
///   distinct
///   `"template variable 'X' was declared optional and not set"` error
///   instead of the generic unresolved-template fallback, which would
///   otherwise hide a real typo behind an already-handled optional miss.
/// * `unresolved`: every other still-unresolved name, i.e. references
///   to variables that were never declared at all (typos, forgotten
///   setup steps, missing env vars).
///
/// Order is preserved and duplicates are kept — the caller typically
/// sorts and dedups when producing a diagnostic.
pub fn classify_unresolved(raw: &[String], ctx: &Context) -> UnresolvedClassification {
    let mut optional_unset_refs = Vec::new();
    let mut unresolved = Vec::new();
    for expr in raw {
        match expr.strip_prefix("capture.") {
            Some(name_expr) => {
                // Pipeline: the capture name is the token before the
                // first `|`. Everything after is a transform that only
                // matters once a value is present.
                let name = name_expr.split('|').next().unwrap_or("").trim();
                if !name.is_empty() && ctx.optional_unset.contains(name) {
                    optional_unset_refs.push(name.to_string());
                } else {
                    unresolved.push(expr.clone());
                }
            }
            None => unresolved.push(expr.clone()),
        }
    }
    UnresolvedClassification {
        optional_unset_refs,
        unresolved,
    }
}

/// Result of [`classify_unresolved`]: optional-unset references are
/// separated from truly-unresolved ones so the runner can emit a
/// distinct diagnostic for each class.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UnresolvedClassification {
    /// `capture.X` references where X was explicitly declared optional
    /// and has no value, in the order they were encountered.
    pub optional_unset_refs: Vec<String>,
    /// Template expressions that remain unresolved for a non-optional
    /// reason (typo, forgotten setup step, missing env var).
    pub unresolved: Vec<String>,
}

/// Interpolate all strings in an ordered string map.
pub fn interpolate_string_map(
    values: &IndexMap<String, String>,
    ctx: &Context,
) -> IndexMap<String, String> {
    values
        .iter()
        .map(|(k, v)| (interpolate(k, ctx), interpolate(v, ctx)))
        .collect()
}

/// The expression of `s` when `s` (trimmed) is exactly one
/// `{{ expr }}` template.
fn single_template(s: &str) -> Option<&str> {
    let s = s.trim();
    let caps = interpolation_regex().captures(s)?;
    let whole = caps.get(0)?;
    if whole.start() != 0 || whole.end() != s.len() {
        return None;
    }
    Some(caps.get(1)?.as_str().trim())
}

/// Whether `s` (trimmed) is exactly one `{{ expr }}` template.
pub fn is_single_template(s: &str) -> bool {
    single_template(s).is_some()
}

/// The value of a string that is exactly one template, with its type:
/// `"{{ capture.id }}"` is the captured number, `"{{ env.port | to_int }}"`
/// a number, `"{{ env.flag | to_bool }}"` a boolean.
fn try_resolve_typed(s: &str, ctx: &Context) -> Option<Value> {
    resolve_value(single_template(s)?, ctx).ok()
}

/// Resolve a single expression (the content inside `{{ ... }}`) to text.
fn resolve_expression(expr: &str, ctx: &Context) -> String {
    match resolve_value(expr, ctx) {
        Ok(value) => capture::value_to_string(&value),
        Err(()) => ctx.unresolved(expr),
    }
}

/// The part of an expression before its transforms: `env.port` in
/// `env.port | to_int`.
pub fn pipeline_source(expr: &str) -> String {
    split_pipeline(expr).swap_remove(0)
}

/// Resolve an expression, `SOURCE | transform | ...`, to its value. The
/// source is `env.NAME` (a string), `capture.NAME` (the captured value),
/// `data.COLUMN` (the row's value), a `$builtin` call (a string) or a quoted string; the transforms are
/// the capture transforms (`to_int`, `first`, ...).
fn resolve_value(expr: &str, ctx: &Context) -> Result<Value, ()> {
    let mut stages = split_pipeline(expr).into_iter();
    let source = stages.next().unwrap_or_default();
    let value = if let Some(name) = source.strip_prefix("env.") {
        Value::String(ctx.env.get(name).ok_or(())?.clone())
    } else if let Some(name) = source.strip_prefix("capture.") {
        if name.is_empty() {
            return Err(());
        }
        ctx.captures.get(name).ok_or(())?.clone()
    } else if let Some(column) = source.strip_prefix("data.") {
        ctx.data.get(column.trim()).ok_or(())?.clone()
    } else if source == "$run_id" {
        Value::String(ctx.run_id.get().to_string())
    } else if source.starts_with('$') {
        Value::String(builtin::evaluate(&source).ok_or(())?)
    } else if let Some(text) = quoted_text(&source) {
        Value::String(text.to_string())
    } else {
        return Err(());
    };
    let transforms = stages
        .map(|stage| capture::parse_transform(&stage))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ())?;
    capture::apply_transforms(&value, &transforms).map_err(|_| ())
}

/// The text of a quoted expression, `"text"` or `'text'`, which holds
/// no quote of its kind.
fn quoted_text(expr: &str) -> Option<&str> {
    let quote = expr.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let text = expr.strip_prefix(quote)?.strip_suffix(quote)?;
    (!text.contains(quote)).then_some(text)
}

/// The stages of `SOURCE | transform | ...`, trimmed; a `|` inside
/// quotes or parentheses does not split.
fn split_pipeline(expr: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut paren_depth = 0usize;

    for ch in expr.chars() {
        match ch {
            '\'' | '"' => {
                if quote == Some(ch) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(ch);
                }
                current.push(ch);
            }
            '(' if quote.is_none() => {
                paren_depth += 1;
                current.push(ch);
            }
            ')' if quote.is_none() => {
                paren_depth = paren_depth.saturating_sub(1);
                current.push(ch);
            }
            '|' if quote.is_none() && paren_depth == 0 => {
                parts.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(ch),
        }
    }

    parts.push(current.trim().to_string());
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_quoted_expression_is_its_text_so_braces_can_be_written() {
        let ctx = Context::new();
        for (template, text) in [
            (r#"{{ "{{" }} name }}"#, "{{ name }}"),
            (r#"{{"{{"}}x}}"#, "{{x}}"),
            ("{{ '{{' }} a }} and {{ 'b' }}", "{{ a }} and b"),
            (r#"{{ "it's" }}"#, "it's"),
            (r#"{{ "" }}"#, ""),
        ] {
            let (out, unresolved) = ctx.collect_unresolved(|| interpolate(template, &ctx));
            assert_eq!(out, text, "{template}");
            assert!(unresolved.is_empty(), "{template}: {unresolved:?}");
        }
        // Not one quoted string: left as written, and unresolved.
        for expr in [r#""a"b""#, r#""a'"#, "\"", "plain"] {
            let template = format!("{{{{ {expr} }}}}");
            let (out, unresolved) = ctx.collect_unresolved(|| interpolate(&template, &ctx));
            assert_eq!(out, template);
            assert_eq!(unresolved, vec![expr.to_string()]);
        }
    }

    #[test]
    fn collect_unresolved_reports_what_could_not_be_resolved_and_never_rescans_values() {
        let ctx = make_ctx(
            &[("host", "h"), ("tpl", "{{ env.host }}")],
            &[
                ("doc", json!({"text": "Hi {{ name }}"})),
                ("who", json!("a b")),
            ],
        );
        let (out, unresolved) = ctx.collect_unresolved(|| {
            interpolate(
                "{{ env.host }}/{{ capture.gone }}/{{ env.tpl }}/{{ $nope }}/{{ capture.doc.text }}/{{ capture.who | urlencode }}",
                &ctx,
            )
        });
        assert_eq!(
            unresolved,
            vec!["capture.gone", "$nope", "capture.doc.text"],
            "{out}"
        );
        assert_eq!(
            out,
            "h/{{ capture.gone }}/{{ env.host }}/{{ $nope }}/{{ capture.doc.text }}/a%20b"
        );

        // A value that reads like a template is data.
        let (body, unresolved) = ctx.collect_unresolved(|| {
            interpolate_json(
                &json!({"doc": "{{ capture.doc }}", "{{ env.missing }}": 1}),
                &ctx,
            )
        });
        assert_eq!(body["doc"], json!({"text": "Hi {{ name }}"}));
        assert_eq!(unresolved, vec!["env.missing"]);
    }

    #[test]
    fn collect_unresolved_nests_and_keeps_nothing_outside_a_collection() {
        let ctx = Context::new();
        assert_eq!(interpolate("{{ env.a }}", &ctx), "{{ env.a }}");
        let ((inner, ()), outer) = ctx.collect_unresolved(|| {
            let inner = ctx
                .collect_unresolved(|| interpolate("{{ env.b }}", &ctx))
                .1;
            interpolate("{{ env.c }}", &ctx);
            (inner, ())
        });
        assert_eq!(inner, vec!["env.b"]);
        assert_eq!(outer, vec!["env.b", "env.c"]);
        let (_, after) = ctx.collect_unresolved(|| ());
        assert!(after.is_empty(), "{after:?}");
    }

    fn make_ctx(env: &[(&str, &str)], captures: &[(&str, serde_json::Value)]) -> Context {
        Context::with_values(
            env.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            captures
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            HashSet::new(),
        )
    }

    #[test]
    fn unresolved_hint_diagnoses_builtins_and_advises_on_references() {
        let names = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            unresolved_hint(&names(&["$uuidd"])),
            "Unknown built-in function `$uuidd`; did you mean `$uuid`?"
        );
        assert_eq!(
            unresolved_hint(&names(&["$nothing_like_it"])),
            "Unknown built-in function `$nothing_like_it`."
        );
        assert_eq!(
            unresolved_hint(&names(&["capture.id", "env.base"])),
            "Check that prior captures succeeded and env vars are set."
        );
        assert_eq!(
            unresolved_hint(&names(&["$uuidd", "capture.id"])),
            "Unknown built-in function `$uuidd`; did you mean `$uuid`? \
             Check that prior captures succeeded and env vars are set."
        );
    }

    #[test]
    fn interpolate_yaml_preserves_whole_capture_types() {
        let ctx = make_ctx(
            &[("name", "jane")],
            &[
                ("n", serde_json::json!(7)),
                ("flag", serde_json::json!(false)),
                ("obj", serde_json::json!({"a": [1, 2]})),
            ],
        );
        let input: serde_yaml::Value = serde_yaml::from_str(
            r#"
num: "{{ capture.n }}"
flag: "{{ capture.flag }}"
obj: "{{ capture.obj }}"
mixed: "n={{ capture.n }}"
env: "{{ env.name }}"
list: ["{{ capture.n }}", "x"]
nested: { eq: "{{ capture.n }}" }
"#,
        )
        .unwrap();
        let out = interpolate_yaml(&input, &ctx);
        assert_eq!(out["num"], serde_yaml::Value::from(7));
        assert_eq!(out["flag"], serde_yaml::Value::Bool(false));
        assert_eq!(out["obj"]["a"][1], serde_yaml::Value::from(2));
        assert_eq!(out["mixed"], serde_yaml::Value::from("n=7"));
        assert_eq!(out["env"], serde_yaml::Value::from("jane"));
        assert_eq!(out["list"][0], serde_yaml::Value::from(7));
        assert_eq!(out["nested"]["eq"], serde_yaml::Value::from(7));
    }

    #[test]
    fn interpolate_yaml_leaves_unresolved_capture_as_text() {
        let ctx = make_ctx(&[], &[]);
        let input = serde_yaml::Value::from("{{ capture.missing }}");
        assert_eq!(
            interpolate_yaml(&input, &ctx),
            serde_yaml::Value::from("{{ capture.missing }}")
        );
    }

    fn make_string_ctx(env: &[(&str, &str)], captures: &[(&str, &str)]) -> Context {
        Context::with_values(
            env.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            captures
                .iter()
                .map(|(k, v)| (k.to_string(), json!(v)))
                .collect(),
            HashSet::new(),
        )
    }

    // --- Basic interpolation ---

    #[test]
    fn interpolate_env_variable() {
        let ctx = make_string_ctx(&[("base_url", "http://localhost:3000")], &[]);
        assert_eq!(
            interpolate("{{ env.base_url }}/health", &ctx),
            "http://localhost:3000/health"
        );
    }

    #[test]
    fn interpolate_capture_variable() {
        let ctx = make_string_ctx(&[], &[("user_id", "usr_123")]);
        assert_eq!(
            interpolate("/users/{{ capture.user_id }}", &ctx),
            "/users/usr_123"
        );
    }

    #[test]
    fn interpolate_builtin_uuid() {
        let ctx = make_string_ctx(&[], &[]);
        let result = interpolate("{{ $uuid }}", &ctx);
        assert_ne!(result, "{{ $uuid }}");
        assert_eq!(result.len(), 36);
    }

    #[test]
    fn interpolate_builtin_random_hex() {
        let ctx = make_string_ctx(&[], &[]);
        let result = interpolate("prefix_{{ $random_hex(6) }}@test.com", &ctx);
        assert!(result.starts_with("prefix_"));
        assert!(result.ends_with("@test.com"));
        // 6 hex chars between
        assert_eq!(result.len(), "prefix_".len() + 6 + "@test.com".len());
    }

    #[test]
    fn interpolate_builtin_timestamp() {
        let ctx = make_string_ctx(&[], &[]);
        let result = interpolate("{{ $timestamp }}", &ctx);
        let ts: i64 = result.parse().unwrap();
        assert!(ts > 1_000_000_000);
    }

    // --- Multiple variables ---

    #[test]
    fn interpolate_multiple_variables() {
        let ctx = make_string_ctx(
            &[("base_url", "http://localhost:3000")],
            &[("token", "abc123")],
        );
        let result = interpolate("{{ env.base_url }}/api?token={{ capture.token }}", &ctx);
        assert_eq!(result, "http://localhost:3000/api?token=abc123");
    }

    // --- Missing variables ---

    #[test]
    fn missing_env_variable_preserved() {
        let ctx = make_string_ctx(&[], &[]);
        let result = interpolate("{{ env.missing }}", &ctx);
        assert_eq!(result, "{{ env.missing }}");
    }

    #[test]
    fn missing_capture_variable_preserved() {
        let ctx = make_string_ctx(&[], &[]);
        let result = interpolate("{{ capture.missing }}", &ctx);
        assert_eq!(result, "{{ capture.missing }}");
    }

    // --- No interpolation needed ---

    #[test]
    fn no_templates_unchanged() {
        let ctx = make_string_ctx(&[], &[]);
        assert_eq!(interpolate("plain text", &ctx), "plain text");
    }

    #[test]
    fn empty_string() {
        let ctx = make_string_ctx(&[], &[]);
        assert_eq!(interpolate("", &ctx), "");
    }

    // --- Whitespace handling ---

    #[test]
    fn extra_whitespace_in_template() {
        let ctx = make_string_ctx(&[("x", "val")], &[]);
        assert_eq!(interpolate("{{  env.x  }}", &ctx), "val");
        assert_eq!(interpolate("{{env.x}}", &ctx), "val");
    }

    // --- JSON interpolation ---

    #[test]
    fn interpolate_json_string() {
        let ctx = make_string_ctx(&[("name", "Alice")], &[]);
        let val = json!("Hello {{ env.name }}");
        let result = interpolate_json(&val, &ctx);
        assert_eq!(result, json!("Hello Alice"));
    }

    #[test]
    fn interpolate_json_object() {
        let ctx = make_string_ctx(&[("email", "a@b.com")], &[]);
        let val = json!({"email": "{{ env.email }}", "count": 5});
        let result = interpolate_json(&val, &ctx);
        assert_eq!(result["email"], "a@b.com");
        assert_eq!(result["count"], 5); // numbers unchanged
    }

    #[test]
    fn interpolate_json_nested() {
        let ctx = make_string_ctx(&[("city", "NYC")], &[]);
        let val = json!({"user": {"address": {"city": "{{ env.city }}"}}});
        let result = interpolate_json(&val, &ctx);
        assert_eq!(result["user"]["address"]["city"], "NYC");
    }

    #[test]
    fn interpolate_json_array() {
        let ctx = make_string_ctx(&[("tag", "test")], &[]);
        let val = json!(["{{ env.tag }}", "static"]);
        let result = interpolate_json(&val, &ctx);
        assert_eq!(result[0], "test");
        assert_eq!(result[1], "static");
    }

    #[test]
    fn interpolate_json_preserves_non_strings() {
        let ctx = make_string_ctx(&[], &[]);
        let val = json!({"num": 42, "bool": true, "null": null});
        let result = interpolate_json(&val, &ctx);
        assert_eq!(result, val);
    }

    // --- Type-aware capture interpolation in JSON ---

    #[test]
    fn interpolate_json_preserves_number_capture() {
        let ctx = make_ctx(&[], &[("count", json!(42))]);
        let val = json!({"count": "{{ capture.count }}"});
        let result = interpolate_json(&val, &ctx);
        assert_eq!(result["count"], json!(42));
        assert!(result["count"].is_number());
    }

    #[test]
    fn interpolate_json_preserves_bool_capture() {
        let ctx = make_ctx(&[], &[("active", json!(true))]);
        let val = json!({"active": "{{ capture.active }}"});
        let result = interpolate_json(&val, &ctx);
        assert_eq!(result["active"], json!(true));
        assert!(result["active"].is_boolean());
    }

    #[test]
    fn interpolate_json_mixed_string_stays_string() {
        let ctx = make_ctx(&[], &[("count", json!(42))]);
        let val = json!("count is {{ capture.count }}");
        let result = interpolate_json(&val, &ctx);
        assert_eq!(result, json!("count is 42"));
    }

    #[test]
    fn interpolate_capture_number_in_url_becomes_string() {
        let ctx = make_ctx(&[], &[("id", json!(42))]);
        let result = interpolate("/users/{{ capture.id }}", &ctx);
        assert_eq!(result, "/users/42");
    }

    #[test]
    fn interpolate_json_preserves_count_transform_number() {
        let ctx = make_ctx(&[], &[("tags", json!(["alpha", "beta", "gamma"]))]);
        let val = json!({"count": "{{ capture.tags | count }}"});
        let result = interpolate_json(&val, &ctx);
        assert_eq!(result["count"], json!(3));
        assert!(result["count"].is_number());
    }

    #[test]
    fn interpolate_json_preserves_first_transform_type() {
        let ctx = make_ctx(&[], &[("users", json!([{"id": "usr_1"}, {"id": "usr_2"}]))]);
        let val = json!({"user": "{{ capture.users | first }}"});
        let result = interpolate_json(&val, &ctx);
        assert_eq!(result["user"], json!({"id": "usr_1"}));
        assert!(result["user"].is_object());
    }

    #[test]
    fn interpolate_json_preserves_split_transform_array() {
        let ctx = make_ctx(&[], &[("body", json!("plain text response"))]);
        let val = json!({"words": "{{ capture.body | split(' ') }}"});
        let result = interpolate_json(&val, &ctx);
        assert_eq!(result["words"], json!(["plain", "text", "response"]));
        assert!(result["words"].is_array());
    }

    #[test]
    fn env_builtins_and_quoted_text_take_transforms_and_keep_their_type() {
        let ctx = make_ctx(
            &[
                ("limit", "10"),
                ("ratio", "0.5"),
                ("debug", "true"),
                ("name", "a b"),
            ],
            &[],
        );
        let body = json!({
            "limit": "{{ env.limit | to_int }}",
            "ratio": "{{env.ratio|to_float}}",
            "debug": " {{ env.debug | to_bool }} ",
            "as_text": "{{ env.limit }}",
            "in_text": "max {{ env.limit | to_int }}",
            "path": "{{ env.name | urlencode }}",
            "n": "{{ $random_int(5, 5) | to_int }}",
            "piped": "{{ '1|2' | split('|') | count }}",
            "flag": "{{ 'TRUE' | to_bool }}"
        });
        let (out, unresolved) = ctx.collect_unresolved(|| interpolate_json(&body, &ctx));
        assert!(unresolved.is_empty(), "{unresolved:?}");
        assert_eq!(
            out,
            json!({
                "limit": 10,
                "ratio": 0.5,
                "debug": true,
                "as_text": "10",
                "in_text": "max 10",
                "path": "a%20b",
                "n": 5,
                "piped": 2,
                "flag": true
            })
        );

        // A transform that fails, an unknown one, a missing source: unresolved.
        let (out, unresolved) = ctx.collect_unresolved(|| {
            interpolate_json(
                &json!({
                    "a": "{{ env.name | to_int }}",
                    "b": "{{ env.limit | nope }}",
                    "c": "{{ env.gone | to_int }}",
                    "d": "{{ capture. }}"
                }),
                &ctx,
            )
        });
        assert_eq!(out["a"], json!("{{ env.name | to_int }}"));
        assert_eq!(
            unresolved,
            vec![
                "env.name | to_int",
                "env.limit | nope",
                "env.gone | to_int",
                "capture."
            ]
        );
    }

    #[test]
    fn pipeline_source_is_the_part_before_the_first_transform() {
        assert_eq!(pipeline_source("env.port | to_int"), "env.port");
        assert_eq!(pipeline_source("$choice(a|b) | to_bool"), "$choice(a|b)");
        assert_eq!(pipeline_source("'x|y'"), "'x|y'");
        assert_eq!(pipeline_source("$uuid"), "$uuid");
    }

    #[test]
    fn interpolate_json_preserves_to_int_transform_number() {
        let ctx = make_ctx(&[], &[("status_text", json!("204"))]);
        let val = json!({"status": "{{ capture.status_text | to_int }}"});
        let result = interpolate_json(&val, &ctx);
        assert_eq!(result["status"], json!(204));
        assert!(result["status"].is_number());
    }

    #[test]
    fn interpolate_join_transform_in_string_context() {
        let ctx = make_ctx(&[], &[("tags", json!(["alpha", "beta", "gamma"]))]);
        let result = interpolate("tags={{ capture.tags | join('|') }}", &ctx);
        assert_eq!(result, "tags=alpha|beta|gamma");
    }

    #[test]
    fn interpolate_replace_and_to_string_in_string_context() {
        let ctx = make_ctx(
            &[],
            &[("body", json!("plain text response")), ("code", json!(204))],
        );
        let result = interpolate(
            "body={{ capture.body | replace(' response', '') }} code={{ capture.code | to_string }}",
            &ctx,
        );
        assert_eq!(result, "body=plain text code=204");
    }

    #[test]
    fn invalid_capture_transform_is_preserved() {
        let ctx = make_ctx(&[], &[("name", json!("alice"))]);
        let result = interpolate("{{ capture.name | first }}", &ctx);
        assert_eq!(result, "{{ capture.name | first }}");
    }

    #[test]
    fn split_pipeline_ignores_pipes_inside_join_arguments() {
        assert_eq!(
            split_pipeline("tags | join('|') | count"),
            vec!["tags", "join('|')", "count"]
        );
    }

    // --- Header interpolation ---

    #[test]
    fn interpolate_headers_basic() {
        let ctx = make_string_ctx(&[], &[("token", "xyz")]);
        let mut headers = HashMap::new();
        headers.insert("Authorization".into(), "Bearer {{ capture.token }}".into());
        headers.insert("Accept".into(), "application/json".into());

        let result = interpolate_headers(&headers, &ctx);
        assert_eq!(result.get("Authorization").unwrap(), "Bearer xyz");
        assert_eq!(result.get("Accept").unwrap(), "application/json");
    }

    #[test]
    fn interpolate_string_map_preserves_order() {
        let ctx = make_string_ctx(&[("prefix", "user"), ("value", "ok")], &[("name", "alice")]);
        let values = IndexMap::from([
            (
                "{{ env.prefix }}_name".to_string(),
                "{{ capture.name }}".to_string(),
            ),
            ("static".to_string(), "{{ env.value }}".to_string()),
        ]);

        let result = interpolate_string_map(&values, &ctx);
        let pairs: Vec<_> = result.into_iter().collect();

        assert_eq!(
            pairs,
            vec![
                ("user_name".to_string(), "alice".to_string()),
                ("static".to_string(), "ok".to_string()),
            ]
        );
    }

    // --- Unknown expressions ---

    #[test]
    fn unknown_expression_preserved() {
        let ctx = make_string_ctx(&[], &[]);
        let result = interpolate("{{ something.else }}", &ctx);
        assert_eq!(result, "{{ something.else }}");
    }

    // --- Context creation ---

    #[test]
    fn context_new_is_empty() {
        let ctx = Context::new();
        assert!(ctx.env.is_empty());
        assert!(ctx.captures.is_empty());
    }

    // --- Unresolved template detection ---

    #[test]
    fn find_unresolved_no_templates() {
        assert!(find_unresolved("plain text").is_empty());
        assert!(find_unresolved("http://localhost:3000/health").is_empty());
    }

    #[test]
    fn find_unresolved_capture() {
        let result = find_unresolved("/api/{{ capture.package_id }}/items");
        assert_eq!(result, vec!["capture.package_id"]);
    }

    #[test]
    fn find_unresolved_env() {
        let result = find_unresolved("{{ env.base_url }}/health");
        assert_eq!(result, vec!["env.base_url"]);
    }

    #[test]
    fn find_unresolved_multiple() {
        let result =
            find_unresolved("{{ env.base_url }}/{{ capture.id }}?token={{ capture.token }}");
        assert_eq!(result, vec!["env.base_url", "capture.id", "capture.token"]);
    }

    #[test]
    fn find_unresolved_in_json_nested() {
        let val = json!({
            "url": "{{ env.base_url }}/api",
            "data": {
                "id": "{{ capture.item_id }}",
                "count": 5
            },
            "tags": ["{{ capture.tag }}", "static"]
        });
        let mut result = find_unresolved_in_json(&val);
        result.sort();
        assert_eq!(
            result,
            vec!["capture.item_id", "capture.tag", "env.base_url"]
        );
    }

    #[test]
    fn find_unresolved_in_json_no_templates() {
        let val = json!({"name": "Alice", "count": 42, "active": true});
        assert!(find_unresolved_in_json(&val).is_empty());
    }

    // --- NAZ-242: classify_unresolved splits generic vs optional-unset ---

    #[test]
    fn classify_unresolved_separates_optional_unset_references() {
        let mut ctx = make_string_ctx(&[("base_url", "http://localhost")], &[]);
        ctx.optional_unset.insert("maybe".into());

        let raw = vec![
            "env.base_url".to_string(),
            "capture.maybe".to_string(),
            "capture.typo".to_string(),
        ];
        let classification = classify_unresolved(&raw, &ctx);
        assert_eq!(classification.optional_unset_refs, vec!["maybe"]);
        assert_eq!(
            classification.unresolved,
            vec!["env.base_url", "capture.typo"]
        );
    }

    #[test]
    fn classify_unresolved_sees_through_pipeline_transforms() {
        // `{{ capture.maybe | to_string }}` must still classify on the
        // base name `maybe` — transforms don't change which variable
        // was referenced.
        let mut ctx = make_string_ctx(&[], &[]);
        ctx.optional_unset.insert("maybe".into());
        let raw = vec!["capture.maybe | to_string".to_string()];
        let c = classify_unresolved(&raw, &ctx);
        assert_eq!(c.optional_unset_refs, vec!["maybe"]);
        assert!(c.unresolved.is_empty());
    }

    #[test]
    fn classify_unresolved_without_optional_returns_all_as_unresolved() {
        let ctx = make_string_ctx(&[], &[]);
        let raw = vec!["env.missing".to_string(), "capture.none".to_string()];
        let c = classify_unresolved(&raw, &ctx);
        assert!(c.optional_unset_refs.is_empty());
        assert_eq!(c.unresolved, vec!["env.missing", "capture.none"]);
    }
}
