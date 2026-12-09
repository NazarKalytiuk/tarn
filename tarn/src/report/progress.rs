//! Streaming progress reporters for `tarn run`.
//!
//! A [`ProgressReporter`] is invoked by the runner as files, setups, tests, and
//! teardowns finish, so the user sees live feedback instead of a single dump
//! once all tests have completed. The sequential path streams per-test; the
//! parallel path streams per-file (atomically under a mutex) so interleaved
//! output from different files never gets scrambled.

use crate::assert::types::{AssertionResult, FileResult, RunResult, StepResult, TestResult};
use crate::model::RedactionConfig;
use crate::report::{human, RenderOptions};
use crate::runner::StepPhase;
use colored::Colorize;
use serde_json::{json, Value};
use std::io::Write;
use std::sync::Mutex;

/// Redaction context passed alongside intermediate results so the reporter can
/// apply the same masking the final report would.
#[derive(Debug)]
pub struct ReportContext<'a> {
    /// The file's `name:`; a test with the same name (a flat `steps:`
    /// file) gets no header of its own under the file's.
    pub file_name: &'a str,
    pub redaction: &'a RedactionConfig,
    pub redacted_values: &'a [String],
}

impl<'a> ReportContext<'a> {
    /// The context of a finished file.
    pub fn of(file: &'a FileResult) -> Self {
        Self {
            file_name: &file.name,
            redaction: &file.redaction,
            redacted_values: &file.redacted_values,
        }
    }
}

/// A step about to run, for reporters that show live progress.
#[derive(Debug, Clone, Copy)]
pub struct StepStart<'a> {
    pub file_path: &'a str,
    pub phase: StepPhase,
    /// The test's name (setup and teardown carry synthetic labels).
    pub test: &'a str,
    pub step_index: usize,
    pub step: &'a str,
    /// `(index, total)` in the run, for test-phase steps of a run that
    /// counts them.
    pub position: Option<(u32, u32)>,
}

/// Whether the progress reporter is running under sequential or parallel
/// execution. Sequential fires per-test hooks; parallel only fires `file_finished`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressMode {
    Sequential,
    Parallel,
}

