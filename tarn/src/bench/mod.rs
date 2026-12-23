//! `tarn bench`: the steps of test files as load.
//!
//! - [`settings`]: how much load, and the limits it must keep
//! - [`data`]: rows for `{{ data.COLUMN }}`
//! - [`engine`]: sends the load
//! - [`stats`]: gathers the numbers
//! - [`server_timing`]: what the server says about its time
//! - [`report`]: results and how they are shown
//! - [`html`]: the results as a page
//! - [`raw`]: a line per request
//! - [`baseline`]: comparison with an earlier run
//!
//! This module picks what is benchmarked and runs the file's `setup:` and
//! `teardown:` around it.

pub mod baseline;
pub mod data;
pub mod engine;
pub mod html;
pub mod raw;
pub mod report;
mod server_timing;
pub mod settings;
pub mod stats;

use crate::assert::types::StepResult;
use crate::config::find_project_root;
use crate::error::TarnError;
use crate::model::{BenchSettings, Step, TestFile};
use crate::parser;
use crate::path_util::to_forward_slash;
use crate::project::{absolute_path, PreparedFile, Project};
use crate::runner::{self, LifecyclePhase, LifecycleState, RunOptions, Selection};
use crate::selector;
use engine::{Ending, Flow, Observer, Outcome, RunError, Scope};
use indexmap::IndexMap;
use raw::RawExport;
use report::{BenchError, BenchReport, BenchResult, ScenarioResult, SkippedStep, Subject};
use settings::{Metric, Plan};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

/// Name of the results of all requests of a scenario or mix.
const TOTAL: &str = "(total)";

/// How to benchmark, whatever is benchmarked.
pub struct BenchOptions<'a> {
    /// Settings from the command line; they win over those of the files.
    pub settings: BenchSettings,
    /// Length of the intervals of the time series.
    pub interval: Duration,
    /// Show the state of the run on stderr.
    pub progress: bool,
    pub raw: Option<&'a RawExport>,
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

/// Named tests to run as scenarios, each with its share of the runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mix {
    /// As `defaults.bench.mix` of the file says.
    FromFile,
    Of(IndexMap<String, u64>),
}

impl FromStr for Mix {
    type Err = String;

    /// `search=70,details=30`, or nothing for the mix of the file.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.trim().is_empty() {
            return Ok(Mix::FromFile);
        }
        let mut weights = IndexMap::new();
        for part in s.split(',') {
            let parsed = part.rsplit_once('=').and_then(|(test, weight)| {
                let weight = weight.trim().parse::<u64>().ok().filter(|w| *w > 0)?;
                Some((test.trim(), weight)).filter(|(test, _)| !test.is_empty())
            });
            let Some((test, weight)) = parsed else {
                return Err(format!(
                    "'{part}' is not TEST=WEIGHT with a weight of at least 1"
                ));
            };
            if weights.insert(test.to_string(), weight).is_some() {
                return Err(format!("'{test}' is given twice"));
            }
        }
        Ok(Mix::Of(weights))
    }
}

/// A test file ready to be benchmarked.
pub struct BenchFile {
    path: String,
    /// The path relative to the project, with `/`: the same on every
    /// machine, so results can be compared. As given outside a project.
    label: String,
    base_dir: PathBuf,
    prepared: PreparedFile,
}

impl BenchFile {
    /// Load the file at `path` with the project it belongs to.
    pub fn load(
        path: &str,
        env_name: Option<&str>,
        cli_vars: &[(String, String)],
        run_opts: &RunOptions,
    ) -> Result<Self, TarnError> {
        let file_path = Path::new(path);
        let base_dir = file_path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let mut test_file = parser::parse_file(file_path)?;
        let project = Project::discover(&base_dir)?;
        project.apply_defaults(&mut test_file);
        let env = project.resolve_env(&test_file.env, env_name, cli_vars)?;
        let opts = RunOptions {
            allow_exec: run_opts.allow_exec || project.config.allow_exec,
            ..project.run_options(run_opts)
        };
        let absolute = absolute_path(file_path);
        let relative = find_project_root(&base_dir)
            .and_then(|root| absolute.strip_prefix(absolute_path(&root)).ok())
            .unwrap_or(file_path);
        Ok(Self {
            path: path.to_string(),
            label: to_forward_slash(relative),
            base_dir,
            prepared: PreparedFile {
                test_file,
                env,
                opts,
            },
        })
    }

