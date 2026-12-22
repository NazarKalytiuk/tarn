//! Sends the load of a benchmark and gathers what comes back.
//!
//! Everything is a flow: a list of steps one virtual user runs in order.
//! A single benchmarked step is a flow of one. The virtual users are
//! futures on the calling thread, so requests are prepared one at a time
//! and a seeded generator gives the same values in every run; sending,
//! assertions, captures and scripts run on the worker threads.

use super::data::{DataSet, Row, Rows};
use super::settings::{Amount, Plan};
use super::stats::{Histogram, Recorder, Sample, Summary};
use crate::assert;
use crate::capture;
use crate::cookie::CookieJar;
use crate::duration::format_ms;
use crate::error::TarnError;
use crate::http::{self, HttpResponse, LoadedFilePart, OwnedBody};
use crate::interpolation::Context;
use crate::model::{Assertion, RedactionConfig, Step, TestFile};
use crate::report::redaction::sanitize_string;
use crate::runner::{self, LifecycleState, RequestScope, RunOptions, SchemaFiles};
use futures_util::future::join_all;
use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Timeout of a request when neither the step nor the defaults set one.
const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 30_000;

/// How often a waiting worker looks whether the run is to stop.
const STOP_CHECK: Duration = Duration::from_millis(50);

/// How many different clean-up failures of a scenario are reported.
const MAX_CLEANUP_ERRORS: usize = 10;

/// What the benchmarks of one file share.
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub test_file: &'a TestFile,
    /// The file's name in results.
    pub label: &'a str,
    pub base_dir: &'a Path,
    pub env: &'a HashMap<String, String>,
    pub run_opts: &'a RunOptions,
    /// Captures and cookies of the setup.
    pub state: &'a LifecycleState,
}

impl Scope<'_> {
    /// What templates resolve against right after the setup.
    pub fn context(&self) -> Context {
        Context::with_values(
            self.env.clone(),
            self.state.captures.clone(),
            self.state.optional_unset.clone(),
        )
        .with_run_id(&self.state.run_id)
    }
}

/// Output of a run besides its numbers.
#[derive(Clone, Copy)]
pub struct Observer<'a> {
    /// Length of the intervals of the time series.
    pub interval: Duration,
    /// Show the state of the run on stderr.
    pub progress: bool,
    pub raw: Option<&'a RawExport>,
}

/// One CSV line per measured request, written as it finishes.
pub struct RawExport {
    writer: RefCell<csv::Writer<Box<dyn Write>>>,
    error: RefCell<Option<String>>,
}

impl RawExport {
    pub fn new(out: Box<dyn Write>) -> Self {
        let export = Self {
            writer: RefCell::new(csv::Writer::from_writer(out)),
            error: RefCell::new(None),
        };
        export.write([
            "elapsed_ms",
            "file",
            "test",
            "step",
            "status",
            "success",
            "latency_ms",
            "ttfb_ms",
            "body_read_ms",
            "wire_bytes",
            "decoded_bytes",
            "error",
        ]);
        export
    }

    fn write<T: AsRef<[u8]>>(&self, record: impl IntoIterator<Item = T>) {
        if let Err(e) = self.writer.borrow_mut().write_record(record) {
            self.error.borrow_mut().get_or_insert(e.to_string());
        }
    }

    fn sample(&self, at: Duration, file: &str, test: &str, step: &str, sample: &Sample) {
        self.write([
            at.as_millis().to_string(),
            file.to_string(),
            test.to_string(),
            step.to_string(),
            sample.status.to_string(),
            sample.error.is_none().to_string(),
            sample.latency_ms.to_string(),
            sample.ttfb_ms.to_string(),
            sample.body_read_ms.to_string(),
            sample.wire_bytes.to_string(),
            sample.decoded_bytes.to_string(),
            sample.error.clone().unwrap_or_default(),
        ]);
    }

    /// Flush, and report the first line that could not be written.
    pub fn finish(self) -> Result<(), String> {
        let flushed = self.writer.into_inner().flush().map_err(|e| e.to_string());
        match self.error.into_inner() {
            Some(error) => Err(error),
            None => flushed,
        }
    }
}

/// Steps one virtual user runs in order.
pub struct Flow<'a> {
    /// The named test the steps belong to.
    pub test: Option<&'a str>,
    pub steps: Vec<&'a Step>,
    /// Whether the steps are run like a test is: with captures, scripts,
    /// `if:`, `delay:` and clean-up. Without it each run is one request,
    /// and what the step defers.
    pub scenario: bool,
    /// Steps that clean up after each run of a scenario.
    pub cleanup: Vec<Step>,
    /// Share of the runs in a mix.
    pub weight: u64,
}

/// A step ready to be sent any number of times.
struct ReadyStep {
    step: Arc<Step>,
    schema_files: Arc<SchemaFiles>,
    client: reqwest::Client,
    /// The step's own data source.
    rows: Option<RefCell<Rows>>,
    /// Multipart files already read, by the paths of the request.
    files: RefCell<HashMap<Vec<String>, Arc<Vec<LoadedFilePart>>>>,
    /// The URL of the first request, with secrets masked.
    url: String,
    deferred: Vec<ReadyStep>,
}

struct ReadyFlow<'a> {
    flow: &'a Flow<'a>,
    steps: Vec<ReadyStep>,
    cleanup: Vec<ReadyStep>,
}

/// Results of one flow.
#[derive(Debug)]
pub struct FlowOutcome {
    pub steps: Vec<StepOutcome>,
    /// Latencies of the runs in which every step passed.
    pub completed: Histogram,
    pub failed: u64,
    pub cleanup_errors: Vec<String>,
}

