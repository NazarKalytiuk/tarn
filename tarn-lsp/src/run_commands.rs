//! Run-from-gutter command handlers (NAZ-256 Requirement A).
//!
//! Ships the four `workspace/executeCommand` entry points the VS Code
//! code-lens and the "last failures" command rely on:
//!
//!   * `tarn.runFile`         — execute every test in a single `.tarn.yaml`
//!   * `tarn.runTest`         — execute exactly one named test
//!   * `tarn.runStep`         — execute exactly one step in one test
//!   * `tarn.runLastFailures` — reread `.tarn/last-run.json` and rerun every
//!     `(file, test)` pair that failed on the previous run
//!
//! The handlers use Tarn's in-process library surface
//! (`tarn::runner::run_file_with_cookie_jars`) rather than spawning a
//! child process. That buys us two things:
//!
//!   1. `tarn-lsp` gets an authoritative `RunResult` value it can shape
//!      into the stable `{ schema_version: 1, data: ... }` envelope
//!      documented in `docs/TARN_LSP.md` — no JSON reparsing, no
//!      exit-code ambiguity, no stdio race conditions.
//!   2. Tests in `tarn-lsp/tests/run_commands_test.rs` can drive the
//!      handlers directly against a fixture test file, asserting on the
//!      returned envelope and the notifications published along the way,
//!      without needing to compile the `tarn` binary into the test
//!      harness.
//!
//! A run takes long — it waits on the network — so the server does not
//! run it on its message loop: [`prepare`] reads the arguments and takes
//! a snapshot of the open buffers ([`OpenBuffers`]) there, and the
//! [`RunJob`] it returns runs on a thread of its own, which sends the
//! response when the run ends. A file open in the editor runs as its
//! buffer reads, unsaved edits included.
//!
//! Progress streaming uses a pluggable [`NotificationSink`] so integration
//! tests can capture every `tarn/progress` notification and assert on the
//! exact sequence. Production wiring passes a sink backed by the real
//! `lsp_server::Connection`.
//!
//! # Error policy
//!
//! Every soft failure collapses to [`lsp_server::ErrorCode::InvalidParams`]
//! so the client sees a precise reason string. Internal server errors
//! (JSON serialise failures, unexpected IO) surface as
//! [`lsp_server::ErrorCode::InternalError`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use lsp_server::{ErrorCode, Notification, ResponseError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tarn::assert::types::{FileResult, RunResult, StepResult, TestResult};
use tarn::model::TestFile;
use tarn::parser;
use tarn::project::Project;
use tarn::report::fixture_writer::FixtureWriteConfig;
use tarn::report::progress::{ProgressReporter, ReportContext};
use tarn::runner::{self, RunOptions};

use crate::server::DocumentStore;

/// The text of the documents open in the editor, by file path, as they
/// were when a run was asked for: a run uses a file's buffer over the
/// file on disk, so what runs is what the user sees. Included files and
/// env files are read from disk.
#[derive(Debug, Clone, Default)]
pub struct OpenBuffers(HashMap<PathBuf, String>);

impl OpenBuffers {
    /// Copy the open `file://` documents out of `documents`.
    pub fn snapshot(documents: &DocumentStore) -> Self {
        Self(
            documents
                .iter()
                .filter_map(|(uri, text)| {
                    let path = uri.to_file_path().ok()?;
                    Some((canonical(&path), text.to_owned()))
                })
                .collect(),
        )
    }

    /// The buffer open for `path`, if any. Paths are compared after
    /// resolving symlinks and `..`, so a relative path or one through a
    /// symlinked directory finds the buffer of the same file.
    pub fn get(&self, path: &Path) -> Option<&str> {
        self.0.get(&canonical(path)).map(String::as_str)
    }

