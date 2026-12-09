//! Renders a normalized test file as YAML in the style Tarn's docs and
//! examples are written in, which `serde_yaml`'s own emitter does not
//! produce (it single-quotes strings, does not indent block sequences,
//! expands `tags: [smoke]`, and puts no blank lines between steps):
//!
//! * strings are plain where YAML reads them back as the same string,
//!   double-quoted otherwise; multi-line strings are literal blocks (`|`);
//!   templates (`"{{ env.base_url }}/users"`) and JSONPath (`"$.id"`) are
//!   always quoted, and so is a string with a space inside `[...]` or
//!   `{...}`;
//! * block sequences are indented under their key;
//! * a short sequence of scalars is written inline (`tags: [smoke, auth]`),
//!   and so is a short JSONPath assertion (`"$.id": { type: string }`);
//! * a blank line separates top-level sections, steps, and named tests.
//!
//! The output always reads back as the value it was rendered from; the
//! tests check that over every `.tarn.yaml` in the repository.

use serde_yaml::{Mapping, Value};

/// Lines longer than this are not written inline.
const MAX_INLINE_WIDTH: usize = 80;
const INDENT: usize = 2;

/// `value` as YAML text ending in a newline, or `None` when it holds
/// something this emitter does not write (a collection used as a mapping
/// key), for which the caller falls back to `serde_yaml`.
pub fn to_yaml(value: &Value) -> Option<String> {
    let mut out = String::new();
    match value {
        Value::Mapping(map) if !map.is_empty() => {
            block_mapping(map, 0, &[], &mut out)?;
        }
        Value::Sequence(seq) if !seq.is_empty() => {
            block_sequence(seq, 0, &[], &mut out)?;
        }
        other => {
            out.push_str(&inline_value(other, Flow::Block)?);
            out.push('\n');
        }
    }
    Some(out)
}

/// Where in the file a collection sits, as the keys leading to it; a
/// sequence item adds `"-"`.
type Path<'a> = [&'a str];

/// A blank line between the entries of the file's root mapping that span
/// several lines, between named tests, and between steps.
fn spaced(path: &Path) -> bool {
    matches!(
        path,
        [] | ["tests"] | ["setup" | "teardown" | "steps"] | ["tests", _, "steps" | "teardown"]
    )
}

fn block_mapping(map: &Mapping, indent: usize, path: &Path, out: &mut String) -> Option<()> {
    let pad = " ".repeat(indent);
    let mut previous_multiline = false;
    for (index, (key, value)) in map.iter().enumerate() {
        let key_text = key_text(key)?;
        let mut entry = String::new();
        entry.push_str(&pad);
        entry.push_str(&key_text);
        entry.push(':');
        let key_name = key.as_str().unwrap_or("");
        let child_path: Vec<&str> = path.iter().copied().chain([key_name]).collect();
        value_after_key(value, indent, &child_path, &mut entry)?;
        let multiline = entry.matches('\n').count() > 1;
        if index > 0 && spaced(path) && (multiline || previous_multiline || !path.is_empty()) {
            out.push('\n');
        }
        out.push_str(&entry);
        previous_multiline = multiline;
    }
    Some(())
}

/// The rest of a `key:` line and the lines under it.
fn value_after_key(value: &Value, indent: usize, path: &Path, out: &mut String) -> Option<()> {
    let line_start = out.rfind('\n').map_or(0, |i| i + 1);
    let used = out.len() - line_start;
    if let Some(inline) = inline_collection(value, path, used + 1) {
        out.push(' ');
        out.push_str(&inline);
        out.push('\n');
        return Some(());
    }
    match untagged(value) {
        (tag, Value::Mapping(map)) if !map.is_empty() => {
            push_tag(tag, out);
            out.push('\n');
            block_mapping(map, indent + INDENT, path, out)
        }
        (tag, Value::Sequence(seq)) if !seq.is_empty() => {
            push_tag(tag, out);
            out.push('\n');
            block_sequence(seq, indent + INDENT, path, out)
        }
        _ => scalar_after_indicator(value, indent + INDENT, out),
    }
}