/// Event sink invoked by the runner as tests progress.
pub trait ProgressReporter: Send + Sync {
    fn file_started(&self, file_path: &str, file_name: &str);
    /// A step is about to run. Only sequential runs report steps as
    /// they go: parallel output is written a file at a time.
    fn step_started(&self, _step: &StepStart<'_>) {}
    /// The step announced by `step_started` has ended.
    fn step_finished(&self, _step: &StepStart<'_>, _result: &StepResult) {}
    fn setup_finished(&self, results: &[StepResult], ctx: &ReportContext);
    fn test_finished(&self, test: &TestResult, ctx: &ReportContext);
    fn teardown_finished(&self, results: &[StepResult], ctx: &ReportContext);
    fn file_finished(&self, file: &FileResult);

    /// Emitted once after the whole run completes. Reporters that produce
    /// batch output (human) don't need this hook; machine-readable streams
    /// (NDJSON) use it to emit a final `done` event with the aggregated
    /// summary. Default implementation is empty.
    fn run_finished(&self, _result: &RunResult) {}
}

/// Erases the live step line: carriage return, then clear the line.
const CLEAR_LIVE_LINE: &str = "\r\x1b[2K";

/// Longest live step line, in characters: a wrapped line could not be
/// erased.
const LIVE_LINE_MAX_CHARS: usize = 72;

/// Human-readable progress reporter that writes to a shared writer.
pub struct HumanProgress {
    writer: Mutex<LiveWriter>,
    opts: RenderOptions,
    mode: ProgressMode,
    /// Show the step that is running on a line of its own, erased by
    /// the next output. Only for a terminal.
    live: bool,
}

struct LiveWriter {
    out: Box<dyn Write + Send>,
    /// A live step line is on screen.
    live_line: bool,
}

impl LiveWriter {
    fn erase_live_line(&mut self) {
        if std::mem::take(&mut self.live_line) {
            let _ = self.out.write_all(CLEAR_LIVE_LINE.as_bytes());
        }
    }
}

impl HumanProgress {
    pub fn new(writer: Box<dyn Write + Send>, opts: RenderOptions, mode: ProgressMode) -> Self {
        Self {
            writer: Mutex::new(LiveWriter {
                out: writer,
                live_line: false,
            }),
            opts,
            mode,
            live: false,
        }
    }

    /// Show the running step on a line that the next output replaces.
    /// Pass `true` only when the writer is a terminal.
    pub fn with_live_step(mut self, live: bool) -> Self {
        self.live = live;
        self
    }

    fn write(&self, content: &str) {
        if content.is_empty() {
            return;
        }
        if let Ok(mut w) = self.writer.lock() {
            w.erase_live_line();
            let _ = w.out.write_all(content.as_bytes());
            let _ = w.out.flush();
        }
    }
}

/// `   … [3/10] login › POST /session`, cut to fit on one line.
fn live_step_line(step: &StepStart<'_>) -> String {
    let position = step
        .position
        .map(|(index, total)| format!("[{index}/{total}] "))
        .unwrap_or_default();
    let group = match step.phase {
        StepPhase::Test => step.test.to_string(),
        StepPhase::TestTeardown => format!("{} teardown", step.test),
        phase => phase.as_str().to_string(),
    };
    let text = format!("{position}{group} › {}", step.step);
    let text = if text.chars().count() > LIVE_LINE_MAX_CHARS {
        let cut: String = text.chars().take(LIVE_LINE_MAX_CHARS - 1).collect();
        format!("{cut}…")
    } else {
        text
    };
    format!("   {} {}", "…".dimmed(), text.as_str().dimmed())
}

impl ProgressReporter for HumanProgress {
    fn file_started(&self, file_path: &str, file_name: &str) {
        if self.mode != ProgressMode::Sequential {
            return;
        }
        self.write(&human::render_file_header_parts(file_path, file_name));
    }

    fn step_started(&self, step: &StepStart<'_>) {
        if !self.live || self.mode != ProgressMode::Sequential {
            return;
        }
        if let Ok(mut w) = self.writer.lock() {
            w.erase_live_line();
            let _ = w.out.write_all(live_step_line(step).as_bytes());
            let _ = w.out.flush();
            w.live_line = true;
        }
    }

    fn setup_finished(&self, results: &[StepResult], ctx: &ReportContext) {
        if self.mode != ProgressMode::Sequential {
            return;
        }
        self.write(&human::render_setup_block(
            results,
            ctx.redaction,
            ctx.redacted_values,
            self.opts,
        ));
    }

    fn test_finished(&self, test: &TestResult, ctx: &ReportContext) {
        if self.mode != ProgressMode::Sequential {
            return;
        }
        self.write(&human::render_test_block(test, ctx, self.opts));
    }

    fn teardown_finished(&self, results: &[StepResult], ctx: &ReportContext) {
        if self.mode != ProgressMode::Sequential {
            return;
        }
        self.write(&human::render_teardown_block(
            results,
            ctx.redaction,
            ctx.redacted_values,
            self.opts,
        ));
    }

    fn file_finished(&self, file: &FileResult) {
        match self.mode {
            ProgressMode::Sequential => {
                // Sequential streams setup/tests/teardown as they complete; the
                // trailing newline separates successive files visually.
                if self.opts.only_failed && file.passed {
                    return;
                }
                self.write("\n");
            }
            ProgressMode::Parallel => {
                if self.opts.only_failed && file.passed {
                    return;
                }
                let mut block = String::new();
                block.push_str(&human::render_file_header(file));
                block.push_str(&human::render_setup_block(
                    &file.setup_results,
                    &file.redaction,
                    &file.redacted_values,
                    self.opts,
                ));
                let ctx = ReportContext::of(file);
                for test in &file.test_results {
                    block.push_str(&human::render_test_block(test, &ctx, self.opts));
                }
                block.push_str(&human::render_teardown_block(
                    &file.teardown_results,
                    &file.redaction,
                    &file.redacted_values,
                    self.opts,
                ));
                block.push('\n');
                self.write(&block);
            }
        }
    }
}

/// Machine-readable streaming reporter that writes one JSON object per
/// line to a shared writer. Designed for editor integrations, MCP
/// consumers, and structured CI pipelines that want live progress.
///
/// Event schema:
///
/// - `{"event":"file_started","file":"...","file_name":"..."}`
/// - `{"event":"step_finished","file":"...","phase":"setup|test|test_teardown|teardown","test":"<test_name>","step":"...","step_index":N,"status":"PASSED|FAILED","duration_ms":N,...}`
/// - `{"event":"test_finished","file":"...","test":"...","status":"...","duration_ms":N,"steps":{"total":N,"passed":N,"failed":N}}`
/// - `{"event":"file_finished","file":"...","status":"...","duration_ms":N,"summary":{"total":N,"passed":N,"failed":N}}`
/// - `{"event":"done","duration_ms":N,"summary":{"files":N,"tests":N,"steps":{"total":N,"passed":N,"failed":N},"status":"..."},"run_id":"...","report":"..."}`
///
/// `run_id` and `report` (the absolute path of the run's
/// `.tarn/runs/<run_id>/report.json`) are present when the run is
/// archived — not under `--no-last-run-json`. The report is written
/// after `done`; it is complete once the process has exited.
///
/// Failing `step_finished` events include `failure_category` and any
/// `error_code` / `remediation_hints` attached to the step so a consumer
/// can diagnose without waiting for the final report.
pub struct NdjsonProgress {
    writer: Mutex<Box<dyn Write + Send>>,
    mode: ProgressMode,
    /// The run's id and archived report, named in `done`.
    archive: Option<(String, std::path::PathBuf)>,
    /// Tracks the file currently being streamed in sequential mode so step
    /// events can carry the `file` field. In parallel mode this stays empty
    /// because per-test hooks are suppressed — parallel emits the whole
    /// file atomically inside `file_finished`, carrying the file name on
    /// every line.
    current_file: Mutex<Option<String>>,
}

impl NdjsonProgress {
    pub fn new(writer: Box<dyn Write + Send>, mode: ProgressMode) -> Self {
        Self {
            writer: Mutex::new(writer),
            mode,
            archive: None,
            current_file: Mutex::new(None),
        }
    }

    /// Name the run's id and the path its report is archived at in the
    /// `done` event, so a consumer reads that run's report rather than
    /// guessing where `.tarn/` is.
    pub fn with_archive(mut self, run_id: String, report: std::path::PathBuf) -> Self {
        self.archive = Some((run_id, report));
        self
    }

    fn emit(&self, value: Value) {
        let line = match serde_json::to_string(&value) {
            Ok(s) => s,
            Err(_) => return,
        };
        if let Ok(mut w) = self.writer.lock() {
            let _ = writeln!(w, "{}", line);
            let _ = w.flush();
        }
    }

    fn step_event(
        &self,
        file_path: &str,
        phase: &str,
        test: &str,
        step_index: usize,
        step: &StepResult,
    ) {
        let mut obj = json!({
            "event": "step_finished",
            "file": file_path,
            "phase": phase,
            "test": test,
            "step": step.name,
            "step_index": step_index,
            "status": if step.passed { "PASSED" } else { "FAILED" },
            "duration_ms": step.duration_ms,
        });

        // `progress` carries the global `[index/total]` position
        // assigned by the shared `ProgressCounter`. Emitted only for
        // test-phase steps (setup/teardown leave the fields `None`),
        // so consumers can render or ignore it without parsing the
        // phase field.
        if let (Some(index), Some(total)) = (step.progress_index, step.progress_total) {
            obj["progress"] = json!({
                "index": index,
                "total": total,
            });
        }

        // A passing step carries a category only when it was skipped on
        // purpose (`if:`, `skip:` / `only:`, `--allow-exec` missing).
        if let Some(category) = step.error_category {
            obj["failure_category"] = serde_json::to_value(category).unwrap_or(Value::Null);
        }
        if !step.passed {
            if let Some(code) = step.error_code() {
                obj["error_code"] = serde_json::to_value(code).unwrap_or(Value::Null);
            }
            let assertion_failures: Vec<&AssertionResult> = step
                .assertion_results
                .iter()
                .filter(|a| !a.passed)
                .collect();
            if !assertion_failures.is_empty() {
                let details: Vec<Value> = assertion_failures
                    .iter()
                    .map(|a| {
                        let mut entry = json!({
                            "assertion": a.assertion,
                            "expected": a.expected,
                            "actual": a.actual,
                        });
                        if !a.message.is_empty() {
                            entry["message"] = json!(a.message);
                        }
                        if let Some(diff) = &a.diff {
                            entry["diff"] = json!(diff);
                        }
                        entry
                    })
                    .collect();
                obj["assertion_failures"] = json!(details);
            }
        }

        self.emit(obj);
    }
}

impl NdjsonProgress {
    fn current_file_path(&self) -> String {
        self.current_file
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_default()
    }

    fn emit_file_started(&self, file_path: &str, file_name: &str) {
        self.emit(json!({
            "event": "file_started",
            "file": file_path,
            "file_name": file_name,
        }));
    }

    fn emit_test_finished(&self, file_path: &str, test: &TestResult) {
        let passed = test.passed_steps();
        let failed = test.failed_steps();
        self.emit(json!({
            "event": "test_finished",
            "file": file_path,
            "test": test.name,
            "status": if test.passed { "PASSED" } else { "FAILED" },
            "duration_ms": test.duration_ms,
            "steps": {
                "total": test.total_steps(),
                "passed": passed,
                "failed": failed,
            },
        }));
    }

    fn emit_file_finished(&self, file: &FileResult) {
        self.emit(json!({
            "event": "file_finished",
            "file": file.file,
            "file_name": file.name,
            "status": if file.passed { "PASSED" } else { "FAILED" },
            "duration_ms": file.duration_ms,
            "summary": {
                "total": file.total_steps(),
                "passed": file.passed_steps(),
                "failed": file.failed_steps(),
            },
        }));
    }
}

/// NDJSON names the file's setup and teardown steps' test `""`; a
/// test's own teardown steps carry the test's name.
fn ndjson_test_name<'a>(step: &StepStart<'a>) -> &'a str {
    match step.phase {
        StepPhase::Test | StepPhase::TestTeardown => step.test,
        StepPhase::Setup | StepPhase::Teardown => "",
    }
}

