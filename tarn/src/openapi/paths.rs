//! Matches URLs with the paths of an OpenAPI document.

use super::document::percent_decode;
use regex::Regex;
use serde_json::Value;

/// One segment of a path; the order is the order of preference.
#[derive(Debug, Clone)]
enum Segment {
    Literal(String),
    /// Text and parameters: `{name}.json`.
    Mixed(Regex),
    /// `{id}`
    Param,
}

/// A path of the document under one base path.
#[derive(Debug, Clone)]
pub(super) struct Template {
    segments: Vec<Segment>,
    /// The base path of no server: a test server often leaves it out.
    without_base: bool,
}

/// How exactly a template matches; less is better.
pub(super) type Rank = (bool, Vec<u8>);

impl Template {
    fn new(base: &str, path: &str, without_base: bool) -> Self {
        let segments = split(base)
            .chain(split(path))
            .map(|segment| Segment::new(&segment))
            .collect();
        Self {
            segments,
            without_base,
        }
    }

    /// `None` when `segments` do not match.
    pub(super) fn rank(&self, segments: &[String]) -> Option<Rank> {
        if self.segments.len() != segments.len() {
            return None;
        }
        let kinds = self
            .segments
            .iter()
            .zip(segments)
            .map(|(template, actual)| template.rank(actual))
            .collect::<Option<Vec<u8>>>()?;
        Some((self.without_base, kinds))
    }
}

impl Segment {
    fn new(text: &str) -> Self {
        let mut pattern = String::from("^");
        let mut rest = text;
        let mut params = 0;
        while let Some((before, after)) = rest.split_once('{') {
            let Some((_, after)) = after.split_once('}') else {
                break;
            };
            pattern.push_str(&regex::escape(before));
            pattern.push_str("(.+)");
            params += 1;
            rest = after;
        }
        if params == 0 {
            return Segment::Literal(text.to_string());
        }
        if params == 1 && pattern == "^(.+)" && rest.is_empty() {
            return Segment::Param;
        }
        pattern.push_str(&regex::escape(rest));
        pattern.push('$');
        // Everything but the parameters is escaped, so it is valid.
        Regex::new(&pattern).map_or(Segment::Param, Segment::Mixed)
    }

    fn rank(&self, actual: &str) -> Option<u8> {
        match self {
            Segment::Literal(text) => (text == actual).then_some(0),
            Segment::Mixed(pattern) => pattern.is_match(actual).then_some(1),
            Segment::Param => (!actual.is_empty()).then_some(2),
        }
    }
}

/// The segments of a path; a slash at its end does not count.
fn split(path: &str) -> impl Iterator<Item = String> + '_ {
    let path = path.trim_start_matches('/').trim_end_matches('/');
    path.split('/')
        .filter(move |_| !path.is_empty())
        .map(str::to_string)
}

/// The segments of the path of `url`, decoded.
pub(super) fn segments_of_url(url: &str) -> Vec<String> {
    let path = path_of(url);
    split(&path)
        .map(|segment| percent_decode(&segment))
        .collect()
}

/// The path of a URL, absolute or not, without query and fragment.
pub(super) fn path_of(url: &str) -> String {
    let url = url.split(['?', '#']).next().unwrap_or_default();
    let after_scheme = url.split_once("://").map(|(_, rest)| rest);
    match after_scheme.or_else(|| url.strip_prefix("//")) {
        Some(rest) => rest
            .find('/')
            .map_or(String::from("/"), |at| rest[at..].to_string()),
        None => format!("/{}", url.trim_start_matches("./").trim_start_matches('/')),
    }
}

/// `path` under the base path of each of `servers`, and by itself.
pub(super) fn templates(path: &str, servers: &[Value]) -> Vec<Template> {
    let mut bases: Vec<String> = Vec::new();
    for server in servers {
        let base = path_of(&server_url(server));
        let base = base.trim_end_matches('/').to_string();
        if !bases.contains(&base) {
            bases.push(base);
        }
    }
    let has_plain = servers.is_empty() || bases.iter().any(String::is_empty);
    let mut templates: Vec<Template> = bases
        .iter()
        .map(|base| Template::new(base, path, false))
        .collect();
    if servers.is_empty() || !has_plain {
        templates.push(Template::new("", path, !servers.is_empty()));
    }
    templates
}

/// The URL of a server. A variable that stands for more than a segment,
/// such as the whole host, is replaced with its default; others are left
/// to match any value: `/{version}`.
fn server_url(server: &Value) -> String {
    let mut url = server
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let variables = server.get("variables").and_then(Value::as_object);
    for (name, variable) in variables.into_iter().flatten() {
        let default = variable.get("default").and_then(Value::as_str);
        if let Some(default) = default.filter(|d| d.is_empty() || d.contains('/')) {
            url = url.replace(&format!("{{{name}}}"), default);
        }
    }
    url
}
