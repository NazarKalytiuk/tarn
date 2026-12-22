//! Results of a benchmark and how they are shown.

use super::baseline::Comparison;
use super::engine::{RateResult, WarmupResult};
use super::settings::{Metric, Plan};
use super::stats::{percent, IntervalStats, LatencyStats, ResponseSize, Summary};
use colored::Colorize;
use serde::Serialize;
use std::collections::BTreeMap;

/// Results of one step, or of all requests of a scenario run.
#[derive(Debug, Clone, Serialize)]
pub struct BenchResult {
    /// The test file, relative to the project.
    pub file: String,
    /// The named test the step belongs to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test: Option<String>,
    pub step_name: String,
    pub method: String,
    pub url: String,
    pub concurrency: u64,
    pub ramp_up_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warmup: Option<WarmupResult>,
    /// Set for a run at a fixed rate; latency then counts from when a
    /// request was due.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate: Option<RateResult>,
    pub total_requests: u64,
    pub successful: u64,
    pub failed: u64,
    pub error_rate: f64,
    pub total_duration_ms: u64,
    pub throughput_rps: f64,
    /// The throughput was taken after the ramp-up, with every worker
    /// running.
    pub throughput_after_ramp_up: bool,
    /// Latency of the successful requests.
    pub latency: LatencyStats,
    /// Time until the failed requests failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_latency: Option<LatencyStats>,
    pub timings: TimingBreakdown,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_size: Option<ResponseSize>,
    pub status_codes: BTreeMap<u16, u64>,
    pub errors: Vec<String>,
    pub gates: Vec<BenchGateResult>,
    pub passed_gates: bool,
    /// The gates passed, and either no request failed or an error-rate
    /// gate allows it.
    pub passed: bool,
    /// The run was stopped (Ctrl-C) before its end.
    pub interrupted: bool,
    pub intervals: Vec<IntervalStats>,
    /// Failures from the file's `teardown:` after the benchmark. They do
    /// not change the benchmark numbers but are surfaced so leaked test
    /// data is not silent.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub teardown_errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TimingBreakdown {
    /// From the send to the end of the response.
    pub total: LatencyStats,
    pub ttfb: LatencyStats,
    pub body_read: LatencyStats,
    pub connect: Option<LatencyStats>,
    pub tls: Option<LatencyStats>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BenchGateResult {
    pub name: String,
    pub passed: bool,
    pub expected: String,
    pub actual: String,
    pub message: String,
}

/// Names one set of results.
#[derive(Debug, Clone, Default)]
pub struct Subject {
    pub file: String,
    pub test: Option<String>,
    pub step_name: String,
    pub method: String,
    pub url: String,
}

impl BenchResult {
    pub fn new(subject: Subject, plan: &Plan, summary: Summary, interrupted: bool) -> Self {
        let mut result = Self {
            file: subject.file,
            test: subject.test,
            step_name: subject.step_name,
            method: subject.method,
            url: subject.url,
            concurrency: plan.concurrency,
            ramp_up_ms: plan.ramp_up.map(|ramp_up| ramp_up.as_millis() as u64),
            warmup: None,
            rate: None,
            total_requests: summary.requests,
            successful: summary.requests - summary.failed,
            failed: summary.failed,
            error_rate: percent(summary.failed, summary.requests),
            total_duration_ms: summary.elapsed.as_millis() as u64,
            throughput_rps: summary.throughput_rps,
            throughput_after_ramp_up: summary.steady,
            latency: summary.latency,
            failed_latency: summary.failed_latency,
            timings: TimingBreakdown {
                total: summary.service,
                ttfb: summary.ttfb,
                body_read: summary.body_read,
                connect: None,
                tls: None,
            },
            response_size: summary.response_size,
            status_codes: summary.status_codes,
            errors: summary.errors,
            gates: Vec::new(),
            passed_gates: true,
            passed: true,
            interrupted,
            intervals: summary.intervals,
            teardown_errors: Vec::new(),
        };
        result.gates = evaluate_gates(&result, plan);
        result.passed_gates = result.gates.iter().all(|gate| gate.passed);
        result.passed = result.passed_gates && (result.failed == 0 || plan.limits_error_rate());
        result
    }
}

fn evaluate_gates(result: &BenchResult, plan: &Plan) -> Vec<BenchGateResult> {
    let latency = |ms: u64| (result.successful > 0).then_some(ms as f64);
    plan.thresholds
        .iter()
        .map(|threshold| {
            let (name, label, actual) = match threshold.metric {
                Metric::Throughput => ("throughput_rps", "Throughput", Some(result.throughput_rps)),
                Metric::ErrorRate => (
                    "error_rate",
                    "Error-rate",
                    (result.total_requests > 0).then_some(result.error_rate),
                ),
                Metric::P50 => (
                    "latency_p50_ms",
                    "P50 latency",
                    latency(result.latency.median_ms),
                ),
                Metric::P90 => (
                    "latency_p90_ms",
                    "P90 latency",
                    latency(result.latency.p90_ms),
                ),
                Metric::P95 => (
                    "latency_p95_ms",
                    "P95 latency",
                    latency(result.latency.p95_ms),
                ),
                Metric::P99 => (
                    "latency_p99_ms",
                    "P99 latency",
                    latency(result.latency.p99_ms),
                ),
            };
            let show = |value: f64| match threshold.metric {
                Metric::Throughput | Metric::ErrorRate => format!("{value:.2}"),
                _ => format!("{value}"),
            };
            let passed =
                actual.is_some_and(|actual| threshold.comparison.holds(actual, threshold.limit));
            BenchGateResult {
                name: name.into(),
                passed,
                expected: format!(
                    "{} {}",
                    threshold.comparison.as_str(),
                    show(threshold.limit)
                ),
                actual: actual.map_or_else(|| "no data".into(), show),
                message: match (actual, passed, threshold.metric) {
                    (_, true, _) => format!("{label} gate passed"),
                    (None, _, Metric::ErrorRate) => {
                        "No request was sent, so there is no error rate to check".into()
                    }
                    (None, ..) => "No request succeeded, so there is no latency to check".into(),
                    (_, _, Metric::Throughput) => {
                        "Throughput dropped below the configured floor".into()
                    }
                    (_, _, Metric::ErrorRate) => {
                        "Error rate exceeded the configured ceiling".into()
                    }
                    _ => format!("{label} exceeded the configured ceiling"),
                },
            }
        })
        .collect()
}

/// Results of `--all`, `--scenario` and `--mix`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct BenchReport {
    /// One entry per step, in the order benchmarked.
    pub steps: Vec<BenchResult>,
    /// Whole runs of each named test of a scenario or mix.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scenarios: Vec<ScenarioResult>,
    /// All requests of the scenario or mix together.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<BenchResult>,
    /// Steps that cannot be benchmarked on their own.
    pub skipped: Vec<SkippedStep>,
    /// Files or steps that could not be benchmarked because of an error.
    pub errors: Vec<BenchError>,
    /// Failures of the `teardown:` of the files.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub teardown_errors: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparison: Option<Comparison>,
    pub interrupted: bool,
    pub passed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScenarioResult {
    pub file: String,
    pub name: String,
    /// Share of the runs in a mix.
    pub weight: u64,
    /// Runs that came to an end; one cut off by the end of the time is
    /// not counted.
    pub runs: u64,
    pub completed: u64,
    pub failed: u64,
    /// Time of the requests of a run together, over the runs in which
    /// every step passed.
    pub latency: LatencyStats,
    /// Failures of the clean-up after the runs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cleanup_errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SkippedStep {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test: Option<String>,
    pub step_name: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct BenchError {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_name: Option<String>,
    pub message: String,
    #[serde(skip)]
    pub exit_code: i32,
}

impl BenchReport {
    /// Set `passed` from everything the report holds.
    pub fn judge(&mut self) {
        self.passed = self.errors.is_empty()
            && !self.interrupted
            && self.steps.iter().chain(&self.total).all(|r| r.passed)
            && self.comparison.as_ref().is_none_or(|c| c.passed);
    }

    /// 0 when everything passed, 1 when a gate, a request or the baseline
    /// did not, else the code of the first error.
    pub fn exit_code(&self) -> i32 {
        match self.errors.first() {
            Some(error) => error.exit_code,
            None => i32::from(!self.passed),
        }
    }
}

/// The result of benchmarking one step. Its JSON is the step's own object
/// with the comparison added.
#[derive(Debug, Clone, Serialize)]
pub struct SingleReport {
    #[serde(flatten)]
    pub result: BenchResult,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comparison: Option<Comparison>,
}

impl SingleReport {
    pub fn exit_code(&self) -> i32 {
        let regressed = self.comparison.as_ref().is_some_and(|c| !c.passed);
        i32::from(!self.result.passed || regressed)
    }
}

pub fn render_json(report: &impl Serialize) -> Result<String, String> {
    serde_json::to_string_pretty(report).map_err(|e| e.to_string())
}

pub fn render_single(report: &SingleReport) -> String {
    let mut out = render_human(&report.result);
    if let Some(comparison) = &report.comparison {
        out.push_str(&comparison.render());
    }
    out.push('\n');
    out
}

/// Render the results of one step.
pub fn render_human(result: &BenchResult) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "\n {} {} {} — {} requests, {} concurrent\n\n",
        "TARN BENCH".bold().white().on_blue(),
        result.method.bold(),
        result.url.dimmed(),
        result.total_requests,
        result.concurrency,
    ));
    out.push_str(&render_load(result));

    out.push_str(&format!("\n  {}:\n", "Latency".bold()));
    if result.successful == 0 {
        out.push_str("    no successful requests\n");
    } else {
        out.push_str(&render_latency(&result.latency));
    }
    if let Some(failed) = &result.failed_latency {
        out.push_str(&format!(
            "\n  {}:\n    p50={}ms p95={}ms p99={}ms max={}ms\n",
            "Time to failure".bold(),
            failed.median_ms,
            failed.p95_ms,
            failed.p99_ms,
            failed.max_ms
        ));
    }

    out.push_str(&format!("\n  {}:\n", "Timings".bold()));
    let mut phases = vec![
        ("ttfb", &result.timings.ttfb),
        ("body-read", &result.timings.body_read),
    ];
    if result.rate.is_some() {
        phases.insert(0, ("service", &result.timings.total));
    }
    for (label, stats) in phases {
        out.push_str(&format!(
            "    {:<10} p50={}ms p95={}ms p99={}ms\n",
            label, stats.median_ms, stats.p95_ms, stats.p99_ms
        ));
    }
    out.push_str("    connect    n/a (reqwest client does not expose phase timing)\n");
    out.push_str("    tls        n/a (reqwest client does not expose phase timing)\n");

    if let Some(size) = &result.response_size {
        out.push_str(&format!("\n  {}:\n", "Response size".bold()));
        for (label, stats) in [("wire", &size.wire), ("decoded", &size.decoded)] {
            out.push_str(&format!(
                "    {:<10} avg={} max={}\n",
                label,
                format_bytes(stats.avg_bytes),
                format_bytes(stats.max_bytes)
            ));
        }
    }

    if !result.status_codes.is_empty() {
        out.push_str(&format!("\n  {}:\n", "Status codes".bold()));
        for (code, count) in &result.status_codes {
            let shown = match code {
                200..=299 => code.to_string().green(),
                400.. => code.to_string().red(),
                _ => code.to_string().normal(),
            };
            out.push_str(&format!("    {} — {} responses\n", shown, count));
        }
    }
    out.push_str(&render_problems(result));
    push_list(&mut out, "Teardown failures", &result.teardown_errors);
    out
}