    fn test_file(&self) -> &TestFile {
        &self.prepared.test_file
    }

    fn interrupted(&self) -> bool {
        self.prepared.opts.interrupt.is_requested()
    }

    /// The settings of `step` under those of the command line, or of the
    /// file when there is no step.
    fn settings(&self, cli: &BenchSettings, step: Option<&Step>) -> BenchSettings {
        let layer = |settings: BenchSettings, base: Option<&BenchSettings>| match base {
            Some(base) => settings.over(base),
            None => settings,
        };
        let settings = layer(cli.clone(), step.and_then(|step| step.bench.as_ref()));
        let defaults = self.test_file().defaults.as_ref();
        layer(settings, defaults.and_then(|d| d.bench.as_ref()))
    }

    fn plan(&self, cli: &BenchSettings, step: Option<&Step>) -> Result<Plan, TarnError> {
        Plan::new(&self.settings(cli, step))
            .map_err(|problem| TarnError::Config(format!("bench settings: {problem}")))
    }

    /// Run `body` between the file's `setup:` and `teardown:`. Returns
    /// what it returns, and the failures of the teardown.
    fn with_setup<T>(
        &self,
        body: impl FnOnce(Scope<'_>) -> Result<T, TarnError>,
    ) -> Result<(T, Vec<String>), TarnError> {
        let PreparedFile {
            test_file,
            env,
            opts,
        } = &self.prepared;
        let mut state = LifecycleState::default();
        let phase = |phase, state: &mut LifecycleState| {
            runner::run_lifecycle_steps(phase, test_file, &self.path, env, opts, state)
        };
        let setup = failed_step_messages(&phase(LifecyclePhase::Setup, &mut state)?);
        let outcome = if setup.is_empty() {
            body(Scope {
                test_file,
                label: &self.label,
                base_dir: &self.base_dir,
                env,
                run_opts: opts,
                state: &state,
            })
        } else {
            Err(TarnError::Config(format!(
                "tarn bench: setup failed, nothing was benchmarked. {}",
                setup.join("; ")
            )))
        };
        let teardown = phase(LifecyclePhase::Teardown, &mut state);
        let outcome = outcome?;
        let teardown_errors = match teardown {
            Ok(steps) => failed_step_messages(&steps),
            Err(e) => vec![e.to_string()],
        };
        Ok((outcome, teardown_errors))
    }
}

fn failed_step_messages(results: &[StepResult]) -> Vec<String> {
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

/// Benchmark one step of `file`.
///
/// The file's `setup:` runs once first, so the step can use captures
/// such as an auth token; `teardown:` runs once afterwards with the same
/// captures. Every response is checked against the step's full `assert:`
/// block, the same way `tarn run` checks it. A step without a `status`
/// assertion counts 4xx and 5xx responses as failures.
pub fn run_step(
    file: &BenchFile,
    target: &BenchTarget,
    options: &BenchOptions<'_>,
) -> Result<BenchResult, TarnError> {
    let (test, step) = resolve_step(file.test_file(), target)?;
    let plan = file.plan(&options.settings, Some(step))?;
    if let Some(problem) = engine::unsupported(step) {
        return Err(TarnError::Config(problem));
    }
    let (mut result, teardown_errors) =
        file.with_setup(|scope| Ok(bench_step(scope, test, step, &plan, options)?))?;
    result.teardown_errors.extend(teardown_errors);
    Ok(result)
}

fn bench_step(
    scope: Scope<'_>,
    test: Option<&str>,
    step: &Step,
    plan: &Plan,
    options: &BenchOptions<'_>,
) -> Result<BenchResult, RunError> {
    let flow = Flow {
        test,
        steps: vec![step],
        limits: vec![plan.thresholds.clone()],
        scenario: false,
        cleanup: Vec::new(),
        weight: 1,
    };
    let outcome = engine::run(scope, &[flow], plan, observer(options))?;
    let flow = &outcome.flows[0];
    let url = flow.steps[0].url.clone();
    let cleanup_errors = flow.cleanup_errors.clone();
    let subject = Subject {
        file: scope.label.to_string(),
        test: test.map(str::to_string),
        step_name: step.name.clone(),
        method: step.request().method.clone(),
        url,
    };
    let mut result = BenchResult::new(subject, plan, outcome.total, &outcome.ending);
    result.warmup = outcome.warmup;
    result.rate = outcome.rate;
    result.teardown_errors = cleanup_errors;
    Ok(result)
}

fn observer<'a>(options: &BenchOptions<'a>) -> Observer<'a> {
    Observer {
        interval: options.interval,
        progress: options.progress,
        raw: options.raw,
    }
}