    /// Record `text` as the open buffer for `path`.
    pub fn insert(&mut self, path: &Path, text: String) {
        self.0.insert(canonical(path), text);
    }
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Stable LSP command IDs advertised in [`crate::capabilities`] and
/// dispatched by [`crate::server::dispatch_request`]. Pinned as
/// constants so the command registry and tests never drift.
pub const RUN_FILE_COMMAND: &str = "tarn.runFile";
pub const RUN_TEST_COMMAND: &str = "tarn.runTest";
pub const RUN_STEP_COMMAND: &str = "tarn.runStep";
pub const RUN_LAST_FAILURES_COMMAND: &str = "tarn.runLastFailures";

/// Notification method used to stream per-step progress while a run is
/// in flight. Client implementations (VS Code, Claude Code) subscribe to
/// this method to update a progress panel; unit tests record notifications
/// through an in-memory sink for assertions.
pub const PROGRESS_NOTIFICATION: &str = "tarn/progress";

/// Arguments to `tarn.runFile`.
#[derive(Debug, Clone, Deserialize)]
pub struct RunFileArgs {
    /// Absolute filesystem path (or `file://` URI) of the `.tarn.yaml`
    /// buffer to execute.
    pub file: String,
    /// Optional environment name. Resolves to `tarn.env.{name}.yaml` if
    /// present, otherwise falls back to the default env chain.
    #[serde(default)]
    pub env: Option<String>,
}

/// Arguments to `tarn.runTest`.
#[derive(Debug, Clone, Deserialize)]
pub struct RunTestArgs {
    /// Absolute filesystem path (or `file://` URI) of the `.tarn.yaml`
    /// buffer containing the test.
    pub file: String,
    /// Name of the named test group (matches the key under `tests:`).
    pub test: String,
    /// Optional environment name (see [`RunFileArgs::env`]).
    #[serde(default)]
    pub env: Option<String>,
}

/// Arguments to `tarn.runStep`. The `step` field accepts either a
/// zero-based numeric index or a step name string so clients that only
/// have one or the other can still invoke the command.
#[derive(Debug, Clone, Deserialize)]
pub struct RunStepArgs {
    /// Absolute filesystem path (or `file://` URI) of the `.tarn.yaml`
    /// buffer.
    pub file: String,
    /// Enclosing test group's name.
    pub test: String,
    /// Step index (as JSON number) or step name (as JSON string).
    pub step: Value,
    /// Optional environment name.
    #[serde(default)]
    pub env: Option<String>,
}

/// Arguments to `tarn.runLastFailures`. Both fields are optional; when
/// unset the handler walks up the working directory looking for
/// `.tarn/last-run.json` the same way the CLI does.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct RunLastFailuresArgs {
    /// Explicit path to a `last-run.json` artifact. Overrides discovery.
    #[serde(default)]
    pub path: Option<String>,
    /// Optional environment override. When absent the handler reuses the
    /// `env_name` field recorded in the artifact (see main.rs's
    /// `augment_last_run_json`).
    #[serde(default)]
    pub env: Option<String>,
}

/// Structured envelope returned by every run-from-gutter command. Mirrors
/// the convention established by `tarn.evaluateJsonpath` so clients
/// always see `{ schema_version: 1, data: ... }` regardless of which
/// command fired. Separate `outcome` carries the machine-readable
/// `RunResult` JSON — identical in shape to `tarn run --format json`.
#[derive(Debug, Clone, Serialize)]
pub struct RunOutcomeEnvelope {
    /// Bumped when the outer envelope shape changes. Stays at `1` for
    /// the life of Phase L4.
    pub schema_version: u32,
    /// Per-command payload. Stable across versions: new fields may be
    /// added, existing fields never change type.
    pub data: Value,
}