#[derive(Debug)]
pub struct StepOutcome {
    pub url: String,
    pub summary: Summary,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WarmupResult {
    pub requests: u64,
    pub failed: u64,
    pub duration_ms: u64,
}

/// How well a fixed rate was kept.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RateResult {
    pub target_rps: f64,
    pub achieved_rps: f64,
    /// Started behind schedule, because no worker was free.
    pub late: u64,
    /// Scheduled but never started.
    pub dropped: u64,
}

#[derive(Debug)]
pub struct Outcome {
    pub flows: Vec<FlowOutcome>,
    pub total: Summary,
    pub warmup: Option<WarmupResult>,
    pub rate: Option<RateResult>,
    pub interrupted: bool,
}

/// Why nothing was measured.
#[derive(Debug)]
pub enum RunError {
    /// The step needs these captures, which the setup does not set.
    NeedsCaptures {
        step: String,
        captures: Vec<String>,
    },
    Failed(TarnError),
}

impl From<TarnError> for RunError {
    fn from(error: TarnError) -> Self {
        RunError::Failed(error)
    }
}

impl From<RunError> for TarnError {
    fn from(error: RunError) -> Self {
        match error {
            RunError::Failed(error) => error,
            RunError::NeedsCaptures { step, captures } => TarnError::Config(format!(
                "tarn bench cannot resolve {} in step '{step}'. Bench runs the file's setup but not earlier steps of a test; capture the value in `setup:`, pass it with --var, or benchmark the whole test with --scenario.",
                captures.join(", ")
            )),
        }
    }
}

/// Check that every request of `flows` can be built, then send the load
/// of `plan`.
pub fn run(
    scope: Scope<'_>,
    flows: &[Flow<'_>],
    plan: &Plan,
    observer: Observer<'_>,
) -> Result<Outcome, RunError> {
    let builder = Builder {
        scope,
        clients: RefCell::default(),
        shared_rows: shared_rows(scope)?,
    };
    let ready = flows
        .iter()
        .map(|flow| builder.ready_flow(flow))
        .collect::<Result<Vec<_>, _>>()?;
    let runtime = tokio::runtime::Runtime::new()
        .map_err(|e| TarnError::Http(format!("Failed to create async runtime: {}", e)))?;
    let engine = Engine {
        scope,
        redaction: Arc::new(scope.test_file.redaction.clone().unwrap_or_default()),
        flows: &ready,
        shared_rows: builder.shared_rows,
        plan,
        observer,
    };
    Ok(runtime.block_on(engine.run())?)
}

/// The rows of `defaults.bench.data`, of which each run takes one for all
/// its steps.
fn shared_rows(scope: Scope<'_>) -> Result<Option<RefCell<Rows>>, TarnError> {
    let bench = scope.test_file.defaults.as_ref();
    let data = bench.and_then(|d| d.bench.as_ref()?.data.as_ref());
    data.map(|data| {
        Ok(RefCell::new(Rows::new(DataSet::load(
            data,
            scope.base_dir,
        )?)))
    })
    .transpose()
}

struct Builder<'a> {
    scope: Scope<'a>,
    /// One client per connect timeout, so steps share connections.
    clients: RefCell<HashMap<Option<u64>, reqwest::Client>>,
    shared_rows: Option<RefCell<Rows>>,
}

impl Builder<'_> {
    fn ready_flow<'f>(&self, flow: &'f Flow<'f>) -> Result<ReadyFlow<'f>, RunError> {
        Ok(ReadyFlow {
            flow,
            steps: self.ready_steps(flow.steps.iter().copied(), flow.scenario)?,
            cleanup: self.ready_steps(flow.cleanup.iter(), true)?,
        })
    }

    fn ready_steps<'s>(
        &self,
        steps: impl Iterator<Item = &'s Step>,
        scenario: bool,
    ) -> Result<Vec<ReadyStep>, RunError> {
        steps.map(|step| self.ready_step(step, scenario)).collect()
    }

    /// Build one request up front: a broken body file or a template that
    /// cannot be resolved would otherwise turn into N identical failures.
    fn ready_step(&self, step: &Step, scenario: bool) -> Result<ReadyStep, RunError> {
        let scope = self.scope;
        if let Some(problem) = unsupported(step) {
            return Err(TarnError::Config(problem).into());
        }
        let rows = match step.bench.as_ref().and_then(|b| b.data.as_ref()) {
            Some(data) => Some(RefCell::new(Rows::new(DataSet::load(
                data,
                scope.base_dir,
            )?))),
            None => None,
        };
        let row = match rows.as_ref().or(self.shared_rows.as_ref()) {
            Some(rows) => rows.borrow().set().common_row(),
            None => Row::new(),
        };
        let jar = runner::cookie_jar_for_step(step, scope.test_file, &scope.state.cookie_jars);
        let probe = runner::prepare_request(
            step,
            RequestScope {
                env: scope.env,
                captures: &scope.state.captures,
                optional_unset: &scope.state.optional_unset,
                test_file: scope.test_file,
                cookie_jar: jar,
                base_dir: scope.base_dir,
                run_id: &scope.state.run_id,
                compressed: scope.run_opts.http.compressed,
                row: Some(&row),
            },
        );
        if let Some(error) = probe.body_error {
            return Err(error.into());
        }
        let schema_files = SchemaFiles::load(step, scope.base_dir)?;
        let mut unresolved = probe.unresolved.clone();
        if let Some(assertion) = &step.assertions {
            unresolved.extend(runner::interpolate_assertion_checked(assertion, &probe.ctx).1);
        }
        if scenario {
            // Set by an earlier step, which the parser has checked.
            unresolved.retain(|name| !name.trim().starts_with("capture."));
        }
        if !unresolved.is_empty() {
            return Err(unresolved_error(step, unresolved));
        }

        let connect_timeout = probe.transport.connect_timeout_ms;
        let client = match self.clients.borrow().get(&connect_timeout) {
            Some(client) => client.clone(),
            None => http::build_async_client(&scope.run_opts.http, connect_timeout)?,
        };
        self.clients
            .borrow_mut()
            .insert(connect_timeout, client.clone());

        let redaction = scope.test_file.redaction.clone().unwrap_or_default();
        let mut secrets = probe.secrets.clone();
        secrets.extend(runner::collect_redacted_env_values(scope.env, &redaction));
        let ready = ReadyStep {
            step: Arc::new(step.clone()),
            schema_files: Arc::new(schema_files),
            client,
            rows,
            files: RefCell::default(),
            url: sanitize_string(&probe.url, &redaction.replacement, &secrets),
            deferred: self.ready_steps(step.defer.iter(), true)?,
        };
        if let Some(multipart) = &probe.multipart {
            // A path may hold a capture that only a run can fill in.
            if probe.unresolved.is_empty() {
                ready.multipart_files(multipart, scope.base_dir)?;
            }
        }
        Ok(ready)
    }
}