/// Benchmark every step of `files` that `selection` keeps, one after
/// another. A file or step that cannot be benchmarked is reported and
/// does not stop the others.
pub fn run_all(
    files: impl IntoIterator<Item = (String, Result<BenchFile, TarnError>)>,
    selection: Selection<'_>,
    options: &BenchOptions<'_>,
) -> BenchReport {
    let mut report = BenchReport::default();
    for (path, file) in files {
        if report.interrupted {
            break;
        }
        let error = |error: &TarnError, label: &str| BenchError {
            file: label.to_string(),
            test: None,
            step_name: None,
            message: error.to_string(),
            exit_code: error.exit_code(),
        };
        match file {
            Err(e) => report.errors.push(error(&e, &path)),
            Ok(file) => {
                if let Err(e) = bench_file(&file, selection, options, &mut report) {
                    report.errors.push(error(&e, &file.label));
                }
                report.interrupted |= file.interrupted();
            }
        }
    }
    report.judge();
    report
}

/// One selected step, with the reason it is not benchmarked, if any.
struct Candidate<'a> {
    test: Option<&'a str>,
    step: &'a Step,
    skip: Option<String>,
}

fn candidates<'a>(file: &'a BenchFile, selection: Selection<'_>) -> Vec<Candidate<'a>> {
    let test_file = file.test_file();
    let Selection { tags, selectors } = selection;
    let mut found = Vec::new();
    let mut collect = |test: Option<&'a str>,
                       steps: &'a [Step],
                       key: selector::TestKey<'_>,
                       test_tags: &[String],
                       skip: Option<String>| {
        let all_tags = [test_file.tags.as_slice(), test_tags].concat();
        if !runner::matches_tags(&all_tags, tags) {
            return;
        }
        for (index, step) in steps.iter().enumerate() {
            if selector::any_matches_step(selectors, &file.path, key, index, &step.name) {
                found.push(Candidate {
                    test,
                    step,
                    skip: skip.clone().or_else(|| engine::unsupported(step)),
                });
            }
        }
    };
    collect(
        None,
        &test_file.steps,
        test_file.name.as_str().into(),
        &[],
        None,
    );
    for (name, group) in &test_file.tests {
        collect(
            Some(name),
            &group.steps,
            (name.as_str(), group).into(),
            &group.tags,
            runner::mark_skip_reason(test_file, group),
        );
    }
    found
}

