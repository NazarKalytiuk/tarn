//! Sends the load of a benchmark and gathers what comes back.
//!
//! Everything is a flow: a list of steps one virtual user runs in order.
//! A single benchmarked step is a flow of one. The virtual users are
//! futures on the calling thread, so requests are prepared one at a time
//! and a seeded generator gives the same values in every run; sending,
//! assertions, captures and scripts run on the worker threads.

use super::data::{DataSet, Rows};
use super::raw::RawExport;
use super::report::format_ms as format_latency;
use super::server_timing;
use super::settings::{Amount, Metric, Plan, Threshold};
use super::stats::{
    per_second, percent, round2, Histogram, LatencyStats, RateResult, Recorder, Sample, Span,
    Summary,
};
use crate::assert;
use crate::assert::types::AssertionResult;
use crate::capture;
use crate::cookie::CookieJar;
use crate::data_file::Row;
use crate::duration::format_ms;
use crate::error::TarnError;
use crate::http::{self, HttpClient, HttpResponse, LoadedFilePart, OwnedBody};
use crate::interpolation::Context;
use crate::model::{Assertion, RedactionConfig, Step, TestFile};
use crate::oauth2::TokenRequest;
use crate::openapi::contract::Contract;
use crate::report::redaction::sanitize_string;
use crate::runner::{self, LifecycleState, RequestScope, RunOptions, SchemaFiles};
use futures_util::future::join_all;
use serde::Serialize;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Timeout of a request when neither the step nor the defaults set one.
const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 30_000;

/// How often a waiting worker looks whether the run is to stop.
const STOP_CHECK: Duration = Duration::from_millis(50);

/// Requests that must all fail before a run is given up, and the time
/// after which fewer are enough: one per worker.
const GIVE_UP_AFTER: u64 = 100;
const GIVE_UP_TIME: Duration = Duration::from_secs(10);

/// With `bail`, how often the limits are checked during the run, and how
/// many requests of a step make its numbers worth checking.
const LIMIT_CHECK: Duration = Duration::from_secs(1);
const MIN_REQUESTS_TO_CHECK: u64 = 100;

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

/// Steps one virtual user runs in order.
pub struct Flow<'a> {
    /// The named test the steps belong to.
    pub test: Option<&'a str>,
    pub steps: Vec<&'a Step>,
    /// The limits of each step, for `bail`.
    pub limits: Vec<Vec<Threshold>>,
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
    /// Runs in which every step passed, and the time of their requests.
    pub completed: u64,
    pub latency: LatencyStats,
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

#[derive(Debug)]
pub struct Outcome {
    pub flows: Vec<FlowOutcome>,
    pub total: Summary,
    pub warmup: Option<WarmupResult>,
    pub rate: Option<RateResult>,
    pub ending: Ending,
}