/// Structured per-step progress notification sent to the client while a
/// run is in flight. One notification fires per executed step; a trailing
/// notification with `stage == "finished"` signals the run has ended.
#[derive(Debug, Clone, Serialize)]
pub struct ProgressPayload {
    /// Absolute path of the test file the notification targets.
    pub file: String,
    /// Name of the enclosing test group (or the file name for flat-step
    /// files) so clients can group progress by test.
    pub test: Option<String>,
    /// Name of the step that just finished. `None` for the trailing
    /// `finished` notification.
    pub step: Option<String>,
    /// Phase identifier: `"setup"`, `"test"`, `"test_teardown"` (a
    /// test's own teardown), `"teardown"`, or `"finished"` (for the
    /// end-of-run sentinel).
    pub stage: String,
    /// Whether the step's assertions passed. `None` for stage =
    /// `"finished"`.
    pub passed: Option<bool>,
    /// Step duration in milliseconds. `None` for stage = `"finished"`.
    pub duration_ms: Option<u64>,
}

/// Abstraction over the LSP connection's notification channel so tests
/// can capture notifications without a real `lsp_server::Connection`.
///
/// `Send + Sync` is required because the debug-session worker thread
/// holds a shared sink and publishes notifications from outside the
/// main LSP loop.
pub trait NotificationSink: Send + Sync {
    /// Send one `Notification`. Errors propagate so the dispatcher can
    /// decide whether to bail out or continue.
    fn send(&self, note: Notification) -> Result<(), String>;
}

/// In-memory notification sink used by tests. Every `send` appends to the
/// internal `Vec<Notification>` so assertions can inspect the full stream
/// after the command finishes.
#[derive(Debug, Default, Clone)]
pub struct CapturingSink {
    inner: Arc<Mutex<Vec<Notification>>>,
}

impl CapturingSink {
    /// Construct an empty sink.
    pub fn new() -> Self {
        Self::default()
    }

    /// Clone of every notification captured so far, in send order.
    pub fn notifications(&self) -> Vec<Notification> {
        self.inner.lock().expect("capturing sink mutex").clone()
    }

    /// Number of notifications captured. Convenience for tests.
    pub fn len(&self) -> usize {
        self.inner.lock().expect("capturing sink mutex").len()
    }

    /// True when no notifications have been captured.
    pub fn is_empty(&self) -> bool {
        self.inner.lock().expect("capturing sink mutex").is_empty()
    }
}

impl NotificationSink for CapturingSink {
    fn send(&self, note: Notification) -> Result<(), String> {
        self.inner
            .lock()
            .map_err(|e| format!("poisoned sink mutex: {e}"))?
            .push(note);
        Ok(())
    }
}

/// Progress reporter that turns every finished step into a
/// `tarn/progress` notification on the provided sink. Shared between
/// the four run-from-gutter commands so every command publishes the
/// same notification shape.
struct ProgressSinkReporter<'a> {
    sink: &'a dyn NotificationSink,
    file: Mutex<Option<String>>,
    current_test: Mutex<Option<String>>,
}

impl<'a> ProgressSinkReporter<'a> {
    fn new(sink: &'a dyn NotificationSink) -> Self {
        Self {
            sink,
            file: Mutex::new(None),
            current_test: Mutex::new(None),
        }
    }

    fn emit(&self, payload: ProgressPayload) {
        let params = match serde_json::to_value(&payload) {
            Ok(v) => v,
            Err(_) => return,
        };
        let note = Notification {
            method: PROGRESS_NOTIFICATION.to_owned(),
            params,
        };
        let _ = self.sink.send(note);
    }

    fn active_file(&self) -> String {
        self.file
            .lock()
            .expect("progress reporter mutex")
            .clone()
            .unwrap_or_default()
    }

    fn active_test(&self) -> Option<String> {
        self.current_test
            .lock()
            .expect("progress reporter mutex")
            .clone()
    }

    fn emit_step_batch(&self, stage: &str, steps: &[StepResult]) {
        for step in steps {
            self.emit(ProgressPayload {
                file: self.active_file(),
                test: self.active_test(),
                step: Some(step.name.clone()),
                stage: stage.to_string(),
                passed: Some(step.passed),
                duration_ms: Some(step.duration_ms),
            });
        }
    }
}

