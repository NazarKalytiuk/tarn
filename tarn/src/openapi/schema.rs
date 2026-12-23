//! Turns a schema of an OpenAPI document into a JSON Schema of its own.
//!
//! What a schema refers to is copied next to it, so it no longer needs
//! the document. On the way it is adapted to responses: what is
//! `writeOnly` is not required in them, and `nullable` of OpenAPI 3.0,
//! which JSON Schema does not know, is written out.

use super::document::{Located, Reader};
use jsonschema::{Draft, Validator};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

/// Which JSON Schema the schemas of the document are written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Dialect {
    /// OpenAPI 3.0: Draft 4 with changes.
    V30,
    /// OpenAPI 3.1 and later: Draft 2020-12.
    V31,
}

impl Dialect {
    pub(super) fn of(document: &Value) -> Result<Self, String> {
        if document.get("swagger").is_some() {
            return Err("is Swagger 2.0; convert it to OpenAPI 3 first".into());
        }
        // YAML reads `openapi: 3.1` as a number.
        let version = match document.get("openapi") {
            Some(Value::String(version)) => version.clone(),
            Some(Value::Number(version)) => version.to_string(),
            _ => return Err("has no `openapi: 3.x` version, so it is not OpenAPI 3".into()),
        };
        if version == "3.0" || version.starts_with("3.0.") {
            Ok(Dialect::V30)
        } else if version.starts_with("3.") {
            Ok(Dialect::V31)
        } else {
            Err(format!("is OpenAPI {version}; only OpenAPI 3 is supported"))
        }
    }

    fn draft(self) -> Draft {
        match self {
            Dialect::V30 => Draft::Draft4,
            Dialect::V31 => Draft::Draft202012,
        }
    }
}

/// Keywords with one schema (or, for `items`, a list of them).
const SCHEMAS: [&str; 13] = [
    "items",
    "additionalItems",
    "additionalProperties",
    "contains",
    "not",
    "if",
    "then",
    "else",
    "propertyNames",
    "unevaluatedItems",
    "unevaluatedProperties",
    "contentSchema",
    "prefixItems",
];

/// Keywords with a list of schemas.
const SCHEMA_LISTS: [&str; 3] = ["allOf", "anyOf", "oneOf"];

/// Keywords with a schema per name.
const SCHEMA_MAPS: [&str; 3] = ["properties", "patternProperties", "dependentSchemas"];

/// Keywords left out: definitions are copied where they are referred to,
/// `$id` would change what references are relative to, and the others say
/// nothing about a value.
const DROPPED: [&str; 9] = [
    "$defs",
    "definitions",
    "$id",
    "id",
    "$schema",
    "example",
    "examples",
    "xml",
    "externalDocs",
];

pub(super) fn compile(
    reader: &Reader,
    dialect: Dialect,
    schema: Located<'_>,
) -> Result<Validator, String> {
    let schema = Bundle::new(reader, dialect).build(schema)?;
    jsonschema::options()
        .with_draft(dialect.draft())
        .should_validate_formats(true)
        // OpenAPI 3.0 has these; Draft 4 does not check them.
        .with_format("uuid", is_uuid)
        .with_format("date", is_date)
        .build(&schema)
        .map_err(|e| {
            let at = e.instance_path().to_string();
            if at.is_empty() {
                e.to_string()
            } else {
                format!("{e} (at {at})")
            }
        })
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36 && uuid::Uuid::try_parse(text).is_ok()
}

/// `2026-01-31`
fn is_date(text: &str) -> bool {
    text.len() == 10 && chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok()
}

struct Bundle<'a> {
    reader: &'a Reader,
    dialect: Dialect,
    /// Name in `definitions` of each schema referred to, by its address.
    names: HashMap<(usize, String), String>,
    /// Those not copied yet.
    pending: Vec<(String, Located<'a>)>,
}

impl<'a> Bundle<'a> {
    fn new(reader: &'a Reader, dialect: Dialect) -> Self {
        Self {
            reader,
            dialect,
            names: HashMap::new(),
            pending: Vec::new(),
        }
    }

    fn build(mut self, schema: Located<'a>) -> Result<Value, String> {
        let root = self.convert(schema)?;
        let mut definitions = Map::new();
        while let Some((name, target)) = self.pending.pop() {
            let converted = self.convert(target)?;
            definitions.insert(name, converted);
        }
        // Draft 4 ignores what is next to a `$ref`, so the root is not one.
        Ok(json!({ "allOf": [root], "definitions": definitions }))
    }