impl ProgressReporter for NdjsonProgress {
    fn file_started(&self, file_path: &str, file_name: &str) {
        if self.mode == ProgressMode::Sequential {
            if let Ok(mut guard) = self.current_file.lock() {
                *guard = Some(file_path.to_string());
            }
            self.emit_file_started(file_path, file_name);
        }
    }

    // Sequential runs stream each step as it starts and ends; the
    // phase hooks only close the test.
    fn step_started(&self, step: &StepStart<'_>) {
        if self.mode != ProgressMode::Sequential {
            return;
        }
        let mut obj = json!({
            "event": "step_started",
            "file": step.file_path,
            "phase": step.phase.as_str(),
            "test": ndjson_test_name(step),
            "step": step.step,
            "step_index": step.step_index,
        });
        if let Some((index, total)) = step.position {
            obj["progress"] = json!({ "index": index, "total": total });
        }
        self.emit(obj);
    }

    fn step_finished(&self, step: &StepStart<'_>, result: &StepResult) {
        if self.mode != ProgressMode::Sequential {
            return;
        }
        self.step_event(
            step.file_path,
            step.phase.as_str(),
            ndjson_test_name(step),
            step.step_index,
            result,
        );
    }

    fn setup_finished(&self, _results: &[StepResult], _ctx: &ReportContext) {}