impl ProgressReporter for ProgressSinkReporter<'_> {
    fn file_started(&self, file: &str, _name: &str) {
        *self.file.lock().expect("progress reporter mutex") = Some(file.to_owned());
    }

    fn setup_finished(&self, results: &[StepResult], _ctx: &ReportContext) {
        self.emit_step_batch("setup", results);
    }

    fn test_finished(&self, test: &TestResult, _ctx: &ReportContext) {
        {
            let mut cur = self.current_test.lock().expect("progress reporter mutex");
            *cur = Some(test.name.clone());
        }
        self.emit_step_batch("test", &test.step_results);
        self.emit_step_batch("test_teardown", &test.teardown_results);
        {
            let mut cur = self.current_test.lock().expect("progress reporter mutex");
            *cur = None;
        }
    }

    fn teardown_finished(&self, results: &[StepResult], _ctx: &ReportContext) {
        self.emit_step_batch("teardown", results);
    }

    fn file_finished(&self, _result: &FileResult) {}

    fn run_finished(&self, _result: &RunResult) {}
}

/// Entry point for `tarn.runFile`.
pub fn execute_run_file(
    args: &RunFileArgs,
    buffers: &OpenBuffers,
    sink: &dyn NotificationSink,
) -> Result<RunOutcomeEnvelope, ResponseError> {
    let file_path = parse_file_arg(&args.file)?;
    let run = run_file_internal(&file_path, buffers, None, args.env.as_deref(), sink)?;
    finalize(sink, run)
}

/// Entry point for `tarn.runTest`.
pub fn execute_run_test(
    args: &RunTestArgs,
    buffers: &OpenBuffers,
    sink: &dyn NotificationSink,
) -> Result<RunOutcomeEnvelope, ResponseError> {
    let file_path = parse_file_arg(&args.file)?;
    let selector = runner::build_filter_selector(Some(&args.test), None)
        .map_err(|e| invalid_params(format!("tarn.runTest: {e}")))?;
    let run = run_file_internal(
        &file_path,
        buffers,
        Some(vec![selector]),
        args.env.as_deref(),
        sink,
    )?;
    finalize(sink, run)
}

/// Entry point for `tarn.runStep`.
pub fn execute_run_step(
    args: &RunStepArgs,
    buffers: &OpenBuffers,
    sink: &dyn NotificationSink,
) -> Result<RunOutcomeEnvelope, ResponseError> {
    let file_path = parse_file_arg(&args.file)?;
    let step_string = step_value_to_string(&args.step)?;
    let selector = runner::build_filter_selector(Some(&args.test), Some(&step_string))
        .map_err(|e| invalid_params(format!("tarn.runStep: {e}")))?;
    let run = run_file_internal(
        &file_path,
        buffers,
        Some(vec![selector]),
        args.env.as_deref(),
        sink,
    )?;
    finalize(sink, run)
}