fn block_sequence(seq: &[Value], indent: usize, path: &Path, out: &mut String) -> Option<()> {
    let pad = " ".repeat(indent);
    let item_path: Vec<&str> = path.iter().copied().chain(["-"]).collect();
    for (index, item) in seq.iter().enumerate() {
        if index > 0 && spaced(path) {
            out.push('\n');
        }
        match untagged(item) {
            (None, Value::Mapping(map)) if !map.is_empty() => {
                // `- ` takes the place of the first entry's indentation.
                let mut body = String::new();
                block_mapping(map, indent + INDENT, &item_path, &mut body)?;
                out.push_str(&pad);
                out.push_str("- ");
                out.push_str(&body[indent + INDENT..]);
            }
            (None, Value::Sequence(inner)) if !inner.is_empty() => {
                let mut body = String::new();
                block_sequence(inner, indent + INDENT, &item_path, &mut body)?;
                out.push_str(&pad);
                out.push_str("- ");
                out.push_str(&body[indent + INDENT..]);
            }
            _ => {
                out.push_str(&pad);
                out.push('-');
                if let Some(inline) = inline_collection(item, &item_path, indent + 2) {
                    out.push(' ');
                    out.push_str(&inline);
                    out.push('\n');
                } else {
                    scalar_after_indicator(item, indent + INDENT, out)?;
                }
            }
        }
    }
    Some(())
}

/// A scalar (or empty collection) after `key:` or `-`: on the same line,
/// or as a literal block indented to `content_indent`.
fn scalar_after_indicator(value: &Value, content_indent: usize, out: &mut String) -> Option<()> {
    if let Value::String(text) = value {
        if let Some((header, body)) = literal_block(text) {
            out.push(' ');
            out.push_str(header);
            out.push('\n');
            let pad = " ".repeat(content_indent);
            for line in body.split('\n') {
                if !line.is_empty() {
                    out.push_str(&pad);
                    out.push_str(line);
                }
                out.push('\n');
            }
            return Some(());
        }
    }
    out.push(' ');
    out.push_str(&inline_value(value, Flow::Block)?);
    out.push('\n');
    Some(())
}

/// A literal block's header and its lines (without the final line
/// break), when `text` can be written as one and read back unchanged.
fn literal_block(text: &str) -> Option<(&'static str, &str)> {
    if !text.contains('\n') {
        return None;
    }
    let trailing = text.len() - text.trim_end_matches('\n').len();
    let (header, body) = match trailing {
        0 => ("|-", text),
        1 => ("|", &text[..text.len() - 1]),
        // Keeping several trailing line breaks (`|+`) would make the
        // blank line before the next section part of the string.
        _ => return None,
    };
    let readable = body
        .chars()
        .all(|c| c == '\n' || c == '\t' || !is_special(c));
    // The first line sets the block's indentation, so it cannot start
    // with a space; a line of only spaces would be read back empty.
    let first_line = body.split('\n').next().unwrap_or("");
    let indent_safe = !first_line.is_empty() && !first_line.starts_with([' ', '\t']);
    let no_blank_with_spaces = body
        .split('\n')
        .all(|line| line.is_empty() || !line.trim().is_empty());
    (readable && indent_safe && no_blank_with_spaces).then_some((header, body))
}

/// A collection written inline, when the path calls for it and it fits.
fn inline_collection(value: &Value, path: &Path, used: usize) -> Option<String> {
    let text = match value {
        Value::Sequence(seq) if !seq.is_empty() && seq.iter().all(is_inline_scalar) => {
            flow_sequence(seq)?
        }
        Value::Mapping(map) if !map.is_empty() && is_jsonpath_assertion(path) => {
            let all_inline = map.values().all(|v| {
                is_inline_scalar(v)
                    || matches!(v, Value::Sequence(s) if s.iter().all(is_inline_scalar))
            });
            if !all_inline {
                return None;
            }
            let entries = map
                .iter()
                .map(|(k, v)| {
                    let value = match v {
                        Value::Sequence(seq) => flow_sequence(seq)?,
                        other => inline_value(other, Flow::Inside)?,
                    };
                    Some(format!("{}: {value}", flow_key_text(k)?))
                })
                .collect::<Option<Vec<_>>>()?;
            format!("{{ {} }}", entries.join(", "))
        }
        _ => return None,
    };
    (used + text.len() <= MAX_INLINE_WIDTH).then_some(text)
}