    fn test_finished(&self, test: &TestResult, _ctx: &ReportContext) {
        if self.mode != ProgressMode::Sequential {
            return;
        }
        self.emit_test_finished(&self.current_file_path(), test);
    }

    fn teardown_finished(&self, _results: &[StepResult], _ctx: &ReportContext) {}

    fn file_finished(&self, file: &FileResult) {
        match self.mode {
            ProgressMode::Sequential => {
                self.emit_file_finished(file);
            }
            ProgressMode::Parallel => {
                // In parallel mode we didn't fire any per-step events, so
                // unroll the entire file here atomically under the writer
                // mutex (each emit() acquires the lock independently, but
                // because there is no interleaving with other threads'
                // hooks for this file, the block stays contiguous).
                self.emit_file_started(&file.file, &file.name);
                for (idx, step) in file.setup_results.iter().enumerate() {
                    self.step_event(&file.file, "setup", "", idx, step);
                }
                for test in &file.test_results {
                    for (idx, step) in test.step_results.iter().enumerate() {
                        self.step_event(&file.file, "test", &test.name, idx, step);
                    }
                    for (idx, step) in test.teardown_results.iter().enumerate() {
                        self.step_event(&file.file, "test_teardown", &test.name, idx, step);
                    }
                    self.emit_test_finished(&file.file, test);
                }
                for (idx, step) in file.teardown_results.iter().enumerate() {
                    self.step_event(&file.file, "teardown", "", idx, step);
                }
                self.emit_file_finished(file);
            }
        }
    }

    fn run_finished(&self, result: &RunResult) {
        let total_steps = result.total_steps();
        let passed_steps = result.passed_steps();
        let failed_steps = result.failed_steps();
        let total_tests: usize = result
            .file_results
            .iter()
            .map(|f| f.test_results.len())
            .sum();
        let mut done = json!({
            "event": "done",
            "duration_ms": result.duration_ms,
            "summary": {
                "files": result.total_files(),
                "tests": total_tests,
                "steps": {
                    "total": total_steps,
                    "passed": passed_steps,
                    "failed": failed_steps,
                },
                "status": if result.passed() { "PASSED" } else { "FAILED" },
            },
        });
        if let Some((run_id, report)) = &self.archive {
            done["run_id"] = json!(run_id);
            done["report"] = json!(report.display().to_string());
        }
        self.emit(done);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assert::types::{AssertionResult, FileResult, StepResult, TestResult};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex as StdMutex};

