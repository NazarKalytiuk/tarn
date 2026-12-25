//! The API's OpenAPI 3 document as a contract: which operation a request
//! belongs to, and whether its response is what the document says.
//!
//! - [`document`]: reads the document and the files it refers to
//! - [`paths`]: matches a URL with the paths of the document
//! - [`schema`]: turns a schema of the document into a JSON Schema
//! - [`contract`]: checks the steps of a test file
//! - [`coverage`]: which operations a run has reached

pub mod contract;
pub mod coverage;
pub(crate) mod document;
mod paths;
mod schema;

use crate::error::TarnError;
use crate::http::{is_json_media_type, HttpResponse};
use document::{Located, Reader};
use jsonschema::Validator;
use paths::{Rank, Template};
use schema::Dialect;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::SystemTime;

/// Verbs of a path item, in the order of the specification. (`query` is
/// new in OpenAPI 3.2.)
pub(crate) const VERBS: [&str; 9] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace", "query",
];

/// An OpenAPI 3 document, ready to be matched with requests.
pub struct Spec {
    reader: Reader,
    dialect: Dialect,
    operations: Vec<Operation>,
    /// Compiled schemas, by operation, response and media type.
    validators: Mutex<HashMap<(usize, usize, usize), Compiled>>,
}

/// A compiled schema, or why it cannot be used.
type Compiled = Arc<Result<Validator, String>>;

impl std::fmt::Debug for Spec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spec")
            .field("path", &self.reader.path())
            .field("operations", &self.operations.len())
            .finish_non_exhaustive()
    }
}

/// `paths.<path>.<method>` of the document.
#[derive(Debug)]
pub struct Operation {
    /// In upper case.
    pub method: String,
    /// As written: `/users/{id}`.
    pub path: String,
    pub id: Option<String>,
    responses: Vec<ResponseSpec>,
    /// Its path under each base path of its servers, and as it is.
    templates: Vec<Template>,
}

impl Operation {
    /// `GET /users/{id}`
    pub fn name(&self) -> String {
        format!("{} {}", self.method, self.path)
    }

    /// The status keys of its responses: `200`, `4XX`, `default`.
    pub fn statuses(&self) -> impl Iterator<Item = &str> {
        self.responses.iter().map(|r| r.status.as_str())
    }

    /// Where the response documented for `status` is: under the code
    /// itself, else its class, else `default`.
    pub fn response_for(&self, status: u16) -> Option<usize> {
        let class = format!("{}XX", status / 100);
        [status.to_string(), class, "default".to_string()]
            .iter()
            .find_map(|key| {
                self.responses
                    .iter()
                    .position(|r| r.status.eq_ignore_ascii_case(key))
            })
    }
}

#[derive(Debug)]
struct ResponseSpec {
    status: String,
    /// Names of the headers it must have.
    required_headers: Vec<String>,
    content: Vec<MediaSpec>,
}

#[derive(Debug)]
struct MediaSpec {
    /// `application/json`, `application/*` or `*/*`.
    range: String,
    /// The schema and the file it is in.
    schema: Option<(usize, Value)>,
}

/// What came of looking for the operation of a request.
#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    Operation(usize),
    /// The path is there, with these methods only.
    OtherMethods(Vec<String>),
    Nothing,
}

impl Spec {
    /// The document at `path`. It is read once per process, and again
    /// after one of its files changed.
    pub fn load(path: &Path) -> Result<Arc<Spec>, TarnError> {
        let path = &crate::path_util::canonical(path);
        type Loaded = HashMap<PathBuf, (Vec<Stamp>, Arc<Spec>)>;
        static LOADED: OnceLock<Mutex<Loaded>> = OnceLock::new();

        let mut loaded = LOADED
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((stamps, spec)) = loaded.get(path) {
            if *stamps == stamps_of(spec.files()) {
                return Ok(spec.clone());
            }
        }
        let spec = Arc::new(Self::read(path).map_err(|problem| {
            TarnError::Config(format!("OpenAPI document {}: {problem}", path.display()))
        })?);
        loaded.insert(
            path.to_path_buf(),
            (stamps_of(spec.files()), Arc::clone(&spec)),
        );
        Ok(spec)
    }