/// A JSONPath assertion's operators: the value under a `"$..."` key of
/// `assert.body`.
fn is_jsonpath_assertion(path: &Path) -> bool {
    matches!(path, [.., "assert", "body", key] if key.starts_with('$'))
}

fn flow_sequence(seq: &[Value]) -> Option<String> {
    let items = seq
        .iter()
        .map(|item| inline_value(item, Flow::Inside))
        .collect::<Option<Vec<_>>>()?;
    Some(format!("[{}]", items.join(", ")))
}

fn is_inline_scalar(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => true,
        Value::String(text) => !text.contains('\n'),
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Flow {
    /// On a line of its own or after `key:` / `-`.
    Block,
    /// Inside `[...]` or `{...}`, where `,[]{}` end a plain scalar.
    Inside,
}

/// A scalar, or an empty collection, on one line.
fn inline_value(value: &Value, flow: Flow) -> Option<String> {
    Some(match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(text) => string_text(text, flow),
        Value::Sequence(seq) if seq.is_empty() => "[]".to_string(),
        Value::Mapping(map) if map.is_empty() => "{}".to_string(),
        Value::Tagged(tagged) => {
            format!("{} {}", tagged.tag, inline_value(&tagged.value, flow)?)
        }
        Value::Sequence(_) | Value::Mapping(_) => return None,
    })
}

fn untagged(value: &Value) -> (Option<&serde_yaml::value::Tag>, &Value) {
    match value {
        Value::Tagged(tagged) => (Some(&tagged.tag), &tagged.value),
        other => (None, other),
    }
}

fn push_tag(tag: Option<&serde_yaml::value::Tag>, out: &mut String) {
    if let Some(tag) = tag {
        out.push(' ');
        out.push_str(&tag.to_string());
    }
}

fn key_text(key: &Value) -> Option<String> {
    match key {
        Value::Sequence(_) | Value::Mapping(_) | Value::Tagged(_) => None,
        other => inline_value(other, Flow::Block),
    }
}

fn flow_key_text(key: &Value) -> Option<String> {
    match key {
        Value::String(text) => Some(string_text(text, Flow::Inside)),
        Value::Sequence(_) | Value::Mapping(_) | Value::Tagged(_) => None,
        other => inline_value(other, Flow::Inside),
    }
}

fn string_text(text: &str, flow: Flow) -> String {
    let quoted_by_style = text.starts_with('$')
        || text.contains("{{")
        || (flow == Flow::Inside && text.contains(' '));
    if !quoted_by_style && is_plain_safe(text, flow) {
        text.to_string()
    } else {
        double_quoted(text)
    }
}

/// Words YAML 1.1 readers take as booleans; quoted so the file means the
/// same to them as to Tarn.
const YAML11_BOOLEANS: &[&str] = &[
    "y", "Y", "yes", "Yes", "YES", "n", "N", "no", "No", "NO", "on", "On", "ON", "off", "Off",
    "OFF",
];

/// Whether `text` can be written without quotes: it reads back as the
/// same string (not a number, boolean, null, mapping, comment, anchor,
/// trimmed...), shows every character as itself, and means the same to
/// YAML 1.1 readers.
fn is_plain_safe(text: &str, flow: Flow) -> bool {
    if text.chars().any(is_special) || YAML11_BOOLEANS.contains(&text) {
        return false;
    }
    // `,[]{}` end a plain scalar inside `[...]` and `{...}`.
    if flow == Flow::Inside && text.contains([',', '[', ']', '{', '}']) {
        return false;
    }
    matches!(serde_yaml::from_str::<Value>(text), Ok(Value::String(read)) if read == text)
}