    struct SharedWriter(Arc<StdMutex<Vec<u8>>>);

    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn snapshot(buf: &Arc<StdMutex<Vec<u8>>>) -> String {
        String::from_utf8(buf.lock().unwrap().clone()).unwrap()
    }

    fn make_test(name: &str, passed: bool) -> TestResult {
        TestResult {
            name: name.into(),
            description: None,
            passed,
            duration_ms: 10,
            step_results: vec![StepResult {
                name: format!("{}/step", name),
                description: None,
                debug: false,
                passed,
                duration_ms: 10,
                assertion_results: if passed {
                    vec![AssertionResult::pass("status", "200", "200")]
                } else {
                    vec![AssertionResult::fail("status", "200", "500", "boom")]
                },
                request_info: None,
                response_info: None,
                error_category: None,
                response_status: None,
                response_summary: None,
                captures_set: vec![],
                location: None,
                response_shape_mismatch: None,
                ..Default::default()
            }],
            captures: HashMap::new(),
            teardown_results: vec![],
            case_of: None,
        }
    }

    fn make_file(name: &str, passed: bool) -> FileResult {
        FileResult {
            file: format!("{}.tarn.yaml", name),
            name: name.into(),
            passed,
            duration_ms: 10,
            redaction: RedactionConfig::default(),
            redacted_values: vec![],
            setup_results: vec![],
            test_results: vec![make_test("t1", passed)],
            teardown_results: vec![],
        }
    }