    fn convert(&mut self, schema: Located<'a>) -> Result<Value, String> {
        // `true` and `false` are schemas in OpenAPI 3.1.
        let Some(map) = schema.value.as_object() else {
            return Ok(schema.value.clone());
        };
        let mut converted = Map::new();
        for (keyword, value) in map {
            let key = keyword.as_str();
            if DROPPED.contains(&key) {
                continue;
            }
            let value = if key == "$ref" {
                let reference = value.as_str().ok_or("a `$ref` is not text")?;
                Value::String(self.refer(schema.file, reference)?)
            } else if SCHEMAS.contains(&key) || SCHEMA_LISTS.contains(&key) {
                self.convert_each(schema.with(value))?
            } else if SCHEMA_MAPS.contains(&key) {
                self.convert_map(schema.with(value))?
            } else if key == "required" {
                match self.required(schema, value) {
                    Some(required) => required,
                    None => continue,
                }
            } else {
                value.clone()
            };
            converted.insert(keyword.clone(), value);
        }
        let nullable = map.get("nullable") == Some(&Value::Bool(true));
        Ok(if nullable && self.dialect == Dialect::V30 {
            or_null(converted)
        } else {
            Value::Object(converted)
        })
    }

    /// A schema or a list of schemas.
    fn convert_each(&mut self, at: Located<'a>) -> Result<Value, String> {
        match at.value {
            Value::Array(items) => items
                .iter()
                .map(|item| self.convert(at.with(item)))
                .collect::<Result<Vec<_>, _>>()
                .map(Value::Array),
            _ => self.convert(at),
        }
    }

    fn convert_map(&mut self, at: Located<'a>) -> Result<Value, String> {
        let Some(map) = at.value.as_object() else {
            return Ok(at.value.clone());
        };
        map.iter()
            .map(|(name, schema)| Ok((name.clone(), self.convert(at.with(schema))?)))
            .collect::<Result<Map<_, _>, String>>()
            .map(Value::Object)
    }

    /// The reference to the copy of what `reference` names.
    fn refer(&mut self, file: usize, reference: &str) -> Result<String, String> {
        let (target, pointer) = self.reader.resolve(file, reference)?;
        let next = format!("s{}", self.names.len());
        let address = (target.file, pointer);
        let name = match self.names.get(&address) {
            Some(name) => name.clone(),
            None => {
                self.names.insert(address, next.clone());
                self.pending.push((next.clone(), target));
                next
            }
        };
        Ok(format!("#/definitions/{name}"))
    }

    /// `required` without the `writeOnly` properties, which a response
    /// does not have. `None` when nothing is left: Draft 4 has no empty
    /// list.
    fn required(&self, schema: Located<'a>, required: &Value) -> Option<Value> {
        let Some(names) = required.as_array() else {
            return Some(required.clone());
        };
        let properties = schema.value.get("properties");
        let mut kept: Vec<Value> = Vec::new();
        for name in names {
            let property = properties
                .zip(name.as_str())
                .and_then(|(properties, name)| properties.get(name));
            let write_only = property.is_some_and(|p| self.is_write_only(schema.with(p)));
            if !write_only && !kept.contains(name) {
                kept.push(name.clone());
            }
        }
        (!kept.is_empty()).then_some(Value::Array(kept))
    }

    fn is_write_only(&self, property: Located<'a>) -> bool {
        let flagged = |value: &Value| value.get("writeOnly") == Some(&Value::Bool(true));
        flagged(property.value)
            || self
                .reader
                .follow(property)
                .is_ok_and(|target| flagged(target.value))
    }
}

/// `schema` or `null`, for `nullable: true`.
fn or_null(mut schema: Map<String, Value>) -> Value {
    let composed = ["$ref", "allOf", "anyOf", "oneOf", "not"]
        .iter()
        .any(|keyword| schema.contains_key(*keyword));
    let one_type = schema.get("type").and_then(Value::as_str);
    match one_type.map(str::to_string) {
        // Violations of a plain type read better than those of `anyOf`.
        Some(one_type) if !composed => {
            schema.insert("type".into(), json!([one_type, "null"]));
            if let Some(Value::Array(values)) = schema.get_mut("enum") {
                if !values.contains(&Value::Null) {
                    values.push(Value::Null);
                }
            }
            Value::Object(schema)
        }
        _ => json!({ "anyOf": [{ "type": "null" }, schema] }),
    }
}