/// How a run ended when not by itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ending {
    /// Stopped from outside (Ctrl-C).
    pub interrupted: bool,
    /// Why Tarn gave the run up.
    pub stopped: Option<String>,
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
        token_client: HttpClient::new(&scope.run_opts.http)?,
        shared_rows: shared_rows(scope)?,
    };
    let contract = Contract::load(scope.test_file, scope.base_dir)?;
    let ready = flows
        .iter()
        .map(|flow| builder.ready_flow(flow))
        .collect::<Result<Vec<_>, _>>()?;
    let runtime = tokio::runtime::Runtime::new()
        .map_err(|e| TarnError::Http(format!("Failed to create async runtime: {}", e)))?;
    let engine = Engine {
        scope,
        contract,
        redaction: Arc::new(scope.test_file.redaction.clone().unwrap_or_default()),
        flows: &ready,
        token_client: builder.token_client,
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
    /// Asks for OAuth2 tokens.
    token_client: HttpClient,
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
        // Credentials that need a capture of an earlier step get their
        // token during the run.
        if let Some(token_request) = probe.oauth2.filter(|_| probe.unresolved.is_empty()) {
            let tokens = &scope.run_opts.tokens;
            tokens.access_token(&token_request, &self.token_client, probe.transport)?;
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
    /// The run's row of `defaults.bench.data` and its position.
    row: Option<(u64, Row)>,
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
    contract: Option<Contract>,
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
        let waited = self
            .due
            .map_or(Duration::ZERO, |due| started.duration_since(due));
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
                reply.sample.service = started.elapsed();
                reply.sample.error = Some(error.to_string());
            }
            Ok(response) => {
                if let Some(jar) = self.jar.as_mut() {
                    jar.capture_from_response(&response.url, &response.raw_headers);
                }
                let openapi = self
                    .contract
                    .as_ref()
                    .and_then(|c| c.observe(self.step.assertions.as_ref(), &response).1);
                reply.sample = Sample {
                    status: response.status,
                    error: response_failure(self.assertion.as_ref(), openapi, &response),
                    service: response.timings.total(),
                    ttfb: response.timings.ttfb,
                    body_read: response.timings.body_read,
                    wire_bytes: response.wire_bytes,
                    decoded_bytes: response.body_bytes.len() as u64,
                    server_timings: server_timing::metrics(
                        &response.raw_headers,
                        response.timings.ttfb,
                    ),
                    ..Sample::default()
                };
                if let (None, Some(chain)) = (&reply.sample.error, self.chain.take()) {
                    chain.apply(&self.step, &response, &mut reply);
                }
            }
        }
        reply.sample.latency = waited + reply.sample.service;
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
/// `openapi` is the result of the step's OpenAPI check, if it has one.
fn response_failure(
    assertion: Option<&Assertion>,
    openapi: Option<AssertionResult>,
    response: &HttpResponse,
) -> Option<String> {
    let results = assertion.map(|a| assert::run_assertions(a, response));
    let mut results = results.into_iter().flatten().chain(openapi);
    if let Some(failed) = results.find(|r| !r.passed) {
        return Some(failed.message);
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
    contract: Option<Contract>,
    token_client: HttpClient,
    redaction: Arc<RedactionConfig>,
    flows: &'a [ReadyFlow<'a>],
    shared_rows: Option<RefCell<Rows>>,
    plan: &'a Plan,
    observer: Observer<'a>,
}

/// One stretch of load: the warm-up or a run of the measurement.
struct Phase {
    start: Instant,
    /// Time of the runs before this one, which the raw export counts on
    /// from.
    offset: Duration,
    /// Whether the limits apply; not to a warm-up.
    measured: bool,
    /// Runs still to be claimed; `None` when time is the limit.
    remaining: Cell<Option<u64>>,
    /// Workers that have not begun; each has a run set aside.
    unstarted: Cell<u64>,
    deadline: Option<Instant>,
    /// When the run was seen to be interrupted, or was given up.
    halted: Cell<Option<Instant>>,
    ending: RefCell<Ending>,
    /// When to look at the limits again.
    next_check: Cell<Duration>,
    /// The fixed rates to keep, one after another; empty without one.
    rates: Vec<Rate>,
    current_rate: Cell<usize>,
    /// When the last request finished.
    last_done: Cell<Duration>,
    /// Smooth weighted round-robin over the flows.
    credits: RefCell<Vec<i64>>,
    results: RefCell<Results>,
}