/// Entry point for `tarn.runLastFailures`.
pub fn execute_run_last_failures(
    args: &RunLastFailuresArgs,
    buffers: &OpenBuffers,
    sink: &dyn NotificationSink,
) -> Result<RunOutcomeEnvelope, ResponseError> {
    let artifact_path = resolve_last_run_path(args.path.as_deref())
        .ok_or_else(|| invalid_params("tarn.runLastFailures: no .tarn/last-run.json found (pass `path` explicitly or run a test at least once)"))?;
    let last_run = read_last_run(&artifact_path)?;
    let failures = extract_failures(&last_run);
    if failures.is_empty() {
        // Graceful success: no failures means there's nothing to rerun.
        // We still emit a finished notification so clients can clear
        // their progress UI.
        let reporter = ProgressSinkReporter::new(sink);
        reporter.emit(ProgressPayload {
            file: String::new(),
            test: None,
            step: None,
            stage: "finished".to_string(),
            passed: None,
            duration_ms: None,
        });
        return Ok(RunOutcomeEnvelope {
            schema_version: 1,
            data: serde_json::json!({
                "files": [],
                "duration_ms": 0,
                "summary": { "files": 0, "tests": 0, "steps": { "total": 0, "passed": 0, "failed": 0 }, "status": "PASSED" },
                "replay": { "count": 0 },
            }),
        });
    }

    let env_override = args.env.clone().or_else(|| last_run.env_name.clone());

    // Replay each failed (file, test) pair sequentially. We merge the
    // resulting RunResults into one synthetic report so the client
    // always sees a single envelope per command call.
    let mut aggregated_files: Vec<FileResult> = Vec::new();
    let mut total_duration = 0u64;
    let mut replayed_pairs: Vec<Value> = Vec::new();
    for failure in &failures {
        let file_path = PathBuf::from(&failure.file);
        let selector = runner::build_filter_selector(Some(&failure.test), None)
            .map_err(|e| invalid_params(format!("tarn.runLastFailures: {e}")))?;
        let run = run_file_internal(
            &file_path,
            buffers,
            Some(vec![selector]),
            env_override.as_deref(),
            sink,
        )?;
        total_duration = total_duration.saturating_add(run.duration_ms);
        aggregated_files.extend(run.file_results);
        replayed_pairs.push(serde_json::json!({
            "file": failure.file,
            "test": failure.test,
        }));
    }

    let aggregate = RunResult {
        file_results: aggregated_files,
        duration_ms: total_duration,
    };
    let mut envelope = finalize(sink, aggregate)?;
    if let Value::Object(obj) = &mut envelope.data {
        obj.insert(
            "replay".to_string(),
            serde_json::json!({ "count": replayed_pairs.len(), "pairs": replayed_pairs }),
        );
    }
    Ok(envelope)
}

/// Shared in-process execution wrapper used by every command.
fn run_file_internal(
    file_path: &Path,
    buffers: &OpenBuffers,
    selectors: Option<Vec<tarn::selector::Selector>>,
    env_name: Option<&str>,
    sink: &dyn NotificationSink,
) -> Result<RunResult, ResponseError> {
    let start = std::time::Instant::now();
    let parsed = match buffers.get(file_path) {
        Some(text) => parser::parse_source(text, file_path),
        None => parser::parse_file(file_path),
    };
    let mut test_file: TestFile = parsed
        .map_err(|e| invalid_params(format!("failed to parse `{}`: {}", file_path.display(), e)))?;

    // The same preparation as `tarn run`: the project is found by
    // walking up from the file to `tarn.config.yaml` / `tarn.env.yaml`,
    // and its defaults, redaction, environment and run settings apply.
    // Fixtures are recorded under the project root, which is where
    // hover, `diffLastPassing` and `--from-recorded` read them.
    let project = Project::discover(file_path.parent().unwrap_or(Path::new(".")))
        .map_err(|e| invalid_params(format!("failed to load tarn.config.yaml: {e}")))?;
    project.apply_defaults(&mut test_file);
    let resolved_env = project
        .resolve_env(&test_file.env, env_name, &[])
        .map_err(|e| invalid_params(format!("env resolution failed: {e}")))?;

    let reporter = ProgressSinkReporter::new(sink);
    let opts = project.run_options(&RunOptions {
        fixtures: FixtureWriteConfig {
            enabled: true,
            workspace_root: project.root_dir.clone(),
            ..FixtureWriteConfig::default()
        },
        ..RunOptions::default()
    });
    let selectors_vec = selectors.unwrap_or_default();
    let mut cookie_jars = std::collections::HashMap::new();

    let file_result = runner::run_file_with_cookie_jars(
        &test_file,
        &file_path.display().to_string(),
        &resolved_env,
        runner::Selection {
            tags: &[],
            selectors: &selectors_vec,
        },
        &opts,
        &mut cookie_jars,
        Some(&reporter),
    )
    .map_err(|e| internal_error(format!("run_file_with_cookie_jars: {e}")))?;

    Ok(RunResult {
        file_results: vec![file_result],
        duration_ms: start.elapsed().as_millis() as u64,
    })
}