fn bench_file(
    file: &BenchFile,
    selection: Selection<'_>,
    options: &BenchOptions<'_>,
    report: &mut BenchReport,
) -> Result<(), TarnError> {
    let candidates = candidates(file, selection);
    let mut ready = Vec::new();
    for candidate in candidates {
        match &candidate.skip {
            Some(reason) => report
                .skipped
                .push(skipped(file, &candidate, reason.clone())),
            None => ready.push((
                file.plan(&options.settings, Some(candidate.step))?,
                candidate,
            )),
        }
    }
    // Nothing to measure: the setup would create data for no reason.
    if ready.is_empty() {
        return Ok(());
    }
    let ((), teardown_errors) = file.with_setup(|scope| {
        for (plan, candidate) in &ready {
            if file.interrupted() {
                break;
            }
            let condition = runner::evaluate_step_condition(candidate.step, || scope.context());
            if let Some(result) = condition {
                let reason = result
                    .assertion_results
                    .first()
                    .map(|a| a.message.clone())
                    .unwrap_or_else(|| "its condition does not hold".into());
                report.skipped.push(skipped(file, candidate, reason));
                continue;
            }
            match bench_step(scope, candidate.test, candidate.step, plan, options) {
                Ok(mut result) => {
                    let errors = std::mem::take(&mut result.teardown_errors);
                    let label = |e| format!("{}: {e}", file.label);
                    report.teardown_errors.extend(errors.iter().map(label));
                    report.steps.push(result);
                }
                Err(RunError::NeedsCaptures { captures, .. }) => {
                    let reason = format!(
                        "needs {} from an earlier step; benchmark the test with --scenario",
                        captures.join(", ")
                    );
                    report.skipped.push(skipped(file, candidate, reason));
                }
                Err(RunError::Failed(error)) => report.errors.push(BenchError {
                    file: file.label.clone(),
                    test: candidate.test.map(str::to_string),
                    step_name: Some(candidate.step.name.clone()),
                    exit_code: error.exit_code(),
                    message: error.to_string(),
                }),
            }
        }
        Ok(())
    })?;
    report.teardown_errors.extend(
        teardown_errors
            .iter()
            .map(|e| format!("{}: {e}", file.label)),
    );
    Ok(())
}

fn skipped(file: &BenchFile, candidate: &Candidate<'_>, reason: String) -> SkippedStep {
    SkippedStep {
        file: file.label.clone(),
        test: candidate.test.map(str::to_string),
        step_name: candidate.step.name.clone(),
        reason,
    }
}

/// Benchmark whole tests of `file`: each virtual user runs the steps of a
/// test in order, with its own captures and cookies, and picks the test
/// of each run by the weights of `mix`.
pub fn run_mix(
    file: &BenchFile,
    mix: &Mix,
    options: &BenchOptions<'_>,
) -> Result<BenchReport, TarnError> {
    let test_file = file.test_file();
    let of_file = file.settings(&options.settings, None).mix;
    let weights = match mix {
        Mix::Of(weights) => weights.clone(),
        Mix::FromFile => of_file.ok_or_else(|| {
            TarnError::Config(
                "--mix without weights needs `defaults: { bench: { mix: ... } }` in the file; or give them: --mix=search=70,details=30"
                    .into(),
            )
        })?,
    };
    let mut chosen = Vec::new();
    for (name, weight) in &weights {
        chosen.push((*weight, tests_named(test_file, name)?));
    }
    // The cases of a parameterized test share its weight.
    let scale: u64 = chosen.iter().map(|(_, tests)| tests.len() as u64).product();
    let mut names = Vec::new();
    let mut flows = Vec::new();
    for (weight, tests) in chosen {
        let share = weight.saturating_mul(scale / tests.len() as u64);
        for (name, test, steps, teardown) in tests {
            names.push((name, weight));
            flows.push(Flow {
                test,
                steps: steps.iter().collect(),
                limits: Vec::new(),
                scenario: true,
                cleanup: runner::test_cleanup(test_file, teardown),
                weight: share,
            });
        }
    }

    let mut plan = file.plan(&options.settings, None)?;
    let step_plans = flows
        .iter()
        .map(|flow| {
            flow.steps
                .iter()
                .map(|step| {
                    let mut own = file.plan(&options.settings, Some(step))?;
                    // Throughput is a matter of the whole run.
                    own.thresholds.retain(|t| t.metric != Metric::Throughput);
                    own.concurrency = plan.concurrency;
                    own.ramp_up = plan.ramp_up;
                    own.stages.clone_from(&plan.stages);
                    Ok(own)
                })
                .collect::<Result<Vec<_>, TarnError>>()
        })
        .collect::<Result<Vec<Vec<Plan>>, _>>()?;
    for (flow, plans) in flows.iter_mut().zip(&step_plans) {
        flow.limits = plans.iter().map(|plan| plan.thresholds.clone()).collect();
    }
    let (outcome, teardown_errors) =
        file.with_setup(|scope| Ok(engine::run(scope, &flows, &plan, observer(options))?))?;

    // Latencies and errors are judged step by step.
    let errors_limited = plan.limits_error_rate();
    plan.thresholds.retain(|t| t.metric == Metric::Throughput);
    let mut report = mix_report(file, &flows, &names, &plan, &step_plans, outcome);
    if let Some(total) = &mut report.total {
        for (index, stage) in total.stages.iter_mut().enumerate() {
            let mut steps = report.steps.iter().filter_map(|s| s.stages.get(index));
            stage.passed = steps.all(|stage| stage.passed);
        }
        total.passed = total.passed_gates
            && total.stopped.is_none()
            && (errors_limited || report.steps.iter().all(|s| s.passed));
    }
    report.teardown_errors = teardown_errors;
    report.judge();
    Ok(report)
}