/// A schedule of runs at a fixed rate. Times are from the start of the
/// phase.
struct Rate {
    per_second: f64,
    start: Duration,
    /// Nothing is due from here on.
    end: Option<Duration>,
    /// Runs started, how many of them late, and the last start.
    started: Cell<u64>,
    late: Cell<u64>,
    last_start: Cell<Duration>,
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
        let warmup = match self.plan.warmup {
            Some(amount) => Some(self.warm_up(amount).await?),
            None => None,
        };
        let mut runs = Vec::new();
        let mut offset = Duration::ZERO;
        for run in 1..=self.plan.repeat {
            let outcome = self.measure(run, offset).await;
            offset += outcome.total.elapsed;
            let ended_early = outcome.ending != Ending::default();
            runs.push(outcome);
            if ended_early {
                break;
            }
        }
        Ok(Outcome {
            warmup,
            ..Outcome::merge(runs)
        })
    }

    async fn warm_up(&self, amount: Amount) -> Result<WarmupResult, TarnError> {
        let phase = self.phase(amount, None);
        self.closed_loop(&phase, Duration::ZERO).await;
        let results = phase.results.into_inner();
        let result = WarmupResult {
            requests: results.total.requests(),
            failed: results.total.failures(),
            duration_ms: phase.last_done.get().as_millis() as u64,
        };
        if result.requests > 0 && result.failed == result.requests {
            return Err(TarnError::Http(format!(
                "tarn bench: all {} warm-up requests failed, nothing was measured. {}",
                result.requests,
                results.total.errors().join("; ")
            )));
        }
        Ok(result)
    }

    /// One run of the plan, after `offset` of others.
    async fn measure(&self, run: u64, offset: Duration) -> Outcome {
        let workers = match self.plan.amount {
            Amount::Requests(requests) => self.plan.concurrency.min(requests),
            Amount::For(_) => self.plan.concurrency,
        };
        let ramp_up = self.plan.ramp_up.unwrap_or_default();
        let ramped_at = ramp_up.mul_f64((workers - 1) as f64 / workers as f64);
        let phase = Phase {
            offset,
            ..self.phase(self.plan.amount, Some(ramped_at))
        };
        let load = async {
            if phase.rates.is_empty() {
                self.closed_loop(&phase, ramp_up).await;
            } else {
                self.open_loop(&phase, workers).await;
            }
        };
        if self.observer.progress {
            tokio::select! {
                () = load => {}
                () = self.show_progress(&phase, run) => {}
            }
            clear_progress();
        } else {
            load.await;
        }
        self.outcome(phase)
    }

    /// A phase of `amount`; the warm-up when there is no `ramped_at`.
    fn phase(&self, amount: Amount, ramped_at: Option<Duration>) -> Phase {
        let measured = ramped_at.is_some();
        let ramped_at = ramped_at.unwrap_or_default();
        let stages = if measured { self.plan.stages.len() } else { 0 };
        let recorder = || Recorder::new(self.observer.interval, ramped_at, stages);
        let start = Instant::now();
        let (remaining, time) = match amount {
            Amount::Requests(requests) => (Some(requests), None),
            Amount::For(duration) => (None, Some(duration)),
        };
        let mut rates = Vec::new();
        if measured {
            let mut begins = Duration::ZERO;
            for stage in &self.plan.stages {
                let end = begins + stage.lasts;
                rates.push(Rate::new(stage.rate, begins, Some(end)));
                begins = end;
            }
            rates.extend(self.plan.rate.map(|r| Rate::new(r, Duration::ZERO, time)));
        }
        Phase {
            start,
            offset: Duration::ZERO,
            measured,
            remaining: Cell::new(remaining),
            unstarted: Cell::new(0),
            deadline: time.map(|time| start + time),
            halted: Cell::new(None),
            ending: RefCell::default(),
            next_check: Cell::new(LIMIT_CHECK),
            rates,
            current_rate: Cell::new(0),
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

    fn outcome(&self, phase: Phase) -> Outcome {
        self.halted(&phase);
        let halted = phase.halted.get().map(|at| at - phase.start);
        let last_done = phase.last_done.get();
        // A timed run lasts its time, even when the last request was done
        // before it.
        let elapsed = match phase.deadline {
            Some(deadline) if halted.is_none() => last_done.max(deadline - phase.start),
            _ => last_done,
        };
        let left = phase.remaining.get();
        let mut rates = phase
            .rates
            .iter()
            .filter(|rate| halted.is_none_or(|halted| halted > rate.start))
            .map(|rate| (rate.lasted(halted), rate.result(halted, left)));
        let (stages, rate) = if self.plan.stages.is_empty() {
            (Vec::new(), rates.next().map(|(_, rate)| rate))
        } else {
            (rates.collect(), None)
        };
        let span = Span {
            elapsed,
            concurrency: self.plan.concurrency,
            stages,
        };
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
                            summary: recorder.finish(&span),
                        })
                        .collect(),
                    completed: results.completed.len(),
                    latency: results.completed.summary(),
                    failed: results.failed,
                    cleanup_errors: results.cleanup_errors,
                })
                .collect(),
            total: results.total.finish(&span),
            warmup: None,
            rate,
            ending: phase.ending.into_inner(),
        }
    }

    /// Whether the run was interrupted or given up.
    fn halted(&self, phase: &Phase) -> bool {
        if phase.halted.get().is_none() && self.scope.run_opts.interrupt.is_requested() {
            phase.halted.set(Some(Instant::now()));
            phase.ending.borrow_mut().interrupted = true;
        }
        phase.halted.get().is_some()
    }

    /// Give the run up when there is nothing more to learn from it: every
    /// request fails or, with `bail`, a limit is broken. `stage` is the
    /// one of the request that finished last.
    fn give_up(&self, phase: &Phase, at: Duration, stage: usize, results: &Results) {
        if phase.halted.get().is_some() {
            return;
        }
        let mut reason = self.all_failed(at, &results.total);
        if reason.is_none() && self.plan.bail && phase.measured && at >= phase.next_check.get() {
            phase.next_check.set(at + LIMIT_CHECK);
            reason = self.broken_limit(stage, results);
        }
        if let Some(reason) = reason {
            phase.halted.set(Some(Instant::now()));
            phase.ending.borrow_mut().stopped = Some(reason);
        }
    }

    fn all_failed(&self, at: Duration, total: &Recorder) -> Option<String> {
        let requests = total.requests();
        let enough =
            requests >= GIVE_UP_AFTER || (at >= GIVE_UP_TIME && requests >= self.plan.concurrency);
        if !enough || total.failures() < requests {
            return None;
        }
        // Failures may be what the benchmark is about.
        let allows_all = |limit: &Threshold| {
            limit.metric == Metric::ErrorRate && limit.comparison.holds(100.0, limit.limit)
        };
        let mut limits = self.flows.iter().flat_map(|flow| flow.flow.limits.iter());
        if limits.any(|limits| limits.iter().any(allows_all)) {
            return None;
        }
        Some(format!("all {requests} requests failed"))
    }

    fn broken_limit(&self, stage: usize, results: &Results) -> Option<String> {
        let flows = self.flows.iter().zip(&results.flows);
        let steps = flows.flat_map(|(flow, results)| {
            let steps = flow.steps.iter().zip(&flow.flow.limits);
            steps.zip(&results.steps)
        });
        for ((step, limits), recorder) in steps {
            let recorder = recorder.stage(stage);
            if recorder.requests() < MIN_REQUESTS_TO_CHECK {
                continue;
            }
            let broken = limits.iter().find_map(|limit| {
                let value = measured(recorder, &limit.metric)?;
                let holds = limit.comparison.holds(value, limit.limit);
                (!holds).then_some((limit, value))
            });
            if let Some((limit, value)) = broken {
                let rate = match self.plan.stages.get(stage) {
                    Some(stage) => format!(" at {}/s", stage.rate),
                    None => String::new(),
                };
                return Some(format!(
                    "{} of '{}' was {} after {} requests{rate}, not {} {}",
                    limit.metric.gate(),
                    step.step.name,
                    limit.metric.show(value),
                    recorder.requests(),
                    limit.comparison.as_str(),
                    limit.metric.show(limit.limit),
                ));
            }
        }
        None
    }

    /// Whether no further request may start.
    fn stopping(&self, phase: &Phase) -> bool {
        self.halted(phase) || phase.deadline.is_some_and(|end| Instant::now() >= end)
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
    async fn closed_loop(&self, phase: &Phase, ramp_up: Duration) {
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
                self.run_flow(phase, 0, None).await;
            }
        }))
        .await;
    }

    /// Start runs when the rates of the phase say, with at most `workers`
    /// at a time. A run that finds no free worker starts late.
    async fn open_loop(&self, phase: &Phase, workers: u64) {
        join_all((0..workers).map(|_| async move {
            while !self.stopping(phase) {
                let Some((stage, due)) = phase.next_due() else {
                    return;
                };
                if !phase.claim() {
                    return;
                }
                let rate = &phase.rates[stage];
                rate.started.set(rate.started.get() + 1);
                let behind = Instant::now().saturating_duration_since(due);
                let late = behind >= Duration::from_millis(1);
                if late {
                    rate.late.set(rate.late.get() + 1);
                } else {
                    self.wait(due, || self.halted(phase)).await;
                    if self.halted(phase) {
                        rate.started.set(rate.started.get() - 1);
                        return;
                    }
                }
                let last = rate.last_start.get().max(phase.start.elapsed());
                rate.last_start.set(last);
                self.run_flow(phase, stage, late.then_some(due)).await;
            }
        }))
        .await;
    }

    /// One virtual user going once through a flow.
    async fn run_flow(&self, phase: &Phase, stage: usize, mut due: Option<Instant>) {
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
        let mut latency = Duration::ZERO;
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
                results.total.record(at, stage, &sample);
                results.flows[index].steps[position].record(at, stage, &sample);
                self.give_up(phase, at, stage, &results);
            }
            if let Some(raw) = self.observer.raw.filter(|_| phase.measured) {
                let test = ready.flow.test.unwrap_or_default();
                let at = phase.offset + at;
                raw.sample(at, self.scope.label, test, &step.step.name, &sample);
            }
            latency += sample.latency;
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
                flow.completed.record(latency);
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
            ctx.data = run.row.clone().map(|(_, row)| row).unwrap_or_default();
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

    /// The access token for a request; a new one when the last is about
    /// to expire. The wait is not part of the request's latency.
    async fn access_token(
        &self,
        token_request: TokenRequest,
        transport: http::RequestTransportOptions,
    ) -> Result<String, TarnError> {
        let tokens = self.scope.run_opts.tokens.clone();
        if let Some(token) = tokens.cached(&token_request) {
            return Ok(token);
        }
        let client = self.token_client.clone();
        tokio::task::spawn_blocking(move || tokens.access_token(&token_request, &client, transport))
            .await
            .unwrap_or_else(|e| Err(TarnError::Auth(format!("Task failed: {e}"))))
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
        let (data_row, row) = match &ready.rows {
            Some(rows) => Some(rows.borrow_mut().take()),
            None => run.row.clone(),
        }
        .unzip();
        let row = row.unwrap_or_default();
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
            data_row,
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
        let mut headers = prepared.headers;
        let mut secrets = prepared.secrets;
        if let Some(token_request) = prepared.oauth2 {
            match self.access_token(token_request, prepared.transport).await {
                Ok(token) => {
                    headers.insert("Authorization".into(), format!("Bearer {token}"));
                    secrets.push(token);
                }
                Err(error) => return failed(error.to_string()),
            }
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
            headers,
            body,
            transport,
            http_version: scope.run_opts.http.http_version,
            assertion,
            contract: self.contract.clone(),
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
        sample.data_row = data_row;
        if let Some(error) = &mut sample.error {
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
    async fn show_progress(&self, phase: &Phase, run: u64) {
        let run = match self.plan.repeat {
            1 => String::new(),
            repeat => format!("run {run}/{repeat}  "),
        };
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
            let stage = match phase.rates.get(phase.current_rate.get()) {
                Some(rate) if !self.plan.stages.is_empty() => format!(", {}/s", rate.per_second),
                _ => String::new(),
            };
            eprint!(
                "\r\x1b[K  {run}{progress}{stage}, {} errors, {} req/s, p95 {}",
                results.total.failures(),
                requests - before,
                format_latency(results.total.latencies().percentile(95.0)),
            );
            before = requests;
        }
    }
}

/// The value of a limited metric so far; `None` without any, and for the
/// throughput, which changes until the end.
fn measured(recorder: &Recorder, metric: &Metric) -> Option<f64> {
    let percentile = |histogram: &Histogram, percent| {
        (!histogram.is_empty()).then(|| histogram.percentile(percent))
    };
    match metric {
        Metric::Latency(p) => percentile(recorder.latencies(), p.percent()),
        Metric::ServerTiming(name, p) => percentile(recorder.server_timing(name)?, p.percent()),
        Metric::ErrorRate => Some(percent(recorder.failures(), recorder.requests())),
        Metric::Throughput => None,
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

    /// The next run to start: its rate, and when it is due. A rate that
    /// is over makes way for the next one, and drops what it still owed.
    fn next_due(&self) -> Option<(usize, Instant)> {
        loop {
            let current = self.current_rate.get();
            let rate = self.rates.get(current)?;
            let due = rate.due(rate.started.get());
            let over = |end| due >= end || self.start.elapsed() >= end;
            if !rate.end.is_some_and(over) {
                return Some((current, self.start + due));
            }
            if current + 1 == self.rates.len() {
                return None;
            }
            self.current_rate.set(current + 1);
        }
    }
}

impl Rate {
    fn new(per_second: f64, start: Duration, end: Option<Duration>) -> Self {
        Self {
            per_second,
            start,
            end,
            started: Cell::new(0),
            late: Cell::new(0),
            last_start: Cell::new(start),
        }
    }

    /// When run number `ticket` is to start.
    fn due(&self, ticket: u64) -> Duration {
        self.start + Duration::from_secs_f64(ticket as f64 / self.per_second)
    }

    /// How long the rate was kept in a run `halted` early.
    fn lasted(&self, halted: Option<Duration>) -> Duration {
        let end = self.end.into_iter().chain(halted).min();
        end.map_or(Duration::ZERO, |end| end - self.start)
    }

    /// How it went, with `left` runs that nobody claimed.
    fn result(&self, halted: Option<Duration>, left: Option<u64>) -> RateResult {
        let started = self.started.get();
        let end = self.end.into_iter().chain(halted).min();
        let dropped = end.map_or(0, |end| {
            let mut scheduled = ((end - self.start).as_secs_f64() * self.per_second).ceil() as u64;
            while scheduled > 0 && self.due(scheduled - 1) >= end {
                scheduled -= 1;
            }
            let dropped = scheduled.saturating_sub(started);
            left.map_or(dropped, |left| dropped.min(left))
        });
        let period = Duration::from_secs_f64(1.0 / self.per_second);
        RateResult {
            target_rps: round2(self.per_second),
            achieved_rps: if started == 0 {
                0.0
            } else {
                per_second(started, self.last_start.get() - self.start + period)
            },
            late: self.late.get(),
            dropped,
        }
    }
}

impl Outcome {
    /// The runs of a repeated benchmark as one.
    ///
    /// Panics without a run.
    fn merge(mut runs: Vec<Outcome>) -> Outcome {
        if runs.len() == 1 {
            return runs.remove(0);
        }
        let flows = (0..runs[0].flows.len()).map(|index| {
            let flows = runs.iter().map(|run| &run.flows[index]);
            let steps = (0..runs[0].flows[index].steps.len()).map(|step| StepOutcome {
                url: runs[0].flows[index].steps[step].url.clone(),
                summary: Summary::merge(
                    flows
                        .clone()
                        .map(|flow| flow.steps[step].summary.clone())
                        .collect(),
                ),
            });
            let latencies: Vec<_> = flows.clone().map(|f| (f.completed, &f.latency)).collect();
            let mut cleanup_errors: Vec<String> = Vec::new();
            for error in flows.clone().flat_map(|flow| &flow.cleanup_errors) {
                if cleanup_errors.len() < MAX_CLEANUP_ERRORS && !cleanup_errors.contains(error) {
                    cleanup_errors.push(error.clone());
                }
            }
            FlowOutcome {
                steps: steps.collect(),
                completed: flows.clone().map(|flow| flow.completed).sum(),
                latency: LatencyStats::merge(&latencies),
                failed: flows.map(|flow| flow.failed).sum(),
                cleanup_errors,
            }
        });
        Outcome {
            flows: flows.collect(),
            rate: RateResult::merge(runs.iter().filter_map(|run| run.rate.clone()).collect()),
            // Only the last run can have ended early.
            ending: runs
                .last()
                .map(|run| run.ending.clone())
                .unwrap_or_default(),
            warmup: None,
            total: Summary::merge(runs.into_iter().map(|run| run.total).collect()),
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
            contract: None,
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
            method: "GET".into(),
            certificate: None,
            url: "http://localhost/x".into(),
            redirect_count: 0,
            headers: HashMap::new(),
            raw_headers: Vec::new(),
            wire_bytes: body_bytes.len() as u64,
            body_bytes,
            body,
            duration_ms: 5,
            timings: http::ResponseTimings {
                ttfb: Duration::from_millis(3),
                body_read: Duration::from_millis(2),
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
            let failure = response_failure(Some(&a), None, &response(404, serde_json::json!({})));
            assert!(failure.is_some(), "{spec} should reject 404");
            assert!(
                response_failure(Some(&a), None, &response(201, serde_json::json!({}))).is_none(),
                "{spec} should accept 201"
            );
        }
    }

    #[test]
    fn response_failure_checks_body_assertions() {
        let a = assertion("status: 200\nbody:\n  \"$.status\": \"ok\"");
        assert!(response_failure(
            Some(&a),
            None,
            &response(200, serde_json::json!({"status": "ok"}))
        )
        .is_none());
        let failure = response_failure(
            Some(&a),
            None,
            &response(200, serde_json::json!({"status": "down"})),
        )
        .expect("wrong body must fail");
        assert!(failure.contains("$.status"), "{failure}");
    }

    #[test]
    fn response_failure_without_status_assertion_rejects_errors() {
        assert!(response_failure(None, None, &response(200, serde_json::Value::Null)).is_none());
        assert!(response_failure(None, None, &response(302, serde_json::Value::Null)).is_none());
        let failure =
            response_failure(None, None, &response(500, serde_json::Value::Null)).unwrap();
        assert!(failure.contains("HTTP 500"), "{failure}");

        // Body-only assertions still get the 4xx/5xx default.
        let body_only = assertion("body:\n  \"$.ok\": true");
        assert!(response_failure(
            Some(&body_only),
            None,
            &response(503, serde_json::json!({"ok": true}))
        )
        .is_some());
    }

    #[test]
    fn response_failure_explicit_status_overrides_default() {
        // A step that expects 404 must count 404 as success.
        let a = assertion("status: 404");
        assert!(
            response_failure(Some(&a), None, &response(404, serde_json::Value::Null)).is_none()
        );
    }

    fn phase(remaining: Option<u64>, rates: Vec<Rate>) -> Phase {
        let start = Instant::now();
        let end = rates.last().and_then(|rate| rate.end);
        Phase {
            start,
            offset: Duration::ZERO,
            measured: true,
            remaining: Cell::new(remaining),
            unstarted: Cell::new(0),
            deadline: end.map(|end| start + end),
            halted: Cell::new(None),
            ending: RefCell::default(),
            next_check: Cell::new(LIMIT_CHECK),
            rates,
            current_rate: Cell::new(0),
            last_done: Cell::new(Duration::ZERO),
            credits: RefCell::default(),
            results: RefCell::new(Results {
                flows: Vec::new(),
                total: Recorder::default(),
            }),
        }
    }

    #[test]
    fn a_run_is_kept_for_each_worker_that_has_not_begun() {
        let phase = phase(Some(3), Vec::new());
        phase.unstarted.set(2);
        assert!(phase.claim(), "one of the three is free");
        assert!(!phase.claim(), "the other two are set aside");
        phase.unstarted.set(1);
        assert!(phase.claim(), "the worker that began takes its own");
        phase.unstarted.set(0);
        assert!(phase.claim());
        assert!(!phase.claim(), "none are left");
    }

    const MS: Duration = Duration::from_millis(1);

    /// 20 runs per second until `end`, of which `started` were started,
    /// the last at `last` ms.
    fn rate(end: Option<Duration>, started: u64, last: u32) -> Rate {
        let rate = Rate::new(20.0, Duration::ZERO, end);
        rate.started.set(started);
        rate.last_start.set(MS * last);
        rate
    }

    #[test]
    fn a_kept_rate_is_reported_as_the_target() {
        let result = rate(None, 10, 450).result(None, Some(0));
        assert_eq!((result.target_rps, result.achieved_rps), (20.0, 20.0));
        assert_eq!((result.late, result.dropped), (0, 0));
        assert_eq!(rate(None, 0, 0).result(None, Some(5)).achieved_rps, 0.0);
    }

    #[test]
    fn runs_due_before_the_end_but_not_started_are_dropped() {
        // Due at 0, 50, ... 950 ms; the one at 1000 ms is not.
        let result = rate(Some(MS * 1000), 5, 900).result(None, None);
        assert_eq!(result.dropped, 15);
        assert!(result.achieved_rps < 6.0, "{}", result.achieved_rps);
    }

    #[test]
    fn an_interrupted_run_drops_only_what_was_due_until_then() {
        let result = rate(None, 5, 200).result(Some(MS * 400), Some(95));
        assert_eq!(result.dropped, 3);
    }

    #[test]
    fn a_stage_that_is_over_makes_way_for_the_next() {
        let over = Rate::new(1000.0, Duration::ZERO, Some(Duration::ZERO));
        let full = Rate::new(10.0, Duration::ZERO, Some(MS * 100));
        full.started.set(1);
        let hour = Duration::from_secs(3600);
        let later = Rate::new(10.0, hour, Some(hour * 2));
        let phase = phase(None, vec![over, full, later]);
        assert_eq!(phase.next_due(), Some((2, phase.start + hour)));
        phase.rates[2].started.set(3);
        assert_eq!(phase.next_due(), Some((2, phase.start + hour + MS * 300)));
        phase.rates[2].started.set(u64::from(u32::MAX));
        assert_eq!(phase.next_due(), None, "nothing is left of the last");
        assert_eq!(phase.rates[1].lasted(Some(MS * 40)), MS * 40);
    }

    #[test]
    fn a_run_without_a_rate_has_nothing_due() {
        assert_eq!(phase(None, Vec::new()).next_due(), None);
    }

    #[test]
    fn a_mix_follows_the_weights_exactly() {
        let flow = |weight| Flow {
            test: None,
            steps: Vec::new(),
            limits: Vec::new(),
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
        let phase = phase(None, Vec::new());
        phase.credits.replace(vec![0; 2]);
        let picks: Vec<usize> = (0..10).map(|_| phase.next_flow(&ready)).collect();
        assert_eq!(picks.iter().filter(|p| **p == 0).count(), 7);
        assert!(
            !picks.windows(3).any(|w| w == [1, 1, 1]),
            "spread out: {picks:?}"
        );
    }
}
