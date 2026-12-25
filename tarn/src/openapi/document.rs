//! Reads an OpenAPI document, in one file or several.

use crate::path_util::canonical;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// How many `$ref`s may lead to one another before it is a loop.
const MAX_REF_CHAIN: usize = 32;

/// A document and the files its `$ref`s name, directly or not.
pub(crate) struct Reader {
    /// The document itself is the first. A file that cannot be read is
    /// an error only where it is needed.
    files: Vec<(PathBuf, Result<Value, String>)>,
}

/// A part of the document and the file it is in, which its `$ref`s are
/// relative to.
#[derive(Clone, Copy)]
pub(crate) struct Located<'a> {
    pub(crate) file: usize,
    pub(crate) value: &'a Value,
}

impl<'a> Located<'a> {
    /// `value`, which is in the same file.
    pub(crate) fn with(self, value: &'a Value) -> Located<'a> {
        Located { value, ..self }
    }
}

/// Read one file, JSON or YAML.
pub(crate) fn read_file(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot be read: {e}"))?;
    serde_json::from_str(&text).or_else(|_| {
        let value: serde_yaml::Value =
            serde_yaml::from_str(&text).map_err(|e| format!("is not JSON or YAML: {e}"))?;
        json_value(value)
    })
}

/// YAML as JSON. A key that is a number, such as the status `200:`,
/// becomes its text.
fn json_value(value: serde_yaml::Value) -> Result<Value, String> {
    Ok(match value {
        serde_yaml::Value::Sequence(items) => items
            .into_iter()
            .map(json_value)
            .collect::<Result<Vec<_>, _>>()?
            .into(),
        serde_yaml::Value::Mapping(map) => map
            .into_iter()
            .map(|(key, value)| {
                let key = match json_value(key)? {
                    Value::String(key) => key,
                    key @ (Value::Number(_) | Value::Bool(_)) => key.to_string(),
                    _ => return Err("has a key that is not text".to_string()),
                };
                Ok((key, json_value(value)?))
            })
            .collect::<Result<serde_json::Map<_, _>, _>>()?
            .into(),
        serde_yaml::Value::Tagged(tagged) => json_value(tagged.value)?,
        scalar => serde_json::to_value(scalar).map_err(|e| e.to_string())?,
    })
}

impl Reader {
    pub(crate) fn open(path: &Path) -> Result<Self, String> {
        let document = read_file(path)?;
        let mut files = vec![(canonical(path), Ok(document))];
        let mut known: HashSet<PathBuf> = files.iter().map(|(path, _)| path.clone()).collect();
        let mut next = 0;
        while next < files.len() {
            let mut references = Vec::new();
            if let (_, Ok(value)) = &files[next] {
                collect_file_refs(value, &mut references);
            }
            for reference in references {
                let path = relative_to(&files[next].0, &reference);
                if known.insert(path.clone()) {
                    let content = read_file(&path);
                    files.push((path, content));
                }
            }
            next += 1;
        }
        Ok(Self { files })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.files[0].0
    }

    pub(crate) fn files(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().map(|(path, _)| path.as_path())
    }

    pub(crate) fn root(&self) -> Located<'_> {
        static NOTHING: Value = Value::Null;
        Located {
            file: 0,
            value: self.files[0].1.as_ref().unwrap_or(&NOTHING),
        }
    }

    /// What `reference`, found in file `from`, names, and its address:
    /// the file and the JSON pointer in it.
    pub(crate) fn resolve(
        &self,
        from: usize,
        reference: &str,
    ) -> Result<(Located<'_>, String), String> {
        let (file_part, fragment) = reference.split_once('#').unwrap_or((reference, ""));
        if file_part.contains("://") {
            return Err(format!(
                "`$ref: {reference}` is a URL, which is not fetched; save it to a file next to the document"
            ));
        }
        let file = if file_part.is_empty() {
            from
        } else {
            let path = relative_to(&self.files[from].0, file_part);
            self.files
                .iter()
                .position(|(known, _)| *known == path)
                .ok_or_else(|| format!("`$ref: {reference}` names an unknown file"))?
        };
        let document = self.files[file]
            .1
            .as_ref()
            .map_err(|e| format!("`$ref: {reference}`: {} {e}", self.files[file].0.display()))?;
        let pointer = percent_decode(fragment);
        if !pointer.is_empty() && !pointer.starts_with('/') {
            return Err(format!(
                "`$ref: {reference}` names an anchor; only a path such as `#/components/schemas/User` is supported"
            ));
        }
        let value = document
            .pointer(&pointer)
            .ok_or_else(|| format!("`$ref: {reference}` leads to nothing"))?;
        Ok((Located { file, value }, pointer))
    }

    /// `at` itself, or what its `$ref` leads to.
    pub(crate) fn follow<'a>(&'a self, at: Located<'a>) -> Result<Located<'a>, String> {
        let mut at = at;
        for _ in 0..MAX_REF_CHAIN {
            match at.value.get("$ref").and_then(Value::as_str) {
                Some(reference) => at = self.resolve(at.file, reference)?.0,
                None => return Ok(at),
            }
        }
        Err("a `$ref` leads back to itself".into())
    }
}

/// The file part of every `$ref` to another file in `value`.
fn collect_file_refs(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(reference)) = map.get("$ref") {
                let file = reference.split('#').next().unwrap_or_default();
                if !file.is_empty() && !file.contains("://") {
                    found.push(file.to_string());
                }
            }
            map.values().for_each(|v| collect_file_refs(v, found));
        }
        Value::Array(items) => items.iter().for_each(|v| collect_file_refs(v, found)),
        _ => {}
    }
}

fn relative_to(file: &Path, reference: &str) -> PathBuf {
    let dir = file.parent().unwrap_or(Path::new("."));
    canonical(&dir.join(percent_decode(reference)))
}

/// Undo `%XX`. Text that is not valid UTF-8 afterwards is left as it was.
pub(super) fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = bytes
            .get(at + 1..at + 3)
            .filter(|_| bytes[at] == b'%')
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        decoded.push(hex.unwrap_or(bytes[at]));
        at += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8(decoded).unwrap_or_else(|_| text.to_string())
}