/// Why a step cannot be sent as load, if it cannot.
pub fn unsupported(step: &Step) -> Option<String> {
    if !step.is_request() {
        return Some(format!(
            "tarn bench targets HTTP request steps; '{}' is a `command:` step and cannot be benchmarked",
            step.name
        ));
    }
    step.poll.as_ref().map(|_| {
        format!(
            "tarn bench cannot benchmark '{}': `poll:` steps wait for a condition and have no meaningful latency",
            step.name
        )
    })
}

fn unresolved_error(step: &Step, mut unresolved: Vec<String>) -> RunError {
    unresolved.sort();
    unresolved.dedup();
    let starts_with = |prefix: &'static str| move |name: &String| name.trim().starts_with(prefix);
    if unresolved.iter().all(starts_with("capture.")) {
        return RunError::NeedsCaptures {
            step: step.name.clone(),
            captures: unresolved,
        };
    }
    let mut message = format!(
        "tarn bench cannot resolve {} in step '{}'.",
        unresolved.join(", "),
        step.name
    );
    if unresolved.iter().any(starts_with("data.")) {
        message.push_str(
            " `data.*` is a column of the `bench: { data: ... }` file, and every row must have it.",
        );
    }
    if unresolved.iter().any(starts_with("env.")) {
        message.push_str(" Set the variable in `env:` or pass it with --var.");
    }
    TarnError::Config(message).into()
}

impl ReadyStep {
    fn multipart_files(
        &self,
        multipart: &crate::model::MultipartBody,
        base_dir: &Path,
    ) -> Result<Arc<Vec<LoadedFilePart>>, TarnError> {
        let paths: Vec<String> = multipart.files.iter().map(|f| f.path.clone()).collect();
        if let Some(files) = self.files.borrow().get(&paths) {
            return Ok(files.clone());
        }
        let files = Arc::new(http::load_multipart_files(multipart, base_dir)?);
        self.files.borrow_mut().insert(paths, files.clone());
        Ok(files)
    }
}

/// What one run of a flow carries from step to step.
struct RunState {
    captures: HashMap<String, serde_json::Value>,
    optional_unset: HashSet<String>,
    cookie_jars: HashMap<String, CookieJar>,
    /// Whether the last step set its captures.
    captured: bool,
    /// The run's row of `defaults.bench.data`.
    row: Option<Row>,
}

/// A request handed to a worker thread, with all it needs.
struct Call {
    step: Arc<Step>,
    client: reqwest::Client,
    url: String,
    headers: HashMap<String, String>,
    body: OwnedBody,
    transport: http::RequestTransportOptions,
    http_version: Option<crate::model::HttpVersionPreference>,
    assertion: Option<Assertion>,
    jar: Option<CookieJar>,
    manages_cookie_header: bool,
    /// When the request was due, if that is what latency counts from.
    due: Option<Instant>,
    /// Captures and scripts are part of the step.
    chain: Option<Chain>,
}

struct Chain {
    ctx: Context,
    captures: HashMap<String, serde_json::Value>,
    redaction: Arc<RedactionConfig>,
}

struct Reply {
    sample: Sample,
    jar: Option<CookieJar>,
    /// The captures after the step, when all of its own succeeded.
    captured: Option<Captured>,
    secrets: BTreeSet<String>,
}

struct Captured {
    captures: HashMap<String, serde_json::Value>,
    optional_unset: HashSet<String>,
}

impl Call {
    async fn send(mut self) -> Reply {
        let started = Instant::now();
        let waited_ms = self
            .due
            .map_or(0, |due| started.duration_since(due).as_millis() as u64);
        let session = self.jar.as_mut().map(|jar| http::CookieSession {
            jar,
            manages_cookie_header: self.manages_cookie_header,
        });
        let response = http::send_async(
            &self.client,
            (&self.step.request().method, &self.url),
            &self.headers,
            &self.body,
            self.transport,
            self.http_version,
            session,
        )
        .await;
        let mut reply = Reply {
            sample: Sample::default(),
            jar: None,
            captured: None,
            secrets: BTreeSet::new(),
        };
        match response {
            Err(error) => {
                reply.sample.service_ms = started.elapsed().as_millis() as u64;
                reply.sample.error = Some(error.to_string());
            }
            Ok(response) => {
                if let Some(jar) = self.jar.as_mut() {
                    jar.capture_from_response(&response.url, &response.raw_headers);
                }
                reply.sample = Sample {
                    status: response.status,
                    error: response_failure(self.assertion.as_ref(), &response),
                    service_ms: response.timings.total_ms,
                    ttfb_ms: response.timings.ttfb_ms,
                    body_read_ms: response.timings.body_read_ms,
                    wire_bytes: response.wire_bytes,
                    decoded_bytes: response.body_bytes.len() as u64,
                    ..Sample::default()
                };
                if let (None, Some(chain)) = (&reply.sample.error, self.chain.take()) {
                    chain.apply(&self.step, &response, &mut reply);
                }
            }
        }
        reply.sample.latency_ms = waited_ms + reply.sample.service_ms;
        reply.jar = self.jar;
        reply
    }
}