fn mix_report(
    file: &BenchFile,
    flows: &[Flow<'_>],
    names: &[(&str, u64)],
    plan: &Plan,
    step_plans: &[Vec<Plan>],
    outcome: Outcome,
) -> BenchReport {
    let mut report = BenchReport {
        interrupted: outcome.ending.interrupted,
        ..BenchReport::default()
    };
    // Why the run was stopped is said once, with the total.
    let steps_ending = Ending {
        stopped: None,
        ..outcome.ending.clone()
    };
    for (((flow, (name, weight)), plans), results) in
        flows.iter().zip(names).zip(step_plans).zip(outcome.flows)
    {
        report.scenarios.push(ScenarioResult {
            file: file.label.clone(),
            name: name.to_string(),
            weight: *weight,
            runs: results.completed + results.failed,
            completed: results.completed,
            failed: results.failed,
            latency: results.latency,
            cleanup_errors: results.cleanup_errors,
        });
        for ((step, plan), result) in flow.steps.iter().zip(plans).zip(results.steps) {
            let subject = Subject {
                file: file.label.clone(),
                test: flow.test.map(str::to_string),
                step_name: step.name.clone(),
                method: step.request().method.clone(),
                url: result.url,
            };
            report.steps.push(BenchResult::new(
                subject,
                plan,
                result.summary,
                &steps_ending,
            ));
        }
    }
    let subject = Subject {
        file: file.label.clone(),
        step_name: TOTAL.into(),
        ..Subject::default()
    };
    let mut total = BenchResult::new(subject, plan, outcome.total, &outcome.ending);
    total.warmup = outcome.warmup;
    total.rate = outcome.rate;
    report.total = Some(total);
    report
}

/// A test as a scenario runs it: its name in results, its key under
/// `tests:`, its steps and its teardown.
type NamedTest<'a> = (&'a str, Option<&'a str>, &'a [Step], &'a [Step]);

/// The test called `name`: a named test, all cases of a parameterized
/// one, or the flat `steps:` under the name of the file.
fn tests_named<'a>(test_file: &'a TestFile, name: &str) -> Result<Vec<NamedTest<'a>>, TarnError> {
    let named: Vec<NamedTest<'a>> = test_file
        .tests
        .iter()
        .filter(|(key, group)| *key == name || group.case_of.as_deref() == Some(name))
        .map(|(key, group)| {
            (
                key.as_str(),
                Some(key.as_str()),
                group.steps.as_slice(),
                group.teardown.as_slice(),
            )
        })
        .filter(|(_, _, steps, _)| !steps.is_empty())
        .collect();
    if !named.is_empty() {
        return Ok(named);
    }
    if test_file.name == name && !test_file.steps.is_empty() {
        return Ok(vec![(&test_file.name, None, &test_file.steps, &[])]);
    }
    Err(unknown_test(test_file, name))
}

fn unknown_test(test_file: &TestFile, name: &str) -> TarnError {
    let mut known: Vec<&str> = test_file.tests.keys().map(String::as_str).collect();
    if known.is_empty() && !test_file.steps.is_empty() {
        return TarnError::Config(format!(
            "Test '{}' not found: the file has no named tests, only `steps:` (as a scenario: '{}')",
            name, test_file.name
        ));
    }
    known.sort_unstable();
    TarnError::Config(format!(
        "Test '{}' not found. Tests in this file: {}",
        name,
        known.join(", ")
    ))
}

