//! Comparing a benchmark with an earlier one, saved with
//! `--export json=PATH`.

use super::report::{step_label, verdict, BenchResult};
use super::stats::{round2, LatencyStats};
use crate::error::TarnError;
use colored::Colorize;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// An error rate has to grow by more than this many percentage points to
/// be a regression.
const ERROR_RATE_FLOOR: f64 = 1.0;

/// The results of an earlier benchmark.
#[derive(Debug, Clone, PartialEq)]
pub struct Baseline {
    path: String,
    steps: Vec<BaselineStep>,
}

/// What a comparison needs of a step's results.
#[derive(Debug, Clone, PartialEq, Deserialize)]
struct BaselineStep {
    /// Missing in results of Tarn 0.15 and older.
    file: Option<String>,
    test: Option<String>,
    step_name: String,
    concurrency: u64,
    successful: u64,
    error_rate: f64,
    throughput_rps: f64,
    latency: BaselineLatency,
    #[serde(default)]
    server_timings: BTreeMap<String, BaselineLatency>,
    rate: Option<BaselineRate>,
    #[serde(default)]
    stages: Vec<BaselineRate>,
    #[serde(default)]
    runs: Vec<serde::de::IgnoredAny>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct BaselineLatency {
    median_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct BaselineRate {
    target_rps: f64,
}

/// What counts as a regression.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tolerance {
    /// Percent a metric may get worse. Without it nothing fails.
    pub limit_percent: Option<f64>,
    /// Milliseconds a latency must grow by to count at all.
    pub floor_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Comparison {
    pub baseline: String,
    pub limit_percent: Option<f64>,
    pub steps: Vec<StepComparison>,
    /// Steps of this run the baseline does not have.
    pub missing_in_baseline: Vec<String>,
    /// Steps of the baseline this run did not benchmark.
    pub missing_in_run: Vec<String>,
    pub passed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StepComparison {
    pub file: String,
    pub test: Option<String>,
    pub step_name: String,
    pub metrics: Vec<MetricChange>,
    /// Why the two runs may not be comparable.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MetricChange {
    pub name: String,
    pub before: f64,
    pub after: f64,
    /// `None` when there is no change in percent from 0.
    pub change_percent: Option<f64>,
    pub regressed: bool,
}

/// `20%` or `20`.
pub fn parse_limit(spec: &str) -> Result<f64, String> {
    let number = spec.trim().trim_end_matches('%').trim();
    match number.parse::<f64>() {
        Ok(limit) if limit.is_finite() && limit >= 0.0 => Ok(limit),
        _ => Err(format!("invalid limit '{spec}': use a percentage (20%)")),
    }
}

impl Baseline {
    pub fn load(path: &Path) -> Result<Self, TarnError> {
        let fail = |problem: String| {
            TarnError::Config(format!(
                "baseline {}: {problem}. Save one with `tarn bench ... --export json=PATH`",
                path.display()
            ))
        };
        let text = std::fs::read_to_string(path).map_err(|e| fail(e.to_string()))?;
        let value: Value = serde_json::from_str(&text).map_err(|e| fail(e.to_string()))?;
        let steps = match value.get("steps") {
            Some(steps) => serde_json::from_value(steps.clone()),
            None => serde_json::from_value(value).map(|step| vec![step]),
        }
        .map_err(|e| fail(format!("not a result of tarn bench ({e})")))?;
        Ok(Self {
            path: path.display().to_string(),
            steps,
        })
    }

    /// Compare `results` with the baseline, step by step. `partial` says
    /// that the run was not meant to cover all the baseline has.
    pub fn compare(
        &self,
        results: &[BenchResult],
        tolerance: Tolerance,
        partial: bool,
    ) -> Comparison {
        let mut used = vec![false; self.steps.len()];
        let mut steps = Vec::new();
        let mut missing_in_baseline = Vec::new();
        let mut seen: HashMap<(&str, Option<&str>, &str), usize> = HashMap::new();
        for result in results {
            let key = (
                result.file.as_str(),
                result.test.as_deref(),
                result.step_name.as_str(),
            );
            // Steps of one test may share a name: the first goes with the
            // first, the second with the second.
            let nth = seen.entry(key).or_insert(0);
            let found = self
                .steps
                .iter()
                .enumerate()
                .filter(|(_, step)| step.matches(result))
                .nth(*nth);
            *nth += 1;
            match found {
                Some((index, before)) => {
                    used[index] = true;
                    steps.push(before.compare(result, tolerance));
                }
                None => missing_in_baseline.push(full_label(
                    &result.file,
                    result.test.as_deref(),
                    &result.step_name,
                )),
            }
        }
        let missing_in_run = self
            .steps
            .iter()
            .zip(used)
            .filter(|(_, used)| !used && !partial)
            .map(|(step, _)| {
                full_label(
                    step.file.as_deref().unwrap_or_default(),
                    step.test.as_deref(),
                    &step.step_name,
                )
            })
            .collect();
        let regressed = |step: &StepComparison| step.metrics.iter().any(|m| m.regressed);
        Comparison {
            baseline: self.path.clone(),
            limit_percent: tolerance.limit_percent,
            passed: !steps.iter().any(regressed),
            steps,
            missing_in_baseline,
            missing_in_run,
        }
    }
}

fn full_label(file: &str, test: Option<&str>, step: &str) -> String {
    let label = step_label(test, step);
    if file.is_empty() {
        label
    } else {
        format!("{file}: {label}")
    }
}

impl BaselineStep {
    fn rate_targets(&self) -> Vec<f64> {
        let rates = self.rate.iter().chain(&self.stages);
        rates.map(|rate| rate.target_rps).collect()
    }

    fn matches(&self, result: &BenchResult) -> bool {
        let same_place = match &self.file {
            Some(file) => *file == result.file && self.test == result.test,
            None => true,
        };
        same_place && self.step_name == result.step_name
    }

    fn compare(&self, after: &BenchResult, tolerance: Tolerance) -> StepComparison {
        let mut metrics = Vec::new();
        // Without a successful request there is no latency to compare.
        if self.successful > 0 && after.successful > 0 {
            metrics.extend(self.latency.compare("latency", &after.latency, tolerance));
        }
        let fixed_rate = [&self.rate_targets(), &targets(after)]
            .iter()
            .any(|targets| !targets.is_empty());
        // The time each worker spends per request, to which the floor for
        // latencies applies too: 1000 or 2000 requests per second are a
        // fraction of a millisecond apart.
        let request_ms = |rps: f64, concurrency: u64| concurrency as f64 / rps * 1000.0;
        metrics.push(change(
            "throughput_rps",
            self.throughput_rps,
            after.throughput_rps,
            |limit| {
                let slower = request_ms(after.throughput_rps, after.concurrency)
                    - request_ms(self.throughput_rps, self.concurrency);
                // Half the throughput is 50% worse.
                !fixed_rate
                    && self.throughput_rps > 0.0
                    && slower > tolerance.floor_ms
                    && -grew(self.throughput_rps, after.throughput_rps) > limit
            },
            tolerance,
        ));
        metrics.push(change(
            "error_rate",
            self.error_rate,
            after.error_rate,
            |limit| {
                after.error_rate - self.error_rate > ERROR_RATE_FLOOR
                    && grew(self.error_rate, after.error_rate) > limit
            },
            tolerance,
        ));

        // Metrics that only one of the runs has cannot be compared.
        for (name, before) in &self.server_timings {
            if let Some(after) = after.server_timings.get(name) {
                let name = format!("server_timing_{name}");
                metrics.extend(before.compare(&name, &after.stats, tolerance));
            }
        }

        let mut notes = Vec::new();
        if self.concurrency != after.concurrency {
            notes.push(format!(
                "concurrency was {}, now {}",
                self.concurrency, after.concurrency
            ));
        }
        let (before_rates, after_rates) = (self.rate_targets(), targets(after));
        if before_rates != after_rates {
            let show = |rates: &[f64]| match rates {
                [] => "none".to_string(),
                rates => {
                    let rates: Vec<_> = rates.iter().map(|rate| format!("{rate}/s")).collect();
                    rates.join(", ")
                }
            };
            notes.push(format!(
                "fixed rate was {}, now {}",
                show(&before_rates),
                show(&after_rates)
            ));
        }
        if self.runs.is_empty() && !after.runs.is_empty() {
            notes.push("the baseline is a single run; save one with --repeat too".into());
        }
        StepComparison {
            file: after.file.clone(),
            test: after.test.clone(),
            step_name: after.step_name.clone(),
            metrics,
            notes,
        }
    }
}

/// The fixed rates of a run: its own, or one per stage.
fn targets(result: &BenchResult) -> Vec<f64> {
    let stages = result.stages.iter().map(|stage| &stage.rate);
    let rates = result.rate.iter().chain(stages);
    rates.map(|rate| rate.target_rps).collect()
}

impl BaselineLatency {
    fn compare(
        &self,
        name: &str,
        after: &LatencyStats,
        tolerance: Tolerance,
    ) -> impl Iterator<Item = MetricChange> {
        [
            ("p50", self.median_ms, after.median_ms),
            ("p95", self.p95_ms, after.p95_ms),
            ("p99", self.p99_ms, after.p99_ms),
        ]
        .map(|(percentile, before, after)| {
            let is_worse =
                |limit| after - before > tolerance.floor_ms && grew(before, after) > limit;
            let name = format!("{name}_{percentile}_ms");
            MetricChange {
                // To the microsecond, as the latencies are measured.
                before,
                after,
                ..change(&name, before, after, is_worse, tolerance)
            }
        })
        .into_iter()
    }
}

/// How much `after` is above `before`, in percent.
fn grew(before: f64, after: f64) -> f64 {
    if before == 0.0 {
        if after > 0.0 {
            f64::INFINITY
        } else {
            0.0
        }
    } else {
        (after - before) / before * 100.0
    }
}

fn change(
    name: &str,
    before: f64,
    after: f64,
    is_worse: impl Fn(f64) -> bool,
    tolerance: Tolerance,
) -> MetricChange {
    let grown = grew(before, after);
    MetricChange {
        name: name.to_string(),
        before: round2(before),
        after: round2(after),
        change_percent: grown.is_finite().then(|| round2(grown)),
        regressed: tolerance.limit_percent.is_some_and(is_worse),
    }
}

impl Comparison {
    pub fn render(&self) -> String {
        let mut out = format!("\n  {} {}\n", "Compared with".bold(), self.baseline);
        for step in &self.steps {
            out.push_str(&format!(
                "    {}\n",
                step_label(step.test.as_deref(), &step.step_name)
            ));
            let names = step.metrics.iter().map(|metric| metric.name.len());
            let width = names.max().unwrap_or(0);
            for metric in &step.metrics {
                let change = match metric.change_percent {
                    Some(percent) => format!("{percent:+.1}%"),
                    None => "n/a".into(),
                };
                let verdict = match (metric.regressed, self.limit_percent) {
                    (true, _) => format!("  {}", verdict(false)),
                    _ => String::new(),
                };
                out.push_str(&format!(
                    "      {:<width$} {:>10} → {:<10} {:>8}{}\n",
                    metric.name, metric.before, metric.after, change, verdict
                ));
            }
            for note in &step.notes {
                out.push_str(&format!("      {}\n", format!("note: {note}").yellow()));
            }
        }
        for (title, labels) in [
            ("Not in the baseline", &self.missing_in_baseline),
            ("Only in the baseline", &self.missing_in_run),
        ] {
            if !labels.is_empty() {
                out.push_str(&format!("    {}:\n", title.bold()));
                for label in labels {
                    out.push_str(&format!("      - {label}\n"));
                }
            }
        }
        if let Some(limit) = self.limit_percent {
            out.push_str(&format!(
                "    [{}] no metric worse by more than {limit}%\n",
                verdict(self.passed)
            ));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::report::tests::{plan, result};
    use crate::bench::report::{render_json, BenchReport, SingleReport};

    const LIMIT_20: Tolerance = Tolerance {
        limit_percent: Some(20.0),
        floor_ms: 10.0,
    };

    fn saved(json: &str) -> Baseline {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("before.json");
        std::fs::write(&path, json).unwrap();
        Baseline::load(&path).unwrap()
    }

    fn baseline(result: BenchResult) -> Baseline {
        let report = SingleReport {
            result,
            comparison: None,
        };
        saved(&render_json(&report).unwrap())
    }

    /// The metrics that got too much worse from `before` to `after`.
    fn regressions(before: BenchResult, after: BenchResult) -> Vec<String> {
        let comparison = baseline(before).compare(&[after], LIMIT_20, true);
        let regressed: Vec<_> = comparison.steps[0]
            .metrics
            .iter()
            .filter(|m| m.regressed)
            .map(|m| m.name.clone())
            .collect();
        assert_eq!(comparison.passed, regressed.is_empty());
        regressed
    }

    #[test]
    fn a_latency_regresses_past_both_the_limit_and_the_floor() {
        let load = plan("{}");
        let of = |ms| result(&load, &[ms; 10], 0);
        let all = ["latency_p50_ms", "latency_p95_ms", "latency_p99_ms"];
        assert_eq!(regressions(of(100), of(121)), all);
        assert!(regressions(of(100), of(120)).is_empty(), "exactly 20%");
        assert!(regressions(of(5), of(15)).is_empty(), "only 10 ms more");
        assert_eq!(regressions(of(5), of(16)), all);
        assert!(regressions(of(100), of(10)).is_empty(), "faster");
        assert_eq!(regressions(of(0), of(11)), all, "from zero");
    }

    #[test]
    fn an_error_rate_regresses_by_more_than_a_point() {
        let load = plan("{}");
        let of = |failed| result(&load, &vec![10; 1000 - failed], failed);
        assert_eq!(regressions(of(0), of(11)), ["error_rate"]);
        assert!(regressions(of(0), of(10)).is_empty(), "one point");
        assert!(regressions(of(100), of(115)).is_empty(), "15% more");
        assert!(regressions(of(50), of(0)).is_empty(), "better");
    }

    #[test]
    fn throughput_regresses_when_requests_take_longer() {
        let load = plan("concurrency: 1");
        let of = |requests: usize| result(&load, &vec![10; requests], 0);
        assert_eq!(regressions(of(50), of(20)), ["throughput_rps"]);
        assert!(regressions(of(50), of(45)).is_empty(), "10% less");
        assert!(
            regressions(of(1000), of(500)).is_empty(),
            "a millisecond per request"
        );
        // At a fixed rate the throughput is what was asked for.
        let mut slow = result(&load, &[10; 20], 0);
        slow.rate = Some(crate::bench::stats::RateResult {
            target_rps: 20.0,
            achieved_rps: 20.0,
            late: 0,
            dropped: 0,
        });
        assert!(regressions(of(50), slow).is_empty());
    }

    #[test]
    fn without_a_limit_changes_are_only_shown() {
        let load = plan("{}");
        let tolerance = Tolerance {
            limit_percent: None,
            floor_ms: 10.0,
        };
        let before = baseline(result(&load, &[100], 0));
        let comparison = before.compare(&[result(&load, &[250], 0)], tolerance, true);
        assert!(comparison.passed);
        let p95 = &comparison.steps[0].metrics[1];
        assert_eq!((p95.before, p95.after), (100.0, 250.0));
        assert_eq!(p95.change_percent, Some(150.0));
        assert!(comparison.render().contains("+150.0%"));
    }

    #[test]
    fn latencies_are_not_compared_when_nothing_succeeded() {
        let load = plan("{}");
        let before = baseline(result(&load, &[100; 10], 0));
        let comparison = before.compare(&[result(&load, &[], 10)], LIMIT_20, true);
        let names: Vec<_> = comparison.steps[0]
            .metrics
            .iter()
            .map(|m| m.name.as_str())
            .collect();
        assert_eq!(names, ["throughput_rps", "error_rate"]);
        assert!(!comparison.passed, "the error rate went to 100%");
        assert!(comparison.render().contains("n/a"));
    }

    #[test]
    fn steps_missing_on_either_side_are_listed() {
        let load = plan("{}");
        let named = |name: &str, ms: u64| {
            let mut result = result(&load, &[ms], 0);
            result.step_name = name.into();
            result
        };
        let report = BenchReport {
            steps: vec![named("a", 10), named("a", 500), named("gone", 10)],
            ..BenchReport::default()
        };
        let before = saved(&render_json(&report).unwrap());
        let after = [named("a", 10), named("a", 500), named("new", 10)];
        let comparison = before.compare(&after, LIMIT_20, false);
        assert!(comparison.passed, "steps of the same name go in order");
        assert_eq!(comparison.steps.len(), 2);
        assert_eq!(comparison.missing_in_baseline, ["a.tarn.yaml: shop › new"]);
        assert_eq!(comparison.missing_in_run, ["a.tarn.yaml: shop › gone"]);
        let shown = comparison.render();
        assert!(shown.contains("Not in the baseline"), "{shown}");
        assert!(shown.contains("Only in the baseline"), "{shown}");
        assert!(before
            .compare(&after, LIMIT_20, true)
            .missing_in_run
            .is_empty());
    }

    #[test]
    fn results_of_older_versions_match_by_step_name() {
        let old = r#"{"step_name": "list, all", "concurrency": 5, "successful": 1,
            "error_rate": 0.0, "throughput_rps": 1.0,
            "latency": {"median_ms": 10, "p95_ms": 10, "p99_ms": 10}}"#;
        let load = plan("rate: 20/s");
        let mut after = result(&load, &[10], 0);
        after.rate = Some(crate::bench::stats::RateResult {
            target_rps: 20.0,
            achieved_rps: 20.0,
            late: 0,
            dropped: 0,
        });
        let comparison = saved(old).compare(&[after], LIMIT_20, true);
        assert_eq!(
            comparison.steps[0].notes,
            ["concurrency was 5, now 10", "fixed rate was none, now 20/s"]
        );
        assert!(comparison.render().contains("note: concurrency"));
    }

    #[test]
    fn a_file_that_is_no_result_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.json");
        let load = || Baseline::load(&path).unwrap_err().to_string();
        assert!(load().contains("--export json=PATH"));
        for content in ["{", "{}", "{\"steps\": [{}]}"] {
            std::fs::write(&path, content).unwrap();
            assert!(load().contains("b.json"), "{content}");
        }
    }

    #[test]
    fn a_limit_is_a_percentage() {
        assert_eq!(parse_limit("20%"), Ok(20.0));
        assert_eq!(parse_limit(" 7.5 "), Ok(7.5));
        for bad in ["", "-1%", "fast", "inf"] {
            assert!(parse_limit(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn changes_below_a_millisecond_are_seen() {
        let load = plan("{}");
        let with_p95 = |ms: f64| {
            let mut result = result(&load, &[1; 10], 0);
            result.latency.p95_ms = ms;
            result
        };
        let before = baseline(with_p95(0.105));
        let of = |floor_ms| {
            let tolerance = Tolerance {
                floor_ms,
                ..LIMIT_20
            };
            before.compare(&[with_p95(0.152)], tolerance, true)
        };
        assert!(of(1.0).passed);
        let strict = of(0.01);
        assert!(!strict.passed);
        let p95 = &strict.steps[0].metrics[1];
        assert_eq!((p95.before, p95.after), (0.105, 0.152));
        assert_eq!(p95.change_percent, Some(44.76));
    }

    #[test]
    fn metrics_of_the_server_that_both_runs_have_are_compared() {
        use crate::bench::stats::ServerTiming;
        let load = plan("{}");
        let with = |metrics: &[(&str, f64)]| {
            let mut result = result(&load, &[100; 10], 0);
            for (name, ms) in metrics {
                let timing = ServerTiming {
                    responses: 10,
                    stats: LatencyStats {
                        median_ms: *ms,
                        ..LatencyStats::default()
                    },
                };
                result.server_timings.insert(name.to_string(), timing);
            }
            result
        };
        let before = with(&[("db", 20.0), ("old", 1.0)]);
        let after = with(&[("db", 90.0), ("new", 500.0)]);
        assert_eq!(regressions(before, after), ["server_timing_db_p50_ms"]);
    }

    #[test]
    fn runs_that_were_loaded_differently_are_noted() {
        use crate::bench::report::StageResult;
        use crate::bench::stats::{RateResult, RunStats};
        let load = plan("{}");
        let stage = |target_rps| StageResult {
            rate: RateResult {
                target_rps,
                achieved_rps: target_rps,
                late: 0,
                dropped: 0,
            },
            duration_ms: 1000,
            total_requests: 1,
            failed: 0,
            error_rate: 0.0,
            throughput_rps: 1.0,
            latency: LatencyStats::default(),
            gates: Vec::new(),
            passed: true,
        };
        let mut before = result(&load, &[10; 50], 0);
        before.stages = vec![stage(5.0), stage(50.0)];
        let mut after = result(&load, &[10; 2], 0);
        after.runs = vec![RunStats {
            total_requests: 1,
            failed: 0,
            throughput_rps: 1.0,
            p50_ms: None,
            p95_ms: None,
            p99_ms: None,
        }];
        let comparison = baseline(before.clone()).compare(&[after.clone()], LIMIT_20, true);
        let notes = &comparison.steps[0].notes;
        assert_eq!(notes[0], "fixed rate was 5/s, 50/s, now none");
        assert!(notes[1].contains("single run"), "{notes:?}");
        assert!(
            comparison.passed,
            "the throughput was asked for, not reached"
        );

        before.runs.clone_from(&after.runs);
        after.stages.clone_from(&before.stages);
        let comparison = baseline(before).compare(&[after], LIMIT_20, true);
        assert!(comparison.steps[0].notes.is_empty());
    }
}