    #[test]
    fn sequential_streams_per_test() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress = HumanProgress::new(
            Box::new(SharedWriter(buf.clone())),
            RenderOptions::default(),
            ProgressMode::Sequential,
        );
        let ctx = ReportContext {
            file_name: "a suite",
            redaction: &RedactionConfig::default(),
            redacted_values: &[],
        };
        progress.file_started("f.tarn.yaml", "F");
        progress.test_finished(&make_test("t1", true), &ctx);
        progress.test_finished(&make_test("t2", false), &ctx);
        let out = snapshot(&buf);
        assert!(out.contains("Running"));
        assert!(out.contains("f.tarn.yaml"));
        assert!(out.contains("t1"));
        assert!(out.contains("t2"));
        assert!(out.contains("boom"));
    }

    #[test]
    fn sequential_only_failed_skips_passing_tests() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress = HumanProgress::new(
            Box::new(SharedWriter(buf.clone())),
            RenderOptions {
                only_failed: true,
                ..RenderOptions::default()
            },
            ProgressMode::Sequential,
        );
        let ctx = ReportContext {
            file_name: "a suite",
            redaction: &RedactionConfig::default(),
            redacted_values: &[],
        };
        progress.test_finished(&make_test("happy", true), &ctx);
        progress.test_finished(&make_test("sad", false), &ctx);
        let out = snapshot(&buf);
        assert!(!out.contains("happy"));
        assert!(out.contains("sad"));
        assert!(out.contains("boom"));
    }

    #[test]
    fn parallel_emits_full_file_atomically_on_file_finished() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress = HumanProgress::new(
            Box::new(SharedWriter(buf.clone())),
            RenderOptions::default(),
            ProgressMode::Parallel,
        );
        progress.file_finished(&make_file("a", true));
        let out = snapshot(&buf);
        assert!(out.contains("Running"));
        assert!(out.contains("a.tarn.yaml"));
        assert!(out.contains("t1"));
    }

    #[test]
    fn parallel_only_failed_skips_passing_files() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress = HumanProgress::new(
            Box::new(SharedWriter(buf.clone())),
            RenderOptions {
                only_failed: true,
                ..RenderOptions::default()
            },
            ProgressMode::Parallel,
        );
        progress.file_finished(&make_file("ok", true));
        progress.file_finished(&make_file("broken", false));
        let out = snapshot(&buf);
        assert!(!out.contains("ok.tarn.yaml"));
        assert!(out.contains("broken.tarn.yaml"));
    }

    #[test]
    fn parallel_ignores_per_test_hooks() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress = HumanProgress::new(
            Box::new(SharedWriter(buf.clone())),
            RenderOptions::default(),
            ProgressMode::Parallel,
        );
        let ctx = ReportContext {
            file_name: "a suite",
            redaction: &RedactionConfig::default(),
            redacted_values: &[],
        };
        progress.file_started("f.tarn.yaml", "F");
        progress.test_finished(&make_test("t1", true), &ctx);
        let out = snapshot(&buf);
        assert!(out.is_empty());
    }

    // -----------------------------------------------------------------
    // NdjsonProgress
    // -----------------------------------------------------------------

    fn collect_ndjson_events(raw: &str) -> Vec<serde_json::Value> {
        raw.lines()
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .collect()
    }

    fn make_run_result(files: Vec<FileResult>) -> RunResult {
        RunResult {
            duration_ms: files.iter().map(|f| f.duration_ms).sum(),
            file_results: files,
        }
    }

    #[test]
    fn ndjson_sequential_emits_file_and_step_and_test_and_file_events() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress = NdjsonProgress::new(
            Box::new(SharedWriter(buf.clone())),
            ProgressMode::Sequential,
        );
        let ctx = ReportContext {
            file_name: "a suite",
            redaction: &RedactionConfig::default(),
            redacted_values: &[],
        };

        progress.file_started("tests/f.tarn.yaml", "F");
        run_test_live(&progress, "tests/f.tarn.yaml", &make_test("t1", true), &ctx);
        run_test_live(
            &progress,
            "tests/f.tarn.yaml",
            &make_test("t2", false),
            &ctx,
        );
        let file = FileResult {
            file: "tests/f.tarn.yaml".into(),
            name: "F".into(),
            passed: false,
            duration_ms: 20,
            redaction: RedactionConfig::default(),
            redacted_values: vec![],
            setup_results: vec![],
            test_results: vec![make_test("t1", true), make_test("t2", false)],
            teardown_results: vec![],
        };
        progress.file_finished(&file);

        let out = snapshot(&buf);
        let events = collect_ndjson_events(&out);

        let kinds: Vec<&str> = events
            .iter()
            .map(|e| e["event"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "file_started",
                "step_started",
                "step_finished",
                "test_finished",
                "step_started",
                "step_finished",
                "test_finished",
                "file_finished",
            ]
        );
        assert_eq!(events[0]["file"], "tests/f.tarn.yaml");

        // t1: its step starts, then passes
        assert_eq!(events[1]["file"], "tests/f.tarn.yaml");
        assert_eq!(events[1]["phase"], "test");
        assert_eq!(events[1]["test"], "t1");
        assert_eq!(events[1]["step"], "t1/step");
        assert_eq!(events[1]["step_index"], 0);
        assert_eq!(events[2]["test"], "t1");
        assert_eq!(events[2]["step"], "t1/step");
        assert_eq!(events[2]["status"], "PASSED");
        assert_eq!(events[3]["test"], "t1");
        assert_eq!(events[3]["status"], "PASSED");

        // t2: its step fails
        assert_eq!(events[5]["test"], "t2");
        assert_eq!(events[5]["status"], "FAILED");
        let fail_details = events[5]["assertion_failures"].as_array().unwrap();
        assert_eq!(fail_details[0]["assertion"], "status");
        assert_eq!(fail_details[0]["expected"], "200");
        assert_eq!(fail_details[0]["actual"], "500");
        assert_eq!(events[6]["test"], "t2");
        assert_eq!(events[6]["status"], "FAILED");

        assert_eq!(events[7]["status"], "FAILED");
    }

    #[test]
    fn ndjson_parallel_emits_atomic_per_file_stream_on_file_finished() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress =
            NdjsonProgress::new(Box::new(SharedWriter(buf.clone())), ProgressMode::Parallel);
        let ctx = ReportContext {
            file_name: "a suite",
            redaction: &RedactionConfig::default(),
            redacted_values: &[],
        };
        // Per-test hooks should be ignored in parallel mode.
        progress.file_started("a.tarn.yaml", "A");
        progress.test_finished(&make_test("ignored", true), &ctx);

        let out = snapshot(&buf);
        assert!(
            out.is_empty(),
            "parallel mode must not emit from per-test hooks: {}",
            out
        );

        progress.file_finished(&make_file("a", true));
        let out = snapshot(&buf);
        let events = collect_ndjson_events(&out);

        // Expect file_started, step_finished for the embedded test, test_finished, file_finished.
        let names: Vec<&str> = events
            .iter()
            .map(|e| e["event"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                "file_started",
                "step_finished",
                "test_finished",
                "file_finished"
            ]
        );
        // Every event must carry the file path.
        for e in &events {
            assert_eq!(e["file"], "a.tarn.yaml");
        }
    }

    #[test]
    fn ndjson_run_finished_emits_done_event_with_summary() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress = NdjsonProgress::new(
            Box::new(SharedWriter(buf.clone())),
            ProgressMode::Sequential,
        );
        let result = make_run_result(vec![make_file("a", true), make_file("b", false)]);
        progress.run_finished(&result);
        let out = snapshot(&buf);
        let events = collect_ndjson_events(&out);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["event"], "done");
        assert_eq!(events[0]["summary"]["files"], 2);
        assert_eq!(events[0]["summary"]["status"], "FAILED");
        assert_eq!(events[0]["summary"]["steps"]["total"], 2);
        assert_eq!(events[0]["summary"]["steps"]["passed"], 1);
        assert_eq!(events[0]["summary"]["steps"]["failed"], 1);
        // No archive: neither field.
        assert!(events[0].get("run_id").is_none() && events[0].get("report").is_none());
    }

    #[test]
    fn ndjson_done_names_the_archived_report() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let report = std::path::PathBuf::from("/p/.tarn/runs/20261209-1/report.json");
        let progress = NdjsonProgress::new(
            Box::new(SharedWriter(buf.clone())),
            ProgressMode::Sequential,
        )
        .with_archive("20261209-1".into(), report.clone());
        progress.run_finished(&make_run_result(vec![make_file("a", true)]));
        let events = collect_ndjson_events(&snapshot(&buf));
        assert_eq!(events[0]["run_id"], "20261209-1");
        assert_eq!(events[0]["report"], report.display().to_string());
    }

    #[test]
    fn ndjson_default_run_finished_is_a_noop_for_human_progress() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress = HumanProgress::new(
            Box::new(SharedWriter(buf.clone())),
            RenderOptions::default(),
            ProgressMode::Sequential,
        );
        progress.run_finished(&make_run_result(vec![make_file("a", true)]));
        let out = snapshot(&buf);
        assert!(out.is_empty(), "HumanProgress should ignore run_finished");
    }

    /// Fire the hooks the runner fires for a test: each step as it
    /// starts and ends, then the test.
    fn run_test_live(
        progress: &dyn ProgressReporter,
        file: &str,
        test: &TestResult,
        ctx: &ReportContext,
    ) {
        for (step_index, result) in test.step_results.iter().enumerate() {
            let start = StepStart {
                file_path: file,
                phase: StepPhase::Test,
                test: &test.name,
                step_index,
                step: &result.name,
                position: result.progress_index.zip(result.progress_total),
            };
            progress.step_started(&start);
            progress.step_finished(&start, result);
        }
        progress.test_finished(test, ctx);
    }

    fn test_with_progress(name: &str, index: Option<u32>, total: Option<u32>) -> TestResult {
        let mut t = make_test(name, true);
        t.step_results[0].progress_index = index;
        t.step_results[0].progress_total = total;
        t
    }

    #[test]
    fn ndjson_step_event_carries_progress_when_stamped() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress = NdjsonProgress::new(
            Box::new(SharedWriter(buf.clone())),
            ProgressMode::Sequential,
        );
        let ctx = ReportContext {
            file_name: "a suite",
            redaction: &RedactionConfig::default(),
            redacted_values: &[],
        };
        progress.file_started("p.tarn.yaml", "P");
        run_test_live(
            &progress,
            "p.tarn.yaml",
            &test_with_progress("t1", Some(3), Some(10)),
            &ctx,
        );

        let events = collect_ndjson_events(&snapshot(&buf));
        for kind in ["step_started", "step_finished"] {
            let step_event = events
                .iter()
                .find(|e| e["event"] == kind)
                .unwrap_or_else(|| panic!("{kind} event should be emitted"));
            assert_eq!(step_event["progress"]["index"], 3, "{kind}");
            assert_eq!(step_event["progress"]["total"], 10, "{kind}");
        }
    }

    #[test]
    fn ndjson_step_event_omits_progress_when_unset() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress = NdjsonProgress::new(
            Box::new(SharedWriter(buf.clone())),
            ProgressMode::Sequential,
        );
        let ctx = ReportContext {
            file_name: "a suite",
            redaction: &RedactionConfig::default(),
            redacted_values: &[],
        };
        progress.file_started("p.tarn.yaml", "P");
        run_test_live(
            &progress,
            "p.tarn.yaml",
            &test_with_progress("t1", None, None),
            &ctx,
        );

        let events = collect_ndjson_events(&snapshot(&buf));
        for kind in ["step_started", "step_finished"] {
            let step_event = events
                .iter()
                .find(|e| e["event"] == kind)
                .unwrap_or_else(|| panic!("{kind} event should be emitted"));
            assert!(
                step_event.get("progress").is_none(),
                "no progress key should be emitted for unstamped steps; got {:?}",
                step_event
            );
        }
    }

    fn live_start<'a>(
        phase: StepPhase,
        test: &'a str,
        step: &'a str,
        position: Option<(u32, u32)>,
    ) -> StepStart<'a> {
        StepStart {
            file_path: "f.tarn.yaml",
            phase,
            test,
            step_index: 0,
            step,
            position,
        }
    }

    #[test]
    fn human_live_step_line_is_erased_by_the_next_output() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress = HumanProgress::new(
            Box::new(SharedWriter(buf.clone())),
            RenderOptions::default(),
            ProgressMode::Sequential,
        )
        .with_live_step(true);
        let ctx = ReportContext {
            file_name: "F",
            redaction: &RedactionConfig::default(),
            redacted_values: &[],
        };
        progress.step_started(&live_start(
            StepPhase::Test,
            "login",
            "POST /session",
            Some((3, 10)),
        ));
        let live = snapshot(&buf);
        assert!(live.contains("[3/10] login › POST /session"), "{live:?}");
        assert!(
            !live.contains('\n'),
            "the live line has no newline: {live:?}"
        );

        // The next step replaces it; the test block erases it.
        progress.step_started(&live_start(StepPhase::Setup, "__setup__", "seed", None));
        progress.test_finished(&make_test("login", true), &ctx);
        let out = snapshot(&buf);
        assert_eq!(out.matches(CLEAR_LIVE_LINE).count(), 2, "{out:?}");
        let after_last_clear = &out[out.rfind(CLEAR_LIVE_LINE).unwrap() + CLEAR_LIVE_LINE.len()..];
        assert!(after_last_clear.contains("login/step"), "{out:?}");
        assert!(!after_last_clear.contains('…'), "{out:?}");
        assert!(
            out.contains("setup › seed"),
            "setup shows its phase: {out:?}"
        );
    }

    #[test]
    fn human_live_step_line_is_cut_to_one_line() {
        let long = "x".repeat(200);
        let line = live_step_line(&live_start(StepPhase::Test, "t", &long, None));
        let plain = strip_ansi_codes(&line);
        assert!(plain.ends_with('…'), "{plain}");
        assert!(plain.chars().count() <= LIVE_LINE_MAX_CHARS + 5, "{plain}");
    }

    #[test]
    fn human_shows_no_live_line_off_a_terminal_or_in_parallel() {
        for (live, mode) in [
            (false, ProgressMode::Sequential),
            (true, ProgressMode::Parallel),
        ] {
            let buf = Arc::new(StdMutex::new(Vec::new()));
            let progress = HumanProgress::new(
                Box::new(SharedWriter(buf.clone())),
                RenderOptions::default(),
                mode,
            )
            .with_live_step(live);
            progress.step_started(&live_start(StepPhase::Test, "t", "s", None));
            assert!(snapshot(&buf).is_empty(), "live={live} mode={mode:?}");
        }
    }

    fn strip_ansi_codes(input: &str) -> String {
        let mut out = String::new();
        let mut chars = input.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test]
    fn ndjson_names_setup_steps_with_an_empty_test() {
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress = NdjsonProgress::new(
            Box::new(SharedWriter(buf.clone())),
            ProgressMode::Sequential,
        );
        let start = live_start(StepPhase::Setup, "__setup__", "seed", None);
        progress.step_started(&start);
        progress.step_finished(&start, &make_test("x", true).step_results[0]);
        let events = collect_ndjson_events(&snapshot(&buf));
        assert_eq!(events.len(), 2);
        for event in &events {
            assert_eq!(event["phase"], "setup");
            assert_eq!(event["test"], "");
        }

        // Parallel output is written a file at a time.
        let buf = Arc::new(StdMutex::new(Vec::new()));
        let progress =
            NdjsonProgress::new(Box::new(SharedWriter(buf.clone())), ProgressMode::Parallel);
        progress.step_started(&start);
        assert!(snapshot(&buf).is_empty());
    }
}
