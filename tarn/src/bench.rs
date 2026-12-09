use crate::assert;
use crate::error::TarnError;
use crate::http::{self, LoadedFilePart};
use crate::model::{Assertion, HttpVersionPreference, MultipartBody, Step, TestFile};
use crate::runner::{self, LifecycleState, RunOptions};
use indexmap::IndexMap;
use std::collections::HashMap;
use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// Timeout applied to each benchmark request when neither the step nor
/// the file defaults set one.
const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 30_000;

/// Options for a benchmark run.
#[derive(Debug, Clone)]
pub struct BenchOptions {
    /// Total number of requests to send
    pub requests: u64,
    /// Number of concurrent workers
    pub concurrency: u64,
    /// Ramp-up duration (gradually add workers)
    pub ramp_up: Option<Duration>,
    /// Optional CI-style threshold checks
    pub thresholds: BenchThresholds,
}

#[derive(Debug, Clone, Default)]
pub struct BenchThresholds {
    pub min_throughput_rps: Option<f64>,
    pub max_error_rate: Option<f64>,
    pub max_p95_ms: Option<u64>,
    pub max_p99_ms: Option<u64>,
}

/// Result of a single request in the benchmark.
#[derive(Debug, Clone)]
struct RequestResult {
    status: u16,
    success: bool,
    error: Option<String>,
    timings: RequestTimings,
}

#[derive(Debug, Clone)]
struct RequestTimings {
    total_ms: u64,
    ttfb_ms: u64,
    body_read_ms: u64,
}

/// Which step of a file to benchmark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepRef {
    /// 0-based position among the selected steps.
    Index(usize),
    /// Exact step name.
    Name(String),
}

impl FromStr for StepRef {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err("step must be a 0-based index or a step name".into());
        }
        Ok(match trimmed.parse::<usize>() {
            Ok(index) => StepRef::Index(index),
            Err(_) => StepRef::Name(trimmed.to_string()),
        })
    }
}

/// The step `tarn bench` targets: a step of the flat `steps:` list, or a
/// step of a named test (`test`). Without `test`, a file with only named
/// tests targets its first test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BenchTarget {
    pub test: Option<String>,
    pub step: StepRef,
}

/// Request body of one benchmark request, already interpolated.
#[derive(Debug, Clone)]
enum BenchPayload {
    Json(serde_json::Value),
    /// A text `body` or `body_file` sent as it is (non-JSON Content-Type).
    Raw(Vec<u8>),
    Form(IndexMap<String, String>),
    Multipart {
        body: MultipartBody,
        files: Arc<Vec<LoadedFilePart>>,
    },
}

/// One fully prepared benchmark request. Each request is interpolated on
/// its own so builtins such as `{{ $uuid }}` differ per request, exactly
/// as they would across separate `tarn run` invocations.
#[derive(Debug, Clone)]
struct BenchRequest {
    method: String,
    url: String,
    headers: HashMap<String, String>,
    payload: Option<BenchPayload>,
    timeout: Duration,
    assertion: Option<Assertion>,
}