impl Chain {
    /// Extract the step's captures and run its script, as `tarn run` does.
    fn apply(mut self, step: &Step, response: &HttpResponse, reply: &mut Reply) {
        let view = capture::ResponseView {
            status: response.status,
            url: &response.url,
            body: &response.body,
            headers: &response.headers,
            raw_headers: &response.raw_headers,
        };
        let extraction = match capture::extract_captures(&view, &step.capture, &self.ctx) {
            Ok(extraction) => extraction,
            Err(error) => {
                reply.sample.error = Some(error.to_string());
                return;
            }
        };
        self.captures.extend(extraction.values);
        for name in &extraction.optional_unset {
            self.captures.remove(name);
        }
        runner::record_redacted_named_values(&self.captures, &self.redaction, &mut reply.secrets);
        let (results, passed) = runner::run_script_if_present(
            step,
            response,
            &mut self.captures,
            Vec::new(),
            &self.redaction,
            &mut reply.secrets,
        );
        if !passed {
            reply.sample.error = results
                .into_iter()
                .find(|result| !result.passed)
                .map(|result| result.message);
        }
        reply.captured = Some(Captured {
            captures: self.captures,
            optional_unset: extraction.optional_unset.into_iter().collect(),
        });
    }
}

/// Why a benchmark response counts as a failure, or `None` when it passes.
/// Uses the step's assertions exactly as `tarn run` does; without a
/// `status` assertion, 4xx and 5xx responses fail.
fn response_failure(assertion: Option<&Assertion>, response: &HttpResponse) -> Option<String> {
    if let Some(assertion) = assertion {
        let results = assert::run_assertions(assertion, response);
        if let Some(failed) = results.iter().find(|r| !r.passed) {
            return Some(failed.message.clone());
        }
    }
    let has_status_assertion = assertion.is_some_and(|a| a.status.is_some());
    if !has_status_assertion && response.status >= 400 {
        return Some(format!(
            "HTTP {} (the step has no `assert.status`, so bench treats 4xx/5xx as failures)",
            response.status
        ));
    }
    None
}

struct Engine<'a> {
    scope: Scope<'a>,
    redaction: Arc<RedactionConfig>,
    flows: &'a [ReadyFlow<'a>],
    shared_rows: Option<RefCell<Rows>>,
    plan: &'a Plan,
    observer: Observer<'a>,
}

/// One stretch of load: the warm-up or the measurement.
struct Phase {
    start: Instant,
    /// Runs still to be claimed; `None` when time is the limit.
    remaining: Cell<Option<u64>>,
    /// Workers that have not begun; each has a run set aside.
    unstarted: Cell<u64>,
    deadline: Option<Instant>,
    /// When the run was seen to be interrupted.
    interrupted: Cell<Option<Instant>>,
    /// Runs started, their total at a fixed rate, and the last start.
    started: Cell<u64>,
    late: Cell<u64>,
    last_start: Cell<Duration>,
    /// When the last request finished.
    last_done: Cell<Duration>,
    /// Smooth weighted round-robin over the flows.
    credits: RefCell<Vec<i64>>,
    results: RefCell<Results>,
}

struct Results {
    flows: Vec<FlowResults>,
    total: Recorder,
}

struct FlowResults {
    steps: Vec<Recorder>,
    completed: Histogram,
    failed: u64,
    cleanup_errors: Vec<String>,
}