/// Build the envelope + trailing `finished` progress notification every
/// command ends with.
fn finalize(
    sink: &dyn NotificationSink,
    run: RunResult,
) -> Result<RunOutcomeEnvelope, ResponseError> {
    let json =
        tarn::report::json::render_with_mode(&run, tarn::report::json::JsonOutputMode::Verbose);
    let data: Value =
        serde_json::from_str(&json).map_err(|e| internal_error(format!("render json: {e}")))?;
    let reporter = ProgressSinkReporter::new(sink);
    // We do not know the "last file" here without threading state — use
    // the first file result's path if available so clients can anchor
    // the finished event. Empty string is fine when no files ran.
    let file = run
        .file_results
        .first()
        .map(|f| f.file.clone())
        .unwrap_or_default();
    reporter.emit(ProgressPayload {
        file,
        test: None,
        step: None,
        stage: "finished".to_string(),
        passed: Some(run.passed()),
        duration_ms: Some(run.duration_ms),
    });
    Ok(RunOutcomeEnvelope {
        schema_version: 1,
        data,
    })
}

/// Convert a step field accepted as either a JSON number or JSON string
/// into the string form [`runner::build_filter_selector`] wants.
fn step_value_to_string(value: &Value) -> Result<String, ResponseError> {
    match value {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        other => Err(invalid_params(format!(
            "step must be a string or integer, got {other}"
        ))),
    }
}

/// Parse the `file` field. Accepts plain filesystem paths and `file://`
/// URIs so clients that only hand out URIs do not need to convert.
pub fn parse_file_arg(raw: &str) -> Result<PathBuf, ResponseError> {
    if let Ok(url) = lsp_types::Url::parse(raw) {
        if let Ok(p) = url.to_file_path() {
            return Ok(p);
        }
    }
    Ok(PathBuf::from(raw))
}

/// Walk up from the current working directory looking for
/// `.tarn/last-run.json`. Used when the client does not pass an explicit
/// path.
fn resolve_last_run_path(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(raw) = explicit {
        let p = PathBuf::from(raw);
        return if p.exists() { Some(p) } else { None };
    }
    let cwd = std::env::current_dir().ok()?;
    let mut current: &Path = cwd.as_path();
    loop {
        let candidate = current.join(".tarn").join("last-run.json");
        if candidate.exists() {
            return Some(candidate);
        }
        match current.parent() {
            Some(parent) => current = parent,
            None => break,
        }
    }
    None
}

/// In-memory decoding of a `last-run.json` artifact. Matches the shape
/// produced by `tarn::report::json::render_with_mode` plus the extra
/// fields added by `main.rs::augment_last_run_json`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LastRunArtifact {
    #[serde(default)]
    pub files: Vec<LastRunFile>,
    #[serde(default)]
    pub env_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LastRunFile {
    pub file: String,
    #[serde(default)]
    pub tests: Vec<LastRunTest>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LastRunTest {
    pub name: String,
    #[serde(default)]
    pub status: String,
}

/// `(file, test)` pair extracted from a last-run artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureRef {
    pub file: String,
    pub test: String,
}

/// Parse a last-run artifact from disk.
pub fn read_last_run(path: &Path) -> Result<LastRunArtifact, ResponseError> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| invalid_params(format!("failed to read `{}`: {}", path.display(), e)))?;
    serde_json::from_str(&content)
        .map_err(|e| invalid_params(format!("failed to parse `{}`: {}", path.display(), e)))
}

/// Walk the artifact, producing one `FailureRef` per failed `(file, test)`
/// pair. Order matches the artifact's natural order so reruns preserve
/// the user's original test ordering.
pub fn extract_failures(artifact: &LastRunArtifact) -> Vec<FailureRef> {
    let mut out = Vec::new();
    for file in &artifact.files {
        for test in &file.tests {
            if test.status.eq_ignore_ascii_case("FAILED") {
                out.push(FailureRef {
                    file: file.file.clone(),
                    test: test.name.clone(),
                });
            }
        }
    }
    out
}