/// Aggregated benchmark results.
#[derive(Debug, Clone, serde::Serialize)]
pub struct BenchResult {
    pub step_name: String,
    pub method: String,
    pub url: String,
    pub concurrency: u64,
    pub ramp_up_ms: Option<u64>,
    pub total_requests: u64,
    pub successful: u64,
    pub failed: u64,
    pub error_rate: f64,
    pub total_duration_ms: u64,
    pub throughput_rps: f64,
    pub latency: LatencyStats,
    pub timings: TimingBreakdown,
    pub status_codes: HashMap<u16, u64>,
    pub errors: Vec<String>,
    pub gates: Vec<BenchGateResult>,
    pub passed_gates: bool,
    /// Failures from the file's `teardown:` after the benchmark. They do
    /// not change the benchmark numbers but are surfaced so leaked test
    /// data is not silent.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub teardown_errors: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct LatencyStats {
    pub min_ms: u64,
    pub max_ms: u64,
    pub mean_ms: f64,
    pub median_ms: u64,
    pub p95_ms: u64,
    pub p99_ms: u64,
    pub stdev_ms: f64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TimingBreakdown {
    pub total: LatencyStats,
    pub ttfb: LatencyStats,
    pub body_read: LatencyStats,
    pub connect: Option<LatencyStats>,
    pub tls: Option<LatencyStats>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BenchGateResult {
    pub name: String,
    pub passed: bool,
    pub expected: String,
    pub actual: String,
    pub message: String,
}

/// Run a benchmark against a single step from a test file.
/// Benchmark one step of `test_file`.
///
/// The file's `setup:` runs once first, so the step can use captures
/// such as an auth token; `teardown:` runs once afterwards with the same
/// captures. Every response is checked against the step's full `assert:`
/// block, the same way `tarn run` checks it. A step without a `status`
/// assertion counts 4xx and 5xx responses as failures.
pub fn run_bench(
    test_file: &TestFile,
    file_path: &str,
    target: &BenchTarget,
    env: &HashMap<String, String>,
    opts: &BenchOptions,
    run_opts: &RunOptions,
) -> Result<BenchResult, TarnError> {
    if opts.requests == 0 || opts.concurrency == 0 {
        return Err(TarnError::Config(
            "tarn bench needs at least 1 request and a concurrency of at least 1".into(),
        ));
    }
    let step = resolve_step(test_file, target)?;
    if !step.is_request() {
        return Err(TarnError::Config(format!(
            "tarn bench targets HTTP request steps; '{}' is a `command:` step and cannot be benchmarked",
            step.name
        )));
    }
    if step.poll.is_some() {
        return Err(TarnError::Config(format!(
            "tarn bench cannot benchmark '{}': `poll:` steps wait for a condition and have no meaningful latency",
            step.name
        )));
    }

    let mut state = LifecycleState::default();
    let setup = runner::run_lifecycle_steps(
        &test_file.setup,
        test_file,
        file_path,
        env,
        run_opts,
        &mut state,
        "setup",
    )?;
    let outcome = match failed_steps(&setup) {
        Some(failure) => Err(TarnError::Config(format!(
            "tarn bench: setup failed, nothing was benchmarked. {}",
            failure
        ))),
        None => bench_step(step, test_file, file_path, env, opts, run_opts, &state),
    };

    let teardown = runner::run_lifecycle_steps(
        &test_file.teardown,
        test_file,
        file_path,
        env,
        run_opts,
        &mut state,
        "teardown",
    );
    let mut result = outcome?;
    match teardown {
        Ok(steps) => result.teardown_errors = failed_step_messages(&steps),
        Err(e) => result.teardown_errors = vec![e.to_string()],
    }
    Ok(result)
}

fn failed_steps(results: &[crate::assert::types::StepResult]) -> Option<String> {
    let messages = failed_step_messages(results);
    if messages.is_empty() {
        None
    } else {
        Some(messages.join("; "))
    }
}

fn failed_step_messages(results: &[crate::assert::types::StepResult]) -> Vec<String> {
    results
        .iter()
        .filter(|r| !r.passed)
        .map(|r| {
            let detail = r
                .failures()
                .first()
                .map(|a| a.message.clone())
                .unwrap_or_else(|| "failed".into());
            format!("step '{}': {}", r.name, detail)
        })
        .collect()
}

fn bench_step(
    step: &Step,
    test_file: &TestFile,
    file_path: &str,
    env: &HashMap<String, String>,
    opts: &BenchOptions,
    run_opts: &RunOptions,
    state: &LifecycleState,
) -> Result<BenchResult, TarnError> {
    let base_dir = Path::new(file_path)
        .parent()
        .unwrap_or(Path::new("."))
        .to_path_buf();
    let jar = runner::cookie_jar_for_step(step, test_file, &state.cookie_jars);
    let prepare = || {
        runner::prepare_request(
            step,
            env,
            &state.captures,
            &state.optional_unset,
            test_file,
            jar,
            &base_dir,
        )
    };

    // Validate one prepared request up front: a broken body file or an
    // unresolvable template would otherwise turn into N identical
    // failures (or, before, N requests with literal `{{ }}` in them).
    let probe = prepare();
    if let Some(error) = probe.body_error {
        return Err(error);
    }
    let schema_files = runner::SchemaFiles::load(step, &base_dir)?;
    let mut unresolved = probe.unresolved.clone();
    if let Some(assertion) = step.assertions.as_ref() {
        unresolved.extend(runner::interpolate_assertion_checked(assertion, &probe.ctx).1);
    }
    unresolved.sort();
    unresolved.dedup();
    if !unresolved.is_empty() {
        return Err(TarnError::Config(format!(
            "tarn bench cannot resolve {} in step '{}'. Bench runs the file's setup but not earlier steps of a test; capture the value in `setup:` or pass it with --var.",
            unresolved.join(", "),
            step.name
        )));
    }

    let files = match probe.multipart {
        Some(ref multipart) => Arc::new(http::load_multipart_files(multipart, &base_dir)?),
        None => Arc::new(Vec::new()),
    };
    let client = http::build_async_client_for_request(&run_opts.http, probe.transport)?;
    let timeout = Duration::from_millis(
        probe
            .transport
            .timeout_ms
            .unwrap_or(DEFAULT_REQUEST_TIMEOUT_MS),
    );
    let method = step.request().method.clone();
    // The URL is shown in the summary: an API key in its query is masked.
    let display_url = crate::report::redaction::sanitize_string(
        &probe.url,
        &test_file.redaction.clone().unwrap_or_default().replacement,
        &probe.secrets,
    );

    let requests = (0..opts.requests).map(|_| {
        let prepared = prepare();
        let payload = if let Some(body) = prepared.multipart {
            Some(BenchPayload::Multipart {
                body,
                files: files.clone(),
            })
        } else if let Some(form) = prepared.form {
            Some(BenchPayload::Form(form))
        } else if let Some(verbatim) = prepared.verbatim {
            Some(BenchPayload::Raw(verbatim.bytes))
        } else {
            prepared.body.map(BenchPayload::Json)
        };
        BenchRequest {
            method: method.clone(),
            url: prepared.url,
            headers: prepared.headers,
            payload,
            timeout,
            assertion: step
                .assertions
                .as_ref()
                .map(|a| schema_files.apply(runner::interpolate_assertion(a, &prepared.ctx))),
        }
    });

    let rt = tokio::runtime::Runtime::new()
        .map_err(|e| TarnError::Http(format!("Failed to create async runtime: {}", e)))?;
    let started = Instant::now();
    let results = rt.block_on(run_requests(
        requests,
        opts,
        client,
        run_opts.http.http_version,
    ));
    let total_duration_ms = started.elapsed().as_millis() as u64;

    let mut result = aggregate_results(
        &step.name,
        &method,
        &display_url,
        opts.concurrency,
        opts.ramp_up,
        results,
        total_duration_ms,
    );
    result.gates = evaluate_gates(&result, &opts.thresholds);
    result.passed_gates = result.gates.iter().all(|gate| gate.passed);
    Ok(result)
}

async fn run_requests(
    requests: impl Iterator<Item = BenchRequest>,
    opts: &BenchOptions,
    client: reqwest::Client,
    http_version: Option<HttpVersionPreference>,
) -> Vec<RequestResult> {
    let semaphore = Arc::new(Semaphore::new(opts.concurrency as usize));
    let mut handles = Vec::with_capacity(opts.requests as usize);

    for (i, request) in requests.enumerate() {
        let i = i as u64;
        // Ramp-up: stagger the first `concurrency` requests.
        if let Some(ramp) = opts.ramp_up {
            if i < opts.concurrency {
                let delay_per_worker = ramp / opts.concurrency as u32;
                tokio::time::sleep(delay_per_worker * i as u32).await;
            }
        }

        let permit = semaphore
            .clone()
            .acquire_owned()
            .await
            .expect("benchmark semaphore is never closed");
        let client = client.clone();
        handles.push(tokio::spawn(async move {
            let result = execute_single(&client, &request, http_version).await;
            drop(permit);
            result
        }));
    }

    let mut results = Vec::with_capacity(handles.len());
    for handle in handles {
        results.push(match handle.await {
            Ok(result) => result,
            Err(e) => RequestResult::failed(0, format!("Task failed: {}", e)),
        });
    }
    results
}

impl RequestResult {
    fn failed(status: u16, error: String) -> Self {
        RequestResult {
            status,
            success: false,
            error: Some(error),
            timings: RequestTimings {
                total_ms: 0,
                ttfb_ms: 0,
                body_read_ms: 0,
            },
        }
    }
}

async fn execute_single(
    client: &reqwest::Client,
    request: &BenchRequest,
    http_version: Option<HttpVersionPreference>,
) -> RequestResult {
    let method = match reqwest::Method::from_bytes(request.method.trim().as_bytes()) {
        Ok(method) => method,
        Err(error) => {
            return RequestResult::failed(
                0,
                format!("Invalid HTTP method '{}': {}", request.method, error),
            )
        }
    };

    let mut builder = client
        .request(method, &request.url)
        .timeout(request.timeout);
    builder = match http_version {
        Some(HttpVersionPreference::Http1_1) => builder.version(reqwest::Version::HTTP_11),
        Some(HttpVersionPreference::Http2) => builder.version(reqwest::Version::HTTP_2),
        None => builder,
    };

    let is_multipart = matches!(request.payload, Some(BenchPayload::Multipart { .. }));
    for (k, v) in &request.headers {
        // reqwest sets the multipart Content-Type (with its boundary).
        if is_multipart && k.eq_ignore_ascii_case("content-type") {
            continue;
        }
        builder = builder.header(k, v);
    }

    builder = match &request.payload {
        None => builder,
        Some(BenchPayload::Json(body)) => builder.json(body),
        Some(BenchPayload::Raw(bytes)) => builder.body(bytes.clone()),
        Some(BenchPayload::Form(form)) => match http::encode_form_body(form) {
            Ok(body) => builder.body(body),
            Err(error) => return RequestResult::failed(0, error.to_string()),
        },
        Some(BenchPayload::Multipart { body, files }) => {
            match http::async_multipart_form(body, files) {
                Ok(form) => builder.multipart(form),
                Err(error) => return RequestResult::failed(0, error.to_string()),
            }
        }
    };

    let start = Instant::now();
    let response = match builder.send().await {
        Ok(response) => response,
        Err(e) => return RequestResult::failed(0, e.to_string()),
    };
    let ttfb_ms = start.elapsed().as_millis() as u64;
    let response = match http::parse_async_response(response, ttfb_ms).await {
        Ok(response) => response,
        Err(e) => return RequestResult::failed(0, e.to_string()),
    };

    let error = response_failure(request.assertion.as_ref(), &response);
    RequestResult {
        status: response.status,
        success: error.is_none(),
        error,
        timings: RequestTimings {
            total_ms: response.timings.total_ms,
            ttfb_ms: response.timings.ttfb_ms,
            body_read_ms: response.timings.body_read_ms,
        },
    }
}

/// Why a benchmark response counts as a failure, or `None` when it passes.
/// Uses the step's assertions exactly as `tarn run` does; without a
/// `status` assertion, 4xx and 5xx responses fail.
fn response_failure(
    assertion: Option<&Assertion>,
    response: &http::HttpResponse,
) -> Option<String> {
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

fn aggregate_results(
    step_name: &str,
    method: &str,
    url: &str,
    concurrency: u64,
    ramp_up: Option<Duration>,
    results: Vec<RequestResult>,
    total_duration_ms: u64,
) -> BenchResult {
    let total = results.len() as u64;
    let successful = results.iter().filter(|r| r.success).count() as u64;
    let failed = total - successful;

    // Collect timings from successful requests
    let mut total_latencies: Vec<u64> = results
        .iter()
        .filter(|r| r.success)
        .map(|r| r.timings.total_ms)
        .collect();
    let mut ttfb_latencies: Vec<u64> = results
        .iter()
        .filter(|r| r.success)
        .map(|r| r.timings.ttfb_ms)
        .collect();
    let mut body_read_latencies: Vec<u64> = results
        .iter()
        .filter(|r| r.success)
        .map(|r| r.timings.body_read_ms)
        .collect();
    total_latencies.sort();
    ttfb_latencies.sort();
    body_read_latencies.sort();

    let latency = summarize_latencies(&total_latencies);
    let timings = TimingBreakdown {
        total: latency.clone(),
        ttfb: summarize_latencies(&ttfb_latencies),
        body_read: summarize_latencies(&body_read_latencies),
        connect: None,
        tls: None,
    };

    // Status code distribution
    let mut status_codes: HashMap<u16, u64> = HashMap::new();
    for r in &results {
        if r.status > 0 {
            *status_codes.entry(r.status).or_insert(0) += 1;
        }
    }

    // Unique errors (limit to 10)
    let mut errors: Vec<String> = Vec::new();
    for r in &results {
        if let Some(ref e) = r.error {
            if errors.len() < 10 && !errors.contains(e) {
                errors.push(e.clone());
            }
        }
    }

    let throughput = if total_duration_ms > 0 {
        (total as f64 / total_duration_ms as f64) * 1000.0
    } else {
        0.0
    };

    BenchResult {
        step_name: step_name.to_string(),
        method: method.to_string(),
        url: url.to_string(),
        concurrency,
        ramp_up_ms: ramp_up.map(|duration| duration.as_millis() as u64),
        total_requests: total,
        successful,
        failed,
        error_rate: if total > 0 {
            (failed as f64 / total as f64) * 100.0
        } else {
            0.0
        },
        total_duration_ms,
        throughput_rps: (throughput * 100.0).round() / 100.0,
        latency,
        timings,
        status_codes,
        errors,
        gates: Vec::new(),
        passed_gates: true,
        teardown_errors: Vec::new(),
    }
}

fn summarize_latencies(latencies: &[u64]) -> LatencyStats {
    if latencies.is_empty() {
        return LatencyStats {
            min_ms: 0,
            max_ms: 0,
            mean_ms: 0.0,
            median_ms: 0,
            p95_ms: 0,
            p99_ms: 0,
            stdev_ms: 0.0,
        };
    }

    let min = *latencies.first().unwrap();
    let max = *latencies.last().unwrap();
    let sum: u64 = latencies.iter().sum();
    let mean = sum as f64 / latencies.len() as f64;
    let median = percentile(latencies, 50.0);
    let p95 = percentile(latencies, 95.0);
    let p99 = percentile(latencies, 99.0);
    let variance = latencies
        .iter()
        .map(|&value| {
            let diff = value as f64 - mean;
            diff * diff
        })
        .sum::<f64>()
        / latencies.len() as f64;

    LatencyStats {
        min_ms: min,
        max_ms: max,
        mean_ms: (mean * 100.0).round() / 100.0,
        median_ms: median,
        p95_ms: p95,
        p99_ms: p99,
        stdev_ms: (variance.sqrt() * 100.0).round() / 100.0,
    }
}

fn evaluate_gates(result: &BenchResult, thresholds: &BenchThresholds) -> Vec<BenchGateResult> {
    let mut gates = Vec::new();

    if let Some(min_rps) = thresholds.min_throughput_rps {
        let passed = result.throughput_rps >= min_rps;
        gates.push(BenchGateResult {
            name: "throughput_rps".into(),
            passed,
            expected: format!(">= {:.2}", min_rps),
            actual: format!("{:.2}", result.throughput_rps),
            message: if passed {
                "Throughput gate passed".into()
            } else {
                "Throughput dropped below the configured floor".into()
            },
        });
    }

    if let Some(max_error_rate) = thresholds.max_error_rate {
        let passed = result.error_rate <= max_error_rate;
        gates.push(BenchGateResult {
            name: "error_rate".into(),
            passed,
            expected: format!("<= {:.2}", max_error_rate),
            actual: format!("{:.2}", result.error_rate),
            message: if passed {
                "Error-rate gate passed".into()
            } else {
                "Error rate exceeded the configured ceiling".into()
            },
        });
    }

    if let Some(max_p95_ms) = thresholds.max_p95_ms {
        let passed = result.latency.p95_ms <= max_p95_ms;
        gates.push(BenchGateResult {
            name: "latency_p95_ms".into(),
            passed,
            expected: format!("<= {}", max_p95_ms),
            actual: result.latency.p95_ms.to_string(),
            message: if passed {
                "P95 latency gate passed".into()
            } else {
                "P95 latency exceeded the configured ceiling".into()
            },
        });
    }

    if let Some(max_p99_ms) = thresholds.max_p99_ms {
        let passed = result.latency.p99_ms <= max_p99_ms;
        gates.push(BenchGateResult {
            name: "latency_p99_ms".into(),
            passed,
            expected: format!("<= {}", max_p99_ms),
            actual: result.latency.p99_ms.to_string(),
            message: if passed {
                "P99 latency gate passed".into()
            } else {
                "P99 latency exceeded the configured ceiling".into()
            },
        });
    }

    gates
}

fn percentile(sorted: &[u64], pct: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((pct / 100.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn resolve_step<'a>(test_file: &'a TestFile, target: &BenchTarget) -> Result<&'a Step, TarnError> {
    let (steps, scope): (&[Step], String) = match target.test {
        Some(ref name) => {
            let group = test_file.tests.get(name).ok_or_else(|| {
                let known: Vec<&str> = test_file.tests.keys().map(String::as_str).collect();
                TarnError::Config(if known.is_empty() {
                    format!("Test '{}' not found: the file has no named tests", name)
                } else {
                    format!(
                        "Test '{}' not found. Tests in this file: {}",
                        name,
                        known.join(", ")
                    )
                })
            })?;
            (&group.steps, format!("test '{}'", name))
        }
        None if !test_file.steps.is_empty() => (&test_file.steps, "the file".to_string()),
        None => match test_file.tests.iter().next() {
            Some((name, group)) => (&group.steps, format!("test '{}'", name)),
            None => return Err(TarnError::Config("No steps found in test file".into())),
        },
    };

    match target.step {
        StepRef::Index(index) => steps.get(index).ok_or_else(|| {
            TarnError::Config(format!(
                "Step index {} out of range ({} has {} steps)",
                index,
                scope,
                steps.len()
            ))
        }),
        StepRef::Name(ref name) => steps.iter().find(|s| &s.name == name).ok_or_else(|| {
            let names: Vec<&str> = steps.iter().map(|s| s.name.as_str()).collect();
            TarnError::Config(format!(
                "Step '{}' not found in {}. Steps: {}",
                name,
                scope,
                names.join(", ")
            ))
        }),
    }
}

/// Render benchmark results as human-readable output.
pub fn render_human(result: &BenchResult) -> String {
    use colored::Colorize;

    let mut out = String::new();

    out.push_str(&format!(
        "\n {} {} {} — {} requests, {} concurrent\n\n",
        "TARN BENCH".bold().white().on_blue(),
        result.method.bold(),
        result.url.dimmed(),
        result.total_requests,
        result.concurrency,
    ));

    // Request summary
    let ok_str = result.successful.to_string().green();
    let fail_str = if result.failed > 0 {
        result.failed.to_string().red()
    } else {
        result.failed.to_string().dimmed()
    };
    out.push_str(&format!(
        "  {:<14} {} total, {} ok, {} failed ({:.1}%)\n",
        "Requests:".bold(),
        result.total_requests,
        ok_str,
        fail_str,
        result.error_rate
    ));

    // Duration & throughput
    let dur = if result.total_duration_ms >= 1000 {
        format!("{:.2}s", result.total_duration_ms as f64 / 1000.0)
    } else {
        format!("{}ms", result.total_duration_ms)
    };
    out.push_str(&format!("  {:<14} {}\n", "Duration:".bold(), dur));
    out.push_str(&format!(
        "  {:<14} {:.1} req/s\n",
        "Throughput:".bold(),
        result.throughput_rps
    ));

    // Latency
    out.push_str(&format!("\n  {}:\n", "Latency".bold()));
    out.push_str(&format!("    {:<10} {}ms\n", "min", result.latency.min_ms));
    out.push_str(&format!(
        "    {:<10} {}ms\n",
        "p50", result.latency.median_ms
    ));
    out.push_str(&format!(
        "    {:<10} {}ms\n",
        "p95".yellow(),
        result.latency.p95_ms.to_string().yellow()
    ));
    out.push_str(&format!(
        "    {:<10} {}ms\n",
        "p99".red(),
        result.latency.p99_ms.to_string().red()
    ));
    out.push_str(&format!("    {:<10} {}ms\n", "max", result.latency.max_ms));
    out.push_str(&format!(
        "    {:<10} {:.2}ms\n",
        "stdev", result.latency.stdev_ms
    ));

    out.push_str(&format!("\n  {}:\n", "Timings".bold()));
    out.push_str(&format!(
        "    {:<10} p50={}ms p95={}ms p99={}ms\n",
        "ttfb",
        result.timings.ttfb.median_ms,
        result.timings.ttfb.p95_ms,
        result.timings.ttfb.p99_ms
    ));
    out.push_str(&format!(
        "    {:<10} p50={}ms p95={}ms p99={}ms\n",
        "body-read",
        result.timings.body_read.median_ms,
        result.timings.body_read.p95_ms,
        result.timings.body_read.p99_ms
    ));
    out.push_str("    connect    n/a (reqwest client does not expose phase timing)\n");
    out.push_str("    tls        n/a (reqwest client does not expose phase timing)\n");

    // Status codes
    if !result.status_codes.is_empty() {
        out.push_str(&format!("\n  {}:\n", "Status codes".bold()));
        let mut codes: Vec<_> = result.status_codes.iter().collect();
        codes.sort_by_key(|(code, _)| *code);
        for (code, count) in codes {
            let code_str = if *code >= 200 && *code < 300 {
                code.to_string().green().to_string()
            } else if *code >= 400 {
                code.to_string().red().to_string()
            } else {
                code.to_string()
            };
            out.push_str(&format!("    {} — {} responses\n", code_str, count));
        }
    }

    // Errors
    if !result.errors.is_empty() {
        out.push_str(&format!("\n  {}:\n", "Errors".bold().red()));
        for e in &result.errors {
            out.push_str(&format!("    - {}\n", e.red()));
        }
    }

    if !result.teardown_errors.is_empty() {
        out.push_str(&format!("\n  {}:\n", "Teardown failures".bold().yellow()));
        for e in &result.teardown_errors {
            out.push_str(&format!("    - {}\n", e.yellow()));
        }
    }

    if !result.gates.is_empty() {
        out.push_str(&format!("\n  {}:\n", "CI gates".bold()));
        for gate in &result.gates {
            let status = if gate.passed {
                "PASS".green().to_string()
            } else {
                "FAIL".red().to_string()
            };
            out.push_str(&format!(
                "    [{}] {} expected {} actual {}\n",
                status, gate.name, gate.expected, gate.actual
            ));
        }
    }

    out.push('\n');
    out
}

/// Render benchmark results as JSON.
pub fn render_json(result: &BenchResult) -> String {
    serde_json::to_string_pretty(result).unwrap_or_else(|_| "{}".to_string())
}

/// Render benchmark results as a single-row CSV summary.
pub fn render_csv(result: &BenchResult) -> String {
    let mut lines = vec![[
        "step_name",
        "method",
        "url",
        "concurrency",
        "requests",
        "successful",
        "failed",
        "error_rate",
        "throughput_rps",
        "latency_p50_ms",
        "latency_p95_ms",
        "latency_p99_ms",
        "ttfb_p50_ms",
        "ttfb_p95_ms",
        "ttfb_p99_ms",
        "body_read_p50_ms",
        "body_read_p95_ms",
        "body_read_p99_ms",
        "passed_gates",
    ]
    .join(",")];

    lines.push(
        vec![
            csv_escape(&result.step_name),
            csv_escape(&result.method),
            csv_escape(&result.url),
            result.concurrency.to_string(),
            result.total_requests.to_string(),
            result.successful.to_string(),
            result.failed.to_string(),
            format!("{:.2}", result.error_rate),
            format!("{:.2}", result.throughput_rps),
            result.latency.median_ms.to_string(),
            result.latency.p95_ms.to_string(),
            result.latency.p99_ms.to_string(),
            result.timings.ttfb.median_ms.to_string(),
            result.timings.ttfb.p95_ms.to_string(),
            result.timings.ttfb.p99_ms.to_string(),
            result.timings.body_read.median_ms.to_string(),
            result.timings.body_read.p95_ms.to_string(),
            result.timings.body_read.p99_ms.to_string(),
            result.passed_gates.to_string(),
        ]
        .join(","),
    );

    lines.join("\n") + "\n"
}

fn csv_escape(value: &str) -> String {
    if value.contains([',', '"', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request_result(
        duration_ms: u64,
        status: u16,
        success: bool,
        error: Option<&str>,
    ) -> RequestResult {
        RequestResult {
            status,
            success,
            error: error.map(str::to_string),
            timings: RequestTimings {
                total_ms: duration_ms,
                ttfb_ms: duration_ms / 2,
                body_read_ms: duration_ms.saturating_sub(duration_ms / 2),
            },
        }
    }

    fn sample_bench_result() -> BenchResult {
        BenchResult {
            step_name: "test".into(),
            method: "GET".into(),
            url: "http://localhost".into(),
            concurrency: 10,
            ramp_up_ms: None,
            total_requests: 10,
            successful: 9,
            failed: 1,
            error_rate: 10.0,
            total_duration_ms: 500,
            throughput_rps: 20.0,
            latency: LatencyStats {
                min_ms: 5,
                max_ms: 50,
                mean_ms: 20.0,
                median_ms: 18,
                p95_ms: 45,
                p99_ms: 50,
                stdev_ms: 12.5,
            },
            timings: TimingBreakdown {
                total: LatencyStats {
                    min_ms: 5,
                    max_ms: 50,
                    mean_ms: 20.0,
                    median_ms: 18,
                    p95_ms: 45,
                    p99_ms: 50,
                    stdev_ms: 12.5,
                },
                ttfb: LatencyStats {
                    min_ms: 2,
                    max_ms: 20,
                    mean_ms: 8.0,
                    median_ms: 7,
                    p95_ms: 18,
                    p99_ms: 20,
                    stdev_ms: 3.5,
                },
                body_read: LatencyStats {
                    min_ms: 1,
                    max_ms: 30,
                    mean_ms: 12.0,
                    median_ms: 10,
                    p95_ms: 27,
                    p99_ms: 30,
                    stdev_ms: 7.0,
                },
                connect: None,
                tls: None,
            },
            status_codes: HashMap::from([(200, 9), (500, 1)]),
            errors: vec!["server error".into()],
            gates: Vec::new(),
            passed_gates: true,
            teardown_errors: Vec::new(),
        }
    }

    fn get_request(method: &str, assertion: Option<Assertion>) -> BenchRequest {
        BenchRequest {
            method: method.into(),
            url: "http://127.0.0.1:1".into(),
            headers: HashMap::new(),
            payload: None,
            timeout: Duration::from_secs(1),
            assertion,
        }
    }

    #[tokio::test]
    async fn execute_single_rejects_invalid_method_token() {
        let client = reqwest::Client::new();
        let result = execute_single(&client, &get_request("BAD METHOD", None), None).await;

        assert!(!result.success);
        assert!(result.error.unwrap().contains("Invalid HTTP method"));
    }

    fn response(status: u16, body: serde_json::Value) -> http::HttpResponse {
        let body_bytes = serde_json::to_vec(&body).unwrap();
        http::HttpResponse {
            status,
            url: "http://localhost/x".into(),
            redirect_count: 0,
            headers: HashMap::new(),
            raw_headers: Vec::new(),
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

    #[test]
    fn step_ref_parses_index_or_name() {
        assert_eq!("2".parse::<StepRef>(), Ok(StepRef::Index(2)));
        assert_eq!(
            "Create user".parse::<StepRef>(),
            Ok(StepRef::Name("Create user".into()))
        );
        assert!("  ".parse::<StepRef>().is_err());
    }

    #[test]
    fn percentile_empty() {
        assert_eq!(percentile(&[], 50.0), 0);
    }

    #[test]
    fn percentile_single() {
        assert_eq!(percentile(&[42], 50.0), 42);
        assert_eq!(percentile(&[42], 99.0), 42);
    }

    #[test]
    fn percentile_multiple() {
        let data: Vec<u64> = (1..=100).collect();
        // p50 of 1..=100: index round(0.5*99)=50, data[50]=51
        assert_eq!(percentile(&data, 50.0), 51);
        assert_eq!(percentile(&data, 95.0), 95);
        assert_eq!(percentile(&data, 99.0), 99);
    }

    #[test]
    fn percentile_small_set() {
        let data = vec![5, 10, 15, 20, 25];
        assert_eq!(percentile(&data, 50.0), 15);
    }

    #[test]
    fn aggregate_all_success() {
        let results = vec![
            request_result(10, 200, true, None),
            request_result(20, 200, true, None),
            request_result(30, 200, true, None),
        ];
        let agg = aggregate_results("test", "GET", "http://localhost", 3, None, results, 100);
        assert_eq!(agg.total_requests, 3);
        assert_eq!(agg.successful, 3);
        assert_eq!(agg.failed, 0);
        assert_eq!(agg.error_rate, 0.0);
        assert_eq!(agg.latency.min_ms, 10);
        assert_eq!(agg.latency.max_ms, 30);
        assert_eq!(agg.latency.median_ms, 20);
        assert_eq!(*agg.status_codes.get(&200).unwrap(), 3);
    }

    #[test]
    fn aggregate_mixed_results() {
        let results = vec![
            request_result(10, 200, true, None),
            request_result(5, 500, false, Some("server error")),
            request_result(0, 0, false, Some("connection refused")),
        ];
        let agg = aggregate_results("test", "GET", "http://localhost", 2, None, results, 50);
        assert_eq!(agg.total_requests, 3);
        assert_eq!(agg.successful, 1);
        assert_eq!(agg.failed, 2);
        assert!(agg.error_rate > 60.0);
        assert_eq!(agg.errors.len(), 2);
        // Latency only from successful requests
        assert_eq!(agg.latency.min_ms, 10);
        assert_eq!(agg.latency.max_ms, 10);
    }

    #[test]
    fn aggregate_all_failures() {
        let results = vec![request_result(0, 0, false, Some("err"))];
        let agg = aggregate_results("test", "GET", "http://localhost", 1, None, results, 10);
        assert_eq!(agg.successful, 0);
        assert_eq!(agg.failed, 1);
        assert_eq!(agg.latency.min_ms, 0);
        assert_eq!(agg.latency.mean_ms, 0.0);
    }

    #[test]
    fn aggregate_throughput() {
        let results = vec![
            request_result(10, 200, true, None),
            request_result(10, 200, true, None),
        ];
        // 2 requests in 100ms = 20 req/s
        let agg = aggregate_results("test", "GET", "http://localhost", 2, None, results, 100);
        assert_eq!(agg.throughput_rps, 20.0);
    }

    #[test]
    fn aggregate_deduplicates_errors() {
        let results = vec![
            request_result(0, 0, false, Some("same error")),
            request_result(0, 0, false, Some("same error")),
            request_result(0, 0, false, Some("different")),
        ];
        let agg = aggregate_results("test", "GET", "http://localhost", 1, None, results, 10);
        assert_eq!(agg.errors.len(), 2);
    }

    fn target(test: Option<&str>, step: StepRef) -> BenchTarget {
        BenchTarget {
            test: test.map(str::to_string),
            step,
        }
    }

    #[test]
    fn resolve_step_flat_steps() {
        let yaml = r#"
name: test
steps:
  - name: first
    request:
      method: GET
      url: "http://localhost"
  - name: second
    request:
      method: POST
      url: "http://localhost"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            resolve_step(&tf, &target(None, StepRef::Index(0)))
                .unwrap()
                .name,
            "first"
        );
        assert_eq!(
            resolve_step(&tf, &target(None, StepRef::Index(1)))
                .unwrap()
                .name,
            "second"
        );
        assert_eq!(
            resolve_step(&tf, &target(None, StepRef::Name("second".into())))
                .unwrap()
                .name,
            "second"
        );
        let err = resolve_step(&tf, &target(None, StepRef::Index(5))).unwrap_err();
        assert!(err.to_string().contains("out of range"), "{err}");
        let err = resolve_step(&tf, &target(None, StepRef::Name("third".into()))).unwrap_err();
        assert!(err.to_string().contains("Steps: first, second"), "{err}");
    }

    #[test]
    fn resolve_step_test_groups() {
        let yaml = r#"
name: test
tests:
  first_test:
    steps:
      - name: grouped
        request:
          method: GET
          url: "http://localhost"
  second_test:
    steps:
      - name: login
        request:
          method: POST
          url: "http://localhost"
      - name: profile
        request:
          method: GET
          url: "http://localhost"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        // Without --test the first named test is used.
        assert_eq!(
            resolve_step(&tf, &target(None, StepRef::Index(0)))
                .unwrap()
                .name,
            "grouped"
        );
        // --test reaches any named test.
        assert_eq!(
            resolve_step(&tf, &target(Some("second_test"), StepRef::Index(1)))
                .unwrap()
                .name,
            "profile"
        );
        assert_eq!(
            resolve_step(
                &tf,
                &target(Some("second_test"), StepRef::Name("login".into()))
            )
            .unwrap()
            .name,
            "login"
        );
        let err = resolve_step(&tf, &target(Some("nope"), StepRef::Index(0))).unwrap_err();
        assert!(
            err.to_string()
                .contains("Tests in this file: first_test, second_test"),
            "{err}"
        );
    }

    #[test]
    fn render_json_output() {
        let result = sample_bench_result();
        let json = render_json(&result);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["total_requests"], 10);
        assert_eq!(parsed["latency"]["p95_ms"], 45);
        assert_eq!(parsed["timings"]["ttfb"]["p95_ms"], 18);
    }

    #[test]
    fn render_human_output() {
        let mut result = sample_bench_result();
        result.step_name = "health".into();
        result.url = "http://localhost/health".into();
        result.total_requests = 100;
        result.successful = 100;
        result.failed = 0;
        result.error_rate = 0.0;
        result.total_duration_ms = 1500;
        result.throughput_rps = 66.67;
        result.status_codes = HashMap::from([(200, 100)]);
        result.errors.clear();
        let output = render_human(&result);
        assert!(output.contains("TARN BENCH"));
        assert!(output.contains("100 total"));
        assert!(output.contains("66.7 req/s"));
        assert!(output.contains("p95"));
        assert!(output.contains("p99"));
        assert!(output.contains("body-read"));
    }

    #[test]
    fn render_csv_output() {
        let csv = render_csv(&sample_bench_result());
        assert!(csv.contains("throughput_rps"));
        assert!(csv.contains("http://localhost"));
    }

    #[test]
    fn evaluate_gates_reports_failures() {
        let mut result = sample_bench_result();
        result.throughput_rps = 15.0;
        result.error_rate = 12.0;
        result.latency.p95_ms = 80;
        let gates = evaluate_gates(
            &result,
            &BenchThresholds {
                min_throughput_rps: Some(20.0),
                max_error_rate: Some(5.0),
                max_p95_ms: Some(50),
                max_p99_ms: None,
            },
        );
        assert_eq!(gates.len(), 3);
        assert!(gates.iter().all(|gate| !gate.passed));
    }
}