    fn read(path: &Path) -> Result<Self, String> {
        let reader = Reader::open(path)?;
        let dialect = Dialect::of(reader.root().value)?;
        let operations = read_operations(&reader)?;
        Ok(Self {
            reader,
            dialect,
            operations,
            validators: Mutex::default(),
        })
    }

    /// The document and the files it refers to.
    pub fn files(&self) -> impl Iterator<Item = &Path> {
        self.reader.files()
    }

    pub fn operations(&self) -> &[Operation] {
        &self.operations
    }

    pub fn by_id(&self, id: &str) -> Option<usize> {
        self.operations
            .iter()
            .position(|operation| operation.id.as_deref() == Some(id))
    }

    /// The operation a request to `url` with `method` belongs to. Of
    /// several paths that match, the one with literal segments where the
    /// others have parameters.
    pub fn find(&self, method: &str, url: &str) -> Found {
        let segments = paths::segments_of_url(url);
        let mut best: Option<(Rank, usize)> = None;
        let mut other_methods = Vec::new();
        for (index, operation) in self.operations.iter().enumerate() {
            let rank = operation
                .templates
                .iter()
                .filter_map(|template| template.rank(&segments))
                .min();
            let Some(rank) = rank else { continue };
            if !operation.method.eq_ignore_ascii_case(method) {
                if !other_methods.contains(&operation.method) {
                    other_methods.push(operation.method.clone());
                }
            } else if best.as_ref().is_none_or(|(known, _)| rank < *known) {
                best = Some((rank, index));
            }
        }
        match best {
            Some((_, index)) => Found::Operation(index),
            None if other_methods.is_empty() => Found::Nothing,
            None => Found::OtherMethods(other_methods),
        }
    }

    /// Check a response of operation `index`. Returns what it was found to
    /// be, or what is wrong with it.
    pub fn check(&self, index: usize, response: &HttpResponse) -> Result<String, String> {
        let operation = &self.operations[index];
        let status = response.status;
        if operation.responses.is_empty() {
            return Ok(format!("{status}, no responses are documented"));
        }
        let Some(position) = operation.response_for(status) else {
            let documented: Vec<&str> = operation.statuses().collect();
            return Err(format!(
                "status {status} is not documented, only {}",
                documented.join(", ")
            ));
        };
        let documented = &operation.responses[position];
        let missing: Vec<&str> = documented
            .required_headers
            .iter()
            .filter(|name| {
                let mut present = response.headers.keys();
                !present.any(|key| key.eq_ignore_ascii_case(name))
            })
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "the {status} response has no required header {}",
                missing.join(", ")
            ));
        }
        // These never have a body, whatever is documented for them.
        let bodiless = response.method.eq_ignore_ascii_case("HEAD") || matches!(status, 204 | 304);
        if documented.content.is_empty() || bodiless {
            return Ok(status.to_string());
        }
        let ranges = || {
            let ranges: Vec<&str> = documented.content.iter().map(|m| &*m.range).collect();
            ranges.join(", ")
        };
        if response.body_bytes.is_empty() {
            return Err(format!(
                "the {status} response has no body; documented is {}",
                ranges()
            ));
        }
        let Some(content_type) = crate::http::content_type_header(&response.headers) else {
            return Err(format!(
                "the {status} response has no Content-Type; documented is {}",
                ranges()
            ));
        };
        let Some(media) = documented.media_for(content_type) else {
            return Err(format!(
                "the {status} response is {content_type}; documented is {}",
                ranges()
            ));
        };
        let passed = format!("{status} {content_type}");
        if !is_json_media_type(content_type) {
            return Ok(passed);
        }
        let Some(validator) = self.validator(index, position, media) else {
            return Ok(passed);
        };
        let validator = validator.as_ref().as_ref().map_err(|problem| {
            format!("the schema of the {status} response cannot be used: {problem}")
        })?;
        let body: Value = serde_json::from_slice(&response.body_bytes)
            .map_err(|e| format!("the body of the {status} response is not JSON: {e}"))?;
        match crate::assert::body::schema_violations(validator, &body) {
            None => Ok(passed),
            Some(violations) => Err(format!(
                "the body of the {status} response does not match its schema: {violations}"
            )),
        }
    }

    /// The compiled schema of a media type; `None` when it has none.
    fn validator(&self, operation: usize, response: usize, media: usize) -> Option<Compiled> {
        let (file, schema) = self.operations[operation].responses[response].content[media]
            .schema
            .as_ref()?;
        let mut validators = self
            .validators
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let compiled = validators
            .entry((operation, response, media))
            .or_insert_with(|| {
                let at = Located {
                    file: *file,
                    value: schema,
                };
                Arc::new(schema::compile(&self.reader, self.dialect, at))
            });
        Some(Arc::clone(compiled))
    }
}