fn resolve_step<'a>(
    test_file: &'a TestFile,
    target: &BenchTarget,
) -> Result<(Option<&'a str>, &'a Step), TarnError> {
    let (test, steps): (Option<&str>, &[Step]) = match &target.test {
        Some(name) => {
            let (key, group) = test_file
                .tests
                .get_key_value(name)
                .ok_or_else(|| unknown_test(test_file, name))?;
            (Some(key), &group.steps)
        }
        None if !test_file.steps.is_empty() => (None, &test_file.steps),
        None => match test_file.tests.iter().next() {
            Some((name, group)) => (Some(name), &group.steps),
            None => return Err(TarnError::Config("No steps found in test file".into())),
        },
    };
    let scope = test.map_or("the file".to_string(), |name| format!("test '{}'", name));

    let step = match &target.step {
        StepRef::Index(index) => steps.get(*index).ok_or_else(|| {
            TarnError::Config(format!(
                "Step index {} out of range ({} has {} steps)",
                index,
                scope,
                steps.len()
            ))
        }),
        StepRef::Name(name) => steps.iter().find(|s| &s.name == name).ok_or_else(|| {
            let names: Vec<&str> = steps.iter().map(|s| s.name.as_str()).collect();
            TarnError::Config(format!(
                "Step '{}' not found in {}. Steps: {}",
                name,
                scope,
                names.join(", ")
            ))
        }),
    }?;
    Ok((test, step))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_ref_parses_index_or_name() {
        assert_eq!("2".parse::<StepRef>(), Ok(StepRef::Index(2)));
        assert_eq!(
            "Create user".parse::<StepRef>(),
            Ok(StepRef::Name("Create user".into()))
        );
        assert!("  ".parse::<StepRef>().is_err());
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
                .1
                .name,
            "first"
        );
        assert_eq!(
            resolve_step(&tf, &target(None, StepRef::Index(1)))
                .unwrap()
                .1
                .name,
            "second"
        );
        assert_eq!(
            resolve_step(&tf, &target(None, StepRef::Name("second".into())))
                .unwrap()
                .1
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
                .1
                .name,
            "grouped"
        );
        // --test reaches any named test.
        assert_eq!(
            resolve_step(&tf, &target(Some("second_test"), StepRef::Index(1)))
                .unwrap()
                .1
                .name,
            "profile"
        );
        assert_eq!(
            resolve_step(
                &tf,
                &target(Some("second_test"), StepRef::Name("login".into()))
            )
            .unwrap()
            .1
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
    fn a_mix_is_read_from_the_flag() {
        assert_eq!("".parse::<Mix>(), Ok(Mix::FromFile));
        let weights = IndexMap::from([("search".to_string(), 70), ("a=b".to_string(), 30)]);
        assert_eq!("search=70, a=b=30".parse(), Ok(Mix::Of(weights)));
        for bad in ["search", "search=0", "search=x", "=5", "a=1,", "a=1,a=2"] {
            assert!(bad.parse::<Mix>().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_test_is_found_by_name_case_or_file() {
        let request = "request: { method: GET, url: 'http://localhost' }";
        let flat: TestFile =
            serde_yaml::from_str(&format!("name: shop\nsteps: [{{ name: a, {request} }}]"))
                .unwrap();
        assert_eq!(tests_named(&flat, "shop").unwrap()[0].1, None);
        let error = tests_named(&flat, "cart").err().unwrap().to_string();
        assert!(error.contains("as a scenario: 'shop'"), "{error}");

        let mut named: TestFile = serde_yaml::from_str(&format!(
            "name: shop\ntests: {{ 'buy [1]': {{ steps: [{{ name: a, {request} }}] }}, 'buy [2]': {{ steps: [{{ name: a, {request} }}] }} }}"
        ))
        .unwrap();
        for group in named.tests.values_mut() {
            group.case_of = Some("buy".into());
        }
        assert_eq!(tests_named(&named, "buy").unwrap().len(), 2);
        assert_eq!(tests_named(&named, "buy [2]").unwrap().len(), 1);
        let error = tests_named(&named, "sell").err().unwrap().to_string();
        assert!(error.contains("buy [1], buy [2]"), "{error}");
    }
}
