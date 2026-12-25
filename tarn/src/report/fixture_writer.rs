//! Per-step fixture writer used by the runner after every HTTP round
//! trip. Companion to [`crate::fixtures`], which owns the on-disk path
//! layout this module writes into.
//!
//! The writer is opt-in from the runner side — callers pass
//! [`FixtureWriteConfig`] into [`RunOptions`](crate::runner::RunOptions).
//! When fixtures are disabled the helper functions in this module are
//! never called.
//!
//! ## Redaction
//!
//! Every string field (URLs, header values, JSON payloads) is routed
//! through the existing redaction helpers in
//! [`crate::report::redaction`] so secrets recorded in the regular
//! JSON report are redacted the same way inside fixture files. We
//! pick up both file-level redaction rules (`redaction:` block) and
//! dynamically-harvested secret values (env vars, capture values that
//! were added to the file's redaction watch list).
//!
//! ## Retention
//!
//! [`write_step_fixture`] prunes older history entries after every
//! write so the per-step directory never holds more than
//! `config.retention` rolling-history files (on top of
//! `latest-passed.json`). Pruning is best-effort: a file that cannot be
//! removed now is removed after a later write.
//!
//! ## Speed
//!
//! The runner records through a [`FixtureRecorder`], which writes on a
//! thread of its own.

use crate::assert::types::{RequestInfo, ResponseInfo, StepResult};
use crate::fixtures::{step_fixture_dir, LATEST_PASSED_FILENAME};
use crate::model::RedactionConfig;
use crate::report::redaction::{redact_headers, sanitize_json, sanitize_string};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::thread::JoinHandle;

/// Options controlling the fixture writer behaviour.
///
/// Passed through `RunOptions` so both the sequential and the parallel
/// runners read the same settings. When `enabled` is false the runner
/// skips every fixture-write call entirely.
#[derive(Debug, Clone)]
pub struct FixtureWriteConfig {
    /// Master switch. The CLI flips this off via `--no-fixtures`.
    pub enabled: bool,
    /// Absolute path to the workspace root the fixtures are written
    /// under: the root of the project the run belongs to
    /// ([`crate::project::Project`]).
    pub workspace_root: PathBuf,
    /// How many rolling-history fixtures to keep per step, on top of
    /// `latest-passed.json`. The CLI overrides this via
    /// `--fixture-retention`.
    pub retention: usize,
}

impl Default for FixtureWriteConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            workspace_root: PathBuf::from("."),
            retention: crate::fixtures::DEFAULT_RETENTION,
        }
    }
}

/// Per-step fixture payload. Serialised into the step directory as
/// `<millis>-<nonce>.json` plus (for a passing step) a copy at
/// `latest-passed.json`.
///
/// Field order is stable — the LSP reads these files back and tests
/// pin on the envelope shape. Added fields must be optional (via
/// `#[serde(default, skip_serializing_if = "Option::is_none")]`) so
/// older readers continue to parse newer writes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fixture {
    /// RFC3339 / ISO 8601 timestamp (UTC) the fixture was captured.
    pub recorded_at: String,
    /// Redacted request payload. Mirrors the shape of the JSON
    /// report's `request` object.
    pub request: FixtureRequest,
    /// Redacted response payload, or `null` when the step never
    /// produced one (connection error, unresolved template, etc.).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<FixtureResponse>,
    /// Captures produced by the step, keyed by capture name. Empty
    /// when the step declared no captures or never got far enough to
    /// extract them.
    #[serde(default)]
    pub captures: serde_json::Map<String, Value>,
    /// Whether the step passed every assertion.
    pub passed: bool,
    /// Optional human-readable failure message. Populated when
    /// `passed` is false; the LSP uses it for the fallback message in
    /// `tarn.explainFailure`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_message: Option<String>,
    /// Duration in milliseconds the runner recorded for the step.
    #[serde(default)]
    pub duration_ms: u64,
}

/// Subset of [`RequestInfo`] captured inside the fixture. We drop the
/// `multipart` block because the fixture is JSON and multipart file
/// references are not round-trippable across machines anyway.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureRequest {
    pub method: String,
    pub url: String,
    pub headers: std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