fn invalid_params(msg: impl Into<String>) -> ResponseError {
    ResponseError {
        code: ErrorCode::InvalidParams as i32,
        message: msg.into(),
        data: None,
    }
}

fn internal_error(msg: impl Into<String>) -> ResponseError {
    ResponseError {
        code: ErrorCode::InternalError as i32,
        message: msg.into(),
        data: None,
    }
}

/// A run command ready to run off the server's message loop: its
/// arguments, read, and the open buffers as they were when it was asked
/// for. See [`prepare`].
#[derive(Debug)]
pub struct RunJob {
    command: RunCommand,
    buffers: OpenBuffers,
}

#[derive(Debug)]
enum RunCommand {
    File(RunFileArgs),
    Test(RunTestArgs),
    Step(RunStepArgs),
    LastFailures(RunLastFailuresArgs),
}

/// Read a `workspace/executeCommand` request for one of the run
/// commands into a [`RunJob`], taking the open buffers from `documents`.
/// `None` when `command` is not a run command, so the caller can route
/// it elsewhere; `InvalidParams` when its arguments do not fit.
pub fn prepare(
    command: &str,
    arguments: &[Value],
    documents: &DocumentStore,
) -> Option<Result<RunJob, ResponseError>> {
    if ![
        RUN_FILE_COMMAND,
        RUN_TEST_COMMAND,
        RUN_STEP_COMMAND,
        RUN_LAST_FAILURES_COMMAND,
    ]
    .contains(&command)
    {
        return None;
    }
    let Some(arg0) = arguments.first() else {
        return Some(Err(invalid_params(format!(
            "{command} requires one argument object"
        ))));
    };
    fn read<T: serde::de::DeserializeOwned>(
        command: &str,
        arg0: &Value,
    ) -> Result<T, ResponseError> {
        serde_json::from_value(arg0.clone()).map_err(|e| invalid_params(format!("{command}: {e}")))
    }
    let parsed = match command {
        RUN_FILE_COMMAND => read(command, arg0).map(RunCommand::File),
        RUN_TEST_COMMAND => read(command, arg0).map(RunCommand::Test),
        RUN_STEP_COMMAND => read(command, arg0).map(RunCommand::Step),
        _ => read(command, arg0).map(RunCommand::LastFailures),
    };
    Some(parsed.map(|command| RunJob {
        command,
        buffers: OpenBuffers::snapshot(documents),
    }))
}