/// Requests, duration, throughput, warm-up and rate.
fn render_load(result: &BenchResult) -> String {
    let mut out = String::new();
    let failed = result.failed.to_string();
    out.push_str(&format!(
        "  {:<14} {} total, {} ok, {} failed ({:.1}%)\n",
        "Requests:".bold(),
        result.total_requests,
        result.successful.to_string().green(),
        if result.failed > 0 {
            failed.red()
        } else {
            failed.dimmed()
        },
        result.error_rate
    ));
    if let Some(warmup) = &result.warmup {
        out.push_str(&format!(
            "  {:<14} {} requests in {}, {} failed (not measured)\n",
            "Warm-up:".bold(),
            warmup.requests,
            format_duration(warmup.duration_ms),
            warmup.failed
        ));
    }
    out.push_str(&format!(
        "  {:<14} {}{}\n",
        "Duration:".bold(),
        format_duration(result.total_duration_ms),
        if result.interrupted {
            " (interrupted)"
        } else {
            ""
        }
    ));
    out.push_str(&format!(
        "  {:<14} {:.1} req/s{}\n",
        "Throughput:".bold(),
        result.throughput_rps,
        match (result.throughput_after_ramp_up, result.ramp_up_ms) {
            (true, _) => " (after the ramp-up)",
            (false, Some(_)) => " (ramp-up included)",
            _ => "",
        }
    ));
    if let Some(rate) = &result.rate {
        out.push_str(&format!(
            "  {:<14} {:.1}/s of {:.1}/s, {} started late, {} dropped\n",
            "Rate:".bold(),
            rate.achieved_rps,
            rate.target_rps,
            rate.late,
            rate.dropped
        ));
    }
    out
}