/// Subset of [`ResponseInfo`] captured inside the fixture.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FixtureResponse {
    pub status: u16,
    pub headers: std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

/// Build a [`Fixture`] from the runner's per-step state, applying
/// redaction in the same shape the JSON report already uses.
pub fn build_fixture(
    result: &StepResult,
    redaction: &RedactionConfig,
    secret_values: &[String],
) -> Fixture {
    let (request, response) = if let Some(req) = result.request_info.as_ref() {
        (
            redact_request(req, redaction, secret_values),
            result
                .response_info
                .as_ref()
                .map(|r| redact_response(r, redaction, secret_values)),
        )
    } else {
        (empty_request(), None)
    };

    // Carry the captures produced by the step. The runner-side
    // `captures_set` is just the key list; the full value map lives
    // on the enclosing `TestResult`, so we fetch the strings here and
    // sanitise them individually in `build_fixture_captures`.
    let captures = serde_json::Map::new();

    let failure_message = result
        .assertion_results
        .iter()
        .find(|a| !a.passed)
        .map(|a| sanitize_string(&a.message, &redaction.replacement, secret_values));

    Fixture {
        recorded_at: Utc::now().to_rfc3339(),
        request,
        response,
        captures,
        passed: result.passed,
        failure_message,
        duration_ms: result.duration_ms,
    }
}

/// Populate `fixture.captures` from the runner's shared map, taking
/// only the keys the step actually set and redacting string-type
/// values that overlap with the current secret list.
pub fn attach_captures(
    fixture: &mut Fixture,
    captures: &HashMap<String, Value>,
    captures_set: &[String],
    redaction: &RedactionConfig,
    secret_values: &[String],
) {
    for name in captures_set {
        if let Some(value) = captures.get(name) {
            let sanitised = sanitize_json(value, &redaction.replacement, secret_values);
            fixture.captures.insert(name.clone(), sanitised);
        }
    }
}

fn empty_request() -> FixtureRequest {
    FixtureRequest {
        method: String::new(),
        url: String::new(),
        headers: std::collections::BTreeMap::new(),
        body: None,
    }
}

fn redact_request(
    request: &RequestInfo,
    redaction: &RedactionConfig,
    secret_values: &[String],
) -> FixtureRequest {
    FixtureRequest {
        method: request.method.clone(),
        url: sanitize_string(&request.url, &redaction.replacement, secret_values),
        headers: redact_headers(&request.headers, redaction, secret_values),
        body: request
            .body
            .as_ref()
            .map(|b| sanitize_json(b, &redaction.replacement, secret_values)),
    }
}

fn redact_response(
    response: &ResponseInfo,
    redaction: &RedactionConfig,
    secret_values: &[String],
) -> FixtureResponse {
    FixtureResponse {
        status: response.status,
        headers: redact_headers(&response.headers, redaction, secret_values),
        body: response
            .body
            .as_ref()
            .map(|b| sanitize_json(b, &redaction.replacement, secret_values)),
    }
}

/// Persist a fixture for a single step.
///
/// Returns `Ok(())` on success, or the first filesystem error
/// encountered. The runner treats write failures as soft errors
/// (logged to stderr, run continues) because a missing fixture never
/// blocks a pass/fail result.
///
/// This runs once per step, so every file operation counts, and a write
/// to a temporary file that then replaces the real one costs several
/// times as much as a plain write. The files are written in place: the
/// history file first, then its copy in `latest-passed.json`, so one of
/// the two is always complete. A reader that meets a file still being
/// written, or cut off by a crash, takes the newest complete one from the
/// history.
pub fn write_step_fixture(
    config: &FixtureWriteConfig,
    file_path: &Path,
    test: &str,
    step_index: usize,
    fixture: &Fixture,
) -> std::io::Result<()> {
    let encoded = serde_json::to_vec_pretty(fixture)?;
    let dir = step_fixture_dir(&config.workspace_root, file_path, test, step_index);
    let history = match history_files(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&dir)?;
            Vec::new()
        }
        found => found?,
    };

    let name = next_history_filename(history.last());
    std::fs::write(dir.join(name), &encoded)?;
    let excess = (history.len() + 1).saturating_sub(config.retention.max(1));
    for old in &history[..excess] {
        let _ = std::fs::remove_file(dir.join(old));
    }

    if fixture.passed {
        std::fs::write(dir.join(LATEST_PASSED_FILENAME), &encoded)?;
    }
    Ok(())
}