impl ResponseSpec {
    /// The most specific media range `content_type` falls in.
    fn media_for(&self, content_type: &str) -> Option<usize> {
        let essence = |text: &str| {
            let essence = text.split(';').next().unwrap_or_default();
            essence.trim().to_ascii_lowercase()
        };
        let actual = essence(content_type);
        let any_subtype = format!("{}/*", actual.split('/').next().unwrap_or_default());
        [actual, any_subtype, "*/*".to_string()]
            .iter()
            .find_map(|range| {
                self.content
                    .iter()
                    .position(|m| essence(&m.range) == *range)
            })
    }
}

/// Changes when a file does.
type Stamp = Option<(SystemTime, u64)>;

fn stamps_of<'a>(files: impl Iterator<Item = &'a Path>) -> Vec<Stamp> {
    files
        .map(|file| {
            let metadata = std::fs::metadata(file).ok()?;
            Some((metadata.modified().ok()?, metadata.len()))
        })
        .collect()
}

fn read_operations(reader: &Reader) -> Result<Vec<Operation>, String> {
    let root = reader.root();
    let mut operations = Vec::new();
    let Some(paths) = root.value.get("paths").and_then(Value::as_object) else {
        return Ok(operations);
    };
    for (path, item) in paths {
        let item = reader
            .follow(root.with(item))
            .map_err(|e| format!("path {path}: {e}"))?;
        for verb in VERBS {
            let Some(definition) = item.value.get(verb) else {
                continue;
            };
            let servers = [definition, item.value, root.value]
                .into_iter()
                .find_map(|owner| owner.get("servers").and_then(Value::as_array));
            let method = verb.to_ascii_uppercase();
            let responses = read_responses(reader, item.with(definition))
                .map_err(|e| format!("{method} {path}: {e}"))?;
            operations.push(Operation {
                templates: paths::templates(path, servers.map_or(&[], Vec::as_slice)),
                method,
                path: path.clone(),
                id: definition
                    .get("operationId")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                responses,
            });
        }
    }
    Ok(operations)
}

fn read_responses(reader: &Reader, operation: Located<'_>) -> Result<Vec<ResponseSpec>, String> {
    let responses = operation.value.get("responses").and_then(Value::as_object);
    responses
        .into_iter()
        .flatten()
        .filter(|(status, _)| !status.starts_with("x-"))
        .map(|(status, response)| {
            let response = reader.follow(operation.with(response))?;
            Ok(ResponseSpec {
                status: status.clone(),
                required_headers: required_headers(reader, response)?,
                content: read_content(reader, response)?,
            })
        })
        .collect()
}

fn required_headers(reader: &Reader, response: Located<'_>) -> Result<Vec<String>, String> {
    let mut required = Vec::new();
    let headers = response.value.get("headers").and_then(Value::as_object);
    for (name, header) in headers.into_iter().flatten() {
        // `Content-Type` is described by `content`, and ignored here.
        let header = reader.follow(response.with(header))?;
        let is_required = header.value.get("required") == Some(&Value::Bool(true));
        if is_required && !name.eq_ignore_ascii_case("content-type") {
            required.push(name.clone());
        }
    }
    Ok(required)
}

fn read_content(reader: &Reader, response: Located<'_>) -> Result<Vec<MediaSpec>, String> {
    let content = response.value.get("content").and_then(Value::as_object);
    content
        .into_iter()
        .flatten()
        .map(|(range, media)| {
            let media = reader.follow(response.with(media))?;
            Ok(MediaSpec {
                range: range.clone(),
                schema: media.value.get("schema").map(|s| (media.file, s.clone())),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