impl Engine<'_> {
    async fn run(&self) -> Result<Outcome, TarnError> {
        let mut warmup = None;
        if let Some(amount) = self.plan.warmup {
            let phase = self.phase(amount, None);
            self.closed_loop(&phase, None, Duration::ZERO).await;
            let results = phase.results.into_inner();
            let result = WarmupResult {
                requests: results.total.requests(),
                failed: results.total.failures(),
                duration_ms: phase.last_done.get().as_millis() as u64,
            };
            if result.requests > 0 && result.failed == result.requests {
                let errors = results.total.finish(Duration::ZERO, 1).errors;
                return Err(TarnError::Http(format!(
                    "tarn bench: all {} warm-up requests failed, nothing was measured. {}",
                    result.requests,
                    errors.join("; ")
                )));
            }
            warmup = Some(result);
        }

        let workers = match self.plan.amount {
            Amount::Requests(requests) => self.plan.concurrency.min(requests),
            Amount::For(_) => self.plan.concurrency,
        };
        let ramp_up = self.plan.ramp_up.unwrap_or_default();
        let ramped_at = ramp_up.mul_f64((workers - 1) as f64 / workers as f64);
        let phase = self.phase(self.plan.amount, Some(ramped_at));
        let load = async {
            match self.plan.rate {
                Some(rate) => self.open_loop(&phase, rate, workers).await,
                None => {
                    self.closed_loop(&phase, self.observer.raw, ramp_up).await;
                }
            }
        };
        if self.observer.progress {
            tokio::select! {
                () = load => {}
                () = self.show_progress(&phase) => {}
            }
            clear_progress();
        } else {
            load.await;
        }
        Ok(self.outcome(phase, warmup))
    }

    fn phase(&self, amount: Amount, ramped_at: Option<Duration>) -> Phase {
        let ramped_at = ramped_at.unwrap_or_default();
        let recorder = || Recorder::new(self.observer.interval, ramped_at);
        let start = Instant::now();
        let (remaining, deadline) = match amount {
            Amount::Requests(requests) => (Some(requests), None),
            Amount::For(duration) => (None, Some(start + duration)),
        };
        Phase {
            start,
            remaining: Cell::new(remaining),
            unstarted: Cell::new(0),
            deadline,
            interrupted: Cell::new(None),
            started: Cell::new(0),
            late: Cell::new(0),
            last_start: Cell::new(Duration::ZERO),
            last_done: Cell::new(Duration::ZERO),
            credits: RefCell::new(vec![0; self.flows.len()]),
            results: RefCell::new(Results {
                flows: self
                    .flows
                    .iter()
                    .map(|flow| FlowResults {
                        steps: flow.steps.iter().map(|_| recorder()).collect(),
                        completed: Histogram::default(),
                        failed: 0,
                        cleanup_errors: Vec::new(),
                    })
                    .collect(),
                total: recorder(),
            }),
        }
    }

    fn outcome(&self, phase: Phase, warmup: Option<WarmupResult>) -> Outcome {
        let interrupted = self.interrupted(&phase);
        let last_done = phase.last_done.get();
        // A timed run lasts its time, even when the last request was done
        // before it.
        let elapsed = match phase.deadline {
            Some(deadline) if !interrupted => last_done.max(deadline - phase.start),
            _ => last_done,
        };
        let rate = self.plan.rate.map(|rate| phase.rate_result(rate));
        let concurrency = self.plan.concurrency;
        let results = phase.results.into_inner();
        Outcome {
            flows: results
                .flows
                .into_iter()
                .zip(self.flows)
                .map(|(results, flow)| FlowOutcome {
                    steps: results
                        .steps
                        .into_iter()
                        .zip(&flow.steps)
                        .map(|(recorder, step)| StepOutcome {
                            url: step.url.clone(),
                            summary: recorder.finish(elapsed, concurrency),
                        })
                        .collect(),
                    completed: results.completed,
                    failed: results.failed,
                    cleanup_errors: results.cleanup_errors,
                })
                .collect(),
            total: results.total.finish(elapsed, concurrency),
            warmup,
            rate,
            interrupted,
        }
    }

    fn interrupted(&self, phase: &Phase) -> bool {
        if phase.interrupted.get().is_none() && self.scope.run_opts.interrupt.is_requested() {
            phase.interrupted.set(Some(Instant::now()));
        }
        phase.interrupted.get().is_some()
    }

    /// Whether no further request may start.
    fn stopping(&self, phase: &Phase) -> bool {
        self.interrupted(phase) || phase.deadline.is_some_and(|end| Instant::now() >= end)
    }

    /// Wait until `until`, or less when `stop` says so.
    async fn wait(&self, until: Instant, stop: impl Fn() -> bool) {
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() || stop() {
                return;
            }
            tokio::time::sleep(left.min(STOP_CHECK)).await;
        }
    }

    /// `concurrency` workers, each starting a run when its last one is
    /// done. The workers begin evenly spread over `ramp_up`.
    async fn closed_loop(&self, phase: &Phase, raw: Option<&RawExport>, ramp_up: Duration) {
        let workers = match phase.remaining.get() {
            Some(runs) => self.plan.concurrency.min(runs),
            None => self.plan.concurrency,
        };
        phase.unstarted.set(workers);
        join_all((0..workers).map(|worker| async move {
            let begin = phase.start + ramp_up.mul_f64(worker as f64 / workers as f64);
            self.wait(begin, || self.stopping(phase)).await;
            phase.unstarted.set(phase.unstarted.get() - 1);
            while !self.stopping(phase) && phase.claim() {
                self.run_flow(phase, raw, None).await;
            }
        }))
        .await;
    }

    /// Start a run every `1 / rate` seconds, with at most `workers` at a
    /// time. A run that finds no free worker starts late.
    async fn open_loop(&self, phase: &Phase, rate: f64, workers: u64) {
        join_all((0..workers).map(|_| async move {
            loop {
                let ticket = phase.started.get();
                let due = phase.due(ticket, rate);
                if phase.deadline.is_some_and(|end| due >= end)
                    || self.stopping(phase)
                    || !phase.claim()
                {
                    return;
                }
                phase.started.set(ticket + 1);
                let behind = Instant::now().saturating_duration_since(due);
                let late = behind >= Duration::from_millis(1);
                if late {
                    phase.late.set(phase.late.get() + 1);
                } else {
                    self.wait(due, || self.interrupted(phase)).await;
                    if self.interrupted(phase) {
                        phase.started.set(phase.started.get() - 1);
                        return;
                    }
                }
                phase
                    .last_start
                    .set(phase.last_start.get().max(phase.start.elapsed()));
                self.run_flow(phase, self.observer.raw, late.then_some(due))
                    .await;
            }
        }))
        .await;
    }

    /// One virtual user going once through a flow.
    async fn run_flow(&self, phase: &Phase, raw: Option<&RawExport>, mut due: Option<Instant>) {
        let index = phase.next_flow(self.flows);
        let ready = &self.flows[index];
        let state = self.scope.state;
        let mut run = RunState {
            captures: state.captures.clone(),
            optional_unset: state.optional_unset.clone(),
            cookie_jars: state.cookie_jars.clone(),
            captured: false,
            row: self
                .shared_rows
                .as_ref()
                .map(|rows| rows.borrow_mut().take()),
        };
        let mut latency_ms = 0;
        let mut passed = true;
        let mut finished = true;
        let mut deferred = Vec::new();

        for (position, step) in ready.steps.iter().enumerate() {
            if ready.flow.scenario {
                if self.skips(step, &run) {
                    continue;
                }
                self.think(step, || self.stopping(phase)).await;
                if position > 0 && self.stopping(phase) {
                    finished = false;
                    break;
                }
            }
            // Deferred steps need what their step captured.
            let chained = ready.flow.scenario || !step.deferred.is_empty();
            let sample = self.request(step, &mut run, chained, due.take()).await;
            let at = phase.start.elapsed();
            phase.last_done.set(at);
            {
                let mut results = phase.results.borrow_mut();
                results.total.record(at, &sample);
                results.flows[index].steps[position].record(at, &sample);
            }
            if let Some(raw) = raw {
                let test = ready.flow.test.unwrap_or_default();
                raw.sample(at, self.scope.label, test, &step.step.name, &sample);
            }
            latency_ms += sample.latency_ms;
            let registers = runner::registers_cleanup(
                &step.step,
                sample.error.is_none(),
                sample.status > 0,
                |_| run.captured,
            );
            if registers {
                deferred.push((
                    &step.deferred,
                    run.captures.clone(),
                    run.optional_unset.clone(),
                ));
            }
            if sample.error.is_some() {
                passed = false;
                break;
            }
        }

        if finished {
            let mut results = phase.results.borrow_mut();
            let flow = &mut results.flows[index];
            if passed {
                flow.completed.record(latency_ms);
            } else {
                flow.failed += 1;
            }
        }
        let (captures, optional_unset) = (run.captures, run.optional_unset);
        deferred.insert(0, (&ready.cleanup, captures, optional_unset));
        for (steps, captures, optional_unset) in deferred.into_iter().rev() {
            run.captures = captures;
            run.optional_unset = optional_unset;
            self.clean_up(phase, index, steps, &mut run).await;
        }
    }

    /// Requests that undo what a run created. They are not measured, but
    /// their failures are reported.
    async fn clean_up(&self, phase: &Phase, flow: usize, steps: &[ReadyStep], run: &mut RunState) {
        for step in steps {
            if self.skips(step, run) {
                continue;
            }
            self.think(step, || false).await;
            let sample = self.request(step, run, true, None).await;
            if let Some(error) = sample.error {
                let message = format!("step '{}': {}", step.step.name, error);
                let errors = &mut phase.results.borrow_mut().flows[flow].cleanup_errors;
                if errors.len() < MAX_CLEANUP_ERRORS && !errors.contains(&message) {
                    errors.push(message);
                }
            }
        }
    }

    /// Whether the step's `if:` / `unless:` leaves it out of this run.
    fn skips(&self, step: &ReadyStep, run: &RunState) -> bool {
        let context = || {
            let mut ctx = Context::with_values(
                self.scope.env.clone(),
                run.captures.clone(),
                run.optional_unset.clone(),
            )
            .with_run_id(&self.scope.state.run_id);
            ctx.data = run.row.clone().unwrap_or_default();
            ctx
        };
        runner::evaluate_step_condition(&step.step, context).is_some()
    }

    /// The step's `delay:`, the time a user would take before it.
    async fn think(&self, step: &ReadyStep, stop: impl Fn() -> bool) {
        if let Some(delay) = runner::step_delay(&step.step, self.scope.test_file) {
            self.wait(Instant::now() + delay, stop).await;
        }
    }

    async fn request(
        &self,
        ready: &ReadyStep,
        run: &mut RunState,
        chained: bool,
        due: Option<Instant>,
    ) -> Sample {
        run.captured = false;
        let scope = self.scope;
        let step = &ready.step;
        let row = match &ready.rows {
            Some(rows) => rows.borrow_mut().take(),
            None => run.row.clone().unwrap_or_default(),
        };
        let jar_name = runner::cookie_jar_name(step, scope.test_file);
        let jar = jar_name
            .as_ref()
            .map(|name| run.cookie_jars.entry(name.clone()).or_default());
        let prepared = runner::prepare_request(
            step,
            RequestScope {
                env: scope.env,
                captures: &run.captures,
                optional_unset: &run.optional_unset,
                test_file: scope.test_file,
                cookie_jar: jar.as_deref(),
                base_dir: scope.base_dir,
                run_id: &scope.state.run_id,
                compressed: scope.run_opts.http.compressed,
                row: Some(&row),
            },
        );
        let failed = |error: String| Sample {
            error: Some(error),
            ..Sample::default()
        };
        if let Some(error) = prepared.body_error {
            return failed(error.to_string());
        }
        let mut unresolved = prepared.unresolved;
        let mut assertion = None;
        if let Some(own) = &step.assertions {
            let (interpolated, missing) = runner::interpolate_assertion_checked(own, &prepared.ctx);
            unresolved.extend(missing);
            assertion = Some(ready.schema_files.apply(interpolated));
        }
        if !unresolved.is_empty() {
            return failed(format!("cannot resolve {}", unresolved.join(", ")));
        }
        let body = if let Some(body) = prepared.multipart {
            match ready.multipart_files(&body, scope.base_dir) {
                Ok(files) => OwnedBody::Multipart { body, files },
                Err(error) => return failed(error.to_string()),
            }
        } else if let Some(form) = prepared.form {
            OwnedBody::Form(form)
        } else if let Some(verbatim) = prepared.verbatim {
            OwnedBody::Raw(verbatim.bytes)
        } else {
            prepared.body.map_or(OwnedBody::Empty, OwnedBody::Json)
        };
        let mut transport = prepared.transport;
        transport
            .timeout_ms
            .get_or_insert(DEFAULT_REQUEST_TIMEOUT_MS);
        let call = Call {
            step: step.clone(),
            client: ready.client.clone(),
            url: prepared.url,
            headers: prepared.headers,
            body,
            transport,
            http_version: scope.run_opts.http.http_version,
            assertion,
            jar: jar.map(|jar| jar.clone()),
            manages_cookie_header: !prepared.user_cookie_header,
            due,
            chain: chained.then(|| Chain {
                ctx: prepared.ctx,
                captures: run.captures.clone(),
                redaction: self.redaction.clone(),
            }),
        };
        let reply = match tokio::spawn(call.send()).await {
            Ok(reply) => reply,
            Err(error) => return failed(format!("Task failed: {error}")),
        };
        if let (Some(name), Some(jar)) = (jar_name, reply.jar) {
            run.cookie_jars.insert(name, jar);
        }
        if let Some(captured) = reply.captured {
            run.captured = true;
            run.captures = captured.captures;
            run.optional_unset.extend(captured.optional_unset);
        }
        let mut sample = reply.sample;
        if let Some(error) = &mut sample.error {
            let mut secrets = prepared.secrets;
            secrets.extend(runner::collect_redacted_env_values(
                scope.env,
                &self.redaction,
            ));
            secrets.extend(reply.secrets);
            *error = sanitize_string(error, &self.redaction.replacement, &secrets);
        }
        sample
    }

    /// A line on stderr that says how the run is doing, once a second.
    async fn show_progress(&self, phase: &Phase) {
        let mut before = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let results = phase.results.borrow();
            let requests = results.total.requests();
            let elapsed = format_ms(phase.start.elapsed().as_millis() as u64);
            let of = match self.plan.amount {
                Amount::Requests(requests) => format!("/{requests}"),
                Amount::For(duration) => {
                    format!(" of {}", format_ms(duration.as_millis() as u64))
                }
            };
            let progress = match self.plan.amount {
                Amount::Requests(_) if self.flows.iter().any(|f| f.flow.scenario) => {
                    format!("{elapsed}  {requests} requests")
                }
                Amount::Requests(_) => format!("{elapsed}  {requests}{of} requests"),
                Amount::For(_) => format!("{elapsed}{of}  {requests} requests"),
            };
            eprint!(
                "\r\x1b[K  {progress}, {} errors, {} req/s, p95 {}ms",
                results.total.failures(),
                requests - before,
                results.total.latencies().percentile(95.0),
            );
            before = requests;
        }
    }
}