/// The names of a step's history files, oldest first.
fn history_files(step_dir: &Path) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(step_dir)? {
        let Ok(name) = entry?.file_name().into_string() else {
            continue;
        };
        if history_millis(&name).is_some() {
            names.push(name);
        }
    }
    names.sort_unstable();
    Ok(names)
}

/// When a history file was recorded; `None` for any other file.
fn history_millis(name: &str) -> Option<i64> {
    let (millis, suffix) = name.strip_suffix(".json")?.split_once('-')?;
    let is_history = millis.len() == 13
        && millis.bytes().all(|b| b.is_ascii_digit())
        && suffix.bytes().all(|b| b.is_ascii_hexdigit());
    is_history.then(|| millis.parse().ok())?
}

/// The next history filename after `newest`.
///
/// Uses the UTC millisecond timestamp, moved past the newest entry when
/// the clock has not (two writes in one millisecond, a clock set back),
/// so lexicographic sort equals the order of writing. The random suffix
/// prevents collisions between two runs at the same time.
fn next_history_filename(newest: Option<&String>) -> String {
    let after = newest.and_then(|name| history_millis(name)).unwrap_or(0) + 1;
    let millis = Utc::now().timestamp_millis().max(after);
    let suffix: u32 = rand::random();
    format!("{:013}-{:08x}.json", millis, suffix)
}

/// How many fixtures may wait for the disk before the run waits for it.
const PENDING_FIXTURES: usize = 64;

/// Records the fixtures of one file's run on a thread of its own, in the
/// order of the steps, so that a step does not wait for the disk.
///
/// Dropping it waits until everything is on disk.
pub struct FixtureRecorder {
    /// `None` once no more fixtures come.
    pending: Option<SyncSender<PendingFixture>>,
    thread: Option<JoinHandle<()>>,
}

struct PendingFixture {
    test: String,
    step_index: usize,
    fixture: Fixture,
}

impl FixtureRecorder {
    pub fn start(config: &FixtureWriteConfig, file_path: &str) -> Self {
        let (pending, fixtures) = sync_channel::<PendingFixture>(PENDING_FIXTURES);
        let config = config.clone();
        let file_path = file_path.to_string();
        let thread = std::thread::spawn(move || {
            for PendingFixture {
                test,
                step_index,
                fixture,
            } in fixtures
            {
                let written =
                    write_step_fixture(&config, Path::new(&file_path), &test, step_index, &fixture);
                if let Err(err) = written {
                    eprintln!(
                        "tarn: fixture write failed for {file_path}::{test}::{step_index}: {err}"
                    );
                }
            }
        });
        Self {
            pending: Some(pending),
            thread: Some(thread),
        }
    }

    /// Hand over the fixture of a step that just ran.
    pub fn record(&self, test: &str, step_index: usize, fixture: Fixture) {
        if let Some(pending) = &self.pending {
            // Fails only when the thread panicked, which it reported.
            let _ = pending.send(PendingFixture {
                test: test.to_string(),
                step_index,
                fixture,
            });
        }
    }
}