/// Characters that are not printed as themselves in YAML: control
/// characters (tab and line break included), and Unicode line separators.
fn is_special(c: char) -> bool {
    c.is_control() || matches!(c, '\u{2028}' | '\u{2029}' | '\u{feff}')
}

fn double_quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            c if is_special(c) => {
                let code = c as u32;
                if code <= 0xff {
                    out.push_str(&format!("\\x{code:02X}"));
                } else {
                    out.push_str(&format!("\\u{code:04X}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Value {
        serde_yaml::from_str(text).unwrap_or_else(|e| panic!("{e}\n{text}"))
    }

    fn roundtrip(value: &Value) -> String {
        let text = to_yaml(value).expect("renders");
        assert_eq!(&parse(&text), value, "read back differently:\n{text}");
        text
    }

    #[test]
    fn writes_the_house_style() {
        let source = r#"
name: "Users"
tags: ["smoke", "users"]
env: { base_url: "http://localhost:3000" }
steps:
  - name: "Create"
    request:
      method: POST
      url: "{{ env.base_url }}/users"
      body: { name: "Jane", "active": true, count: 2, address: { city: Kyiv } }
    capture: { id: "$.id" }
    assert:
      status: 201
      body:
        "$.name": { eq: "Jane Doe", type: string }
        "$.tags": { length: 2 }
  - name: "Script"
    script: "local x = 1\n\nassert(x == 1)\n"
    description: "tab\there"
    tags: [yes, "on"]
"#;
        let expected = r#"name: Users
tags: [smoke, users]

env:
  base_url: http://localhost:3000

steps:
  - name: Create
    request:
      method: POST
      url: "{{ env.base_url }}/users"
      body:
        name: Jane
        active: true
        count: 2
        address:
          city: Kyiv
    capture:
      id: "$.id"
    assert:
      status: 201
      body:
        "$.name": { eq: "Jane Doe", type: string }
        "$.tags": { length: 2 }

  - name: Script
    script: |
      local x = 1

      assert(x == 1)
    description: "tab\there"
    tags: ["yes", "on"]
"#;
        let value = parse(source);
        assert_eq!(roundtrip(&value), expected);
    }

    #[test]
    fn separates_named_tests_and_their_steps() {
        let value = parse(
            "name: t\ntests:\n  a:\n    steps:\n      - name: one\n        request: { method: GET, url: x }\n      - name: two\n        request: { method: GET, url: x }\n  b:\n    steps:\n      - name: three\n        request: { method: GET, url: x }\n",
        );
        let expected = "name: t\n\ntests:\n  a:\n    steps:\n      - name: one\n        request:\n          method: GET\n          url: x\n\n      - name: two\n        request:\n          method: GET\n          url: x\n\n  b:\n    steps:\n      - name: three\n        request:\n          method: GET\n          url: x\n";
        assert_eq!(roundtrip(&value), expected);
    }

    /// Every awkward string reads back as itself, as a value, as a key,
    /// inside a sequence, and inside a JSONPath assertion.
    #[test]
    fn strings_read_back_unchanged() {
        let cases = [
            "",
            " ",
            " lead",
            "trail ",
            "yes",
            "No",
            "on",
            "OFF",
            "y",
            "true",
            "False",
            "null",
            "~",
            "1",
            "-1",
            "1.5",
            "1e3",
            "0x1F",
            "0o17",
            ".inf",
            "-.nan",
            "12:30",
            "2026-01-01",
            "a: b",
            "a:b",
            "ends:",
            "a #b",
            "a#b",
            "#x",
            "- x",
            "-x",
            "? x",
            "[x",
            "]x",
            "{x",
            "x}",
            "a, b",
            "a,b",
            "&anchor",
            "*alias",
            "!tag",
            "|",
            ">",
            "'q'",
            "\"q\"",
            "it's",
            "say \"hi\"",
            "back\\slash",
            "a: b\\c",
            "\\d+ #x",
            "%x",
            "@x",
            "`x`",
            "{{ env.x }}",
            "Bearer {{ capture.t }}",
            "$.id",
            "$uuid",
            "tab\there",
            "cr\rhere",
            "nul\0x",
            "bell\u{7}",
            "del\u{7f}",
            "line\u{2028}sep",
            "\u{feff}bom",
            "é ü 中文 😀",
            "http://x:3000/a?b=c#frag",
            "multi\nline",
            "multi\nline\n",
            "trail\n\n",
            "\nlead",
            " lead\nx",
            "a\n  \nb",
            "a\n\nb\n",
            "\tindent\nx",
            "x\n  indented\n",
            "only\n",
        ];
        for text in cases {
            let s = Value::String(text.to_string());
            let mut map = Mapping::new();
            map.insert(s.clone(), s.clone());
            map.insert(
                Value::String("seq".into()),
                Value::Sequence(vec![s.clone(), s.clone()]),
            );
            let mut assertion = Mapping::new();
            assertion.insert(Value::String("eq".into()), s.clone());
            assertion.insert(Value::String("in".into()), Value::Sequence(vec![s.clone()]));
            let mut body = Mapping::new();
            body.insert(Value::String("$.x".into()), Value::Mapping(assertion));
            let mut assert_map = Mapping::new();
            assert_map.insert(Value::String("body".into()), Value::Mapping(body));
            let mut step = Mapping::new();
            step.insert(Value::String("assert".into()), Value::Mapping(assert_map));
            map.insert(
                Value::String("steps".into()),
                Value::Sequence(vec![Value::Mapping(step), s]),
            );
            roundtrip(&Value::Mapping(map));
        }
    }

    #[test]
    fn non_string_scalars_and_empty_collections_read_back_unchanged() {
        let value = parse(
            "a: null\nb: true\nc: -3\nd: 2.5\ne: 18446744073709551615\nf: []\ng: {}\nh: [1, null, false, 2.0]\n1: one\ntrue: yes-key\n",
        );
        roundtrip(&value);
    }

    #[test]
    fn nested_sequences_and_tags_read_back_unchanged() {
        roundtrip(&parse(
            "a:\n  - - 1\n    - [2, 3]\n  - - name: x\n      v: 1\n  - !custom 5\n",
        ));
    }

    #[test]
    fn long_collections_are_not_written_inline() {
        let long: Vec<Value> = (0..30).map(|i| Value::String(format!("tag{i}"))).collect();
        let mut map = Mapping::new();
        map.insert(Value::String("tags".into()), Value::Sequence(long));
        let text = roundtrip(&Value::Mapping(map));
        assert!(text.starts_with("tags:\n  - tag0\n"), "{text}");
    }

    #[test]
    fn a_collection_key_is_left_to_serde_yaml() {
        let value = parse("? [a, b]\n: c\n");
        assert_eq!(to_yaml(&value), None);
    }

    /// The emitter reads back every Tarn file in the repository unchanged,
    /// and writing its output again changes nothing.
    #[test]
    fn every_repository_test_file_reads_back_unchanged() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap();
        let mut files = Vec::new();
        for dir in [
            "examples",
            "tarn/init-scaffolds",
            "tarn/tests",
            "editors/vscode/tests",
        ] {
            collect(&root.join(dir), &mut files);
        }
        assert!(files.len() > 30, "found only {} files", files.len());
        for file in files {
            let source = std::fs::read_to_string(&file).unwrap();
            let Ok(value) = serde_yaml::from_str::<Value>(&source) else {
                continue; // fixtures of broken YAML
            };
            let Some(text) = to_yaml(&value) else {
                continue;
            };
            let read: Value = serde_yaml::from_str(&text)
                .unwrap_or_else(|e| panic!("{}: {e}\n{text}", file.display()));
            assert_eq!(read, value, "{}:\n{text}", file.display());
            assert_eq!(
                to_yaml(&read).as_deref(),
                Some(text.as_str()),
                "{}",
                file.display()
            );
        }
    }

    fn collect(dir: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if !path.ends_with("node_modules") && !path.ends_with(".vscode-test") {
                    collect(&path, files);
                }
            } else if path.to_string_lossy().ends_with(".tarn.yaml") {
                files.push(path);
            }
        }
    }
}