fn render_latency(stats: &LatencyStats) -> String {
    let mut out = String::new();
    let mut line = |label: colored::ColoredString, value: colored::ColoredString| {
        out.push_str(&format!("    {:<10} {}ms\n", label, value));
    };
    line("min".normal(), stats.min_ms.to_string().normal());
    line("p50".normal(), stats.median_ms.to_string().normal());
    line("p90".normal(), stats.p90_ms.to_string().normal());
    line("p95".yellow(), stats.p95_ms.to_string().yellow());
    line("p99".red(), stats.p99_ms.to_string().red());
    if let Some(p999) = stats.p999_ms {
        line("p99.9".red(), p999.to_string().red());
    }
    line("max".normal(), stats.max_ms.to_string().normal());
    line("stdev".normal(), format!("{:.2}", stats.stdev_ms).normal());
    out
}

/// The errors and gates of one set of results.
fn render_problems(result: &BenchResult) -> String {
    let mut out = String::new();
    push_list(&mut out, "Errors", &result.errors);
    if !result.gates.is_empty() {
        out.push_str(&format!("\n  {}:\n", "CI gates".bold()));
        for gate in &result.gates {
            out.push_str(&format!(
                "    [{}] {} expected {} actual {}\n",
                verdict(gate.passed),
                gate.name,
                gate.expected,
                gate.actual
            ));
        }
    }
    out
}