impl Drop for FixtureRecorder {
    fn drop(&mut self) {
        self.pending = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Clear every fixture under a workspace, or under a single test file
/// path. Used by the LSP's `tarn.clearFixtures` command.
///
/// `file_path == None` removes `<root>/.tarn/fixtures/` entirely.
/// `file_path == Some(path)` removes the subtree for that file only.
pub fn clear_fixtures(root: &Path, file_path: Option<&Path>) -> std::io::Result<()> {
    let target = match file_path {
        Some(file) => {
            use crate::fixtures::file_path_hash;
            root.join(".tarn")
                .join("fixtures")
                .join(file_path_hash(root, file))
        }
        None => root.join(".tarn").join("fixtures"),
    };
    if target.exists() {
        std::fs::remove_dir_all(&target)?;
    }
    Ok(())
}

/// Read the most recent fixture on file for a step. Preference order:
///
/// 1. `latest-passed.json` — always returned when present. This is the
///    most useful signal for the LSP: the last known-good response.
/// 2. The newest history entry, regardless of pass/fail.
///
/// Returns `None` when neither is present or when neither parses as
/// JSON. Every I/O and parse failure collapses to `None` so the LSP
/// reader always gracefully degrades.
pub fn read_latest_fixture(
    root: &Path,
    file_path: &Path,
    test: &str,
    step_index: usize,
) -> Option<Fixture> {
    latest_in(&step_fixture_dir(root, file_path, test, step_index))
}

/// [`read_latest_fixture`] of a step's directory.
pub(crate) fn latest_in(step_dir: &Path) -> Option<Fixture> {
    latest_passed_in(step_dir).or_else(|| newest_in(step_dir, |_| true))
}

/// The step's last passing fixture, if any: `latest-passed.json`, or its
/// newest complete original in the history.
pub fn read_latest_passed_fixture(
    root: &Path,
    file_path: &Path,
    test: &str,
    step_index: usize,
) -> Option<Fixture> {
    latest_passed_in(&step_fixture_dir(root, file_path, test, step_index))
}

fn latest_passed_in(step_dir: &Path) -> Option<Fixture> {
    read_fixture_file(&step_dir.join(LATEST_PASSED_FILENAME))
        .or_else(|| newest_in(step_dir, |fixture| fixture.passed))
}

/// The step's most recent fixture, passed or failed: the newest history
/// entry that is complete.
pub fn read_newest_fixture(
    root: &Path,
    file_path: &Path,
    test: &str,
    step_index: usize,
) -> Option<Fixture> {
    newest_in(&step_fixture_dir(root, file_path, test, step_index), |_| {
        true
    })
}

/// The newest complete history entry that is `wanted`. One that is being
/// written, or was cut off by a crash, does not parse.
fn newest_in(step_dir: &Path, wanted: impl Fn(&Fixture) -> bool) -> Option<Fixture> {
    let history = history_files(step_dir).ok()?;
    let newest_first = history.iter().rev();
    newest_first
        .filter_map(|name| read_fixture_file(&step_dir.join(name)))
        .find(wanted)
}

/// Read the most recent fixture as a raw [`serde_json::Value`]. Used
/// by the LSP's JSONPath evaluator to reuse the existing
/// `RecordedResponseSource` contract without teaching it about the
/// strongly-typed [`Fixture`].
pub fn read_latest_response_value(
    root: &Path,
    file_path: &Path,
    test: &str,
    step_index: usize,
) -> Option<Value> {
    let fx = read_latest_fixture(root, file_path, test, step_index)?;
    fx.response.and_then(|r| r.body)
}

fn read_fixture_file(path: &Path) -> Option<Fixture> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice::<Fixture>(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assert::types::{AssertionResult, RequestInfo, ResponseInfo};
    use crate::fixtures::{file_path_hash, slugify_name};
    use std::collections::HashMap;
    use tempfile::TempDir;

    fn step_result_ok() -> StepResult {
        StepResult {
            name: "create user".into(),
            description: None,
            debug: false,
            passed: true,
            duration_ms: 42,
            assertion_results: vec![AssertionResult::pass("status", "200", "200")],
            request_info: Some(RequestInfo {
                method: "POST".into(),
                url: "http://x.test/users".into(),
                headers: HashMap::from([("X-Trace".into(), "leaky-secret".into())]),
                body: Some(serde_json::json!({"name": "leaky-secret"})),
                multipart: None,
                body_file: None,
            }),
            response_info: Some(ResponseInfo {
                status: 200,
                headers: HashMap::from([("content-type".into(), "application/json".into())]),
                body: Some(serde_json::json!({"id": 7, "token": "leaky-secret"})),
            }),
            error_category: None,
            response_status: Some(200),
            response_summary: Some("200 OK".into()),
            captures_set: vec!["user_id".into()],
            location: None,
            response_shape_mismatch: None,
            ..Default::default()
        }
    }

    #[test]
    fn build_fixture_redacts_strings_in_request_and_response() {
        let sr = step_result_ok();
        let redaction = RedactionConfig::default();
        let fx = build_fixture(&sr, &redaction, &["leaky-secret".into()]);

        assert!(fx.passed);
        let rep = &redaction.replacement;
        assert_eq!(fx.request.headers.get("X-Trace"), Some(rep));
        let body = fx.request.body.as_ref().unwrap();
        assert_eq!(body["name"], serde_json::Value::String(rep.clone()));
        let resp = fx.response.as_ref().unwrap();
        let resp_body = resp.body.as_ref().unwrap();
        assert_eq!(resp_body["token"], serde_json::Value::String(rep.clone()));
    }

    #[test]
    fn attach_captures_drops_unknown_names_and_redacts_values() {
        let sr = step_result_ok();
        let redaction = RedactionConfig::default();
        let mut fx = build_fixture(&sr, &redaction, &["leaky-secret".into()]);
        let mut all_captures = HashMap::new();
        all_captures.insert("user_id".to_string(), serde_json::json!(7));
        all_captures.insert("other".to_string(), serde_json::json!("should-not-appear"));
        attach_captures(&mut fx, &all_captures, &["user_id".into()], &redaction, &[]);
        assert_eq!(fx.captures.get("user_id"), Some(&serde_json::json!(7)));
        assert!(!fx.captures.contains_key("other"));
    }

    #[test]
    fn write_step_fixture_creates_directory_tree_and_latest_passed() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        let file = root.join("tests/users.tarn.yaml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "name: fixture\n").unwrap();

        let sr = step_result_ok();
        let fx = build_fixture(&sr, &RedactionConfig::default(), &[]);
        let config = FixtureWriteConfig {
            enabled: true,
            workspace_root: root.clone(),
            retention: 5,
        };

        write_step_fixture(&config, &file, "create user", 0, &fx).unwrap();

        let expected_dir = root
            .join(".tarn/fixtures")
            .join(file_path_hash(&root, &file))
            .join(slugify_name("create user"))
            .join("0");
        assert!(expected_dir.is_dir());
        let latest = expected_dir.join("latest-passed.json");
        assert!(latest.is_file(), "latest-passed missing");
        assert_eq!(history_files(&expected_dir).unwrap().len(), 1);
        assert_eq!(
            std::fs::read_dir(&expected_dir).unwrap().count(),
            2,
            "one history file, latest-passed.json and nothing else"
        );
    }

    /// A workspace with one test file, and a config that keeps `retention`.
    fn workspace(retention: usize) -> (TempDir, PathBuf, FixtureWriteConfig) {
        let tmp = TempDir::new().unwrap();
        let file = tmp.path().join("a.tarn.yaml");
        std::fs::write(&file, "name: x\n").unwrap();
        let config = FixtureWriteConfig {
            enabled: true,
            workspace_root: tmp.path().to_path_buf(),
            retention,
        };
        (tmp, file, config)
    }

    /// A passing fixture that `duration_ms` tells apart from others.
    fn numbered(n: u64) -> Fixture {
        let mut fixture = build_fixture(&step_result_ok(), &RedactionConfig::default(), &[]);
        fixture.duration_ms = n;
        fixture
    }

    #[test]
    fn writes_within_one_millisecond_keep_their_order() {
        let (tmp, file, config) = workspace(3);
        for n in 0..20 {
            write_step_fixture(&config, &file, "t", 0, &numbered(n)).unwrap();
        }
        let dir = step_fixture_dir(tmp.path(), &file, "t", 0);
        let kept: Vec<u64> = history_files(&dir)
            .unwrap()
            .iter()
            .map(|name| read_fixture_file(&dir.join(name)).unwrap().duration_ms)
            .collect();
        assert_eq!(kept, [17, 18, 19]);
        let latest = read_latest_passed_fixture(tmp.path(), &file, "t", 0).unwrap();
        assert_eq!(latest.duration_ms, 19);
    }

    #[test]
    fn a_name_comes_after_the_newest_one_even_when_the_clock_went_back() {
        let future = "9000000000000-0000abcd.json".to_string();
        let name = next_history_filename(Some(&future));
        assert_eq!(history_millis(&name), Some(9_000_000_000_001));
    }

    #[test]
    fn only_history_files_count_as_history() {
        assert_eq!(
            history_millis("1798068101167-1301da74.json"),
            Some(1_798_068_101_167)
        );
        for other in [
            "latest-passed.json",
            "_index.json",
            "request.json",
            "1798068101167-1301da74.tmp",
            "1798068101167.json",
            "179806810116x-1301da74.json",
            "1798068101167-nothex.json",
            "42-1301da74.json",
        ] {
            assert_eq!(history_millis(other), None, "{other}");
        }
    }

    #[test]
    fn the_newest_fixture_is_the_newest_complete_one() {
        let (tmp, file, config) = workspace(5);
        write_step_fixture(&config, &file, "t", 0, &numbered(1)).unwrap();
        let dir = step_fixture_dir(tmp.path(), &file, "t", 0);
        std::fs::write(
            dir.join("9000000000000-0000abcd.json"),
            "{\"recorded_at\": \"20",
        )
        .unwrap();
        let newest = read_newest_fixture(tmp.path(), &file, "t", 0).unwrap();
        assert_eq!(newest.duration_ms, 1);
        assert!(read_newest_fixture(tmp.path(), &file, "never ran", 0).is_none());
    }

    #[test]
    fn a_cut_off_latest_passed_is_read_from_the_history() {
        let (tmp, file, config) = workspace(5);
        write_step_fixture(&config, &file, "t", 0, &numbered(1)).unwrap();
        write_step_fixture(&config, &file, "t", 0, &numbered(2)).unwrap();
        let mut failed = numbered(3);
        failed.passed = false;
        write_step_fixture(&config, &file, "t", 0, &failed).unwrap();
        let latest = crate::fixtures::latest_passed_path(tmp.path(), &file, "t", 0);
        std::fs::write(&latest, "").unwrap();

        let passed = read_latest_passed_fixture(tmp.path(), &file, "t", 0).unwrap();
        assert_eq!(passed.duration_ms, 2);
        let best = read_latest_fixture(tmp.path(), &file, "t", 0).unwrap();
        assert_eq!(best.duration_ms, 2);
    }

    #[test]
    fn a_step_that_never_passed_has_no_passing_fixture() {
        let (tmp, file, config) = workspace(5);
        let mut failed = numbered(1);
        failed.passed = false;
        write_step_fixture(&config, &file, "t", 0, &failed).unwrap();
        assert!(read_latest_passed_fixture(tmp.path(), &file, "t", 0).is_none());
        assert!(
            !read_latest_fixture(tmp.path(), &file, "t", 0)
                .unwrap()
                .passed
        );
    }

    #[test]
    fn a_step_directory_that_cannot_be_created_is_an_error() {
        let (tmp, file, config) = workspace(5);
        std::fs::write(tmp.path().join(".tarn"), "a file, not a directory").unwrap();
        assert!(write_step_fixture(&config, &file, "t", 0, &numbered(1)).is_err());
    }

    #[test]
    fn the_recorder_has_written_everything_when_it_is_dropped() {
        let (tmp, file, config) = workspace(2);
        let steps = PENDING_FIXTURES * 2;
        let recorder = FixtureRecorder::start(&config, file.to_str().unwrap());
        for step in 0..steps {
            recorder.record("t", step, numbered(step as u64));
        }
        // The same step again: the later fixture is the newest.
        recorder.record("t", 0, numbered(777));
        drop(recorder);
        for step in 1..steps {
            let fixture = read_newest_fixture(tmp.path(), &file, "t", step).unwrap();
            assert_eq!(fixture.duration_ms, step as u64);
        }
        let again = read_newest_fixture(tmp.path(), &file, "t", 0).unwrap();
        assert_eq!(again.duration_ms, 777);
    }

    #[test]
    fn the_recorder_goes_on_after_a_fixture_it_could_not_write() {
        let (tmp, file, config) = workspace(2);
        // Where the directory of the test "blocked" would be.
        let blocked = crate::fixtures::test_fixture_dir(tmp.path(), &file, "blocked");
        std::fs::create_dir_all(blocked.parent().unwrap()).unwrap();
        std::fs::write(&blocked, "").unwrap();
        let recorder = FixtureRecorder::start(&config, file.to_str().unwrap());
        recorder.record("blocked", 0, numbered(1));
        recorder.record("t", 0, numbered(2));
        drop(recorder);
        let fixture = read_newest_fixture(tmp.path(), &file, "t", 0).unwrap();
        assert_eq!(fixture.duration_ms, 2);
    }

    #[test]
    fn write_step_fixture_prunes_history_to_retention_cap() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        let file = root.join("tests/users.tarn.yaml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "name: x\n").unwrap();

        let sr = step_result_ok();
        let fx = build_fixture(&sr, &RedactionConfig::default(), &[]);
        let config = FixtureWriteConfig {
            enabled: true,
            workspace_root: root.clone(),
            retention: 3,
        };

        for _ in 0..7 {
            write_step_fixture(&config, &file, "t", 0, &fx).unwrap();
        }

        let dir = step_fixture_dir(&root, &file, "t", 0);
        let entries = history_files(&dir).unwrap();
        assert_eq!(
            entries.len(),
            3,
            "retention cap of 3 should keep exactly 3 rolling files, got {:?}",
            entries
        );
    }

    #[test]
    fn read_latest_fixture_prefers_latest_passed() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        let file = root.join("tests/users.tarn.yaml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "name: x\n").unwrap();

        let mut fx_pass = build_fixture(&step_result_ok(), &RedactionConfig::default(), &[]);
        fx_pass.passed = true;
        let config = FixtureWriteConfig {
            enabled: true,
            workspace_root: root.clone(),
            retention: 3,
        };
        write_step_fixture(&config, &file, "t", 0, &fx_pass).unwrap();

        // Overwrite with a failure fixture. The rolling history now
        // ends with a failure, but `latest-passed.json` still holds
        // the earlier passing run, so the reader should prefer the
        // passing fixture.
        let mut failing = fx_pass.clone();
        failing.passed = false;
        failing.failure_message = Some("boom".into());
        failing.recorded_at = "2026-04-17T00:00:00Z".into();
        write_step_fixture(&config, &file, "t", 0, &failing).unwrap();

        let read = read_latest_fixture(&root, &file, "t", 0).expect("fixture");
        assert!(read.passed, "should prefer latest-passed.json");
    }

    #[test]
    fn clear_fixtures_removes_entire_subtree() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        let file = root.join("tests/users.tarn.yaml");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "name: x\n").unwrap();

        let fx = build_fixture(&step_result_ok(), &RedactionConfig::default(), &[]);
        let config = FixtureWriteConfig {
            enabled: true,
            workspace_root: root.clone(),
            retention: 3,
        };
        write_step_fixture(&config, &file, "t", 0, &fx).unwrap();

        let base = root.join(".tarn/fixtures");
        assert!(base.exists());
        clear_fixtures(&root, None).unwrap();
        assert!(!base.exists());
    }

    #[test]
    fn clear_fixtures_can_scope_to_single_file() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        let file_a = root.join("tests/a.tarn.yaml");
        let file_b = root.join("tests/b.tarn.yaml");
        std::fs::create_dir_all(file_a.parent().unwrap()).unwrap();
        std::fs::write(&file_a, "name: a\n").unwrap();
        std::fs::write(&file_b, "name: b\n").unwrap();

        let fx = build_fixture(&step_result_ok(), &RedactionConfig::default(), &[]);
        let config = FixtureWriteConfig {
            enabled: true,
            workspace_root: root.clone(),
            retention: 3,
        };
        write_step_fixture(&config, &file_a, "t", 0, &fx).unwrap();
        write_step_fixture(&config, &file_b, "t", 0, &fx).unwrap();

        clear_fixtures(&root, Some(&file_a)).unwrap();

        let dir_a = root
            .join(".tarn/fixtures")
            .join(file_path_hash(&root, &file_a));
        let dir_b = root
            .join(".tarn/fixtures")
            .join(file_path_hash(&root, &file_b));
        assert!(!dir_a.exists(), "file_a fixtures should be removed");
        assert!(dir_b.exists(), "file_b fixtures should remain");
    }
}