fn clear_progress() {
    eprint!("\r\x1b[K");
}

impl Phase {
    /// Take one run of those left. A run set aside for a worker that has
    /// not begun is not taken.
    fn claim(&self) -> bool {
        let Some(remaining) = self.remaining.get() else {
            return true;
        };
        let free = remaining > self.unstarted.get();
        if free {
            self.remaining.set(Some(remaining - 1));
        }
        free
    }

    /// The flow of the next run: each comes up as often as its weight
    /// says, evenly spread.
    fn next_flow(&self, flows: &[ReadyFlow<'_>]) -> usize {
        let mut credits = self.credits.borrow_mut();
        let mut chosen = 0;
        let mut total = 0;
        for (index, flow) in flows.iter().enumerate() {
            let weight = flow.flow.weight as i64;
            credits[index] += weight;
            total += weight;
            if credits[index] > credits[chosen] {
                chosen = index;
            }
        }
        credits[chosen] -= total;
        chosen
    }

    /// When run number `ticket` is to start.
    fn due(&self, ticket: u64, rate: f64) -> Instant {
        self.start + Duration::from_secs_f64(ticket as f64 / rate)
    }

    fn rate_result(&self, rate: f64) -> RateResult {
        let started = self.started.get();
        let end = match (self.deadline, self.interrupted.get()) {
            (Some(deadline), Some(interrupted)) => Some(deadline.min(interrupted)),
            (deadline, interrupted) => deadline.or(interrupted),
        };
        let dropped = end.map_or(0, |end| {
            let span = (end - self.start).as_secs_f64();
            let mut scheduled = (span * rate).ceil() as u64;
            while scheduled > 0 && self.due(scheduled - 1, rate) >= end {
                scheduled -= 1;
            }
            let left = self.remaining.get().unwrap_or(u64::MAX);
            scheduled.saturating_sub(started).min(left)
        });
        let period = Duration::from_secs_f64(1.0 / rate);
        RateResult {
            target_rps: super::stats::round2(rate),
            achieved_rps: if started == 0 {
                0.0
            } else {
                super::stats::per_second(started, self.last_start.get() + period)
            },
            late: self.late.get(),
            dropped,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::HttpTransportConfig;

    #[tokio::test]
    async fn a_method_that_is_no_token_fails_the_request() {
        let mut step: Step =
            serde_yaml::from_str("name: x\nrequest: { method: GET, url: 'http://127.0.0.1:1' }")
                .unwrap();
        step.request.as_mut().unwrap().method = "BAD METHOD".into();
        let call = Call {
            step: Arc::new(step),
            client: http::build_async_client(&HttpTransportConfig::default(), None).unwrap(),
            url: "http://127.0.0.1:1".into(),
            headers: HashMap::new(),
            body: OwnedBody::Empty,
            transport: http::RequestTransportOptions::default(),
            http_version: None,
            assertion: None,
            jar: None,
            manages_cookie_header: true,
            due: None,
            chain: None,
        };
        let sample = call.send().await.sample;
        assert_eq!(sample.status, 0);
        assert!(sample.error.unwrap().contains("Invalid HTTP method"));
    }

    fn response(status: u16, body: serde_json::Value) -> http::HttpResponse {
        let body_bytes = serde_json::to_vec(&body).unwrap();
        http::HttpResponse {
            status,
            url: "http://localhost/x".into(),
            redirect_count: 0,
            headers: HashMap::new(),
            raw_headers: Vec::new(),
            wire_bytes: body_bytes.len() as u64,
            body_bytes,
            body,
            duration_ms: 5,
            timings: http::ResponseTimings {
                total_ms: 5,
                ttfb_ms: 3,
                body_read_ms: 2,
                connect_ms: None,
                tls_ms: None,
            },
        }
    }

    fn assertion(yaml: &str) -> Assertion {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn response_failure_applies_every_status_matcher_form() {
        // Regression for issue #9: only `status: 200` used to be checked.
        for spec in [
            "status: 201",
            "status: { in: [201, 202] }",
            "status: { gte: 200, lt: 300 }",
            "status: \"2xx\"",
        ] {
            let a = assertion(spec);
            let failure = response_failure(Some(&a), &response(404, serde_json::json!({})));
            assert!(failure.is_some(), "{spec} should reject 404");
            assert!(
                response_failure(Some(&a), &response(201, serde_json::json!({}))).is_none(),
                "{spec} should accept 201"
            );
        }
    }

    #[test]
    fn response_failure_checks_body_assertions() {
        let a = assertion("status: 200\nbody:\n  \"$.status\": \"ok\"");
        assert!(response_failure(
            Some(&a),
            &response(200, serde_json::json!({"status": "ok"}))
        )
        .is_none());
        let failure = response_failure(
            Some(&a),
            &response(200, serde_json::json!({"status": "down"})),
        )
        .expect("wrong body must fail");
        assert!(failure.contains("$.status"), "{failure}");
    }

    #[test]
    fn response_failure_without_status_assertion_rejects_errors() {
        assert!(response_failure(None, &response(200, serde_json::Value::Null)).is_none());
        assert!(response_failure(None, &response(302, serde_json::Value::Null)).is_none());
        let failure = response_failure(None, &response(500, serde_json::Value::Null)).unwrap();
        assert!(failure.contains("HTTP 500"), "{failure}");

        // Body-only assertions still get the 4xx/5xx default.
        let body_only = assertion("body:\n  \"$.ok\": true");
        assert!(response_failure(
            Some(&body_only),
            &response(503, serde_json::json!({"ok": true}))
        )
        .is_some());
    }

    #[test]
    fn response_failure_explicit_status_overrides_default() {
        // A step that expects 404 must count 404 as success.
        let a = assertion("status: 404");
        assert!(response_failure(Some(&a), &response(404, serde_json::Value::Null)).is_none());
    }

    fn phase(remaining: Option<u64>, deadline_ms: Option<u64>) -> Phase {
        let start = Instant::now();
        Phase {
            start,
            remaining: Cell::new(remaining),
            unstarted: Cell::new(0),
            deadline: deadline_ms.map(|ms| start + Duration::from_millis(ms)),
            interrupted: Cell::new(None),
            started: Cell::new(0),
            late: Cell::new(0),
            last_start: Cell::new(Duration::ZERO),
            last_done: Cell::new(Duration::ZERO),
            credits: RefCell::default(),
            results: RefCell::new(Results {
                flows: Vec::new(),
                total: Recorder::new(Duration::from_secs(1), Duration::ZERO),
            }),
        }
    }

    #[test]
    fn a_run_is_kept_for_each_worker_that_has_not_begun() {
        let phase = phase(Some(3), None);
        phase.unstarted.set(2);
        assert!(phase.claim(), "one of the three is free");
        assert!(!phase.claim(), "the other two are set aside");
        phase.unstarted.set(1);
        assert!(phase.claim(), "the worker that began takes its own");
        phase.unstarted.set(0);
        assert!(phase.claim());
        assert!(!phase.claim(), "none are left");
    }

    #[test]
    fn a_kept_rate_is_reported_as_the_target() {
        let phase = phase(Some(0), None);
        phase.started.set(10);
        phase.last_start.set(Duration::from_millis(450));
        let rate = phase.rate_result(20.0);
        assert_eq!((rate.target_rps, rate.achieved_rps), (20.0, 20.0));
        assert_eq!((rate.late, rate.dropped), (0, 0));
    }

    #[test]
    fn runs_due_before_the_end_but_not_started_are_dropped() {
        // Due at 0, 50, ... 950 ms; the one at 1000 ms is not.
        let phase = phase(None, Some(1000));
        phase.started.set(5);
        phase.last_start.set(Duration::from_millis(900));
        let rate = phase.rate_result(20.0);
        assert_eq!(rate.dropped, 15);
        assert!(rate.achieved_rps < 6.0, "{}", rate.achieved_rps);
    }

    #[test]
    fn an_interrupted_run_drops_only_what_was_due_until_then() {
        let phase = phase(Some(95), None);
        phase.started.set(5);
        phase
            .interrupted
            .set(Some(phase.start + Duration::from_millis(400)));
        assert_eq!(phase.rate_result(20.0).dropped, 3);
    }

    #[test]
    fn a_mix_follows_the_weights_exactly() {
        let flow = |weight| Flow {
            test: None,
            steps: Vec::new(),
            scenario: true,
            cleanup: Vec::new(),
            weight,
        };
        let flows = [flow(7), flow(3)];
        let ready: Vec<ReadyFlow> = flows
            .iter()
            .map(|flow| ReadyFlow {
                flow,
                steps: Vec::new(),
                cleanup: Vec::new(),
            })
            .collect();
        let phase = phase(None, None);
        phase.credits.replace(vec![0; 2]);
        let picks: Vec<usize> = (0..10).map(|_| phase.next_flow(&ready)).collect();
        assert_eq!(picks.iter().filter(|p| **p == 0).count(), 7);
        assert!(
            !picks.windows(3).any(|w| w == [1, 1, 1]),
            "spread out: {picks:?}"
        );
    }

    #[test]
    fn the_raw_export_reports_a_failed_write() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("disk full"))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let error = RawExport::new(Box::new(Full)).finish().unwrap_err();
        assert!(error.contains("disk full"), "{error}");
    }
}