fn push_list(out: &mut String, title: &str, items: &[String]) {
    if !items.is_empty() {
        out.push_str(&format!("\n  {}:\n", title.bold().red()));
        for item in items {
            out.push_str(&format!("    - {}\n", item.red()));
        }
    }
}

pub(super) fn verdict(passed: bool) -> colored::ColoredString {
    if passed {
        "PASS".green()
    } else {
        "FAIL".red()
    }
}

fn format_duration(ms: u64) -> String {
    if ms >= 1000 {
        format!("{:.2}s", ms as f64 / 1000.0)
    } else {
        format!("{}ms", ms)
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// `test › step`, or the step alone.
pub(super) fn step_label(test: Option<&str>, step: &str) -> String {
    match test {
        Some(test) => format!("{test} › {step}"),
        None => step.to_string(),
    }
}

/// Render the results of several steps as one table.
pub fn render_report(report: &BenchReport) -> String {
    let mut out = format!("\n {}\n", "TARN BENCH".bold().white().on_blue());
    if let Some(total) = &report.total {
        out.push('\n');
        out.push_str(&render_load(total));
    }

    let mut rows: Vec<(String, &BenchResult)> = report
        .steps
        .iter()
        .map(|r| (step_label(r.test.as_deref(), &r.step_name), r))
        .collect();
    if let Some(total) = &report.total {
        rows.push(("total".into(), total));
    }
    let width = rows
        .iter()
        .map(|(label, _)| label.chars().count())
        .chain(report.scenarios.iter().map(|s| s.name.chars().count()))
        .max()
        .unwrap_or(0)
        .max("Step".len());
    if !rows.is_empty() {
        let header = format!(
            "  {:<width$}  {:>8}  {:>7}  {:>9}  {:>7}  {:>7}  {:>7}  Gates",
            "Step", "Requests", "Errors", "RPS", "p50", "p95", "p99"
        );
        out.push_str(&format!("\n{}\n", header.bold()));
    }
    let mut file = "";
    for (label, result) in &rows {
        if result.file != file {
            file = &result.file;
            out.push_str(&format!("  {}\n", file.dimmed()));
        }
        let ms = |value: u64| {
            if result.successful == 0 {
                "-".to_string()
            } else {
                format!("{value}ms")
            }
        };
        out.push_str(&format!(
            "  {:<width$}  {:>8}  {:>7}  {:>9.1}  {:>7}  {:>7}  {:>7}  {}\n",
            label,
            result.total_requests,
            result.failed,
            result.throughput_rps,
            ms(result.latency.median_ms),
            ms(result.latency.p95_ms),
            ms(result.latency.p99_ms),
            match (result.passed, result.gates.is_empty()) {
                (true, true) => "-".normal(),
                (passed, _) => verdict(passed),
            }
        ));
    }

    if !report.scenarios.is_empty() {
        let header = format!(
            "  {:<width$}  {:>8}  {:>7}  {:>9}  {:>7}  {:>7}  {:>7}",
            "Scenario", "Runs", "Failed", "Weight", "p50", "p95", "p99"
        );
        out.push_str(&format!("\n{}\n", header.bold()));
        for scenario in &report.scenarios {
            let ms = |value: u64| {
                if scenario.completed == 0 {
                    "-".to_string()
                } else {
                    format!("{value}ms")
                }
            };
            out.push_str(&format!(
                "  {:<width$}  {:>8}  {:>7}  {:>9}  {:>7}  {:>7}  {:>7}\n",
                scenario.name,
                scenario.runs,
                scenario.failed,
                scenario.weight,
                ms(scenario.latency.median_ms),
                ms(scenario.latency.p95_ms),
                ms(scenario.latency.p99_ms),
            ));
        }
    }

    for (label, result) in &rows {
        let is_total = report.scenarios.is_empty() || label != "total";
        let problems = render_problems(result);
        if !result.passed && is_total {
            out.push_str(&format!("\n  {}", label.bold()));
            out.push_str(&problems.replace("\n  ", "\n    "));
        }
    }
    for scenario in &report.scenarios {
        let title = format!("Clean-up failures of {}", scenario.name);
        push_list(&mut out, &title, &scenario.cleanup_errors);
    }
    let skipped: Vec<String> = report
        .skipped
        .iter()
        .map(|s| {
            format!(
                "{}: {}",
                step_label(s.test.as_deref(), &s.step_name),
                s.reason
            )
        })
        .collect();
    if !skipped.is_empty() {
        out.push_str(&format!("\n  {}:\n", "Not benchmarked".bold()));
        for line in skipped {
            out.push_str(&format!("    - {}\n", line));
        }
    }
    let errors: Vec<String> = report
        .errors
        .iter()
        .map(|e| {
            let step = e.step_name.as_deref().unwrap_or_default();
            let at = step_label(e.test.as_deref(), step);
            let at = if at.is_empty() {
                at
            } else {
                format!(" ({at})")
            };
            format!("{}{}: {}", e.file, at, e.message)
        })
        .collect();
    push_list(&mut out, "Errors", &errors);
    push_list(&mut out, "Teardown failures", &report.teardown_errors);
    if let Some(comparison) = &report.comparison {
        out.push_str(&comparison.render());
    }
    if report.interrupted {
        out.push_str(&format!(
            "\n  {}\n",
            "Interrupted: the numbers are for what was measured until then".yellow()
        ));
    }
    out.push('\n');
    out
}

const CSV_COLUMNS: [&str; 30] = [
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
    "file",
    "test",
    "latency_p90_ms",
    "latency_p999_ms",
    "failed_p50_ms",
    "failed_p99_ms",
    "wire_avg_bytes",
    "wire_max_bytes",
    "decoded_avg_bytes",
    "decoded_max_bytes",
    "passed",
];

/// Render results as CSV, one line per step.
pub fn render_csv<'a>(
    results: impl IntoIterator<Item = &'a BenchResult>,
) -> Result<String, String> {
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer
        .write_record(CSV_COLUMNS)
        .map_err(|e| e.to_string())?;
    for result in results {
        writer
            .write_record(csv_record(result))
            .map_err(|e| e.to_string())?;
    }
    let bytes = writer.into_inner().map_err(|e| e.to_string())?;
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

fn csv_record(result: &BenchResult) -> [String; 30] {
    let optional = |value: Option<u64>| value.map(|v| v.to_string()).unwrap_or_default();
    let failed = result.failed_latency.as_ref();
    let size = result.response_size.as_ref();
    [
        result.step_name.clone(),
        result.method.clone(),
        result.url.clone(),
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
        result.file.clone(),
        result.test.clone().unwrap_or_default(),
        result.latency.p90_ms.to_string(),
        optional(result.latency.p999_ms),
        optional(failed.map(|f| f.median_ms)),
        optional(failed.map(|f| f.p99_ms)),
        optional(size.map(|s| s.wire.avg_bytes)),
        optional(size.map(|s| s.wire.max_bytes)),
        optional(size.map(|s| s.decoded.avg_bytes)),
        optional(size.map(|s| s.decoded.max_bytes)),
        result.passed.to_string(),
    ]
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::bench::stats::{Recorder, Sample};
    use crate::model::BenchSettings;
    use std::time::Duration;

    pub fn plan(yaml: &str) -> Plan {
        Plan::new(&serde_yaml::from_str::<BenchSettings>(yaml).unwrap()).unwrap()
    }

    /// A result of requests with these latencies; `failed` of them more
    /// took 5 seconds and failed. It lasted a second.
    pub fn result(plan: &Plan, latencies: &[u64], failed: usize) -> BenchResult {
        let mut recorder = Recorder::new(Duration::from_secs(1), Duration::ZERO);
        for latency_ms in latencies {
            let sample = Sample {
                status: 200,
                latency_ms: *latency_ms,
                service_ms: *latency_ms,
                wire_bytes: 100,
                decoded_bytes: 2048,
                ..Sample::default()
            };
            recorder.record(Duration::ZERO, &sample);
        }
        for _ in 0..failed {
            let sample = Sample {
                error: Some("timed out".into()),
                latency_ms: 5000,
                ..Sample::default()
            };
            recorder.record(Duration::ZERO, &sample);
        }
        let subject = Subject {
            file: "a.tarn.yaml".into(),
            test: Some("shop".into()),
            step_name: "list, all".into(),
            method: "GET".into(),
            url: "http://localhost".into(),
        };
        let summary = recorder.finish(Duration::from_secs(1), plan.concurrency);
        BenchResult::new(subject, plan, summary, false)
    }

    #[test]
    fn a_failed_request_fails_the_step_unless_a_gate_allows_it() {
        // Regression for issue #55.
        let latencies = [10; 9];
        assert!(!result(&plan("{}"), &latencies, 1).passed);
        assert!(result(&plan("error_rate: '<= 10%'"), &latencies, 1).passed);
        assert!(!result(&plan("error_rate: '<= 5%'"), &latencies, 1).passed);
        // Another gate says nothing about failed requests.
        let other = result(&plan("p95: '< 1s'"), &latencies, 1);
        assert!(other.passed_gates && !other.passed);
        assert!(result(&plan("{}"), &latencies, 0).passed);
    }

    #[test]
    fn a_latency_gate_without_a_success_fails() {
        // Regression for issue #56.
        let all_failed = result(&plan("p95: '< 1s'\nerror_rate: '<= 100%'"), &[], 3);
        let gate = &all_failed.gates[1];
        assert_eq!((gate.name.as_str(), gate.passed), ("latency_p95_ms", false));
        assert_eq!(gate.actual, "no data");
        assert!(gate.message.contains("No request succeeded"));
        assert!(!all_failed.passed);
        assert_eq!(all_failed.failed_latency.unwrap().median_ms, 5000);
    }

    #[test]
    fn every_gate_is_checked_against_its_metric() {
        let limits = "rps: '>= 20'\nerror_rate: '<= 5%'\np50: '< 10ms'\np90: '< 10ms'\np95: '<= 10'\np99: '< 10ms'";
        let gates = result(&plan(limits), &[80; 9], 1).gates;
        let shown: Vec<_> = gates
            .iter()
            .map(|g| {
                (
                    g.name.as_str(),
                    g.passed,
                    g.expected.as_str(),
                    g.actual.as_str(),
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("throughput_rps", false, ">= 20.00", "10.00"),
                ("error_rate", false, "<= 5.00", "10.00"),
                ("latency_p50_ms", false, "< 10", "80"),
                ("latency_p90_ms", false, "< 10", "80"),
                ("latency_p95_ms", false, "<= 10", "80"),
                ("latency_p99_ms", false, "< 10", "80"),
            ]
        );
        let kept = "rps: '>= 10'\nerror_rate: '<= 0%'\np95: '<= 80ms'";
        assert!(result(&plan(kept), &[80; 10], 0).passed);
        let nothing_sent = result(&plan("error_rate: '<= 5%'"), &[], 0);
        assert_eq!(nothing_sent.gates[0].actual, "no data");
        assert!(!nothing_sent.passed);
    }

    #[test]
    fn a_single_result_keeps_its_place_at_the_top_of_the_json() {
        let report = SingleReport {
            result: result(&plan("{}"), &[10, 20, 30], 0),
            comparison: None,
        };
        let json: serde_json::Value = serde_json::from_str(&render_json(&report).unwrap()).unwrap();
        assert_eq!(json["total_requests"], 3);
        assert_eq!(json["latency"]["p95_ms"], 30);
        assert_eq!(json["status_codes"]["200"], 3);
        assert_eq!(json["response_size"]["decoded"]["avg_bytes"], 2048);
        assert_eq!(json["passed"], true);
        for absent in [
            "comparison",
            "warmup",
            "rate",
            "failed_latency",
            "teardown_errors",
        ] {
            assert!(json.get(absent).is_none(), "{absent}");
        }
    }

    #[test]
    fn the_human_output_shows_what_was_measured() {
        let mut one = result(&plan("p95: '< 1s'"), &[10; 9], 1);
        one.warmup = Some(WarmupResult {
            requests: 5,
            failed: 1,
            duration_ms: 1500,
        });
        one.rate = Some(RateResult {
            target_rps: 20.0,
            achieved_rps: 18.0,
            late: 2,
            dropped: 1,
        });
        one.teardown_errors = vec!["step 'delete': 500".into()];
        let shown = render_human(&one);
        for part in [
            "10 total, 9 ok, 1 failed (10.0%)",
            "5 requests in 1.50s, 1 failed (not measured)",
            "10.0 req/s",
            "18.0/s of 20.0/s, 2 started late, 1 dropped",
            "p90",
            "p50=5000ms",
            "service",
            "avg=2.0 KiB",
            "avg=100 B",
            "timed out",
            "latency_p95_ms expected < 1000 actual 10",
            "step 'delete': 500",
        ] {
            assert!(shown.contains(part), "{part} in:\n{shown}");
        }
        let none = render_human(&result(&plan("{}"), &[], 1));
        assert!(none.contains("no successful requests"), "{none}");
    }

    #[test]
    fn the_csv_has_a_line_per_result() {
        let one = result(&plan("{}"), &[10], 1);
        let csv = render_csv([&one, &one]).unwrap();
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("step_name,method,url,concurrency,requests,"));
        assert!(lines[1].starts_with("\"list, all\",GET,http://localhost,10,2,1,1,50.00,2.00,"));
        assert!(
            lines[1].ends_with(",true,a.tarn.yaml,shop,10,,5000,5000,100,100,2048,2048,false"),
            "{}",
            lines[1]
        );
    }

    fn error(exit_code: i32) -> BenchError {
        BenchError {
            file: "b.tarn.yaml".into(),
            test: Some("buy".into()),
            step_name: Some("pay".into()),
            message: "no body file".into(),
            exit_code,
        }
    }

    #[test]
    fn a_report_shows_and_judges_all_its_parts() {
        let mut report = BenchReport {
            steps: vec![
                result(&plan("p95: '< 1s'"), &[10], 0),
                result(&plan("p95: '< 5ms'"), &[10], 0),
                result(&plan("{}"), &[], 1),
            ],
            skipped: vec![SkippedStep {
                file: "a.tarn.yaml".into(),
                test: None,
                step_name: "wait".into(),
                reason: "it polls".into(),
            }],
            teardown_errors: vec!["a.tarn.yaml: step 'x': 500".into()],
            ..BenchReport::default()
        };
        report.judge();
        assert_eq!((report.passed, report.exit_code()), (false, 1));
        report.errors.push(error(2));
        report.interrupted = true;
        assert_eq!(report.exit_code(), 2);
        let shown = render_report(&report);
        for part in [
            "shop › list, all",
            "PASS",
            "FAIL",
            "expected < 5 actual 10",
            "wait: it polls",
            "b.tarn.yaml (buy › pay): no body file",
            "step 'x': 500",
            "Interrupted",
        ] {
            assert!(shown.contains(part), "{part} in:\n{shown}");
        }

        report.steps.truncate(1);
        report.errors.clear();
        report.interrupted = false;
        report.judge();
        assert_eq!((report.passed, report.exit_code()), (true, 0));
    }

    #[test]
    fn a_scenario_report_has_its_runs_and_a_total() {
        let one = result(&plan("{}"), &[10], 0);
        let report = BenchReport {
            steps: vec![one.clone()],
            total: Some(one),
            scenarios: vec![ScenarioResult {
                file: "a.tarn.yaml".into(),
                name: "shop".into(),
                weight: 70,
                runs: 4,
                completed: 3,
                failed: 1,
                latency: LatencyStats {
                    median_ms: 321,
                    ..LatencyStats::default()
                },
                cleanup_errors: vec!["step 'delete': 404".into()],
            }],
            ..BenchReport::default()
        };
        let shown = render_report(&report);
        for part in [
            "Scenario",
            "321ms",
            "total",
            "Clean-up failures of shop",
            "'delete': 404",
        ] {
            assert!(shown.contains(part), "{part} in:\n{shown}");
        }
    }

    #[test]
    fn sizes_and_durations_are_readable() {
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MiB");
        assert_eq!(format_duration(999), "999ms");
        assert_eq!(format_duration(1500), "1.50s");
    }
}