impl RunJob {
    /// Run it, streaming `tarn/progress` notifications to `sink`, and
    /// return the `{ schema_version, data }` envelope the client gets.
    pub fn execute(self, sink: &dyn NotificationSink) -> Result<Value, ResponseError> {
        let buffers = &self.buffers;
        let envelope = match &self.command {
            RunCommand::File(args) => execute_run_file(args, buffers, sink),
            RunCommand::Test(args) => execute_run_test(args, buffers, sink),
            RunCommand::Step(args) => execute_run_step(args, buffers, sink),
            RunCommand::LastFailures(args) => execute_run_last_failures(args, buffers, sink),
        }?;
        serde_json::to_value(envelope)
            .map_err(|e| internal_error(format!("serialize envelope: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_file_arg_accepts_plain_path() {
        let p = parse_file_arg("/tmp/foo.tarn.yaml").unwrap();
        assert_eq!(p, PathBuf::from("/tmp/foo.tarn.yaml"));
    }

    #[test]
    fn parse_file_arg_accepts_file_url() {
        // Build the URL from a platform-valid absolute path so this works
        // on Windows (where `file:///tmp/foo.tarn.yaml` is not a valid
        // file URL — `Url::to_file_path` requires a drive letter).
        let path = std::env::temp_dir().join("foo.tarn.yaml");
        let url = lsp_types::Url::from_file_path(&path).expect("path is absolute");
        let p = parse_file_arg(url.as_str()).unwrap();
        assert_eq!(p, path);
    }

    #[test]
    fn step_value_to_string_handles_int_and_string() {
        assert_eq!(step_value_to_string(&json!(2)).unwrap(), "2");
        assert_eq!(step_value_to_string(&json!("my step")).unwrap(), "my step");
        assert!(step_value_to_string(&json!(true)).is_err());
    }

    #[test]
    fn extract_failures_filters_by_status() {
        let artifact = LastRunArtifact {
            env_name: Some("staging".into()),
            files: vec![LastRunFile {
                file: "tests/users.tarn.yaml".into(),
                tests: vec![
                    LastRunTest {
                        name: "login".into(),
                        status: "PASSED".into(),
                    },
                    LastRunTest {
                        name: "logout".into(),
                        status: "FAILED".into(),
                    },
                    LastRunTest {
                        name: "admin".into(),
                        status: "FAILED".into(),
                    },
                ],
            }],
        };
        let fails = extract_failures(&artifact);
        assert_eq!(fails.len(), 2);
        assert_eq!(fails[0].test, "logout");
        assert_eq!(fails[1].test, "admin");
    }

    #[test]
    fn extract_failures_is_case_insensitive() {
        let artifact = LastRunArtifact {
            env_name: None,
            files: vec![LastRunFile {
                file: "f.tarn.yaml".into(),
                tests: vec![LastRunTest {
                    name: "t".into(),
                    status: "failed".into(),
                }],
            }],
        };
        assert_eq!(extract_failures(&artifact).len(), 1);
    }

    #[test]
    fn prepare_returns_none_for_unknown_command() {
        let res = prepare("tarn.unknown", &[json!({})], &DocumentStore::new());
        assert!(res.is_none());
    }

    #[test]
    fn prepare_requires_argument_object() {
        let res = prepare(RUN_FILE_COMMAND, &[], &DocumentStore::new()).expect("a run command");
        let err = res.expect_err("missing args should error");
        assert_eq!(err.code, ErrorCode::InvalidParams as i32);
        assert_eq!(err.message, "tarn.runFile requires one argument object");
    }

    #[test]
    fn prepare_rejects_arguments_that_do_not_fit() {
        let err = prepare(
            RUN_TEST_COMMAND,
            &[json!({ "file": "a.tarn.yaml" })],
            &DocumentStore::new(),
        )
        .expect("a run command")
        .expect_err("`test` is missing");
        assert_eq!(err.code, ErrorCode::InvalidParams as i32);
        assert!(
            err.message
                .starts_with("tarn.runTest: missing field `test`"),
            "{}",
            err.message
        );
    }

    #[test]
    fn prepare_snapshots_the_open_file_buffers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.tarn.yaml");
        std::fs::write(&path, "on disk").unwrap();
        let mut documents = DocumentStore::new();
        documents.open(
            lsp_types::Url::from_file_path(&path).unwrap(),
            "in the buffer".into(),
        );
        documents.open(
            lsp_types::Url::parse("untitled:Untitled-1").unwrap(),
            "scratch".into(),
        );
        let job = prepare(RUN_FILE_COMMAND, &[json!({ "file": path })], &documents)
            .unwrap()
            .unwrap();
        // Edits after the request do not change the run.
        documents.change(
            lsp_types::Url::from_file_path(&path).unwrap(),
            "later".into(),
        );
        assert_eq!(job.buffers.get(&path), Some("in the buffer"));
        assert_eq!(job.buffers.0.len(), 1, "only file:// documents");
        // The same file through `..` finds the buffer.
        let indirect = dir.path().join("sub").join("..").join("a.tarn.yaml");
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        assert_eq!(job.buffers.get(&indirect), Some("in the buffer"));
    }

    #[test]
    fn capturing_sink_collects_notifications_in_order() {
        let sink = CapturingSink::new();
        sink.send(Notification {
            method: "a".into(),
            params: json!({}),
        })
        .unwrap();
        sink.send(Notification {
            method: "b".into(),
            params: json!({}),
        })
        .unwrap();
        let recorded = sink.notifications();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].method, "a");
        assert_eq!(recorded[1].method, "b");
    }
}
