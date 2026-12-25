use crate::assert;
use crate::assert::types::{
    AssertionResult, FailureCategory, FileResult, RequestInfo, ResponseInfo, StepResult, TestResult,
};
use crate::bench;
use crate::capture;
use crate::command;
use crate::cookie::CookieJar;
use crate::error::TarnError;
use crate::fixtures;
use crate::http;
use crate::interpolation::{self, Context, RunId};
use crate::model::{
    Assertion, AuthConfig, CookieMode, HttpTransportConfig, PollConfig, RedactionConfig, Step,
    StepCookies, TestFile,
};
use crate::oauth2::TokenRequest;
use crate::openapi::contract::{Contract, ObservedOperation};
use crate::parser;
use crate::report::event_stream::{EventStream, StepCoords};
use crate::report::fixture_writer::{self, FixtureRecorder, FixtureWriteConfig};
use crate::report::progress::{ProgressReporter, ReportContext, StepStart};
use crate::scripting;
use crate::selector::{self, Selector};
use base64::Engine;
use indexmap::IndexMap;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// Shared, run-scoped counter that assigns each test-phase step its
/// global position in the form `[index/total]`. The CLI sums up all
/// planned test steps (after tag and selector filtering) into `total`
/// before any test runs and then plumbs the counter through
/// [`RunObservers::progress_counter`]. `next` is incremented with
/// [`Ordering::SeqCst`] so concurrent workers in `run_files_parallel`
/// never see a duplicate or skipped index, and the resulting stamp is
/// written onto each [`crate::assert::types::StepResult`] so both
/// streaming progress reporters and batch renderers can display it
/// from a single source.
///
/// Setup and teardown steps are intentionally not counted: only steps
/// that ran as part of a named test (or simple-format `steps:`) get a
/// position. Library callers that do not attach a counter leave the
/// `progress_index` / `progress_total` fields on `StepResult` as
/// `None`, and renderers omit the `[X/Y]` prefix in that case.
#[derive(Debug)]
pub struct ProgressCounter {
    total: u32,
    next: AtomicU32,
}

impl ProgressCounter {
    /// Build a counter for a run with `total` planned test-phase steps.
    pub fn new(total: u32) -> Self {
        Self {
            total,
            next: AtomicU32::new(1),
        }
    }

    /// Reserve and return the next 1-based index. Safe to call from
    /// multiple threads.
    pub fn advance(&self) -> u32 {
        self.next.fetch_add(1, Ordering::SeqCst)
    }

    /// Total step count this counter was initialized with.
    pub fn total(&self) -> u32 {
        self.total
    }
}

/// Options controlling how tests are run.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// Print full request/response for every step
    pub verbose: bool,
    /// Show interpolated requests without sending
    pub dry_run: bool,
    /// Runtime HTTP transport settings.
    pub http: HttpTransportConfig,
    /// CLI override that forces per-test cookie jar isolation regardless
    /// of the file's declared `cookies:` mode. Used by the
    /// `--cookie-jar-per-test` flag and the VS Code extension's subset runs.
    pub cookie_jar_per_test: bool,
    /// When true, any step failure inside a test marks every later
    /// step in the same test as `SkippedDueToFailFast` instead of
    /// running it. Keeps reports short when the first failure already
    /// tells the whole story (auth break, schema mismatch, etc.).
    pub fail_fast_within_test: bool,
    /// When true, capture response body, headers, and captures into
    /// the report for every step — not just failed ones. Individual
    /// steps can opt in via `debug: true` even when this flag is off.
    /// (NAZ-244.)
    pub verbose_responses: bool,
    /// Maximum response body size (bytes) to embed in the report when
    /// `verbose_responses` or step-level `debug: true` is active. Bodies
    /// larger than this are truncated and a `"...<truncated: N bytes>"`
    /// marker is appended. Defaults to 8 KiB.
    pub max_body_bytes: usize,
    /// Per-step fixture writer settings. When
    /// [`FixtureWriteConfig::enabled`] is false no fixtures are
    /// persisted — this is the `--no-fixtures` CLI path.
    pub fixtures: FixtureWriteConfig,
    /// Authorize `command:` steps (NAZ-464) to actually execute. When
    /// `false` (the default), every `command:` step is reported as
    /// `failure_category: skipped_by_policy` and the underlying child
    /// process is never spawned. Set via the CLI `--allow-exec` flag
    /// or `tarn.config.yaml: allow_exec: true`.
    pub allow_exec: bool,
    /// Stops the run early, its clean-up still run; see
    /// [`crate::interrupt`]. Never requested by default.
    pub interrupt: crate::interrupt::Interrupt,
    /// The OAuth2 access tokens the run has obtained.
    pub tokens: crate::oauth2::Tokens,
}

/// Default cap for verbose/debug response body embedding.
pub const DEFAULT_MAX_BODY_BYTES: usize = 8 * 1024;

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            verbose: false,
            dry_run: false,
            http: HttpTransportConfig::default(),
            cookie_jar_per_test: false,
            fail_fast_within_test: false,
            verbose_responses: false,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            fixtures: FixtureWriteConfig::default(),
            allow_exec: false,
            interrupt: crate::interrupt::Interrupt::default(),
            tokens: crate::oauth2::Tokens::default(),
        }
    }
}

/// Name of the default cookie jar used when no `cookies: <name>` is set on a step.
const DEFAULT_JAR_NAME: &str = "default";

/// Which tests of a file to run.
#[derive(Debug, Clone, Copy, Default)]
pub struct Selection<'a> {
    /// Run only tests carrying every one of these tags (empty: any).
    pub tags: &'a [String],
    /// `--select FILE[::TEST[::STEP]]` filters (empty: everything).
    pub selectors: &'a [Selector],
}

/// Observers the runner fires as a file / test / step lifecycle
/// progresses. Both fields are optional so callers can mix and match
/// (e.g. CI wants NDJSON stdout + events.jsonl on disk; a plain local
/// run wants human progress and no events; watch-mode reruns might
/// want neither). Grouped into one struct so adding a new observer in
/// the future does not require yet another parameter on every call
/// site.
#[derive(Default, Clone)]
pub struct RunObservers<'a> {
    pub progress: Option<&'a (dyn ProgressReporter + Send + Sync)>,
    pub events: Option<&'a Arc<EventStream>>,
    /// Shared counter that stamps each test-phase step with its global
    /// `[index/total]` position. `None` when the caller did not
    /// pre-compute a total (library use, watch-mode reruns, individual
    /// `run_file` callers); steps then carry `progress_index = None`
    /// and renderers omit the prefix.
    pub progress_counter: Option<&'a Arc<ProgressCounter>>,
}

impl<'a> RunObservers<'a> {
    pub fn new() -> Self {
        Self {
            progress: None,
            events: None,
            progress_counter: None,
        }
    }

    pub fn with_progress(
        mut self,
        progress: Option<&'a (dyn ProgressReporter + Send + Sync)>,
    ) -> Self {
        self.progress = progress;
        self
    }

    pub fn with_events(mut self, events: Option<&'a Arc<EventStream>>) -> Self {
        self.events = events;
        self
    }

    pub fn with_progress_counter(mut self, counter: Option<&'a Arc<ProgressCounter>>) -> Self {
        self.progress_counter = counter;
        self
    }
}

/// Scheduling metadata extracted from a `.tarn.yaml` file before the
/// scheduler decides where the file belongs. Kept deliberately small so
/// the scheduler can inspect every discovered file cheaply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulingMetadata {
    /// The file's path (as reported to the user in results).
    pub file: String,
    /// Forced onto the serial worker when true, either because the file
    /// sets `serial_only: true` at the top level or because any of its
    /// named tests do. Individual-test pinning promotes the whole file
    /// to serial since Tarn's parallelism unit is the file.
    pub serial_only: bool,
    /// Optional resource group name. Files sharing the same `group:`
    /// string must land in the same parallel bucket so they run
    /// sequentially relative to each other.
    pub group: Option<String>,
}

impl SchedulingMetadata {
    /// Build metadata directly from a parsed `TestFile`. Any named test
    /// marked `serial_only: true` escalates the whole file to serial —
    /// see docs on [`crate::model::TestGroup::serial_only`].
    pub fn from_test_file(file: &str, test_file: &TestFile) -> Self {
        let any_test_serial = test_file.tests.values().any(|t| t.serial_only);
        Self {
            file: file.to_string(),
            serial_only: test_file.serial_only || any_test_serial,
            group: test_file.group.clone(),
        }
    }
}

/// Output of the scheduler planning step.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SchedulePlan {
    /// Buckets to run in parallel with each other. Files inside a
    /// bucket run sequentially (to preserve `group:` ordering and keep
    /// per-bucket shared-resource assumptions intact).
    pub parallel_buckets: Vec<Vec<String>>,
    /// Files that must run after every parallel bucket finishes, in
    /// sequence, on a single worker. Ordering matches input discovery
    /// order so reports stay deterministic.
    pub serial: Vec<String>,
}

/// Plan how a flat list of files should be dispatched across `jobs`
/// parallel workers under `--parallel`. Pure function — no I/O, no
/// rayon — so it can be exhaustively unit-tested.
///
/// Rules (in order):
///
/// 1. Any file flagged `serial_only` (either file-level or because one
///    of its named tests set `serial_only: true`) is pulled out of the
///    parallel set and deferred to the serial bucket.
/// 2. The remaining files are bucketed by their `group:` string. Files
///    without a group get their own singleton bucket so they can run on
///    any worker. Files sharing a group land in the same bucket so
///    they run sequentially relative to each other.
/// 3. Buckets are assigned across the available workers round-robin
///    based on `jobs`. When `jobs` is 0 or 1 the plan collapses to a
///    single parallel bucket (functionally sequential).
///
/// Within a bucket, file ordering matches the input slice so operators
/// can still reason about side-effect ordering inside a resource group.
pub fn plan_schedule(metadata: &[SchedulingMetadata], jobs: usize) -> SchedulePlan {
    let worker_count = jobs.max(1);
    let mut serial: Vec<String> = Vec::new();
    let mut parallel_metadata: Vec<&SchedulingMetadata> = Vec::new();
    for entry in metadata {
        if entry.serial_only {
            serial.push(entry.file.clone());
        } else {
            parallel_metadata.push(entry);
        }
    }

    // Bucket parallel-safe files by group. Files without a group are
    // given a unique synthetic key (their index) so every ungrouped file
    // becomes its own bucket — this preserves the previous behaviour
    // where every file could run on any worker. `IndexMap` preserves
    // insertion order, which gives deterministic bucket ordering across
    // runs with the same inputs.
    let mut buckets: IndexMap<String, Vec<String>> = IndexMap::new();
    for (idx, entry) in parallel_metadata.iter().enumerate() {
        let key = match entry.group.as_deref() {
            Some(name) if !name.is_empty() => format!("group:{}", name),
            _ => format!("__ungrouped__:{}", idx),
        };
        buckets.entry(key).or_default().push(entry.file.clone());
    }

    // Distribute buckets across workers round-robin so a small number of
    // groups does not starve the pool. `worker_buckets` collapses many
    // logical groups into `worker_count` scheduling lanes that rayon can
    // drive in parallel.
    let mut worker_buckets: Vec<Vec<String>> = vec![Vec::new(); worker_count];
    for (i, (_key, files)) in buckets.into_iter().enumerate() {
        let slot = i % worker_count;
        worker_buckets[slot].extend(files);
    }
    worker_buckets.retain(|b| !b.is_empty());

    SchedulePlan {
        parallel_buckets: worker_buckets,
        serial,
    }
}

/// Resolve the effective cookie mode for a file run. CLI override wins over
/// the file's declared mode. `Off` always wins over per-test because "off"
/// means no jar activity at all, and there is nothing to reset.
fn effective_cookie_mode(declared: Option<CookieMode>, cli_per_test: bool) -> CookieMode {
    let base = declared.unwrap_or_default();
    if base == CookieMode::Off {
        return CookieMode::Off;
    }
    if cli_per_test {
        return CookieMode::PerTest;
    }
    base
}

/// Check if a file or test matches a tag filter: every tag must be
/// present, and every `!tag` absent (`smoke,!slow`).
pub fn matches_tags(item_tags: &[String], filter_tags: &[String]) -> bool {
    filter_tags
        .iter()
        .all(|filter| match filter.strip_prefix('!') {
            Some(excluded) => !item_tags.iter().any(|tag| tag == excluded),
            None => item_tags.contains(filter),
        })
}

/// Parse tag filter string (comma-separated) into a list.
pub fn parse_tag_filter(tag_str: &str) -> Vec<String> {
    tag_str
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Whether a test file should be kept under the given tag filter.
///
/// Empty filter ⇒ always keep. Otherwise keep iff at least one of:
/// - the file is in simple format (`steps:` populated) and its file-level
///   tags match the filter, or
/// - it has a named test group whose tags (combined with file-level tags)
///   match the filter.
///
/// Both `tarn run` and `tarn list` use this predicate so their discovery
/// surfaces stay in lock-step.
pub fn file_matches_tag_filter(test_file: &TestFile, tag_filter: &[String]) -> bool {
    if tag_filter.is_empty() {
        return true;
    }
    let matches_simple = !test_file.steps.is_empty() && matches_tags(&test_file.tags, tag_filter);
    let any_group_matches = test_file.tests.iter().any(|(_, group)| {
        let combined: Vec<String> = test_file
            .tags
            .iter()
            .chain(group.tags.iter())
            .cloned()
            .collect();
        matches_tags(&combined, tag_filter)
    });
    matches_simple || any_group_matches
}

/// Count the test-phase steps that the runner will execute across
/// `parsed` test files, honoring the same tag and selector filters
/// that [`run_file_with_observers`] applies at execution time.
///
/// This is the source of the `Y` in the `[X/Y]` progress prefix that
/// streaming and batch renderers print next to each step. Only steps
/// that belong to a tag/selector-matched test (named group or
/// simple-format `steps:` array) are counted — setup and teardown are
/// not, since those phases never participate in the progress sequence.
///
/// Steps that would be skipped at runtime (`fail_fast_within_test`
/// cascades, capture-cascade short-circuits, `if:`/`unless:` skips)
/// are still counted because the runner emits a [`StepResult`] for
/// each of them and the counter increments alongside.
pub fn count_planned_test_steps(
    parsed: &[(String, TestFile)],
    tag_filter: &[String],
    selectors: &[Selector],
) -> u32 {
    parsed
        .iter()
        .map(|(file_path, test_file)| {
            planned_test_steps(file_path, test_file, tag_filter, selectors)
        })
        .fold(0u32, u32::saturating_add)
}

/// Whether the filters leave at least one test step to run in `files`.
/// True when no filter is active, and when a file fails to parse (the
/// run reports that file itself). Callers use `false` to refuse a run
/// that would execute nothing and report green.
pub fn filters_select_any_step(
    files: &[String],
    tag_filter: &[String],
    selectors: &[Selector],
) -> bool {
    if tag_filter.is_empty() && selectors.is_empty() {
        return true;
    }
    files
        .iter()
        .any(|file| match crate::parser::parse_file(Path::new(file)) {
            Ok(test_file) => planned_test_steps(file, &test_file, tag_filter, selectors) > 0,
            Err(_) => true,
        })
}

/// Each `(file, test)` among `files` whose test is marked `only: true`,
/// for `--forbid-only`. Files that fail to parse are left to the run.
pub fn tests_marked_only(files: &[String]) -> Vec<(String, String)> {
    files
        .iter()
        .filter_map(|file| {
            crate::parser::parse_file(Path::new(file))
                .ok()
                .map(|test_file| (file, test_file))
        })
        .flat_map(|(file, test_file)| {
            test_file
                .tests
                .into_iter()
                .filter(|(_, group)| group.only)
                .map(move |(name, _)| (file.clone(), name))
        })
        .collect()
}

/// Number of test-phase steps of one file that the tag filter and
/// selectors keep. Zero means the run would execute nothing from this
/// file, not even its setup.
pub fn planned_test_steps(
    file_path: &str,
    test_file: &TestFile,
    tag_filter: &[String],
    selectors: &[Selector],
) -> u32 {
    if !file_matches_tag_filter(test_file, tag_filter) {
        return 0;
    }
    if !selector::any_matches_file(selectors, file_path) {
        return 0;
    }
    let mut total: u32 = 0;
    if !test_file.steps.is_empty()
        && selector::any_matches_test(selectors, file_path, &test_file.name)
        && (tag_filter.is_empty() || matches_tags(&test_file.tags, tag_filter))
    {
        let selected = filter_steps(&test_file.steps, selectors, file_path, &test_file.name);
        total = total.saturating_add(selected.len() as u32);
    }

    for (name, group) in &test_file.tests {
        if !tag_filter.is_empty() {
            let combined: Vec<String> = test_file
                .tags
                .iter()
                .chain(group.tags.iter())
                .cloned()
                .collect();
            if !matches_tags(&combined, tag_filter) {
                continue;
            }
        }
        let key = (name.as_str(), group);
        if !selector::any_matches_test(selectors, file_path, key) {
            continue;
        }
        let selected = filter_steps(&group.steps, selectors, file_path, key);
        total = total.saturating_add(selected.len() as u32);
    }
    total
}

/// Compose the `--test-filter` / `--step-filter` CLI shorthand flags into
/// a single wildcard [`Selector`] that applies to every discovered file.
///
/// The step filter accepts a zero-based numeric index or an exact step
/// name, matching [`selector::StepSelector`]'s parse rules. Returns an
/// error when both filters are empty (the caller is expected to skip the
/// synthesis in that case) or when the step value would be ambiguous
/// (empty string).
pub fn build_filter_selector(
    test_filter: Option<&str>,
    step_filter: Option<&str>,
) -> Result<Selector, String> {
    if test_filter.is_none() && step_filter.is_none() {
        return Err("build_filter_selector called without any filter".to_string());
    }
    let test = test_filter
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let step = match step_filter {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("--step-filter value is empty".to_string());
            }
            if let Ok(idx) = trimmed.parse::<usize>() {
                Some(selector::StepSelector::Index(idx))
            } else {
                Some(selector::StepSelector::Name(trimmed.to_string()))
            }
        }
    };
    Ok(Selector::wildcard(test, step))
}

/// Run a single test file and return results.
pub fn run_file(
    test_file: &TestFile,
    file_path: &str,
    env: &HashMap<String, String>,
    tag_filter: &[String],
    opts: &RunOptions,
) -> Result<FileResult, TarnError> {
    let mut cookie_jars = HashMap::new();
    run_file_with_cookie_jars(
        test_file,
        file_path,
        env,
        Selection {
            tags: tag_filter,
            selectors: &[],
        },
        opts,
        &mut cookie_jars,
        None,
    )
}

/// Run a single test file with an externally managed cookie jar set.
///
/// Thin wrapper over [`run_file_with_observers`] that carries only a
/// progress reporter, preserved for call sites that do not need the
/// `events.jsonl` stream (watch mode, library consumers, legacy tests).
pub fn run_file_with_cookie_jars(
    test_file: &TestFile,
    file_path: &str,
    env: &HashMap<String, String>,
    selection: Selection<'_>,
    opts: &RunOptions,
    cookie_jars: &mut HashMap<String, CookieJar>,
    progress: Option<&(dyn ProgressReporter + Send + Sync)>,
) -> Result<FileResult, TarnError> {
    let observers = RunObservers::new().with_progress(progress);
    run_file_with_observers(
        test_file,
        file_path,
        env,
        selection,
        opts,
        cookie_jars,
        &observers,
    )
}

/// Run a single test file with an externally managed cookie jar set and
/// a combined [`RunObservers`] bundle (progress reporter + events.jsonl
/// stream). The runner fires both observers at matching lifecycle
/// points; either may be absent.
///
/// When `selectors` is non-empty, only tests and steps matching at least
/// one selector run. Setup and teardown always run for a file that has
/// any matching work, so captures and cleanup behave consistently.
pub fn run_file_with_observers(
    test_file: &TestFile,
    file_path: &str,
    env: &HashMap<String, String>,
    selection: Selection<'_>,
    opts: &RunOptions,
    cookie_jars: &mut HashMap<String, CookieJar>,
    observers: &RunObservers<'_>,
) -> Result<FileResult, TarnError> {
    let Selection {
        tags: tag_filter,
        selectors,
    } = selection;
    let progress = observers.progress;
    let events = observers.events;
    let progress_counter = observers.progress_counter;
    let start = Instant::now();
    let client = http::HttpClient::new(&opts.http)?;
    let redaction = test_file.redaction.clone().unwrap_or_default();
    let mut redacted_values = collect_redacted_env_values(env, &redaction);

    // NAZ-465: skip the entire file (including setup/teardown) when no
    // simple-format steps and no named test groups match the filter. The
    // previous guard fired only for simple-format files, so full-format
    // files still ran their setup even when every group was filtered out.
    if !file_matches_tag_filter(test_file, tag_filter) {
        return Ok(FileResult {
            file: file_path.to_string(),
            name: test_file.name.clone(),
            passed: true,
            duration_ms: 0,
            redaction,
            redacted_values: vec![],
            setup_results: vec![],
            test_results: vec![],
            teardown_results: vec![],
        });
    }

    // Skip the whole file when selectors exclude it.
    if !selector::any_matches_file(selectors, file_path) {
        return Ok(FileResult {
            file: file_path.to_string(),
            name: test_file.name.clone(),
            passed: true,
            duration_ms: 0,
            redaction,
            redacted_values: vec![],
            setup_results: vec![],
            test_results: vec![],
            teardown_results: vec![],
        });
    }

    // Build interpolation context with resolved env.
    //
    // `optional_unset` tracks captures that were declared `optional:`,
    // backed by `default:` on a missed path, or gated out by `when:` —
    // i.e. the ones that should produce a distinct "declared optional
    // and not set" error when referenced downstream. Kept next to
    // `captures` (not merged into a single enum map) so the existing
    // `HashMap<String, serde_json::Value>` type on `TestResult` and the
    // `Context` stays source-compatible with consumers that serialize
    // the final captures.
    let mut captures: HashMap<String, serde_json::Value> = HashMap::new();
    let mut optional_unset: HashSet<String> = HashSet::new();

    // Cookie jars: enabled by default, disabled with `cookies: "off"`.
    // `per-test` (file-level) or `--cookie-jar-per-test` (CLI override) clear
    // the default jar between named tests; setup/teardown still share it.
    let cookie_mode = effective_cookie_mode(test_file.cookies, opts.cookie_jar_per_test);
    let cookies_enabled = cookie_mode != CookieMode::Off;

    // Resolve base directory for file paths (e.g., multipart file references)
    let base_dir = Path::new(file_path)
        .parent()
        .unwrap_or(Path::new("."))
        .to_path_buf();

    if let Some(p) = progress {
        p.file_started(file_path, &test_file.name);
    }
    if let Some(ev) = events {
        ev.emit_file_started(file_path);
    }
    // Interrupted before the file started: its setup is reported
    // skipped, and with nothing set up there is nothing to tear down.
    let interrupted_before_start = opts.interrupt.is_requested();
    // Setup and teardown steps are reported under synthetic test labels
    // so consumers can correlate them back to the file without
    // inventing a test name; only real tests get `test_started` /
    // `test_completed`. Only test-phase steps take a run position.
    let watch = StepWatch {
        file_path,
        phase: StepPhase::Setup,
        test_name: fixtures::SETUP_TEST_SLUG,
        counter: None,
        first_index: 0,
        progress,
        events,
    };

    // Run setup steps
    let run_id = RunId::default();
    let mut setup_deferred = Vec::new();
    let contract = Contract::load(test_file, &base_dir)?;
    let recorder = fixture_recorder(opts, file_path);
    let file = FileEnv {
        env,
        test_file,
        redaction: &redaction,
        client: &client,
        opts,
        cookies_enabled,
        base_dir: &base_dir,
        run_id: &run_id,
        contract: contract.as_ref(),
        recorder: recorder.as_ref(),
    };
    let setup_results = run_steps(
        &test_file.setup,
        file,
        StepState {
            captures: &mut captures,
            optional_unset: &mut optional_unset,
            redacted_values: &mut redacted_values,
            cookie_jars,
        },
        fixtures::SETUP_TEST_SLUG,
        watch,
        &mut setup_deferred,
    )?;
    let setup_failed = setup_results.iter().any(|s| !s.passed);

    if let Some(p) = progress {
        let snapshot: Vec<String> = redacted_values.iter().cloned().collect();
        let ctx = ReportContext {
            file_name: &test_file.name,
            redaction: &redaction,
            redacted_values: &snapshot,
        };
        p.setup_finished(&setup_results, &ctx);
    }

    let mut test_results = Vec::new();

    if !setup_failed {
        let mut run = |spec: TestSpec<'_>, cookie_jars: &mut HashMap<String, CookieJar>| {
            run_test(
                spec,
                file,
                TestState {
                    setup_captures: &captures,
                    setup_optional_unset: &optional_unset,
                    redacted_values: &mut redacted_values,
                    cookie_jars,
                },
                watch,
                progress_counter,
            )
        };
        if !test_file.steps.is_empty()
            && selector::any_matches_test(selectors, file_path, &test_file.name)
        {
            // Simple format: flat steps (treated as a single "default" test
            // whose name is the file's own name).
            test_results.push(run(
                TestSpec {
                    name: &test_file.name,
                    description: test_file.description.clone(),
                    steps: filter_steps(&test_file.steps, selectors, file_path, &test_file.name),
                    teardown: test_cleanup(test_file, &[]),
                    fixture_label: fixtures::FLAT_TEST_SLUG,
                    skip: test_skip(opts, None),
                    case_of: None,
                },
                cookie_jars,
            )?);
        }

        // Full format: named test groups (with tag filtering)
        for (name, test_group) in &test_file.tests {
            // Skip test groups that don't match tag filter
            // Check both file-level and test-level tags
            if !tag_filter.is_empty() {
                let combined_tags: Vec<String> = test_file
                    .tags
                    .iter()
                    .chain(test_group.tags.iter())
                    .cloned()
                    .collect();
                if !matches_tags(&combined_tags, tag_filter) {
                    continue;
                }
            }

            // Skip tests that no selector matches.
            let key = (name.as_str(), test_group);
            if !selector::any_matches_test(selectors, file_path, key) {
                continue;
            }

            // Per-test cookie isolation: wipe the default jar before each
            // named test runs so session state never leaks between tests.
            // Named jars (multi-user scenarios) are intentionally preserved.
            if cookie_mode == CookieMode::PerTest {
                cookie_jars.remove(DEFAULT_JAR_NAME);
            }

            // A step selector narrows the test's steps, never its
            // teardown: whatever the chosen steps create is cleaned up.
            test_results.push(run(
                TestSpec {
                    name,
                    description: test_group.description.clone(),
                    steps: filter_steps(&test_group.steps, selectors, file_path, key),
                    teardown: test_cleanup(test_file, &test_group.teardown),
                    fixture_label: name,
                    skip: test_skip(opts, mark_skip_reason(test_file, test_group)),
                    case_of: test_group.case_of.as_deref(),
                },
                cookie_jars,
            )?);
        }
    }

    // Run what the setup deferred, then the teardown steps (always, even
    // on failure or an interrupt, unless the file never started)
    let no_teardown: &[Step] = &[];
    let teardown_results = run_cleanup(
        setup_deferred,
        if interrupted_before_start {
            no_teardown
        } else {
            &test_file.teardown
        },
        file,
        StepState {
            captures: &mut captures,
            optional_unset: &mut optional_unset,
            redacted_values: &mut redacted_values,
            cookie_jars,
        },
        fixtures::TEARDOWN_TEST_SLUG,
        watch.phase(StepPhase::Teardown, fixtures::TEARDOWN_TEST_SLUG, None),
    )?;

    if let Some(p) = progress {
        let snapshot: Vec<String> = redacted_values.iter().cloned().collect();
        let ctx = ReportContext {
            file_name: &test_file.name,
            redaction: &redaction,
            redacted_values: &snapshot,
        };
        p.teardown_finished(&teardown_results, &ctx);
    }

    // Whoever hears that the file is finished may read its fixtures.
    drop(recorder);

    let all_passed = !setup_failed
        && test_results.iter().all(|t| t.passed)
        && teardown_results.iter().all(|s| s.passed);

    let file_result = FileResult {
        file: file_path.to_string(),
        name: test_file.name.clone(),
        passed: all_passed,
        duration_ms: start.elapsed().as_millis() as u64,
        redaction,
        redacted_values: redacted_values.into_iter().collect(),
        setup_results,
        test_results,
        teardown_results,
    };

    if let Some(p) = progress {
        p.file_finished(&file_result);
    }
    if let Some(ev) = events {
        ev.emit_file_completed(&file_result);
    }

    Ok(file_result)
}

/// Fire the events that close a step: `capture_failure` /
/// `polling_timeout` derived from its `error_category`, then
/// `step_completed`.
fn emit_step_outcome(
    events: &Arc<EventStream>,
    coords: StepCoords<'_>,
    step: &Step,
    result: &StepResult,
) {
    // Synthesize derived events from the step's classification.
    // These fire *before* step_completed so a reader sees the
    // diagnostic-rich event first, then the terminal status line —
    // matching how `failures.json` carries the same information.
    if let Some(category) = result.error_category {
        match category {
            FailureCategory::CaptureError | FailureCategory::SkippedDueToFailedCapture => {
                let (message, missing) = capture_failure_details(result, Some(step));
                events.emit_capture_failure(coords, &message, &missing);
            }
            FailureCategory::Timeout if result.is_poll_timeout() => {
                let (attempts, last_status) = poll_metadata(result);
                events.emit_polling_timeout(
                    coords,
                    crate::report::event_stream::PollingTimeoutInfo {
                        elapsed_ms: result.duration_ms,
                        attempts,
                        last_status,
                    },
                );
            }
            _ => {}
        }
    }

    events.emit_step_completed(coords, result);
}

/// Extract the primary human-readable message and the list of missing
/// capture names for a step whose `error_category` signals a capture
/// failure or a cascade skip caused by an upstream capture failure.
fn capture_failure_details(result: &StepResult, step: Option<&Step>) -> (String, Vec<String>) {
    let message = result
        .assertion_results
        .iter()
        .find(|a| !a.passed)
        .map(|a| a.message.clone())
        .unwrap_or_default();
    let missing: Vec<String> = match step {
        // On an actual `CaptureError`, the missing names are the
        // capture keys declared on the step that we could not record.
        Some(s) if matches!(result.error_category, Some(FailureCategory::CaptureError)) => s
            .capture
            .keys()
            .filter(|k| !result.captures_set.iter().any(|set| set == *k))
            .cloned()
            .collect(),
        // On a cascade skip, the assertion's `actual` field holds the
        // upstream name the runner already classified as missing;
        // surface it so the event still carries the correlation key.
        _ => result
            .assertion_results
            .iter()
            .find(|a| !a.passed)
            .and_then(|a| parse_cascade_missing_names(&a.actual))
            .unwrap_or_default(),
    };
    (message, missing)
}

/// Parse the runner's cascade-skip `actual` string, which lists the
/// upstream capture names like `"user_id, email"`. Returns `None` when
/// the string is empty or unparseable so the caller can fall back.
fn parse_cascade_missing_names(actual: &str) -> Option<Vec<String>> {
    let trimmed = actual.trim();
    if trimmed.is_empty() {
        return None;
    }
    let names: Vec<String> = trimmed
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if names.is_empty() {
        None
    } else {
        Some(names)
    }
}

/// Recover the attempt count and last observed response status for a
/// polling timeout. The runner stamps both into the poll assertion's
/// `actual` field in NAZ-339 as part of the structured timeout
/// diagnostic, but they are not otherwise exposed on `StepResult`; this
/// helper gives a best-effort extraction that never fails the event
/// pipeline — unrecognised shapes yield `(0, None)` so the event still
/// fires, just with weaker metadata.
fn poll_metadata(result: &StepResult) -> (u32, Option<u16>) {
    let last_status = result.response_status;
    let attempts = result
        .assertion_results
        .iter()
        .filter(|a| a.assertion == "poll")
        .count() as u32;
    (attempts.max(1), last_status)
}

/// Return the subset of steps matching the active selectors. Without
/// selectors (or without step-level constraints for this test) the full
/// input is returned. Step selection drops prior steps, so tests that
/// rely on chained captures should use a test-level selector instead of
/// a step-level selector.
fn filter_steps<'a>(
    steps: &[Step],
    selectors: &[Selector],
    file_path: &str,
    test: impl Into<selector::TestKey<'a>>,
) -> Vec<Step> {
    let test = test.into();
    if selectors.is_empty() || !selector::has_step_level_filter(selectors, file_path, test) {
        return steps.to_vec();
    }
    steps
        .iter()
        .enumerate()
        .filter(|(index, step)| {
            selector::any_matches_step(selectors, file_path, test, *index, &step.name)
        })
        .map(|(_, step)| step.clone())
        .collect()
}

/// Run a sequence of steps, accumulating captures.
///
/// `progress` is `Some(counter)` only for test-phase calls (named-test
/// `steps:` and the simple-format flat `steps:` array). Setup and
/// teardown calls intentionally pass `None` so those phases do not
/// consume positions in the `[index/total]` progress sequence — only
/// real test work is counted.
/// Captures and cookie jars carried between standalone lifecycle phases.
/// `tarn bench` runs a file's `setup:` once, benchmarks one step with the
/// captures it produced, then runs `teardown:` with the same state.
#[derive(Debug, Default)]
pub struct LifecycleState {
    pub captures: HashMap<String, serde_json::Value>,
    pub optional_unset: HashSet<String>,
    pub cookie_jars: HashMap<String, CookieJar>,
    /// What the setup steps deferred until the teardown.
    pub deferred: Vec<Deferred>,
    /// What `{{ $run_id }}` is in every phase.
    pub run_id: RunId,
}

/// Which lifecycle phase of a file [`run_lifecycle_steps`] runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecyclePhase {
    Setup,
    /// What the setup deferred, then the `teardown:`.
    Teardown,
}

/// Run the `setup:` or `teardown:` steps of `test_file` outside a full
/// file run, threading captures and cookies through `state`.
pub fn run_lifecycle_steps(
    phase: LifecyclePhase,
    test_file: &TestFile,
    file_path: &str,
    env: &HashMap<String, String>,
    opts: &RunOptions,
    state: &mut LifecycleState,
) -> Result<Vec<StepResult>, TarnError> {
    let client = http::HttpClient::new(&opts.http)?;
    let redaction = test_file.redaction.clone().unwrap_or_default();
    let mut redacted_values = collect_redacted_env_values(env, &redaction);
    let cookies_enabled =
        effective_cookie_mode(test_file.cookies, opts.cookie_jar_per_test) != CookieMode::Off;
    let base_dir = Path::new(file_path)
        .parent()
        .unwrap_or(Path::new("."))
        .to_path_buf();
    let contract = Contract::load(test_file, &base_dir)?;
    let recorder = fixture_recorder(opts, file_path);
    let file = FileEnv {
        env,
        test_file,
        redaction: &redaction,
        client: &client,
        opts,
        cookies_enabled,
        base_dir: &base_dir,
        run_id: &state.run_id,
        contract: contract.as_ref(),
        recorder: recorder.as_ref(),
    };
    let step_state = StepState {
        captures: &mut state.captures,
        optional_unset: &mut state.optional_unset,
        redacted_values: &mut redacted_values,
        cookie_jars: &mut state.cookie_jars,
    };
    match phase {
        LifecyclePhase::Setup => run_steps(
            &test_file.setup,
            file,
            step_state,
            fixtures::SETUP_TEST_SLUG,
            StepWatch::unobserved(file_path, StepPhase::Setup, fixtures::SETUP_TEST_SLUG),
            &mut state.deferred,
        ),
        LifecyclePhase::Teardown => run_cleanup(
            std::mem::take(&mut state.deferred),
            &test_file.teardown,
            file,
            step_state,
            fixtures::TEARDOWN_TEST_SLUG,
            StepWatch::unobserved(file_path, StepPhase::Teardown, fixtures::TEARDOWN_TEST_SLUG),
        ),
    }
}

/// The cookie jar a step reads from, honouring `cookies:` on the step and
/// `cookies: "off"` on the file.
pub(crate) fn cookie_jar_for_step<'a>(
    step: &Step,
    test_file: &TestFile,
    cookie_jars: &'a HashMap<String, CookieJar>,
) -> Option<&'a CookieJar> {
    cookie_jar_name(step, test_file).and_then(|name| cookie_jars.get(&name))
}

/// The name of the cookie jar a step uses; `None` when it uses none.
pub(crate) fn cookie_jar_name(step: &Step, test_file: &TestFile) -> Option<String> {
    if effective_cookie_mode(test_file.cookies, false) == CookieMode::Off {
        return None;
    }
    resolve_jar_name(step)
}

/// The step's `delay:`, else the one in `defaults:`.
pub(crate) fn step_delay(step: &Step, test_file: &TestFile) -> Option<std::time::Duration> {
    let of_defaults = || test_file.defaults.as_ref()?.delay.as_ref();
    let spec = step.delay.as_ref().or_else(of_defaults)?;
    parse_delay(spec).map(std::time::Duration::from_millis)
}

/// What every step of one file runs with, unchanged while it runs.
#[derive(Clone, Copy)]
struct FileEnv<'a> {
    env: &'a HashMap<String, String>,
    test_file: &'a TestFile,
    redaction: &'a RedactionConfig,
    client: &'a http::HttpClient,
    opts: &'a RunOptions,
    cookies_enabled: bool,
    /// Directory relative paths in the file (multipart files, body
    /// files) resolve against.
    base_dir: &'a Path,
    /// What `{{ $run_id }}` is in this run of the file.
    run_id: &'a RunId,
    /// The file's OpenAPI document.
    contract: Option<&'a Contract>,
    /// Where the fixtures of its steps go; `None` records none.
    recorder: Option<&'a FixtureRecorder>,
}

impl FileEnv<'_> {
    /// Interpolate a step's request against the current state of its test.
    fn prepare(
        &self,
        step: &Step,
        captures: &HashMap<String, serde_json::Value>,
        optional_unset: &HashSet<String>,
        cookie_jar: Option<&CookieJar>,
    ) -> PreparedRequest {
        prepare_request(
            step,
            RequestScope {
                env: self.env,
                captures,
                optional_unset,
                test_file: self.test_file,
                cookie_jar,
                base_dir: self.base_dir,
                run_id: self.run_id,
                compressed: self.opts.http.compressed,
                row: None,
            },
        )
    }

    /// What the templates of a step outside its request resolve against.
    fn context(
        &self,
        captures: &HashMap<String, serde_json::Value>,
        optional_unset: &HashSet<String>,
    ) -> Context {
        Context::with_values(self.env.clone(), captures.clone(), optional_unset.clone())
            .with_run_id(self.run_id)
    }
}

/// Clean-up a step registered with `defer:`.
#[derive(Debug, Clone)]
pub struct Deferred {
    steps: Vec<Step>,
    /// The test's captures when it was registered, so a later step that
    /// captures the same name does not change what is cleaned up.
    captures: HashMap<String, serde_json::Value>,
    optional_unset: HashSet<String>,
}

impl Deferred {
    fn new(
        steps: &[Step],
        captures: &HashMap<String, serde_json::Value>,
        optional_unset: &HashSet<String>,
    ) -> Self {
        Self {
            steps: steps.to_vec(),
            captures: captures.clone(),
            optional_unset: optional_unset.clone(),
        }
    }
}

/// The clean-up a finished step registers: its `defer:`, when it ran and
/// every capture it declares is set (or legally unset), so a deferred
/// step never runs without the id it needs.
fn deferred_by(
    step: &Step,
    result: &StepResult,
    captures: &HashMap<String, serde_json::Value>,
    optional_unset: &HashSet<String>,
) -> Option<Deferred> {
    if result.error_category.is_some_and(|c| c.is_skip()) {
        return None;
    }
    let captured = |name: &str| {
        result.captures_set.iter().any(|set| set == name) || optional_unset.contains(name)
    };
    registers_cleanup(
        step,
        result.passed,
        result.response_status.is_some(),
        captured,
    )
    .then(|| Deferred::new(&step.defer, captures, optional_unset))
}

/// Whether a step that ran registers its `defer:`. One that failed after
/// its captures (in its script), or that has none and got a response, may
/// still have created something.
pub(crate) fn registers_cleanup(
    step: &Step,
    passed: bool,
    answered: bool,
    captured: impl Fn(&str) -> bool,
) -> bool {
    !step.defer.is_empty()
        && (passed || (answered && step.capture.keys().all(|name| captured(name))))
}

/// Run the clean-up of a test or of the file: what its steps deferred,
/// the last registered first, each with the captures of its moment, then
/// `teardown`. The results come in the order run. Deferred steps are
/// numbered after the teardown's, which keep their place in the file.
fn run_cleanup(
    deferred: Vec<Deferred>,
    teardown: &[Step],
    file: FileEnv<'_>,
    state: StepState<'_>,
    fixture_label: &str,
    watch: StepWatch<'_>,
) -> Result<Vec<StepResult>, TarnError> {
    let StepState {
        captures,
        optional_unset,
        redacted_values,
        cookie_jars,
    } = state;
    let mut results = Vec::new();
    let mut first_index = teardown.len();
    for mut group in deferred.into_iter().rev() {
        results.extend(run_steps(
            &group.steps,
            file,
            StepState {
                captures: &mut group.captures,
                optional_unset: &mut group.optional_unset,
                redacted_values,
                cookie_jars,
            },
            fixture_label,
            watch.numbered_from(first_index),
            &mut Vec::new(),
        )?);
        first_index += group.steps.len();
    }
    results.extend(run_steps(
        teardown,
        file,
        StepState {
            captures,
            optional_unset,
            redacted_values,
            cookie_jars,
        },
        fixture_label,
        watch,
        &mut Vec::new(),
    )?);
    Ok(results)
}

/// The steps that clean up after a test: its own `teardown:`, then the
/// file's `after_each:`.
pub(crate) fn test_cleanup(test_file: &TestFile, teardown: &[Step]) -> Vec<Step> {
    teardown
        .iter()
        .chain(&test_file.after_each)
        .cloned()
        .collect()
}

/// What the steps of one test change as they run.
struct StepState<'a> {
    /// Values captured so far in this test (setup's included).
    captures: &'a mut HashMap<String, serde_json::Value>,
    /// Optional captures that were declared but not set.
    optional_unset: &'a mut HashSet<String>,
    /// Secret values seen so far, masked in every report.
    redacted_values: &'a mut BTreeSet<String>,
    cookie_jars: &'a mut HashMap<String, CookieJar>,
}

/// One test of a file, as [`run_test`] runs it.
struct TestSpec<'a> {
    name: &'a str,
    description: Option<String>,
    /// The steps the selectors chose.
    steps: Vec<Step>,
    /// The test's `teardown:`, run in full whatever its steps did,
    /// followed by the file's `after_each:`.
    teardown: Vec<Step>,
    /// The label its fixtures are stored under.
    fixture_label: &'a str,
    /// Why the test does not run, if it does not; its steps are then
    /// reported skipped and its teardown does not run.
    skip: Option<TestSkip>,
    /// For a case of a parameterized test, the test's written name.
    case_of: Option<&'a str>,
}

/// Why a test does not run.
enum TestSkip {
    /// It is marked `skip:`, or another test of its file `only:`.
    Marked(String),
    /// The run was interrupted before it started.
    Interrupted,
}

/// What a test starts from: the setup's captures, which it copies, and
/// the state every test of the file shares.
struct TestState<'a> {
    setup_captures: &'a HashMap<String, serde_json::Value>,
    setup_optional_unset: &'a HashSet<String>,
    redacted_values: &'a mut BTreeSet<String>,
    cookie_jars: &'a mut HashMap<String, CookieJar>,
}

/// Run one test: its steps on a copy of the setup's captures, then its
/// teardown with the captures they left, in the same cookie jar. The
/// test passes when every step of both does. Reported to the observers
/// of `watch` as it starts and ends.
fn run_test(
    spec: TestSpec<'_>,
    file: FileEnv<'_>,
    state: TestState<'_>,
    watch: StepWatch<'_>,
    counter: Option<&Arc<ProgressCounter>>,
) -> Result<TestResult, TarnError> {
    let TestState {
        setup_captures,
        setup_optional_unset,
        redacted_values,
        cookie_jars,
    } = state;
    let mut captures = setup_captures.clone();
    let mut optional_unset = setup_optional_unset.clone();
    if let Some(events) = watch.events {
        events.emit_test_started(watch.file_path, spec.name);
    }
    let (step_results, teardown_results) = match spec.skip {
        // A skipped test reports each step skipped and has nothing to
        // clean up, so its teardown does not run.
        Some(skip) => {
            let watch = watch.phase(StepPhase::Test, spec.name, counter);
            let skipped = spec
                .steps
                .iter()
                .enumerate()
                .map(|(step_index, step)| {
                    let position = watch.start(step_index, step);
                    let mut result = match &skip {
                        TestSkip::Marked(reason) => mark_skipped_step(step, reason),
                        TestSkip::Interrupted => interrupted_step(step),
                    };
                    watch.finish(step_index, step, &mut result, position);
                    result
                })
                .collect();
            (skipped, Vec::new())
        }
        None => {
            let mut deferred = Vec::new();
            let step_results = run_steps(
                &spec.steps,
                file,
                StepState {
                    captures: &mut captures,
                    optional_unset: &mut optional_unset,
                    redacted_values,
                    cookie_jars,
                },
                spec.fixture_label,
                watch.phase(StepPhase::Test, spec.name, counter),
                &mut deferred,
            )?;
            let teardown_label = fixtures::test_teardown_label(spec.name);
            let teardown_results = run_cleanup(
                deferred,
                &spec.teardown,
                file,
                StepState {
                    captures: &mut captures,
                    optional_unset: &mut optional_unset,
                    redacted_values,
                    cookie_jars,
                },
                &teardown_label,
                watch.phase(StepPhase::TestTeardown, spec.name, None),
            )?;
            (step_results, teardown_results)
        }
    };
    let test_result = TestResult {
        name: spec.name.to_string(),
        description: spec.description,
        passed: step_results
            .iter()
            .chain(&teardown_results)
            .all(|s| s.passed),
        duration_ms: step_results
            .iter()
            .chain(&teardown_results)
            .map(|s| s.duration_ms)
            .sum(),
        step_results,
        captures: masked_captures(captures, file.redaction, redacted_values),
        teardown_results,
        case_of: spec.case_of.map(str::to_string),
    };
    if let Some(progress) = watch.progress {
        let snapshot: Vec<String> = redacted_values.iter().cloned().collect();
        let ctx = ReportContext {
            file_name: &file.test_file.name,
            redaction: file.redaction,
            redacted_values: &snapshot,
        };
        progress.test_finished(&test_result, &ctx);
    }
    if let Some(events) = watch.events {
        events.emit_test_completed(watch.file_path, &test_result);
    }
    Ok(test_result)
}

fn run_steps(
    steps: &[Step],
    file: FileEnv<'_>,
    state: StepState<'_>,
    fixture_label: &str,
    watch: StepWatch<'_>,
    deferred: &mut Vec<Deferred>,
) -> Result<Vec<StepResult>, TarnError> {
    let FileEnv {
        redaction,
        opts,
        recorder,
        ..
    } = file;
    let StepState {
        captures,
        optional_unset,
        redacted_values,
        cookie_jars,
    } = state;
    let mut results = Vec::new();
    // Track which capture names this scope failed to produce so that
    // downstream steps referencing them can be classified as cascade
    // fallout (`SkippedDueToFailedCapture`) instead of re-failing the
    // run with `UnresolvedTemplate`. Keyed on capture name (not
    // per-step) because callers can reference a single failed capture
    // in many later steps; one failure name suppresses them all.
    let mut failed_captures: BTreeSet<String> = BTreeSet::new();
    let mut any_step_failed = false;

    for (index, step) in steps.iter().enumerate() {
        let step_index = watch.first_index + index;
        let position = watch.start(step_index, step);
        if watch.phase.stops_at_interrupt() && opts.interrupt.is_requested() {
            let mut skipped = interrupted_step(step);
            watch.finish(step_index, step, &mut skipped, position);
            results.push(skipped);
            continue;
        }
        // `fail_fast_within_test`: once any step in this scope has
        // failed, short-circuit the remaining ones so reports stop at
        // the root cause.
        if opts.fail_fast_within_test && watch.phase.stops_at_failure() && any_step_failed {
            let mut skipped = fail_fast_skipped_step(step);
            watch.finish(step_index, step, &mut skipped, position);
            results.push(skipped);
            continue;
        }

        // If this step's request interpolates a capture that the test
        // already failed to produce, skip the HTTP round-trip and
        // record the cascade explicitly. This keeps the output short
        // and machine-classifiable instead of flooding it with
        // unresolved-template duplicates.
        let cascade_refs = step_references_failed_captures(step, &failed_captures);
        if !cascade_refs.is_empty() {
            let mut cascade = skipped_due_to_failed_capture(step, &cascade_refs);
            watch.finish(step_index, step, &mut cascade, position);
            results.push(cascade);
            any_step_failed = true;
            // Propagate: anything this step would have captured is
            // also unavailable downstream.
            for name in step.capture.keys() {
                failed_captures.insert(name.clone());
            }
            continue;
        }

        let mut result = run_step(
            step,
            file,
            StepState {
                captures,
                optional_unset,
                redacted_values,
                cookie_jars,
            },
        )?;
        watch.finish(step_index, step, &mut result, position);
        deferred.extend(deferred_by(step, &result, captures, optional_unset));

        if let Some(recorder) = recorder {
            record_step_fixture(
                recorder,
                fixture_label,
                step_index,
                &result,
                captures,
                redaction,
                redacted_values,
            );
        }

        if !result.passed {
            any_step_failed = true;
            // Any declared capture whose value never made it into the
            // shared `captures` map is a failed capture for cascade
            // detection purposes. We use `captures_set` (the authority
            // on what this step did produce) rather than the
            // `error_category`, so a partial-failure path that captured
            // some values and failed assertions on others still blocks
            // downstream references to the missing names.
            for name in step.capture.keys() {
                if !result.captures_set.iter().any(|k| k == name) {
                    failed_captures.insert(name.clone());
                }
            }
        }

        results.push(result);
    }

    Ok(results)
}

/// Who hears about each step of a phase as it starts and as it ends,
/// and the names it is reported under.
#[derive(Clone, Copy)]
struct StepWatch<'a> {
    file_path: &'a str,
    phase: StepPhase,
    /// The test name in events: the test's own name, or the synthetic
    /// setup / teardown labels.
    test_name: &'a str,
    /// Stamps test-phase steps with their `[index/total]` position.
    counter: Option<&'a Arc<ProgressCounter>>,
    /// The number of the phase's first step (see [`run_cleanup`]).
    first_index: usize,
    progress: Option<&'a (dyn ProgressReporter + Send + Sync)>,
    events: Option<&'a Arc<EventStream>>,
}

impl<'a> StepWatch<'a> {
    /// The same watch, with its steps numbered from `first_index`.
    fn numbered_from(self, first_index: usize) -> Self {
        Self {
            first_index,
            ..self
        }
    }

    /// A watch that only names the steps (no counter, reporter or
    /// event stream).
    fn unobserved(file_path: &'a str, phase: StepPhase, test_name: &'a str) -> Self {
        Self {
            file_path,
            phase,
            test_name,
            counter: None,
            first_index: 0,
            progress: None,
            events: None,
        }
    }

    /// The same observers for another phase.
    fn phase(
        self,
        phase: StepPhase,
        test_name: &'a str,
        counter: Option<&'a Arc<ProgressCounter>>,
    ) -> Self {
        Self {
            phase,
            test_name,
            counter,
            ..self
        }
    }

    fn step_start<'s>(
        &'s self,
        step_index: usize,
        step: &'s Step,
        position: Option<(u32, u32)>,
    ) -> StepStart<'s> {
        StepStart {
            file_path: self.file_path,
            phase: self.phase,
            test: self.test_name,
            step_index,
            step: &step.name,
            position,
        }
    }

    /// Where a step is, as the event stream names it.
    fn coords<'s>(&'s self, step_index: usize, step: &'s Step) -> StepCoords<'s> {
        StepCoords {
            file: self.file_path,
            test: self.test_name,
            phase: self.phase,
            step: &step.name,
            step_index,
        }
    }

    /// Announce a step that is about to run (or be skipped) and reserve
    /// its position in the run.
    fn start(&self, step_index: usize, step: &Step) -> Option<(u32, u32)> {
        let position = self.counter.map(|c| (c.advance(), c.total()));
        if let Some(progress) = self.progress {
            progress.step_started(&self.step_start(step_index, step, position));
        }
        if let Some(events) = self.events {
            // The request as written: templates are resolved inside the
            // step, and an unresolved one must not leak env values.
            let (method, url) = step
                .request
                .as_ref()
                .map_or(("", ""), |r| (r.method.as_str(), r.url.as_str()));
            events.emit_step_started(self.coords(step_index, step), method, url);
        }
        position
    }

    /// Stamp the step's position and announce how it ended.
    fn finish(
        &self,
        step_index: usize,
        step: &Step,
        result: &mut StepResult,
        position: Option<(u32, u32)>,
    ) {
        if let Some((index, total)) = position {
            result.progress_index = Some(index);
            result.progress_total = Some(total);
        }
        if let Some(progress) = self.progress {
            progress.step_finished(&self.step_start(step_index, step, position), result);
        }
        if let Some(events) = self.events {
            emit_step_outcome(events, self.coords(step_index, step), step, result);
        }
    }
}

/// Collect the `capture.<name>` references that `step`'s request makes
/// and that appear in `failed_captures`. Returns the set of referenced
/// names (sorted, deduped) so the caller can render a diagnostic like
/// `skipped: prior capture 'user_id' failed`.
fn step_references_failed_captures(step: &Step, failed_captures: &BTreeSet<String>) -> Vec<String> {
    if failed_captures.is_empty() {
        return Vec::new();
    }

    let mut refs: BTreeSet<String> = BTreeSet::new();
    fn collect(out: &mut BTreeSet<String>, s: &str) {
        for expr in interpolation::find_unresolved(s) {
            if let Some(name) = expr.strip_prefix("capture.") {
                out.insert(name.trim().to_string());
            }
        }
    }
    fn collect_json(out: &mut BTreeSet<String>, value: &serde_json::Value) {
        for expr in interpolation::find_unresolved_in_json(value) {
            if let Some(name) = expr.strip_prefix("capture.") {
                out.insert(name.trim().to_string());
            }
        }
    }

    if let Some(request) = step.request.as_ref() {
        collect(&mut refs, &request.url);
        for v in request.headers.values() {
            collect(&mut refs, v);
        }
        if let Some(ref body) = request.body {
            collect_json(&mut refs, body);
        }
        if let Some(ref form) = request.form {
            for v in form.values() {
                collect(&mut refs, v);
            }
        }
        if let Some(ref auth) = request.auth {
            if let Some(ref bearer) = auth.bearer {
                collect(&mut refs, bearer);
            }
            if let Some(ref basic) = auth.basic {
                collect(&mut refs, &basic.username);
                collect(&mut refs, &basic.password);
            }
        }
        if let Some(ref graphql) = request.graphql {
            collect(&mut refs, &graphql.query);
            if let Some(ref vars) = graphql.variables {
                collect_json(&mut refs, vars);
            }
        }
    } else if let Some(command) = step.command.as_ref() {
        collect(&mut refs, &command.run);
        if let Some(ref workdir) = command.workdir {
            collect(&mut refs, workdir);
        }
    }

    refs.retain(|name| failed_captures.contains(name));
    refs.into_iter().collect()
}

/// Records the fixtures of a file's run, if fixture writing is enabled.
///
/// Dry runs never produce a fixture worth inspecting: the request was
/// never sent, the response never existed.
fn fixture_recorder(opts: &RunOptions, file_path: &str) -> Option<FixtureRecorder> {
    (opts.fixtures.enabled && !opts.dry_run)
        .then(|| FixtureRecorder::start(&opts.fixtures, file_path))
}

/// Record the fixture of a freshly-completed step.
///
/// Skipped steps (`SkippedDueToFailedCapture`, `SkippedDueToFailFast`)
/// carry no request info; recording a fixture for them would overwrite
/// the most recent real fixture with a placeholder.
fn record_step_fixture(
    recorder: &FixtureRecorder,
    test_label: &str,
    step_index: usize,
    result: &StepResult,
    captures: &HashMap<String, serde_json::Value>,
    redaction: &RedactionConfig,
    redacted_values: &BTreeSet<String>,
) {
    if result.request_info.is_none() {
        return;
    }
    let secret_vec: Vec<String> = redacted_values.iter().cloned().collect();
    let mut fixture = fixture_writer::build_fixture(result, redaction, &secret_vec);
    fixture_writer::attach_captures(
        &mut fixture,
        captures,
        &result.captures_set,
        redaction,
        &secret_vec,
    );
    recorder.record(test_label, step_index, fixture);
}

fn skipped_due_to_failed_capture(step: &Step, failed_refs: &[String]) -> StepResult {
    let message = format!(
        "Skipped: step references capture(s) that failed earlier in this test: {}. \
         Fix the root-cause step first — this cascade failure is a direct consequence.",
        failed_refs.join(", ")
    );
    StepResult {
        name: step.name.clone(),
        description: step.description.clone(),
        debug: step.debug,
        passed: false,
        duration_ms: 0,
        assertion_results: vec![AssertionResult::fail(
            "cascade",
            "prior captures available".to_string(),
            format!("missing: {}", failed_refs.join(", ")),
            message,
        )],
        request_info: None,
        response_info: None,
        error_category: Some(FailureCategory::SkippedDueToFailedCapture),
        response_status: None,
        response_summary: None,
        captures_set: vec![],
        location: step.location.clone(),
        response_shape_mismatch: None,
        ..Default::default()
    }
}

fn fail_fast_skipped_step(step: &Step) -> StepResult {
    StepResult {
        name: step.name.clone(),
        description: step.description.clone(),
        debug: step.debug,
        passed: false,
        duration_ms: 0,
        assertion_results: vec![AssertionResult::fail(
            "fail_fast",
            "earlier steps passing".to_string(),
            "earlier step failed".to_string(),
            "Skipped: `fail_fast_within_test` aborted the remaining steps after an earlier failure.".to_string(),
        )],
        request_info: None,
        response_info: None,
        error_category: Some(FailureCategory::SkippedDueToFailFast),
        response_status: None,
        response_summary: None,
        captures_set: vec![],
        location: step.location.clone(),
        response_shape_mismatch: None,
        ..Default::default()
    }
}

/// A step of a test that does not run because of `skip:` or `only:`.
/// Passing, like an `if:` skip: the author chose it.
fn interrupted_step(step: &Step) -> StepResult {
    StepResult {
        name: step.name.clone(),
        description: step.description.clone(),
        debug: step.debug,
        passed: false,
        duration_ms: 0,
        assertion_results: vec![AssertionResult::fail(
            "interrupt",
            "the step runs".to_string(),
            "the run was interrupted".to_string(),
            "Skipped: the run was interrupted before this step started.".to_string(),
        )],
        error_category: Some(FailureCategory::SkippedDueToInterrupt),
        location: step.location.clone(),
        ..Default::default()
    }
}

fn mark_skipped_step(step: &Step, reason: &str) -> StepResult {
    StepResult {
        name: step.name.clone(),
        description: step.description.clone(),
        debug: step.debug,
        passed: true,
        duration_ms: 0,
        assertion_results: vec![AssertionResult::pass("skip", "skip", reason)],
        error_category: Some(FailureCategory::SkippedByMark),
        location: step.location.clone(),
        ..Default::default()
    }
}

/// Why a test does not run: the run was interrupted before it started,
/// or `marked` says why (see [`mark_skip_reason`]).
fn test_skip(opts: &RunOptions, marked: Option<String>) -> Option<TestSkip> {
    if opts.interrupt.is_requested() {
        Some(TestSkip::Interrupted)
    } else {
        marked.map(TestSkip::Marked)
    }
}

/// Why a named test of `test_file` does not run, if it does not: it is
/// marked `skip:`, or another test of the file is marked `only:`.
pub fn mark_skip_reason(test_file: &TestFile, group: &crate::model::TestGroup) -> Option<String> {
    match &group.skip {
        Some(reason) if reason.trim().is_empty() => Some("the test is marked `skip`".to_string()),
        Some(reason) => Some(format!("the test is marked `skip`: {}", reason.trim())),
        None if !group.only && test_file.tests.values().any(|g| g.only) => {
            Some("another test in this file is marked `only`".to_string())
        }
        None => None,
    }
}

/// Produce a passing skipped-step result when an inline `if:` /
/// `unless:` predicate selected the skip branch. `passed: true` is
/// deliberate: the step's conditional author asked for the skip, so
/// the test as a whole stays green.
fn condition_skipped_step(step: &Step, message: String) -> StepResult {
    StepResult {
        name: step.name.clone(),
        description: step.description.clone(),
        debug: step.debug,
        passed: true,
        duration_ms: 0,
        assertion_results: vec![AssertionResult::pass("condition", "skip", message)],
        request_info: None,
        response_info: None,
        error_category: Some(FailureCategory::SkippedByCondition),
        response_status: None,
        response_summary: None,
        captures_set: vec![],
        location: step.location.clone(),
        response_shape_mismatch: None,
        ..Default::default()
    }
}

/// Execute a `command:` step (NAZ-464). Routed from `run_step_inner`
/// once the runner knows the step is a shell command rather than an
/// HTTP request. Owns the policy gate (`--allow-exec` /
/// `tarn.config.yaml: allow_exec`) and the result-shape mapping —
/// command failures land in the same `StepResult` shape every other
/// step uses, so reporters and the JSON envelope keep working without
/// special-casing.
fn run_command_step(step: &Step, file: FileEnv<'_>, state: StepState<'_>) -> StepResult {
    let FileEnv {
        redaction,
        opts,
        base_dir,
        ..
    } = file;
    let StepState {
        captures,
        optional_unset,
        redacted_values,
        ..
    } = state;
    let location = step.location.clone();
    let description = step.description.clone();
    let debug = step.debug;
    let name = step.name.clone();
    let spec = step.command();

    if !opts.allow_exec {
        return StepResult {
            name,
            description,
            debug,
            passed: true,
            duration_ms: 0,
            assertion_results: vec![AssertionResult::pass(
                "command",
                "allow_exec",
                "skipped: shell command steps are inert without `--allow-exec` (CLI) or `allow_exec: true` in tarn.config.yaml",
            )],
            request_info: None,
            response_info: None,
            error_category: Some(FailureCategory::SkippedByPolicy),
            response_status: None,
            response_summary: Some("skipped (policy)".into()),
            captures_set: vec![],
            location,
            response_shape_mismatch: None,
            ..Default::default()
        };
    }

    if opts.dry_run {
        let interpolated =
            interpolation::interpolate(&spec.run, &file.context(captures, optional_unset));
        eprintln!("  [dry-run] command: {}", interpolated);
        return StepResult {
            name,
            description,
            debug,
            passed: true,
            duration_ms: 0,
            assertion_results: vec![],
            request_info: None,
            response_info: None,
            error_category: None,
            response_status: None,
            response_summary: Some(format!("dry-run command: {}", interpolated)),
            captures_set: vec![],
            location,
            response_shape_mismatch: None,
            ..Default::default()
        };
    }

    let ctx = file.context(captures, optional_unset);

    let started = std::time::Instant::now();
    // `workdir:` and the default working directory are the project
    // root (the nearest directory with tarn.config.yaml / tarn.env.yaml),
    // as documented; the test file's directory when there is none.
    let project_root =
        crate::config::find_project_root(base_dir).unwrap_or_else(|| base_dir.to_path_buf());
    // Only the step's own `timeout:` applies: `defaults.timeout` is an
    // HTTP request budget and would cut off long-running setup scripts.
    let timeout = step.timeout.map(std::time::Duration::from_millis);
    let result = command::run_command(spec, &ctx, &project_root, &command::ProcessEnv, timeout);
    let elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;

    match result {
        Ok(success) => {
            let mut captures_set: Vec<String> = Vec::new();
            for (name, value) in &success.captures {
                if let Some(value) = value {
                    captures.insert(name.clone(), value.clone());
                    captures_set.push(name.clone());
                }
            }
            // Apply redaction policy in one shot — the helper expects
            // the full capture map and walks the configured names.
            record_redacted_named_values(captures, redaction, redacted_values);
            for name in &success.optional_unset {
                optional_unset.insert(name.clone());
            }
            let exit_str = match success.exit_code {
                Some(code) => format!("exit {}", code),
                None => "no exit code".to_string(),
            };
            StepResult {
                name,
                description,
                debug,
                passed: true,
                duration_ms: elapsed_ms.max(success.duration_ms),
                assertion_results: vec![AssertionResult::pass("command", "exit_code: 0", exit_str)],
                request_info: None,
                response_info: None,
                error_category: None,
                response_status: None,
                response_summary: Some(format!(
                    "command exit 0 ({} bytes stdout)",
                    success.stdout.len()
                )),
                captures_set,
                location,
                response_shape_mismatch: None,
                ..Default::default()
            }
        }
        Err(reason) => {
            let (assertion, message) = format_command_failure(&reason);
            StepResult {
                name,
                description,
                debug,
                passed: false,
                duration_ms: elapsed_ms,
                assertion_results: vec![AssertionResult::fail(
                    "command",
                    "exit_code: 0",
                    assertion,
                    message,
                )],
                request_info: None,
                response_info: None,
                error_category: Some(FailureCategory::CommandFailed),
                response_status: None,
                response_summary: Some("command failed".into()),
                captures_set: vec![],
                location,
                response_shape_mismatch: None,
                ..Default::default()
            }
        }
    }
}

fn format_command_failure(reason: &command::CommandFailureReason) -> (String, String) {
    match reason {
        command::CommandFailureReason::NonZeroExit { code } => (
            format!("exit {}", code),
            format!("command exited with status {}", code),
        ),
        command::CommandFailureReason::SignalTerminated => (
            "signal".into(),
            "command was terminated by a signal".into(),
        ),
        command::CommandFailureReason::CaptureMissed { name, pattern } => (
            "no match".into(),
            format!(
                "capture '{}' regex `{}` did not match command stdout (mark `optional: true` to allow misses)",
                name, pattern
            ),
        ),
        command::CommandFailureReason::SpawnFailed { message } => (
            "spawn failed".into(),
            format!("could not spawn shell: {}", message),
        ),
        command::CommandFailureReason::InvalidRegex { name, error } => (
            "invalid regex".into(),
            format!("capture '{}' regex did not compile: {}", name, error),
        ),
        command::CommandFailureReason::TimedOut { after_ms } => (
            "timed out".into(),
            format!(
                "command was still running after {} ms and was killed (raise the step's `timeout:`)",
                after_ms
            ),
        ),
    }
}

/// Evaluate inline `if:` / `unless:` conditions against the current
/// interpolation context. Returns `Some(StepResult)` when the step
/// should be skipped (already populated with the skip-category
/// result), or `None` when the step should run.
///
/// Truthy rules mirror the user-facing contract in `model::Step`:
///   - unset / missing / optional-unset capture → falsy
///   - empty string → falsy
///   - `"false"` / `"0"` / `"null"` (case-insensitive) → falsy
///   - anything else (including whitespace, non-empty strings,
///     numbers rendered as strings) → truthy
pub(crate) fn evaluate_step_condition(
    step: &Step,
    context: impl FnOnce() -> Context,
) -> Option<StepResult> {
    if step.run_if.is_none() && step.unless.is_none() {
        return None;
    }
    let ctx = context();

    if let Some(ref expr) = step.run_if {
        if !condition_is_truthy(expr, &ctx) {
            return Some(condition_skipped_step(
                step,
                format!(
                    "`if:` expression {} evaluated falsy; step skipped.",
                    quote(expr)
                ),
            ));
        }
    }
    if let Some(ref expr) = step.unless {
        if condition_is_truthy(expr, &ctx) {
            return Some(condition_skipped_step(
                step,
                format!(
                    "`unless:` expression {} evaluated truthy; step skipped.",
                    quote(expr)
                ),
            ));
        }
    }
    None
}

/// Tarn's cross-the-board truthy rule. Centralizing it here keeps
/// `if:` and `unless:` semantically exact inverses and documents the
/// exact behavior in one place so parity with docs is easy to verify.
fn is_truthy(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    !matches!(lower.as_str(), "false" | "0" | "null")
}

/// Whether an `if:` / `unless:` condition holds. A condition that is one
/// template which cannot be resolved is falsy, so `if: "{{ capture.x }}"`
/// reads "if x is set" without a `default:`.
fn condition_is_truthy(expr: &str, ctx: &Context) -> bool {
    let (rendered, unresolved) = ctx.collect_unresolved(|| interpolation::interpolate(expr, ctx));
    if !unresolved.is_empty() && interpolation::is_single_template(expr) {
        return false;
    }
    is_truthy(&rendered)
}

fn quote(expr: &str) -> String {
    format!("'{}'", expr)
}

/// Generate a "unresolved template" step result if the request still
/// contains `{{ ... }}` placeholders after interpolation. Splits the
/// diagnostic between two classes — generic unresolved variables
/// (typos, forgotten setup) and variables explicitly declared
/// `optional:` / `when:`-gated in an earlier step — so the user sees
/// the actionable root cause instead of one umbrella message.
fn unresolved_template_step(
    step: &Step,
    request: &PreparedRequest,
    request_info: &RequestInfo,
    ctx: &Context,
) -> Option<StepResult> {
    let mut raw = request.unresolved.clone();
    // Assertion expectations are interpolated with the same context; an
    // unresolved `{{ capture.x }}` there would otherwise be compared as
    // literal text, which silently passes `not_eq` / `not_contains`.
    // The same goes for the conditions of a `poll:`.
    let polled = step.poll.iter().flat_map(|poll| poll.conditions());
    for assertion in step.assertions.iter().chain(polled.map(|(_, c)| c)) {
        raw.extend(interpolate_assertion_checked(assertion, ctx).1);
    }
    if raw.is_empty() {
        return None;
    }

    let mut classification = interpolation::classify_unresolved(&raw, ctx);
    classification.optional_unset_refs.sort();
    classification.optional_unset_refs.dedup();
    classification.unresolved.sort();
    classification.unresolved.dedup();

    // Optional-unset references wear a distinct message wording and
    // error category. The runner rule is "optional-unset wins" —
    // when both classes are present, a reference to an optional
    // capture is the more actionable signal (the user made an
    // explicit contract; the next step must handle the absence).
    if !classification.optional_unset_refs.is_empty() {
        let names = classification.optional_unset_refs.join(", ");
        let primary = classification
            .optional_unset_refs
            .first()
            .cloned()
            .unwrap_or_default();
        return Some(StepResult {
            name: step.name.clone(),
            description: step.description.clone(),
            debug: step.debug,
            passed: false,
            duration_ms: 0,
            assertion_results: vec![AssertionResult::fail(
                "interpolation",
                "optional capture is set".to_string(),
                format!("unset: {}", names),
                format!(
                    "template variable '{}' was declared optional and not set. \
                     Gate this step with `if:`/`unless:` or provide a `default:` on the capture.",
                    primary
                ),
            )],
            request_info: Some(request_info.clone()),
            response_info: None,
            error_category: Some(FailureCategory::UnresolvedTemplate),
            response_status: None,
            response_summary: None,
            captures_set: vec![],
            location: step.location.clone(),
            response_shape_mismatch: None,
            ..Default::default()
        });
    }

    let names = classification.unresolved.join(", ");
    let hint = interpolation::unresolved_hint(&classification.unresolved);
    Some(StepResult {
        name: step.name.clone(),
        description: step.description.clone(),
        debug: step.debug,
        passed: false,
        duration_ms: 0,
        assertion_results: vec![AssertionResult::fail(
            "interpolation",
            "all templates resolved",
            format!("unresolved: {}", names),
            format!("Unresolved template variables: {}. {}", names, hint),
        )],
        request_info: Some(request_info.clone()),
        response_info: None,
        error_category: Some(FailureCategory::UnresolvedTemplate),
        response_status: None,
        response_summary: None,
        captures_set: vec![],
        location: step.location.clone(),
        response_shape_mismatch: None,
        ..Default::default()
    })
}

/// Stamp each `AssertionResult` with its source `Location` (if the
/// parser recorded one for that operator key on this step). The lookup
/// is keyed on the same label the assertion modules emit — `"status"`,
/// `"duration"`, `"redirect.url"`, `"header <Name>"`, `"body <path>"`
/// — so there is no risk of mis-attribution across operators.
fn stamp_assertion_locations(step: &Step, results: Vec<AssertionResult>) -> Vec<AssertionResult> {
    if step.assertion_locations.is_empty() {
        return results;
    }
    results
        .into_iter()
        .map(|result| {
            let location = parser::assertion_location(step, &result.assertion);
            result.with_location(location)
        })
        .collect()
}

/// Result for a file that could not be run at all: it failed to parse,
/// its project config or inline `env:` could not be resolved, or the
/// runner hit a setup-level error. The file is reported as failed with
/// one synthetic `load file` step carrying the error (category from the
/// error kind, `parse_error` for YAML/config problems) so the rest of
/// the run continues and the report still accounts for the file.
pub fn file_error_result(file_path: &str, error: &TarnError) -> FileResult {
    let step = StepResult {
        name: "load file".to_string(),
        passed: false,
        assertion_results: vec![AssertionResult::fail(
            "file",
            "file loads and resolves",
            "error",
            error.to_string(),
        )],
        error_category: error_failure_category(error),
        ..Default::default()
    };
    FileResult {
        file: file_path.to_string(),
        name: file_path.to_string(),
        passed: false,
        duration_ms: 0,
        redaction: RedactionConfig::default(),
        redacted_values: vec![],
        setup_results: vec![step],
        test_results: vec![],
        teardown_results: vec![],
    }
}

/// [`file_error_result`] plus the observer notifications a normal file
/// run emits, so streaming reporters and `events.jsonl` show the failed
/// file in order instead of only the final report.
pub fn report_file_error(
    file_path: &str,
    error: &TarnError,
    observers: &RunObservers<'_>,
) -> FileResult {
    let result = file_error_result(file_path, error);
    if let Some(p) = observers.progress {
        p.file_started(file_path, &result.name);
        p.setup_finished(
            &result.setup_results,
            &ReportContext {
                file_name: &result.name,
                redaction: &result.redaction,
                redacted_values: &[],
            },
        );
        p.file_finished(&result);
    }
    if let Some(ev) = observers.events {
        ev.emit_file_started(file_path);
        ev.emit_file_completed(&result);
    }
    result
}

fn error_failure_category(error: &TarnError) -> Option<FailureCategory> {
    match error {
        TarnError::Http(message) => Some(http_failure_category(message)),
        TarnError::Capture(_) => Some(FailureCategory::CaptureError),
        TarnError::Parse(_)
        | TarnError::Config(_)
        | TarnError::Interpolation(_)
        | TarnError::Validation(_) => Some(FailureCategory::ParseError),
        TarnError::Io(_) => Some(FailureCategory::ConnectionError),
        TarnError::Auth(_) => Some(FailureCategory::AuthFailed),
        TarnError::Script(_) => None,
    }
}

fn runtime_failure_step(
    step: &Step,
    duration_ms: u64,
    request_info: RequestInfo,
    error: TarnError,
) -> StepResult {
    let error_category = error_failure_category(&error);

    StepResult {
        name: step.name.clone(),
        description: step.description.clone(),
        debug: step.debug,
        passed: false,
        duration_ms,
        assertion_results: vec![AssertionResult::fail(
            "runtime",
            "step completed successfully",
            "runtime error",
            error.to_string(),
        )],
        request_info: Some(request_info),
        response_info: None,
        error_category,
        response_status: None,
        response_summary: None,
        captures_set: vec![],
        location: step.location.clone(),
        response_shape_mismatch: None,
        ..Default::default()
    }
}

/// NAZ-415: run the shape-drift heuristic against the first
/// JSONPath-based capture spec in `capture_map` and return a
/// diagnosis. This is a best-effort picker — if several captures in
/// the same step each use JSONPath, we diagnose the first one that
/// produces candidates (or, failing that, the first one at all) so
/// the lifted hint matches the dominant cause without requiring the
/// runner to know which specific capture the error message is for.
/// Header / cookie / body / status / url captures are skipped because
/// drift diagnosis is about response-body shape.
fn diagnose_capture_shape_drift(
    capture_map: &IndexMap<String, crate::model::CaptureSpec>,
    body: &serde_json::Value,
    ctx: &crate::interpolation::Context,
) -> Option<crate::report::shape_diagnosis::ShapeMismatchDiagnosis> {
    let mut fallback: Option<crate::report::shape_diagnosis::ShapeMismatchDiagnosis> = None;
    for (name, spec) in capture_map {
        let resolved = match capture::resolve_capture_spec_public(name, spec, ctx) {
            Ok(r) => r,
            Err(_) => continue,
        };
        let Some(path) = capture::capture_jsonpath(&resolved) else {
            continue;
        };
        let diag = crate::report::shape_diagnosis::diagnose(path, body);
        if !diag.candidate_fixes.is_empty() {
            return Some(diag);
        }
        if fallback.is_none() {
            fallback = Some(diag);
        }
    }
    fallback
}

/// NAZ-415: propagate the first shape-drift diagnosis attached to a
/// failing assertion up to the step-level `response_shape_mismatch`
/// field so downstream reporting can surface it without scanning
/// every assertion.
///
/// Category upgrade rule: a step's `error_category` is lifted to
/// [`FailureCategory::ResponseShapeMismatch`] **only** when all of the
/// following hold:
///
/// 1. The step is currently categorized as `AssertionFailed` or
///    `CaptureError`. Any other category (network, timeout, parse,
///    cascade skip) is already more specific and wins.
/// 2. The diagnosis has at least one `High` confidence candidate
///    (`high_confidence == true`).
/// 3. Every failing assertion on the step is a pure "no match for
///    path" miss — i.e. every failing assertion carries the same
///    diagnosis. If the step also has a non-drift failure (status
///    mismatch, value mismatch, header miss), we keep the original
///    category so the report doesn't misrepresent a compound failure
///    as "just drift".
fn lift_shape_diagnosis(mut step: StepResult) -> StepResult {
    if step.passed {
        return step;
    }
    let failing: Vec<&AssertionResult> = step.failures();
    if failing.is_empty() {
        return step;
    }
    let all_drift = failing.iter().all(|a| a.response_shape_mismatch.is_some());
    let first_diagnosis = failing
        .iter()
        .find_map(|a| a.response_shape_mismatch.clone());
    let Some(diagnosis) = first_diagnosis else {
        return step;
    };

    // Always surface the observed-shape hint — even for low-confidence
    // drift, agents benefit from "here are the observed keys".
    step.response_shape_mismatch = Some(diagnosis.clone());

    let upgradable = matches!(
        step.error_category,
        Some(FailureCategory::AssertionFailed) | Some(FailureCategory::CaptureError)
    );
    if all_drift && diagnosis.high_confidence && upgradable {
        step.error_category = Some(FailureCategory::ResponseShapeMismatch);
    }
    step
}

fn http_failure_category(message: &str) -> FailureCategory {
    if message.to_ascii_lowercase().contains("timed out") {
        FailureCategory::Timeout
    } else {
        FailureCategory::ConnectionError
    }
}

/// Parse a delay spec like "500ms" or "2s" into milliseconds. Malformed
/// specs are rejected by `tarn validate` before a run starts.
fn parse_delay(spec: &str) -> Option<u64> {
    crate::duration::parse_duration_ms(spec).ok()
}

fn format_transport(transport: http::RequestTransportOptions) -> String {
    match (transport.timeout_ms, transport.connect_timeout_ms) {
        (None, None) => "none".into(),
        (Some(total), None) => format!("{}ms", total),
        (None, Some(connect)) => format!("connect={}ms", connect),
        (Some(total), Some(connect)) => format!("{}ms, connect={}ms", total, connect),
    }
}

/// Resolve which cookie jar a step should use.
/// Returns None if cookies are disabled for this step, or the jar name.
fn resolve_jar_name(step: &Step) -> Option<String> {
    match &step.cookies {
        None => Some(DEFAULT_JAR_NAME.to_string()),
        Some(StepCookies::Enabled(true)) => Some(DEFAULT_JAR_NAME.to_string()),
        Some(StepCookies::Enabled(false)) => None,
        Some(StepCookies::Named(name)) => Some(name.clone()),
    }
}

pub(crate) fn collect_redacted_env_values(
    env: &HashMap<String, String>,
    redaction: &RedactionConfig,
) -> BTreeSet<String> {
    let mut values = BTreeSet::new();
    for name in &redaction.env_vars {
        if let Some(value) = env.get(name) {
            if !value.is_empty() {
                values.insert(value.clone());
            }
        }
    }
    values
}

fn record_redacted_capture_candidates(
    response: &http::HttpResponse,
    capture_map: &IndexMap<String, crate::model::CaptureSpec>,
    redaction: &RedactionConfig,
    redacted_values: &mut BTreeSet<String>,
    ctx: &Context,
) {
    for name in &redaction.captures {
        let Some(spec) = capture_map.get(name) else {
            continue;
        };
        let view = capture::ResponseView {
            status: response.status,
            url: &response.url,
            body: &response.body,
            headers: &response.headers,
            raw_headers: &response.raw_headers,
        };
        if let Ok(capture::CaptureOutcome::Set(value)) =
            capture::extract_capture(&view, name, spec, ctx)
        {
            insert_redacted_value(&capture::value_to_string(&value), redacted_values);
        }
    }
}

pub(crate) fn record_redacted_named_values(
    values: &HashMap<String, serde_json::Value>,
    redaction: &RedactionConfig,
    redacted_values: &mut BTreeSet<String>,
) {
    for name in &redaction.captures {
        if let Some(value) = values.get(name) {
            insert_redacted_value(&capture::value_to_string(value), redacted_values);
        }
    }
}

/// `text` with every secret value seen so far masked, as reports show it.
fn masked(text: &str, redaction: &RedactionConfig, redacted_values: &BTreeSet<String>) -> String {
    let secrets: Vec<String> = redacted_values.iter().cloned().collect();
    crate::report::redaction::sanitize_string(text, &redaction.replacement, &secrets)
}

/// A test's captures as reports show them: every secret value seen so
/// far masked, the values of `redaction.captures` included.
fn masked_captures(
    captures: HashMap<String, serde_json::Value>,
    redaction: &RedactionConfig,
    redacted_values: &BTreeSet<String>,
) -> HashMap<String, serde_json::Value> {
    let secrets: Vec<String> = redacted_values.iter().cloned().collect();
    captures
        .into_iter()
        .map(|(name, value)| {
            let value =
                crate::report::redaction::sanitize_json(&value, &redaction.replacement, &secrets);
            (name, value)
        })
        .collect()
}

fn insert_redacted_value(value: &str, redacted_values: &mut BTreeSet<String>) {
    if !value.is_empty() {
        redacted_values.insert(value.to_string());
    }
}

/// What the templates of one request resolve against, and what is added
/// to it from outside the step.
#[derive(Clone, Copy)]
pub(crate) struct RequestScope<'a> {
    pub(crate) env: &'a HashMap<String, String>,
    pub(crate) captures: &'a HashMap<String, serde_json::Value>,
    pub(crate) optional_unset: &'a HashSet<String>,
    pub(crate) test_file: &'a TestFile,
    pub(crate) cookie_jar: Option<&'a CookieJar>,
    /// Directory relative paths in the file resolve against.
    pub(crate) base_dir: &'a Path,
    pub(crate) run_id: &'a RunId,
    /// Ask for a compressed response when neither the step nor the
    /// defaults say.
    pub(crate) compressed: bool,
    /// The row `{{ data.* }}` reads from; `None` for the first row of the
    /// step's data file, if it has one.
    pub(crate) row: Option<&'a crate::data_file::Row>,
}

pub(crate) struct PreparedRequest {
    /// The URL with the `query:` parameters appended, encoded.
    pub(crate) url: String,
    /// Credentials the request carries outside the `Authorization`
    /// header (an API key), to be masked in every report.
    pub(crate) secrets: Vec<String>,
    /// The access token the request still needs in its `Authorization`
    /// header, see [`PreparedRequest::authorize`].
    pub(crate) oauth2: Option<TokenRequest>,
    pub(crate) headers: HashMap<String, String>,
    /// The body as reports show it: the JSON body, the form fields, or the
    /// text of a verbatim `body`. `None` for a verbatim `body_file`.
    pub(crate) body: Option<serde_json::Value>,
    /// Set when the body goes out as it is instead of as JSON (see
    /// [`http::sends_body_verbatim`]).
    pub(crate) verbatim: Option<VerbatimBody>,
    pub(crate) form: Option<IndexMap<String, String>>,
    /// Multipart body with every string field (field names/values and file
    /// path/filename/content_type) already template-resolved against `ctx`,
    /// mirroring how `body`/`form` are resolved here. Sending and reporting
    /// both read this resolved copy so multipart fields support the same
    /// `{{ capture.* }}` / `{{ env.* }}` / `{{ $fn() }}` syntax as JSON
    /// bodies. (NAZ-470)
    pub(crate) multipart: Option<crate::model::MultipartBody>,
    pub(crate) transport: http::RequestTransportOptions,
    pub(crate) ctx: Context,
    /// Every `{{ expr }}` in the request that could not be resolved, in
    /// the order met.
    pub(crate) unresolved: Vec<String>,
    /// Deferred error from resolving `request.body_file` (unreadable file or
    /// invalid JSON). Surfaced by the runner as a graceful per-step failure
    /// so a broken body file never aborts the whole run — mirroring how
    /// transport/capture failures stay step-local.
    pub(crate) body_error: Option<TarnError>,
    /// The step (or its defaults/auth) set a `Cookie` header itself. The
    /// jar then never replaces it, not even across redirects.
    pub(crate) user_cookie_header: bool,
}

impl PreparedRequest {
    /// Get the access token of `auth: { oauth2: ... }`, if the request
    /// needs one, and put it into the headers of the request and of its
    /// report, where it is masked.
    fn authorize(
        &mut self,
        request_info: &mut RequestInfo,
        file: &FileEnv<'_>,
        redacted_values: &mut BTreeSet<String>,
    ) -> Result<(), TarnError> {
        let Some(token_request) = self.oauth2.take() else {
            return Ok(());
        };
        let token = file
            .opts
            .tokens
            .access_token(&token_request, file.client, self.transport)?;
        insert_redacted_value(&token, redacted_values);
        for headers in [&mut self.headers, &mut request_info.headers] {
            headers.insert("Authorization".into(), format!("Bearer {token}"));
        }
        Ok(())
    }
}

/// A request body sent as it is, under the request's own non-JSON
/// `Content-Type`: the interpolated text of a string `body`, or the bytes
/// of a `body_file`, which are never interpolated.
pub(crate) struct VerbatimBody {
    pub(crate) bytes: Vec<u8>,
    /// The file the bytes were read from, for a `body_file`.
    pub(crate) file: Option<PathBuf>,
}

/// Resolve `{{ ... }}` templates in every string of a multipart body —
/// field names/values and file path/filename/content_type — against `ctx`.
///
/// Without this, multipart fields were sent and reported verbatim while JSON
/// bodies, form fields, headers, and URLs all went through interpolation,
/// so `value: "{{ capture.mfg_id }}"` shipped the literal placeholder to the
/// server. This brings multipart in line with every other request part.
/// (NAZ-470)
fn interpolate_multipart(
    multipart: &crate::model::MultipartBody,
    ctx: &Context,
) -> crate::model::MultipartBody {
    crate::model::MultipartBody {
        fields: multipart
            .fields
            .iter()
            .map(|field| crate::model::FormField {
                name: interpolation::interpolate(&field.name, ctx),
                value: interpolation::interpolate(&field.value, ctx),
            })
            .collect(),
        files: multipart
            .files
            .iter()
            .map(|file| crate::model::FileField {
                name: interpolation::interpolate(&file.name, ctx),
                path: interpolation::interpolate(&file.path, ctx),
                content_type: file
                    .content_type
                    .as_ref()
                    .map(|ct| interpolation::interpolate(ct, ctx)),
                filename: file
                    .filename
                    .as_ref()
                    .map(|name| interpolation::interpolate(name, ctx)),
            })
            .collect(),
    }
}

fn resolve_multipart_for_report(
    multipart: &crate::model::MultipartBody,
    base_dir: &Path,
) -> crate::model::MultipartBody {
    let mut resolved = multipart.clone();
    for file in &mut resolved.files {
        file.path = base_dir.join(&file.path).display().to_string();
    }
    resolved
}

/// Dry-run result for an HTTP step. Captures come from responses, which
/// a dry run never receives, so `{{ capture.* }}` references stay as
/// placeholders and are listed; any other unresolved reference (a
/// missing env key, an unknown builtin) fails the step the same way a
/// real run would. Prints the request that would be sent to stderr with
/// secrets redacted.
fn dry_run_step(
    step: &Step,
    request: &PreparedRequest,
    request_info: RequestInfo,
    redaction: &RedactionConfig,
    redacted_values: &BTreeSet<String>,
) -> StepResult {
    let refs = request.unresolved.clone();
    let (pending_captures, unresolved): (Vec<String>, Vec<String>) =
        refs.into_iter().partition(|r| r.starts_with("capture."));
    if !unresolved.is_empty() {
        if let Some(failed) = unresolved_template_step(step, request, &request_info, &request.ctx) {
            return failed;
        }
    }
    let secrets: Vec<String> = redacted_values.iter().cloned().collect();
    eprint!(
        "{}",
        render_dry_run_request(
            step,
            request,
            &request_info,
            redaction,
            &secrets,
            &pending_captures
        )
    );
    StepResult {
        name: step.name.clone(),
        description: step.description.clone(),
        debug: step.debug,
        passed: true,
        request_info: Some(request_info),
        location: step.location.clone(),
        ..Default::default()
    }
}

fn render_dry_run_request(
    step: &Step,
    request: &PreparedRequest,
    request_info: &RequestInfo,
    redaction: &RedactionConfig,
    secrets: &[String],
    pending_captures: &[String],
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let url = crate::report::redaction::sanitize_string(
        &request_info.url,
        &redaction.replacement,
        secrets,
    );
    let _ = writeln!(out, "  [dry-run] {}", step.name);
    let _ = writeln!(out, "    {} {}", request_info.method, url);
    if let Some(poll) = &step.poll {
        let _ = writeln!(out, "    (poll: {})", poll_limits(poll));
    }
    for (name, value) in
        crate::report::redaction::redact_headers(&request_info.headers, redaction, secrets)
    {
        let _ = writeln!(out, "    {}: {}", name, value);
    }
    if let Some(token_request) = &request.oauth2 {
        let token_url = crate::report::redaction::sanitize_string(
            token_request.token_url(),
            &redaction.replacement,
            secrets,
        );
        let _ = writeln!(out, "    Authorization: Bearer <token from {token_url}>");
    }
    if let Some(file) = &request_info.body_file {
        let _ = writeln!(
            out,
            "    body_file: {} ({} bytes, sent as is)",
            file.path, file.bytes
        );
    }
    if let Some(body) = &request_info.body {
        let body = crate::report::redaction::sanitize_json(body, &redaction.replacement, secrets);
        // A verbatim text body is shown as the text that is sent.
        let rendered = match (&request.verbatim, &body) {
            (Some(_), serde_json::Value::String(text)) => text.clone(),
            _ => serde_json::to_string_pretty(&body).unwrap_or_default(),
        };
        let _ = writeln!(out, "    body:");
        for line in rendered.lines() {
            let _ = writeln!(out, "      {}", line);
        }
    }
    if let Some(form) = &request.form {
        let _ = writeln!(out, "    form:");
        for (key, value) in form {
            let value =
                crate::report::redaction::sanitize_string(value, &redaction.replacement, secrets);
            let _ = writeln!(out, "      {}={}", key, value);
        }
    }
    if let Some(multipart) = &request_info.multipart {
        let _ = writeln!(out, "    multipart:");
        for field in &multipart.fields {
            let value = crate::report::redaction::sanitize_string(
                &field.value,
                &redaction.replacement,
                secrets,
            );
            let _ = writeln!(out, "      {}={}", field.name, value);
        }
        for file in &multipart.files {
            let _ = writeln!(out, "      {}=@{}", file.name, file.path);
        }
    }
    if !pending_captures.is_empty() {
        let mut names: Vec<&str> = pending_captures.iter().map(String::as_str).collect();
        names.sort_unstable();
        names.dedup();
        let _ = writeln!(out, "    (set at run time: {})", names.join(", "));
    }
    out
}

fn build_request_info(step: &Step, request: &PreparedRequest, base_dir: &Path) -> RequestInfo {
    let req = step.request();
    let multipart = request
        .multipart
        .as_ref()
        .map(|multipart| resolve_multipart_for_report(multipart, base_dir));
    let mut headers = request.headers.clone();
    if multipart.is_some() {
        headers.retain(|key, _| !key.eq_ignore_ascii_case("content-type"));
    }

    RequestInfo {
        method: req.method.clone(),
        url: request.url.clone(),
        headers,
        body: request.body.clone(),
        multipart,
        body_file: request
            .verbatim
            .as_ref()
            .and_then(|verbatim| {
                verbatim
                    .file
                    .as_ref()
                    .map(|path| (path, verbatim.bytes.len()))
            })
            .map(|(path, len)| crate::assert::types::RequestBodyFile {
                path: path.display().to_string(),
                bytes: len as u64,
            }),
    }
}

/// Build a [`ResponseInfo`] suitable for report embedding, truncating the
/// body payload if its serialized form exceeds `max_body_bytes`. When the
/// body is truncated we replace it with a JSON string marker so every
/// downstream consumer (JSON, HTML, compact, llm) sees the same shape.
fn build_response_info(response: &http::HttpResponse, max_body_bytes: usize) -> ResponseInfo {
    ResponseInfo {
        status: response.status,
        headers: response.headers.clone(),
        body: Some(truncate_report_body(&response.body, max_body_bytes)),
    }
}

/// Truncate a JSON body for report embedding. Bodies whose serialized
/// form is within `max_bytes` are returned unchanged. Larger bodies are
/// replaced with a string marker so the output stays machine-parseable
/// (`"...<truncated: N bytes>"`).
pub(crate) fn truncate_report_body(
    body: &serde_json::Value,
    max_bytes: usize,
) -> serde_json::Value {
    if max_bytes == 0 {
        return body.clone();
    }
    let serialized = serde_json::to_string(body).unwrap_or_default();
    if serialized.len() <= max_bytes {
        return body.clone();
    }
    // Walk to a UTF-8 boundary so we never slice inside a multi-byte
    // character; serde_json's output is always valid UTF-8.
    let end = serialized
        .char_indices()
        .take_while(|(idx, _)| *idx < max_bytes)
        .last()
        .map(|(idx, ch)| idx + ch.len_utf8())
        .unwrap_or(0);
    let prefix = &serialized[..end];
    serde_json::Value::String(format!(
        "{}...<truncated: {} bytes>",
        prefix,
        serialized.len()
    ))
}

fn form_to_report_body(form: &IndexMap<String, String>) -> serde_json::Value {
    let body: serde_json::Map<String, serde_json::Value> = form
        .iter()
        .map(|(key, value)| (key.clone(), serde_json::Value::String(value.clone())))
        .collect();
    serde_json::Value::Object(body)
}

fn effective_auth<'a>(step: &'a Step, test_file: &'a TestFile) -> Option<&'a AuthConfig> {
    step.request().auth.as_ref().or_else(|| {
        test_file
            .defaults
            .as_ref()
            .and_then(|defaults| defaults.auth.as_ref())
    })
}

fn has_header(headers: &HashMap<String, String>, name: &str) -> bool {
    headers.keys().any(|key| key.eq_ignore_ascii_case(name))
}

/// Add the credentials of `auth` to a request whose own templates are
/// resolved, unless it already carries them: an `Authorization` header
/// for bearer and basic, the named header or query parameter for an API
/// key. (The token of `oauth2` comes later, see
/// [`PreparedRequest::authorize`].) Returns the API key it added (and its form in the URL), which
/// reports must mask.
fn apply_auth(
    headers: &mut HashMap<String, String>,
    query: &mut Vec<(String, String)>,
    auth: Option<&AuthConfig>,
    ctx: &Context,
) -> Vec<String> {
    let Some(auth) = auth else {
        return Vec::new();
    };
    if let Some(api_key) = auth.api_key.as_ref() {
        let value = interpolation::interpolate(&api_key.value, ctx);
        if let Some(name) = api_key.header.as_deref() {
            if has_header(headers, name) {
                return Vec::new();
            }
            headers.insert(name.to_string(), value.clone());
        } else if let Some(name) = api_key.query.as_deref() {
            if query.iter().any(|(key, _)| key == name) {
                return Vec::new();
            }
            query.push((name.to_string(), value.clone()));
            // The URL carries the key percent-encoded.
            let encoded = http::percent_encode(&value);
            if encoded != value {
                return vec![value, encoded];
            }
        }
        return vec![value];
    }

    if has_header(headers, "authorization") {
        return Vec::new();
    }
    if let Some(token) = auth.bearer.as_ref() {
        headers.insert(
            "Authorization".into(),
            format!("Bearer {}", interpolation::interpolate(token, ctx)),
        );
    } else if let Some(basic) = auth.basic.as_ref() {
        let username = interpolation::interpolate(&basic.username, ctx);
        let password = interpolation::interpolate(&basic.password, ctx);
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
        headers.insert("Authorization".into(), format!("Basic {encoded}"));
    }
    Vec::new()
}

/// Prepare interpolated request parts from a step.
pub(crate) fn prepare_request(step: &Step, scope: RequestScope<'_>) -> PreparedRequest {
    let RequestScope {
        env,
        captures,
        optional_unset,
        test_file,
        cookie_jar,
        base_dir,
        run_id,
        compressed,
        row,
    } = scope;
    let mut ctx = Context::with_values(env.clone(), captures.clone(), optional_unset.clone())
        .with_run_id(run_id);
    // A step with a data file runs with its first row outside a
    // benchmark, so the same file serves `tarn run`.
    let mut data_error = None;
    match row {
        Some(row) => ctx.data = row.clone(),
        None => match bench::data::first_row(step, test_file, base_dir) {
            Ok(row) => ctx.data = row,
            Err(error) => data_error = Some(error),
        },
    }

    let (mut resolved, unresolved) =
        ctx.collect_unresolved(|| resolve_request(step, test_file, cookie_jar, base_dir, &ctx));
    let compressed = step
        .compressed
        .or_else(|| test_file.defaults.as_ref().and_then(|d| d.compressed))
        .unwrap_or(compressed);
    if compressed {
        http::accept_compressed(&mut resolved.headers);
    }
    let ResolvedRequest {
        url,
        secrets,
        oauth2,
        headers,
        body,
        verbatim,
        form,
        multipart,
        body_error,
        user_cookie_header,
    } = resolved;
    let transport = http::RequestTransportOptions {
        timeout_ms: step
            .timeout
            .or_else(|| test_file.defaults.as_ref().and_then(|d| d.timeout)),
        connect_timeout_ms: step
            .connect_timeout
            .or_else(|| test_file.defaults.as_ref().and_then(|d| d.connect_timeout)),
        follow_redirects: step
            .follow_redirects
            .or_else(|| test_file.defaults.as_ref().and_then(|d| d.follow_redirects)),
        max_redirs: step
            .max_redirs
            .or_else(|| test_file.defaults.as_ref().and_then(|d| d.max_redirs)),
        decompress: compressed,
    };

    PreparedRequest {
        url,
        secrets,
        oauth2,
        headers,
        body,
        verbatim,
        form,
        multipart,
        transport,
        ctx,
        unresolved,
        body_error: data_error.or(body_error),
        user_cookie_header,
    }
}

/// The parts of a request that come from its templates, resolved
/// against `ctx`.
struct ResolvedRequest {
    url: String,
    secrets: Vec<String>,
    oauth2: Option<TokenRequest>,
    headers: HashMap<String, String>,
    body: Option<serde_json::Value>,
    verbatim: Option<VerbatimBody>,
    form: Option<IndexMap<String, String>>,
    multipart: Option<crate::model::MultipartBody>,
    body_error: Option<TarnError>,
    user_cookie_header: bool,
}

fn resolve_request(
    step: &Step,
    test_file: &TestFile,
    cookie_jar: Option<&CookieJar>,
    base_dir: &Path,
    ctx: &Context,
) -> ResolvedRequest {
    // Carries a `body_file` resolution failure out of the body-selection
    // block below so the caller can turn it into a step-level failure.
    let mut body_error: Option<TarnError> = None;
    let mut verbatim: Option<VerbatimBody> = None;

    let request_spec = step.request();
    let mut query: Vec<(String, String)> = request_spec
        .query
        .iter()
        .flat_map(|(key, values)| {
            let key = interpolation::interpolate(key, ctx);
            values
                .0
                .iter()
                .map(move |value| (key.clone(), interpolation::interpolate(value, ctx)))
        })
        .collect();

    let mut merged_headers = test_file
        .defaults
        .as_ref()
        .map(|d| d.headers.clone())
        .unwrap_or_default();
    for (k, v) in &request_spec.headers {
        merged_headers.insert(k.clone(), v.clone());
    }

    // GraphQL: build body from graphql block and auto-set Content-Type
    let (body, form) = if let Some(ref gql) = request_spec.graphql {
        let mut gql_body = serde_json::json!({
            "query": interpolation::interpolate(&gql.query, ctx),
        });
        if let Some(ref vars) = gql.variables {
            gql_body["variables"] = interpolation::interpolate_json(vars, ctx);
        }
        if let Some(ref op) = gql.operation_name {
            gql_body["operationName"] =
                serde_json::Value::String(interpolation::interpolate(op, ctx));
        }
        if !merged_headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("content-type"))
        {
            merged_headers.insert("Content-Type".to_string(), "application/json".to_string());
        }
        (Some(gql_body), None)
    } else if let Some(ref form) = request_spec.form {
        // Ensure the content type is form-urlencoded. Override any non-form
        // content type (e.g. application/json from defaults), but preserve
        // form-urlencoded variants (e.g. with charset param).
        let has_form_ct = merged_headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("content-type")
                && v.starts_with("application/x-www-form-urlencoded")
        });
        if !has_form_ct {
            merged_headers.retain(|k, _| !k.eq_ignore_ascii_case("content-type"));
            merged_headers.insert(
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            );
        }
        let form = interpolation::interpolate_string_map(form, ctx);
        (Some(form_to_report_body(&form)), Some(form))
    } else if let Some(ref inline_body) = request_spec.body {
        match inline_body {
            // A string under a non-JSON Content-Type is the body's text.
            serde_json::Value::String(text) if verbatim_content_type(&merged_headers, ctx) => {
                let text = interpolation::interpolate(text, ctx);
                verbatim = Some(VerbatimBody {
                    bytes: text.clone().into_bytes(),
                    file: None,
                });
                (Some(serde_json::Value::String(text)), None)
            }
            _ => (
                Some(interpolation::interpolate_json(inline_body, ctx)),
                None,
            ),
        }
    } else if let Some(ref body_file) = request_spec.body_file {
        // Under a non-JSON Content-Type the file is sent byte for byte.
        // Otherwise it is just an external source for the JSON body: read,
        // parse as JSON, then interpolate exactly like an inline `body` so
        // downstream reporting, curl export, and assertions see an identical
        // resolved value. A read/parse failure is deferred to the caller.
        let full_path = base_dir.join(body_file);
        let loaded = if verbatim_content_type(&merged_headers, ctx) {
            read_body_file(&full_path).map(|bytes| {
                verbatim = Some(VerbatimBody {
                    bytes,
                    file: Some(full_path.clone()),
                });
                None
            })
        } else {
            load_json_body_file(&full_path, ctx).map(Some)
        };
        match loaded {
            Ok(value) => (value, None),
            Err(e) => {
                body_error = Some(e);
                (None, None)
            }
        }
    } else {
        (None, None)
    };

    // Resolve templates in multipart fields up front, exactly like body/form
    // above, so sending and reporting share one interpolated copy. (NAZ-470)
    let multipart = request_spec
        .multipart
        .as_ref()
        .map(|mp| interpolate_multipart(mp, ctx));

    let mut headers = interpolation::interpolate_headers(&merged_headers, ctx);
    // Credentials and cookies go in after the request's own templates are
    // resolved, so their values are never read as templates.
    let auth = effective_auth(step, test_file);
    let mut secrets = apply_auth(&mut headers, &mut query, auth, ctx);
    let oauth2 = auth
        .and_then(|auth| auth.oauth2.as_ref())
        .filter(|_| !has_header(&headers, "authorization"))
        .map(|config| TokenRequest::new(config, |text| interpolation::interpolate(text, ctx)));
    secrets.extend(oauth2.iter().flat_map(|o| o.secrets().iter().cloned()));
    let url = http::append_query(&interpolation::interpolate(&request_spec.url, ctx), &query);

    // Inject cookies from jar (if not already set by the user)
    let user_cookie_header = headers.keys().any(|k| k.eq_ignore_ascii_case("cookie"));
    if let Some(jar) = cookie_jar {
        if !user_cookie_header {
            if let Some(cookie_header) = jar.cookie_header(&url) {
                headers.insert("Cookie".to_string(), cookie_header);
            }
        }
    }
    ResolvedRequest {
        url,
        headers,
        secrets,
        oauth2,
        body,
        verbatim,
        form,
        multipart,
        body_error,
        user_cookie_header,
    }
}

/// Whether the request's `Content-Type` (from the step or the file's
/// defaults, templates resolved) makes a string `body` or a `body_file`
/// go out as it is.
fn verbatim_content_type(headers: &HashMap<String, String>, ctx: &Context) -> bool {
    let content_type =
        http::content_type_header(headers).map(|value| interpolation::interpolate(value, ctx));
    http::sends_body_verbatim(content_type.as_deref())
}

/// Read the bytes of a `body_file` sent as it is. The path is already
/// resolved against the test file's directory (like multipart files).
/// A failure becomes [`TarnError::Config`] so the runner reports a
/// parse-category step failure instead of aborting the run.
fn read_body_file(full_path: &Path) -> Result<Vec<u8>, TarnError> {
    std::fs::read(full_path).map_err(|e| {
        TarnError::Config(format!(
            "Failed to read body_file '{}': {}",
            full_path.display(),
            e
        ))
    })
}

/// The JSON Schemas a step's `schema_file:` body assertions name (in
/// `assert:` and the conditions of `poll:`), read relative to the test file before
/// the request is sent, so a missing or broken file fails the step
/// without sending it. Keyed by the path as written; the content is used
/// as it is, without templates.
#[derive(Debug, Default)]
pub(crate) struct SchemaFiles(HashMap<String, serde_yaml::Value>);

impl SchemaFiles {
    pub(crate) fn load(step: &Step, base_dir: &Path) -> Result<Self, TarnError> {
        let mut files = HashMap::new();
        let polled = step.poll.iter().flat_map(|poll| poll.conditions());
        for assertion in step.assertions.iter().chain(polled.map(|(_, c)| c)) {
            for spec in assertion.body.iter().flat_map(|body| body.values()) {
                let Some(path) = spec
                    .as_mapping()
                    .and_then(|map| map.get("schema_file"))
                    .and_then(serde_yaml::Value::as_str)
                else {
                    continue;
                };
                if !files.contains_key(path) {
                    files.insert(path.to_string(), read_schema_file(&base_dir.join(path))?);
                }
            }
        }
        Ok(SchemaFiles(files))
    }

    /// `assertion` with each `schema_file: PATH` replaced by the schema
    /// read from it, as `schema:`.
    pub(crate) fn apply(&self, mut assertion: Assertion) -> Assertion {
        for spec in assertion.body.iter_mut().flat_map(|body| body.values_mut()) {
            let Some(map) = spec.as_mapping_mut() else {
                continue;
            };
            let schema = map
                .get("schema_file")
                .and_then(serde_yaml::Value::as_str)
                .and_then(|path| self.0.get(path));
            if let Some(schema) = schema.cloned() {
                map.remove("schema_file");
                map.insert("schema".into(), schema);
            }
        }
        assertion
    }
}

/// A `schema_file`: JSON or YAML.
fn read_schema_file(full_path: &Path) -> Result<serde_yaml::Value, TarnError> {
    let text = std::fs::read_to_string(full_path).map_err(|e| {
        TarnError::Config(format!(
            "Failed to read schema_file '{}': {}",
            full_path.display(),
            e
        ))
    })?;
    serde_yaml::from_str(&text).map_err(|e| {
        TarnError::Config(format!(
            "schema_file '{}' is not JSON or YAML: {}",
            full_path.display(),
            e
        ))
    })
}

/// How a poll is bounded, for messages: `interval: 2s, max_attempts: 10,
/// timeout: 30s`.
fn poll_limits(poll: &crate::model::PollConfig) -> String {
    let mut limits = format!("interval: {}", poll.interval);
    if let Some(max) = poll.max_attempts {
        limits.push_str(&format!(", max_attempts: {max}"));
    }
    if let Some(timeout) = &poll.timeout {
        limits.push_str(&format!(", timeout: {timeout}"));
    }
    limits
}

/// The waits between a step's retries: `retry_delay` (default 100ms)
/// grown by `retry_backoff`, the step's or else the file's defaults.
struct RetryWait {
    delay_ms: u64,
    backoff: crate::model::RetryBackoff,
}

impl RetryWait {
    const DEFAULT_DELAY_MS: u64 = 100;

    fn of(step: &Step, test_file: &TestFile) -> Self {
        let defaults = test_file.defaults.as_ref();
        let delay_ms = step
            .retry_delay
            .as_deref()
            .or_else(|| defaults.and_then(|d| d.retry_delay.as_deref()))
            .and_then(parse_delay)
            .unwrap_or(Self::DEFAULT_DELAY_MS);
        let backoff = step
            .retry_backoff
            .or_else(|| defaults.and_then(|d| d.retry_backoff))
            .unwrap_or_default();
        RetryWait { delay_ms, backoff }
    }

    fn before_retry(&self, retry: u32) {
        std::thread::sleep(std::time::Duration::from_millis(
            self.backoff.wait_ms(self.delay_ms, retry),
        ));
    }
}

/// Read a JSON request body from a `body_file`. The content is parsed as
/// JSON, then interpolated with [`interpolation::interpolate_json`] so it
/// behaves identically to an inline `body`. Failures (missing/unreadable
/// file, invalid JSON) become [`TarnError::Config`] so the runner reports a
/// parse-category step failure instead of aborting the run.
fn load_json_body_file(full_path: &Path, ctx: &Context) -> Result<serde_json::Value, TarnError> {
    let raw = String::from_utf8(read_body_file(full_path)?)
        .map_err(|_| not_json_body_file(full_path, "it is not UTF-8 text".to_string()))?;
    let parsed: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| not_json_body_file(full_path, e.to_string()))?;
    Ok(interpolation::interpolate_json(&parsed, ctx))
}

fn not_json_body_file(full_path: &Path, reason: String) -> TarnError {
    TarnError::Config(format!(
        "body_file '{}' is not valid JSON: {}. Without a Content-Type header, or with a JSON one, \
         the file must hold JSON; to send it as it is, set its Content-Type \
         (for example `application/octet-stream` or `application/xml`)",
        full_path.display(),
        reason
    ))
}

fn execute_prepared_request(
    client: &http::HttpClient,
    step: &Step,
    request: &PreparedRequest,
    base_dir: &Path,
    cookies: Option<http::CookieSession<'_>>,
) -> Result<http::HttpResponse, TarnError> {
    let body = if let Some(ref multipart) = request.multipart {
        http::RequestBody::Multipart {
            body: multipart,
            base_dir,
        }
    } else if let Some(ref form) = request.form {
        http::RequestBody::Form(form)
    } else if let Some(ref verbatim) = request.verbatim {
        http::RequestBody::Raw(&verbatim.bytes)
    } else if let Some(ref body) = request.body {
        http::RequestBody::Json(body)
    } else {
        http::RequestBody::Empty
    };
    http::send(
        client,
        &step.request().method,
        &request.url,
        &request.headers,
        body,
        request.transport,
        cookies,
    )
}

/// The cookie jar a step's request follows redirects with: the step's
/// jar when cookies are enabled, created on first use.
fn cookie_session<'a>(
    jar_name: Option<&String>,
    cookie_jars: &'a mut HashMap<String, CookieJar>,
    request: &PreparedRequest,
) -> Option<http::CookieSession<'a>> {
    jar_name.map(|name| http::CookieSession {
        jar: cookie_jars.entry(name.clone()).or_default(),
        manages_cookie_header: !request.user_cookie_header,
    })
}

/// Run a single step: interpolate, execute HTTP request, run assertions, extract captures.
/// Supports retries, polling, GraphQL, multipart, Lua scripts, step-level timeout, delay, verbose, dry-run.
/// Capture failures are handled gracefully — the step is marked as failed instead of aborting the run.
fn run_step(step: &Step, file: FileEnv<'_>, state: StepState<'_>) -> Result<StepResult, TarnError> {
    // NAZ-415: run the step, then lift any shape-drift diagnosis
    // attached to a failing body/capture assertion onto the
    // step-level `response_shape_mismatch` field. The inner function
    // is the historical body of this fn — this wrapper exists so
    // every return path is post-processed in exactly one place.
    let mut observed = None;
    let mut result = run_step_inner(step, file, state, &mut observed)?;
    result.openapi = observed;
    Ok(lift_shape_diagnosis(result))
}

/// `observed` is set to the operation the last answered request
/// belongs to.
fn run_step_inner(
    step: &Step,
    file: FileEnv<'_>,
    state: StepState<'_>,
    observed: &mut Option<ObservedOperation>,
) -> Result<StepResult, TarnError> {
    let FileEnv {
        test_file,
        redaction,
        client,
        opts,
        cookies_enabled,
        base_dir,
        ..
    } = file;
    let StepState {
        captures,
        optional_unset,
        redacted_values,
        cookie_jars,
    } = state;
    // Evaluate `if:` / `unless:` before anything else so a falsy gate
    // produces a clean skipped step without spending a delay or
    // preparing a request. Interpolation uses the same context as a
    // normal request so `{{ capture.x }}` / `{{ env.y }}` work, and
    // `optional_unset` is honored — an optional capture that never set
    // correctly evaluates to a falsy empty string rather than the raw
    // `{{ capture.x }}` placeholder.
    if let Some(skipped) = evaluate_step_condition(step, || file.context(captures, optional_unset))
    {
        return Ok(skipped);
    }

    // Apply delay: step-level > defaults > none
    // A dry run sends nothing, so there is nothing to wait for.
    if let Some(delay) = step_delay(step, test_file).filter(|_| !opts.dry_run) {
        std::thread::sleep(delay);
    }

    // NAZ-464: shell `command:` steps. Routed before HTTP setup so
    // they never trip cookie / multipart / capture-prep machinery.
    if step.is_command() {
        return Ok(run_command_step(
            step,
            file,
            StepState {
                captures,
                optional_unset,
                redacted_values,
                cookie_jars,
            },
        ));
    }

    // Resolve which cookie jar to use (None = disabled)
    let jar_name = if cookies_enabled {
        resolve_jar_name(step)
    } else {
        None
    };

    // Dry run: show what would be sent and stop. Handled before poll
    // dispatch so polling steps never send real requests either.
    if opts.dry_run {
        let mut request = file.prepare(
            step,
            captures,
            optional_unset,
            jar_name
                .as_ref()
                .and_then(|name| cookie_jars.get(name.as_str())),
        );
        for secret in &request.secrets {
            insert_redacted_value(secret, redacted_values);
        }
        let request_info = build_request_info(step, &request, base_dir);
        if let Some(error) = request.body_error.take() {
            return Ok(runtime_failure_step(step, 0, request_info, error));
        }
        return Ok(dry_run_step(
            step,
            &request,
            request_info,
            redaction,
            redacted_values,
        ));
    }

    // Dispatch to poll mode if configured
    if let Some(ref poll) = step.poll {
        return run_step_poll(
            step,
            poll,
            file,
            StepState {
                captures,
                optional_unset,
                redacted_values,
                cookie_jars,
            },
            observed,
        );
    }

    let mut request = file.prepare(
        step,
        captures,
        optional_unset,
        jar_name
            .as_ref()
            .and_then(|name| cookie_jars.get(name.as_str())),
    );
    for secret in &request.secrets {
        insert_redacted_value(secret, redacted_values);
    }
    let mut request_info = build_request_info(step, &request, base_dir);

    // A `body_file` that could not be read or parsed fails this step (with
    // full request context) rather than aborting the run — same posture as
    // a transport error.
    if let Some(error) = request.body_error.take() {
        return Ok(runtime_failure_step(step, 0, request_info, error));
    }
    let schema_files = match SchemaFiles::load(step, base_dir) {
        Ok(files) => files,
        Err(error) => return Ok(runtime_failure_step(step, 0, request_info, error)),
    };

    // Check for unresolved template expressions (e.g. failed captures, missing env vars).
    // Classify against the live context so a reference to an
    // optional-and-unset capture surfaces a distinct error message
    // instead of the generic "unresolved template" fallback — the
    // shape of the report's failure message is load-bearing for users
    // debugging missing captures.
    if let Some(result) = unresolved_template_step(step, &request, &request_info, &request.ctx) {
        return Ok(result);
    }
    if let Err(error) = request.authorize(&mut request_info, &file, redacted_values) {
        return Ok(runtime_failure_step(step, 0, request_info, error));
    }

    // Verbose: print request details
    if opts.verbose {
        eprintln!(
            "  --> {} {} (timeout: {})",
            step.request().method,
            masked(&request.url, redaction, redacted_values),
            format_transport(request.transport)
        );
    }

    // Resolve retries: step-level > defaults > 0
    let max_retries = step
        .retries
        .or_else(|| test_file.defaults.as_ref().and_then(|d| d.retries))
        .unwrap_or(0);
    let retry_wait = RetryWait::of(step, test_file);

    // Execute with retries
    let mut last_result = None;
    for attempt in 0..=max_retries {
        let response = execute_prepared_request(
            client,
            step,
            &request,
            base_dir,
            cookie_session(jar_name.as_ref(), cookie_jars, &request),
        );

        let response = match response {
            Ok(response) => response,
            Err(error) => {
                if opts.verbose {
                    eprintln!("  !! {}", error);
                }
                if attempt < max_retries {
                    retry_wait.before_retry(attempt + 1);
                    continue;
                }
                return Ok(runtime_failure_step(step, 0, request_info.clone(), error));
            }
        };

        // Capture cookies from response into the appropriate jar
        if let Some(ref name) = jar_name {
            let jar = cookie_jars.entry(name.clone()).or_default();
            jar.capture_from_response(&response.url, &response.raw_headers);
        }

        record_redacted_capture_candidates(
            &response,
            &step.capture,
            redaction,
            redacted_values,
            &request.ctx,
        );

        if opts.verbose {
            eprintln!("  <-- {} ({}ms)", response.status, response.duration_ms);
            if max_retries > 0 && attempt > 0 {
                eprintln!("      (retry {}/{})", attempt, max_retries);
            }
        }

        let assertion_results = check_response(
            step,
            &schema_files,
            &request.ctx,
            file.contract,
            &response,
            observed,
        );

        let passed = assertion_results.iter().all(|a| a.passed);

        if passed {
            let resp_status = response.status;
            let resp_summary = summarize_response(&response);

            // Extract captures on success — graceful failure (P0 fix).
            // `optional:` / `default:` / `when:` captures that legally
            // miss come back in `optional_unset` so later steps can
            // reference them without triggering an unresolved-template
            // failure.
            let mut captured_keys = Vec::new();
            let capture_result = if !step.capture.is_empty() {
                match capture::extract_captures(
                    &capture::ResponseView {
                        status: response.status,
                        url: &response.url,
                        body: &response.body,
                        headers: &response.headers,
                        raw_headers: &response.raw_headers,
                    },
                    &step.capture,
                    &request.ctx,
                ) {
                    Ok(extraction) => {
                        captured_keys = extraction.values.keys().cloned().collect();
                        record_redacted_named_values(
                            &extraction.values,
                            redaction,
                            redacted_values,
                        );
                        captures.extend(extraction.values);
                        for name in extraction.optional_unset {
                            // New optional-unset declarations shadow any
                            // stale concrete value from an earlier step
                            // — the contract is "this step's optional
                            // capture produced no value".
                            captures.remove(&name);
                            optional_unset.insert(name);
                        }
                        None
                    }
                    Err(e) => Some(e),
                }
            } else {
                None
            };

            // If capture failed, mark step as failed instead of aborting
            if let Some(capture_err) = capture_result {
                let mut all_assertions = assertion_results;
                // NAZ-415: if the first failing JSONPath capture missed on
                // an object response, attach a shape-drift diagnosis so
                // the lift pass can surface it at the step level.
                let mut capture_assertion = AssertionResult::fail(
                    "capture",
                    "successful extraction",
                    "extraction failed",
                    format!("{}", capture_err),
                );
                if let Some(diag) =
                    diagnose_capture_shape_drift(&step.capture, &response.body, &request.ctx)
                {
                    capture_assertion = capture_assertion.with_shape_diagnosis(diag);
                }
                all_assertions.push(capture_assertion);
                return Ok(StepResult {
                    name: step.name.clone(),
                    description: step.description.clone(),
                    debug: step.debug,
                    passed: false,
                    duration_ms: response.duration_ms,
                    assertion_results: all_assertions,
                    request_info: Some(request_info.clone()),
                    response_info: Some(ResponseInfo {
                        status: response.status,
                        headers: response.headers,
                        body: Some(response.body),
                    }),
                    error_category: Some(FailureCategory::CaptureError),
                    response_status: Some(resp_status),
                    response_summary: Some(resp_summary),
                    captures_set: vec![],
                    location: step.location.clone(),
                    response_shape_mismatch: None,
                    ..Default::default()
                });
            }

            // Run Lua script if present
            let (all_assertions, all_passed) = run_script_if_present(
                step,
                &response,
                captures,
                assertion_results,
                redaction,
                redacted_values,
            );

            // Always populate response_info so the fixture writer can
            // persist passing responses (for debug / diff / hover in the
            // LSP). Render-time gates in the JSON/LLM formatters decide
            // whether a passing step actually surfaces its response in
            // the CLI output (honors `--verbose-responses` and
            // step-level `debug: true`).
            let response_info = Some(build_response_info(&response, opts.max_body_bytes));

            return Ok(StepResult {
                name: step.name.clone(),
                description: step.description.clone(),
                debug: step.debug,
                passed: all_passed,
                duration_ms: response.duration_ms,
                assertion_results: all_assertions,
                request_info: Some(request_info.clone()),
                response_info,
                error_category: if all_passed {
                    None
                } else {
                    Some(FailureCategory::AssertionFailed)
                },
                response_status: Some(resp_status),
                response_summary: Some(resp_summary),
                captures_set: captured_keys,
                location: step.location.clone(),
                response_shape_mismatch: None,
                ..Default::default()
            });
        }

        last_result = Some((response, assertion_results));

        if attempt < max_retries {
            retry_wait.before_retry(attempt + 1);
        }
    }

    // All attempts failed
    let (response, assertion_results) = last_result.unwrap();
    let resp_status = response.status;
    let resp_summary = summarize_response(&response);

    Ok(StepResult {
        name: step.name.clone(),
        description: step.description.clone(),
        debug: step.debug,
        passed: false,
        duration_ms: response.duration_ms,
        assertion_results,
        request_info: Some(request_info),
        response_info: Some(ResponseInfo {
            status: response.status,
            headers: response.headers,
            body: Some(response.body),
        }),
        error_category: Some(FailureCategory::AssertionFailed),
        response_status: Some(resp_status),
        response_summary: Some(resp_summary),
        captures_set: vec![],
        location: step.location.clone(),
        response_shape_mismatch: None,
        ..Default::default()
    })
}

/// The step's assertions on `response`, the OpenAPI check included.
fn check_response(
    step: &Step,
    schema_files: &SchemaFiles,
    ctx: &Context,
    contract: Option<&Contract>,
    response: &http::HttpResponse,
    observed: &mut Option<ObservedOperation>,
) -> Vec<AssertionResult> {
    let mut results = match &step.assertions {
        Some(assertion) => {
            let interpolated = schema_files.apply(interpolate_assertion(assertion, ctx));
            assert::run_assertions(&interpolated, response)
        }
        None => vec![],
    };
    if let Some(contract) = contract {
        let (operation, result) = contract.observe(step.assertions.as_ref(), response);
        *observed = Some(operation);
        results.extend(result);
    }
    stamp_assertion_locations(step, results)
}

/// Execute a step with polling: re-execute until `poll.until` assertions
/// pass, or fail the step as soon as those of `poll.fail_when` do.
fn run_step_poll(
    step: &Step,
    poll: &PollConfig,
    file: FileEnv<'_>,
    state: StepState<'_>,
    observed: &mut Option<ObservedOperation>,
) -> Result<StepResult, TarnError> {
    let FileEnv {
        redaction,
        client,
        opts,
        cookies_enabled,
        base_dir,
        ..
    } = file;
    let StepState {
        captures,
        optional_unset,
        redacted_values,
        cookie_jars,
    } = state;
    let interval_ms = parse_delay(&poll.interval).unwrap_or(1000);
    let timeout_ms = poll.timeout.as_deref().and_then(parse_delay);
    let jar_name = if cookies_enabled {
        resolve_jar_name(step)
    } else {
        None
    };

    // Persist enough context from each attempt so that a timeout can
    // emit a real diagnostic instead of "Polling timed out after N
    // attempts". NAZ-339: users cannot tell a real product bug from a
    // brittle assertion or slow eventual consistency without the final
    // observed value. We capture both the first and last attempts so the
    // timeout report can flag whether the system is making progress
    // (`"pending" → "ready"`, changing) or actually stuck.
    let mut first_snapshot: Option<PollSnapshot> = None;
    let mut last_snapshot: Option<PollSnapshot> = None;
    let poll_started = std::time::Instant::now();

    for attempt in 0..poll.max_attempts.unwrap_or(u32::MAX) {
        if attempt > 0 {
            // No attempt starts once the wait for it would pass the
            // timeout.
            let elapsed_ms = poll_started.elapsed().as_millis();
            if timeout_ms
                .is_some_and(|limit| elapsed_ms + u128::from(interval_ms) > u128::from(limit))
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(interval_ms));
        }

        let mut request = file.prepare(
            step,
            captures,
            optional_unset,
            jar_name
                .as_ref()
                .and_then(|name| cookie_jars.get(name.as_str())),
        );
        for secret in &request.secrets {
            insert_redacted_value(secret, redacted_values);
        }
        let mut request_info = build_request_info(step, &request, base_dir);

        // A broken `body_file` or `schema_file` fails the step instead
        // of aborting the poll.
        if let Some(error) = request.body_error.take() {
            return Ok(runtime_failure_step(step, 0, request_info, error));
        }
        let schema_files = match SchemaFiles::load(step, base_dir) {
            Ok(files) => files,
            Err(error) => return Ok(runtime_failure_step(step, 0, request_info, error)),
        };

        // Check for unresolved template expressions before sending.
        // Shares its classification with the non-poll path so a single
        // optional-unset message wording serves both entry points.
        if let Some(result) = unresolved_template_step(step, &request, &request_info, &request.ctx)
        {
            return Ok(result);
        }
        if let Err(error) = request.authorize(&mut request_info, &file, redacted_values) {
            return Ok(runtime_failure_step(step, 0, request_info, error));
        }

        if opts.verbose {
            let of = poll
                .max_attempts
                .map(|max| format!("/{max}"))
                .unwrap_or_default();
            eprintln!(
                "  [poll {}{of}] {} {}",
                attempt + 1,
                step.request().method,
                masked(&request.url, redaction, redacted_values)
            );
        }

        let response = execute_prepared_request(
            client,
            step,
            &request,
            base_dir,
            cookie_session(jar_name.as_ref(), cookie_jars, &request),
        );

        let response = match response {
            Ok(response) => response,
            Err(error) => return Ok(runtime_failure_step(step, 0, request_info, error)),
        };

        // Capture cookies into the appropriate jar
        if let Some(ref name) = jar_name {
            let jar = cookie_jars.entry(name.clone()).or_default();
            jar.capture_from_response(&response.url, &response.raw_headers);
        }

        record_redacted_capture_candidates(
            &response,
            &step.capture,
            redaction,
            redacted_values,
            &request.ctx,
        );

        if let Some(contract) = file.contract {
            *observed = Some(contract.observe(None, &response).0);
        }
        let check = |condition: &Assertion| {
            let interpolated = schema_files.apply(interpolate_assertion(condition, &request.ctx));
            let mut results = assert::run_assertions(&interpolated, &response);
            let contract = file.contract;
            results.extend(contract.and_then(|c| c.check_condition(condition, &response)));
            results
        };
        let until_results = check(&poll.until);
        let until_passed = until_results.iter().all(|a| a.passed);

        // Snapshot this attempt in case it turns out to be the final one.
        // We clone the response info pieces that are cheap (headers, url,
        // body) rather than holding a ref — the response is consumed on
        // each iteration, and on timeout we want the last attempt's data
        // even though the loop has moved on.
        let snapshot = PollSnapshot {
            attempt_index: attempt,
            response_status: response.status,
            response_summary: summarize_response(&response),
            response_info: ResponseInfo {
                status: response.status,
                headers: response.headers.clone(),
                body: Some(response.body.clone()),
            },
            request_info: request_info.clone(),
            until_results,
        };

        // Before `until`: a response that is both is a failure.
        let fail_when = poll.fail_when.as_ref().map(check).unwrap_or_default();
        if !fail_when.is_empty() && fail_when.iter().all(|a| a.passed) {
            let elapsed_ms = elapsed_ms_since(poll_started);
            return Ok(poll_stopped_step(step, snapshot, &fail_when, elapsed_ms));
        }

        if first_snapshot.is_none() {
            first_snapshot = Some(snapshot.clone());
        }
        last_snapshot = Some(snapshot);

        if until_passed {
            // Condition met — run the step's own assertions
            let assertion_results = check_response(
                step,
                &schema_files,
                &request.ctx,
                file.contract,
                &response,
                observed,
            );

            let passed = assertion_results.iter().all(|a| a.passed);

            let resp_status = response.status;
            let resp_summary = summarize_response(&response);

            // Extract captures — graceful failure
            let mut captured_keys = Vec::new();
            if passed && !step.capture.is_empty() {
                match capture::extract_captures(
                    &capture::ResponseView {
                        status: response.status,
                        url: &response.url,
                        body: &response.body,
                        headers: &response.headers,
                        raw_headers: &response.raw_headers,
                    },
                    &step.capture,
                    &request.ctx,
                ) {
                    Ok(extraction) => {
                        captured_keys = extraction.values.keys().cloned().collect();
                        record_redacted_named_values(
                            &extraction.values,
                            redaction,
                            redacted_values,
                        );
                        captures.extend(extraction.values);
                        for name in extraction.optional_unset {
                            captures.remove(&name);
                            optional_unset.insert(name);
                        }
                    }
                    Err(e) => {
                        let mut all_assertions = assertion_results;
                        all_assertions.push(AssertionResult::fail(
                            "capture",
                            "successful extraction",
                            "extraction failed",
                            format!("{}", e),
                        ));
                        return Ok(StepResult {
                            name: step.name.clone(),
                            description: step.description.clone(),
                            debug: step.debug,
                            passed: false,
                            duration_ms: response.duration_ms,
                            assertion_results: all_assertions,
                            request_info: Some(request_info.clone()),
                            response_info: Some(ResponseInfo {
                                status: response.status,
                                headers: response.headers,
                                body: Some(response.body),
                            }),
                            error_category: Some(FailureCategory::CaptureError),
                            response_status: Some(resp_status),
                            response_summary: Some(resp_summary),
                            captures_set: vec![],
                            location: step.location.clone(),
                            response_shape_mismatch: None,
                            ..Default::default()
                        });
                    }
                }
            }

            // Run Lua script if present
            let (all_assertions, all_passed) = run_script_if_present(
                step,
                &response,
                captures,
                assertion_results,
                redaction,
                redacted_values,
            );

            // Always populate response_info so the fixture writer has
            // data for passing polled steps too. Render-time gates
            // decide whether the CLI output surfaces the response.
            let response_info = Some(build_response_info(&response, opts.max_body_bytes));

            return Ok(StepResult {
                name: step.name.clone(),
                description: step.description.clone(),
                debug: step.debug,
                passed: all_passed,
                duration_ms: response.duration_ms,
                assertion_results: all_assertions,
                request_info: Some(request_info.clone()),
                response_info,
                error_category: if all_passed {
                    None
                } else {
                    Some(FailureCategory::AssertionFailed)
                },
                response_status: Some(resp_status),
                response_summary: Some(resp_summary),
                captures_set: captured_keys,
                location: step.location.clone(),
                response_shape_mismatch: None,
                ..Default::default()
            });
        }
    }

    // Wall-clock time spent polling, attempts and intervals included.
    let elapsed_ms = elapsed_ms_since(poll_started);

    // Polling timed out. Build a diagnostic that captures the final
    // observed state plus a first-vs-last progress comparison so users
    // can tell an actually-stuck system apart from a brittle assertion
    // or slow eventual consistency.
    let last = match last_snapshot {
        Some(s) => s,
        None => {
            // poll.max_attempts == 0 is the only way we never entered the
            // loop body; fall back to the original minimal message.
            return Ok(StepResult {
                name: step.name.clone(),
                description: step.description.clone(),
                debug: step.debug,
                passed: false,
                duration_ms: elapsed_ms,
                assertion_results: vec![AssertionResult::fail(
                    "poll",
                    "condition met",
                    "not met after 0 attempts",
                    format!("Polling made no attempt ({})", poll_limits(poll)),
                )],
                request_info: None,
                response_info: None,
                error_category: Some(FailureCategory::Timeout),
                response_status: None,
                response_summary: None,
                captures_set: vec![],
                location: step.location.clone(),
                response_shape_mismatch: None,
                ..Default::default()
            });
        }
    };

    let mut assertion_results: Vec<AssertionResult> = Vec::new();
    let attempts = last.attempt_index + 1;
    assertion_results.push(AssertionResult::fail(
        "poll",
        "condition met",
        format!("not met after {attempts} attempts"),
        format!(
            "Polling timed out after {attempts} attempts in {} ({}). Last response: HTTP {}.",
            crate::duration::format_ms(elapsed_ms),
            poll_limits(poll),
            last.response_summary
        ),
    ));

    assertion_results.extend(last.unmet());

    // First-vs-last comparison: when the actual value changed between
    // attempts, the system is making progress but not reaching the
    // expected state — a strong hint that the assertion is too strict
    // rather than the endpoint being broken. When it stayed the same,
    // the system is actually stuck.
    if let Some(first) = first_snapshot {
        if first.attempt_index != last.attempt_index {
            for (i, last_res) in last.until_results.iter().enumerate() {
                if last_res.passed {
                    continue;
                }
                let first_actual = first
                    .until_results
                    .get(i)
                    .map(|r| r.actual.as_str())
                    .unwrap_or("<unknown>");
                let progress_label = if first_actual == last_res.actual {
                    "unchanged"
                } else {
                    "changed"
                };
                assertion_results.push(AssertionResult::fail(
                    format!("poll progress: {}", last_res.assertion),
                    first_actual.to_string(),
                    last_res.actual.clone(),
                    format!(
                        "{} across {} attempts: first {:?}, last {:?}",
                        progress_label,
                        last.attempt_index + 1,
                        first_actual,
                        last_res.actual
                    ),
                ));
            }
        }
    }

    let category = FailureCategory::Timeout;
    Ok(last.failed_step(step, category, assertion_results, elapsed_ms))
}

fn elapsed_ms_since(started: std::time::Instant) -> u64 {
    started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64
}

/// The result of a polling step whose `fail_when` conditions, `met`, all
/// passed on the attempt of `last`.
fn poll_stopped_step(
    step: &Step,
    last: PollSnapshot,
    met: &[AssertionResult],
    elapsed_ms: u64,
) -> StepResult {
    let attempt = last.attempt_index + 1;
    let met: Vec<String> = met
        .iter()
        .map(|a| format!("{} is {}", a.assertion, a.actual))
        .collect();
    let mut assertion_results = vec![AssertionResult::fail(
        "poll",
        "`fail_when` not met",
        format!("met on attempt {attempt}"),
        format!(
            "Polling stopped on attempt {attempt} after {}: `fail_when` is met ({}). Last response: HTTP {}.",
            crate::duration::format_ms(elapsed_ms),
            met.join(", "),
            last.response_summary
        ),
    )];
    assertion_results.extend(last.unmet());
    let category = FailureCategory::AssertionFailed;
    last.failed_step(step, category, assertion_results, elapsed_ms)
}

/// Per-attempt state we need to carry across iterations so that a poll
/// timeout can report the final observed value and whether the system
/// was making progress between attempts. Clone-heavy because attempts
/// are sparse and poll intervals typically dominate the total runtime;
/// the allocation is cheap compared to the HTTP round-trip.
#[derive(Debug, Clone)]
struct PollSnapshot {
    /// 0-based attempt index — used to decide whether first/last are
    /// the same snapshot (single-attempt poll).
    attempt_index: u32,
    response_status: u16,
    response_summary: String,
    response_info: ResponseInfo,
    request_info: RequestInfo,
    /// Per-predicate assertion results from the `poll.until` check on
    /// this attempt; their `actual` field is the observed value at each
    /// JSONPath.
    until_results: Vec<AssertionResult>,
}

impl PollSnapshot {
    /// The `until` conditions this attempt did not meet, for the report
    /// to show the actual value of each. Those it met are left out: a
    /// passed assertion under a failed poll would look confusing.
    fn unmet(&self) -> impl Iterator<Item = AssertionResult> + '_ {
        let unmet = self.until_results.iter().filter(|r| !r.passed);
        unmet.cloned().map(|mut result| {
            result.assertion = format!("poll final: {}", result.assertion);
            result
        })
    }

    /// The result of a poll that failed with this as its last attempt.
    fn failed_step(
        self,
        step: &Step,
        category: FailureCategory,
        assertion_results: Vec<AssertionResult>,
        elapsed_ms: u64,
    ) -> StepResult {
        StepResult {
            name: step.name.clone(),
            description: step.description.clone(),
            debug: step.debug,
            passed: false,
            duration_ms: elapsed_ms,
            assertion_results,
            request_info: Some(self.request_info),
            response_info: Some(self.response_info),
            error_category: Some(category),
            response_status: Some(self.response_status),
            response_summary: Some(self.response_summary),
            location: step.location.clone(),
            ..Default::default()
        }
    }
}

/// Run Lua script after HTTP step if `script:` field is present.
/// Returns combined assertion results and overall pass/fail. A script
/// that fails to load or raises an error fails this step with a
/// `script` assertion; it never aborts the run, so later files and the
/// file's teardown still execute.
pub(crate) fn run_script_if_present(
    step: &Step,
    response: &http::HttpResponse,
    captures: &mut HashMap<String, serde_json::Value>,
    mut assertion_results: Vec<AssertionResult>,
    redaction: &RedactionConfig,
    redacted_values: &mut BTreeSet<String>,
) -> (Vec<AssertionResult>, bool) {
    if let Some(ref script) = step.script {
        match scripting::run_script(script, response, captures, &step.name) {
            Ok(script_result) => {
                record_redacted_named_values(&script_result.captures, redaction, redacted_values);
                captures.extend(script_result.captures);
                assertion_results.extend(script_result.assertion_results);
            }
            Err(error) => assertion_results.push(AssertionResult::fail(
                "script",
                "script runs without error",
                "script error",
                error.to_string(),
            )),
        }
    }
    let passed = assertion_results.iter().all(|a| a.passed);
    (assertion_results, passed)
}

/// Generate a brief summary of an HTTP response for AI-friendly output.
fn summarize_response(response: &http::HttpResponse) -> String {
    let status_text = match response.status {
        200 => "200 OK",
        201 => "201 Created",
        204 => "204 No Content",
        301 => "301 Moved",
        302 => "302 Found",
        304 => "304 Not Modified",
        400 => "400 Bad Request",
        401 => "401 Unauthorized",
        403 => "403 Forbidden",
        404 => "404 Not Found",
        409 => "409 Conflict",
        422 => "422 Unprocessable Entity",
        429 => "429 Too Many Requests",
        500 => "500 Internal Server Error",
        502 => "502 Bad Gateway",
        503 => "503 Service Unavailable",
        code => return format_response_summary(code, &response.body),
    };

    let body_hint = body_shape_hint(&response.body);
    if body_hint.is_empty() {
        status_text.to_string()
    } else {
        format!("{}: {}", status_text, body_hint)
    }
}

fn format_response_summary(status: u16, body: &serde_json::Value) -> String {
    let body_hint = body_shape_hint(body);
    if body_hint.is_empty() {
        format!("{}", status)
    } else {
        format!("{}: {}", status, body_hint)
    }
}

fn body_shape_hint(body: &serde_json::Value) -> String {
    match body {
        serde_json::Value::Array(arr) => format!("Array[{}]", arr.len()),
        serde_json::Value::Object(obj) => {
            if let Some(serde_json::Value::String(msg)) = obj.get("message") {
                truncate_str(msg, 80).to_string()
            } else if let Some(serde_json::Value::String(err)) = obj.get("error") {
                truncate_str(err, 80).to_string()
            } else {
                format!("Object{{{} keys}}", obj.len())
            }
        }
        serde_json::Value::String(s) => truncate_str(s, 80).to_string(),
        serde_json::Value::Null => String::new(),
        other => truncate_str(&other.to_string(), 80).to_string(),
    }
}

fn truncate_str(s: &str, max_len: usize) -> &str {
    if s.len() <= max_len {
        s
    } else {
        let end = s.floor_char_boundary(max_len.saturating_sub(3));
        // We return the truncated portion; caller may append "..."
        &s[..end]
    }
}

/// Interpolate template expressions within assertion values.
pub(crate) fn interpolate_assertion(assertion: &Assertion, ctx: &Context) -> Assertion {
    let mut result = assertion.clone();

    // Interpolate header assertion values
    if let Some(ref headers) = assertion.headers {
        result.headers = Some(
            headers
                .iter()
                .map(|(name, expected)| {
                    let expected = match expected {
                        crate::model::HeaderAssertion::Value(spec) => {
                            crate::model::HeaderAssertion::Value(interpolation::interpolate(
                                spec, ctx,
                            ))
                        }
                        presence => presence.clone(),
                    };
                    (name.clone(), expected)
                })
                .collect(),
        );
    }

    // Interpolate body assertion values (YAML values containing {{ }})
    if let Some(ref body) = assertion.body {
        let interpolated: indexmap::IndexMap<String, serde_yaml::Value> = body
            .iter()
            .map(|(k, v)| (k.clone(), interpolation::interpolate_yaml(v, ctx)))
            .collect();
        result.body = Some(interpolated);
    }

    let text = |spec: &Option<String>| {
        spec.as_ref()
            .map(|spec| interpolation::interpolate(spec, ctx))
    };
    result.duration = text(&assertion.duration);
    result.ttfb = text(&assertion.ttfb);
    if let Some(ref certificate) = assertion.certificate {
        result.certificate = Some(crate::model::CertificateAssertion {
            expires_in: text(&certificate.expires_in),
            subject: text(&certificate.subject),
            issuer: text(&certificate.issuer),
            dns_name: text(&certificate.dns_name),
        });
    }

    if let Some(ref redirect) = assertion.redirect {
        result.redirect = Some(crate::model::RedirectAssertion {
            url: redirect
                .url
                .as_ref()
                .map(|url| interpolation::interpolate(url, ctx)),
            count: redirect.count,
        });
    }

    result
}

/// [`interpolate_assertion`], with every `{{ ... }}` reference it could
/// not resolve: in header values, body assertion values (at any depth),
/// the duration, TTFB and certificate specs and the redirect URL.
pub(crate) fn interpolate_assertion_checked(
    assertion: &Assertion,
    ctx: &Context,
) -> (Assertion, Vec<String>) {
    ctx.collect_unresolved(|| interpolate_assertion(assertion, ctx))
}

/// Direction given by a debug session callback after each step outcome.
///
/// Returned by the closure passed to [`run_test_steps`]. The runner reads
/// this value after each step's [`StepOutcome`] and decides whether to
/// advance to the next step, re-run the current one without advancing, or
/// abort the remaining steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepControl {
    /// Advance to the next step (or stop if the test is finished).
    Continue,
    /// Re-run the current step without advancing the index. Captures and
    /// cookies survive the retry so late-attempt success can still feed
    /// downstream steps.
    Retry,
    /// Abort the remaining steps. The session finishes with
    /// whatever step results have accumulated up to this point.
    Stop,
}

/// Phase identifier so callbacks (and the LSP debug UI) can tell a setup
/// step apart from a "real" test step or a teardown step. The runner
/// emits setup/teardown outcomes too so the debugger can surface captures
/// and responses from shared fixtures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepPhase {
    /// A step in the file's `setup:` block.
    Setup,
    /// A step inside the targeted test (`tests.<name>.steps` or the
    /// file-level flat `steps:`).
    Test,
    /// A step in the file's `teardown:` block. Teardown is emitted even if
    /// a previous step triggered [`StepControl::Stop`] so users can still
    /// see clean-up results.
    Teardown,
    /// A step in the targeted test's own `teardown:` block
    /// (`tests.<name>.teardown`), run after the test's steps.
    TestTeardown,
}

impl StepPhase {
    /// `setup`, `test`, `teardown` or `test_teardown`, as reports and
    /// events name it.
    pub fn as_str(self) -> &'static str {
        match self {
            StepPhase::Setup => "setup",
            StepPhase::Test => "test",
            StepPhase::Teardown => "teardown",
            StepPhase::TestTeardown => "test_teardown",
        }
    }

    /// Whether `fail_fast_within_test` skips the rest of this phase
    /// after a failed step. Clean-up phases run every step: one failed
    /// delete must not leave the other records behind.
    pub fn stops_at_failure(self) -> bool {
        matches!(self, StepPhase::Setup | StepPhase::Test)
    }

    /// Whether an interrupt skips the steps of this phase not yet
    /// started. Clean-up phases run in full: what the run created is
    /// removed even when it is stopped.
    pub fn stops_at_interrupt(self) -> bool {
        matches!(self, StepPhase::Setup | StepPhase::Test)
    }
}

/// Payload emitted by [`run_test_steps`] between steps. Combines the
/// finished step's raw [`StepResult`], its source phase, and a snapshot of
/// the captures visible after the step ran so the debugger can render a
/// full UI state (captures panel, last-response panel, step counter)
/// without reaching back into runner internals.
#[derive(Debug, Clone)]
pub struct StepOutcome {
    /// Which phase produced this step (setup / test / teardown).
    pub phase: StepPhase,
    /// Zero-based index of the step within its phase's step list.
    pub step_index: usize,
    /// Full `StepResult` — including assertion results, request/response
    /// info, and the list of capture names the step wrote.
    pub result: StepResult,
    /// Snapshot of every capture visible to subsequent steps after this
    /// step finished. Only includes the callers' view of capture state —
    /// the runner's internal machinery (cookies, redaction cache) is not
    /// surfaced here.
    pub captures: HashMap<String, serde_json::Value>,
}

/// Options for [`run_test_steps`]. Separate from [`RunOptions`] because
/// step-by-step runs rarely need parallel cookie jars, multi-file CLI
/// plumbing, etc. — a debug session always targets a single test.
#[derive(Debug, Clone, Default)]
pub struct StepByStepOptions {
    /// Underlying runner options (verbose, dry-run, HTTP transport, etc.).
    pub run: RunOptions,
    /// When true, the teardown phase is skipped. Useful for a debug
    /// session that aborted mid-way and should not mutate external state.
    pub skip_teardown: bool,
    /// When true, the setup phase is skipped. Handy when the caller wants
    /// to single-step through test steps without re-running shared
    /// fixtures — the debugger uses this after a
    /// [`StepControl::Retry`] against a setup step has already rebuilt
    /// the initial state.
    pub skip_setup: bool,
}

/// Outcome of a full step-by-step run. Collected for callers that want
/// to hand the session back to the normal reporting pipeline after a
/// debug session ends.
#[derive(Debug, Clone, Default)]
pub struct StepByStepReport {
    /// Results from setup steps that were actually executed (setup stops
    /// on [`StepControl::Stop`] and does not run when `skip_setup` is
    /// true).
    pub setup_results: Vec<StepResult>,
    /// Results from the targeted test's steps.
    pub test_results: Vec<StepResult>,
    /// Results from the targeted test's own `teardown:` steps.
    pub test_teardown_results: Vec<StepResult>,
    /// Results from the file's teardown steps.
    pub teardown_results: Vec<StepResult>,
    /// The test's captures at the end of the session: the setup's, plus
    /// those its steps and its own teardown set. (The file's teardown
    /// works on the setup's, as in a full run.)
    pub captures: HashMap<String, serde_json::Value>,
    /// True when the callback returned [`StepControl::Stop`] at any
    /// point so the caller can tell an aborted session from a
    /// fully-finished one.
    pub aborted: bool,
}

/// Drive a single test in step-by-step mode, invoking `on_step` after
/// each step completes to decide what to do next.
///
/// The callback receives a [`StepOutcome`] with the finished step's full
/// [`StepResult`] plus a post-step captures snapshot, and returns a
/// [`StepControl`] value that tells the runner whether to advance, retry
/// the current step, or stop.
///
/// This is the core primitive the LSP debug session ([`tarn-lsp`'s
/// `debug_session`]) wraps with channel-based pausing so a human user
/// can step through a Tarn test interactively. The runner here is
/// synchronous: it calls `on_step` inline between steps, and the LSP
/// wrapper turns that inline call into "publish a `tarn/captureState`
/// notification, wait for a `tarn.debug*` command, map it to a
/// `StepControl`".
pub fn run_test_steps<F>(
    test_file: &TestFile,
    file_path: &str,
    env: &HashMap<String, String>,
    test_name: &str,
    opts: &StepByStepOptions,
    mut on_step: F,
) -> Result<StepByStepReport, TarnError>
where
    F: FnMut(&StepOutcome) -> StepControl,
{
    let client = http::HttpClient::new(&opts.run.http)?;
    let redaction = test_file.redaction.clone().unwrap_or_default();
    let mut redacted_values = collect_redacted_env_values(env, &redaction);
    let mut cookie_jars: HashMap<String, CookieJar> = HashMap::new();
    let cookie_mode = effective_cookie_mode(test_file.cookies, opts.run.cookie_jar_per_test);
    let cookies_enabled = cookie_mode != CookieMode::Off;
    let base_dir = Path::new(file_path)
        .parent()
        .unwrap_or(Path::new("."))
        .to_path_buf();

    // Locate the steps this session should drive. The caller names the
    // enclosing test: either a named group (`tests.<name>`), the file's
    // flat `steps:` block (test_name == test_file.name), or an empty
    // lookup error.
    let (test_steps, own_teardown): (&[Step], &[Step]) =
        if let Some(group) = test_file.tests.get(test_name) {
            (&group.steps, &group.teardown)
        } else if test_file.name == test_name && !test_file.steps.is_empty() {
            (&test_file.steps, &[])
        } else {
            return Err(TarnError::Config(format!(
                "run_test_steps: no test named `{}` in `{}`",
                test_name, file_path
            )));
        };
    let test_teardown = test_cleanup(test_file, own_teardown);

    let run_id = RunId::default();
    let mut captures: HashMap<String, serde_json::Value> = HashMap::new();
    let mut optional_unset: HashSet<String> = HashSet::new();
    let mut setup_deferred = Vec::new();
    let mut test_deferred = Vec::new();
    let mut aborted = false;
    let mut report = StepByStepReport::default();
    let contract = Contract::load(test_file, &base_dir)?;
    let file = FileEnv {
        env,
        test_file,
        redaction: &redaction,
        client: &client,
        opts: &opts.run,
        cookies_enabled,
        base_dir: &base_dir,
        run_id: &run_id,
        contract: contract.as_ref(),
        recorder: None,
    };

    // Phase 1: setup
    if !opts.skip_setup && !test_file.setup.is_empty() {
        let outcome = drive_phase_steps(
            &test_file.setup,
            (StepPhase::Setup, 0),
            file,
            StepState {
                captures: &mut captures,
                optional_unset: &mut optional_unset,
                redacted_values: &mut redacted_values,
                cookie_jars: &mut cookie_jars,
            },
            &mut setup_deferred,
            &mut on_step,
        )?;
        report.setup_results = outcome.results;
        aborted |= outcome.aborted;
    }

    // Phase 2: target test, on a copy of the setup's captures as in a
    // full run, so the file's teardown sees only the setup's. Still run
    // even when setup failed — the LSP debugger wants to show the user
    // each failed step so they can retry after a fix, not silently skip
    // to teardown.
    let mut test_captures = captures.clone();
    let mut test_optional_unset = optional_unset.clone();
    if !aborted {
        let outcome = drive_phase_steps(
            test_steps,
            (StepPhase::Test, 0),
            file,
            StepState {
                captures: &mut test_captures,
                optional_unset: &mut test_optional_unset,
                redacted_values: &mut redacted_values,
                cookie_jars: &mut cookie_jars,
            },
            &mut test_deferred,
            &mut on_step,
        )?;
        report.test_results = outcome.results;
        aborted |= outcome.aborted;
    }

    // Phases 3 and 4: the test's teardown, with the test's captures,
    // then the file's. Both always run (like the regular runner) unless
    // the caller explicitly disables them, and ignore `aborted` — they
    // are clean-up passes that should fire whether or not the user
    // stopped the debug session early.
    if !opts.skip_teardown {
        let outcome = drive_cleanup(
            test_deferred,
            &test_teardown,
            StepPhase::TestTeardown,
            file,
            StepState {
                captures: &mut test_captures,
                optional_unset: &mut test_optional_unset,
                redacted_values: &mut redacted_values,
                cookie_jars: &mut cookie_jars,
            },
            &mut on_step,
        )?;
        report.test_teardown_results = outcome.results;
        aborted |= outcome.aborted;
        let outcome = drive_cleanup(
            setup_deferred,
            &test_file.teardown,
            StepPhase::Teardown,
            file,
            StepState {
                captures: &mut captures,
                optional_unset: &mut optional_unset,
                redacted_values: &mut redacted_values,
                cookie_jars: &mut cookie_jars,
            },
            &mut on_step,
        )?;
        report.teardown_results = outcome.results;
        aborted |= outcome.aborted;
    }

    report.captures = test_captures;
    report.aborted = aborted;
    Ok(report)
}

/// Execution result of one phase of [`run_test_steps`].
struct DrivenPhaseOutcome {
    results: Vec<StepResult>,
    aborted: bool,
}

/// [`run_cleanup`] with callback-driven flow control. A
/// [`StepControl::Stop`] ends the group of steps it was given for; the
/// other deferred groups and the teardown still run.
fn drive_cleanup<F>(
    deferred: Vec<Deferred>,
    teardown: &[Step],
    phase: StepPhase,
    file: FileEnv<'_>,
    state: StepState<'_>,
    on_step: &mut F,
) -> Result<DrivenPhaseOutcome, TarnError>
where
    F: FnMut(&StepOutcome) -> StepControl,
{
    let StepState {
        captures,
        optional_unset,
        redacted_values,
        cookie_jars,
    } = state;
    let mut all = DrivenPhaseOutcome {
        results: Vec::new(),
        aborted: false,
    };
    let mut first_index = teardown.len();
    for mut group in deferred.into_iter().rev() {
        let outcome = drive_phase_steps(
            &group.steps,
            (phase, first_index),
            file,
            StepState {
                captures: &mut group.captures,
                optional_unset: &mut group.optional_unset,
                redacted_values,
                cookie_jars,
            },
            &mut Vec::new(),
            on_step,
        )?;
        first_index += group.steps.len();
        all.results.extend(outcome.results);
        all.aborted |= outcome.aborted;
    }
    let outcome = drive_phase_steps(
        teardown,
        (phase, 0),
        file,
        StepState {
            captures,
            optional_unset,
            redacted_values,
            cookie_jars,
        },
        &mut Vec::new(),
        on_step,
    )?;
    all.results.extend(outcome.results);
    all.aborted |= outcome.aborted;
    Ok(all)
}

/// Run one phase's step list with callback-driven flow control. Shared
/// implementation behind [`run_test_steps`]. The phase comes with the
/// number of its first step.
fn drive_phase_steps<F>(
    steps: &[Step],
    (phase, first_index): (StepPhase, usize),
    file: FileEnv<'_>,
    state: StepState<'_>,
    deferred: &mut Vec<Deferred>,
    on_step: &mut F,
) -> Result<DrivenPhaseOutcome, TarnError>
where
    F: FnMut(&StepOutcome) -> StepControl,
{
    let StepState {
        captures,
        optional_unset,
        redacted_values,
        cookie_jars,
    } = state;
    let mut results: Vec<StepResult> = Vec::with_capacity(steps.len());
    let mut aborted = false;
    let mut index = 0;

    while index < steps.len() {
        let step = &steps[index];
        let result = run_step(
            step,
            file,
            StepState {
                captures,
                optional_unset,
                redacted_values,
                cookie_jars,
            },
        )?;

        let outcome = StepOutcome {
            phase,
            step_index: first_index + index,
            result: result.clone(),
            captures: captures.clone(),
        };

        match on_step(&outcome) {
            StepControl::Continue => {
                deferred.extend(deferred_by(step, &result, captures, optional_unset));
                results.push(result);
                index += 1;
            }
            StepControl::Retry => {
                // Do not record this result. Captures from the retry will
                // overwrite anything the retried step wrote; the runner's
                // `run_step` is idempotent with respect to captures
                // (they're re-extracted on every call) so rerunning a
                // failed step is safe.
                //
                // We deliberately do not touch `results` so the previous
                // attempt stays out of the final report.
            }
            StepControl::Stop => {
                deferred.extend(deferred_by(step, &result, captures, optional_unset));
                results.push(result);
                aborted = true;
                break;
            }
        }
    }

    Ok(DrivenPhaseOutcome { results, aborted })
}

/// Directory basenames that are skipped during recursive test discovery
/// unless the caller opts out. These cover three classes of false positives:
/// nested Git worktrees that duplicate the whole suite
/// (`.git`, `.worktrees`), vendored dependency trees (`node_modules`,
/// `.venv`, `venv`), and build/scratch outputs (`dist`, `build`, `target`,
/// `tmp`, `.tarn`). Matched by basename, not full path, so a user's own
/// `tests/node_modules` is skipped the same way as a repo-root one.
pub const DEFAULT_DISCOVERY_IGNORES: &[&str] = &[
    ".git",
    ".worktrees",
    "node_modules",
    ".venv",
    "venv",
    "dist",
    "build",
    "target",
    "tmp",
    ".tarn",
];

/// Configuration for [`discover_test_files_with_report`]. Callers wanting the
/// documented defaults should use [`DiscoveryOptions::default`]; callers that
/// truly want to scan everything (e.g. the `--no-default-excludes` flag) build
/// an empty `ignored_dirs` vec.
#[derive(Debug, Clone)]
pub struct DiscoveryOptions {
    /// Directory names (basename-matched) to skip during recursion.
    pub ignored_dirs: Vec<String>,
}

impl Default for DiscoveryOptions {
    fn default() -> Self {
        Self {
            ignored_dirs: DEFAULT_DISCOVERY_IGNORES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
        }
    }
}

/// Output of a discovery scan. `files` is the list of `.tarn.yaml` paths
/// that were selected; `excluded_roots` records the directories that were
/// skipped because they matched `DiscoveryOptions.ignored_dirs`, and
/// `duplicate_test_trees` flags the case where the search root contains more
/// than one `tests/` ancestor holding discovered files (a strong hint of
/// stale copies or nested worktrees surviving the excludes).
#[derive(Debug, Clone)]
pub struct DiscoveryReport {
    /// The root directory that was scanned.
    pub root: PathBuf,
    /// Discovered `.tarn.yaml` files, sorted lexicographically.
    pub files: Vec<String>,
    /// Directories that were skipped by the ignore rules. Full paths, sorted.
    pub excluded_roots: Vec<String>,
    /// Ancestor directories whose basename is `tests` and that contain
    /// at least one discovered file. Populated only when there are two or
    /// more such ancestors under `root`.
    pub duplicate_test_trees: Vec<String>,
}

/// File name suffixes of Tarn test files.
pub const TEST_FILE_SUFFIXES: &[&str] = &[".tarn.yaml", ".tarn.yml"];

/// Whether `name` (a file name or path) names a Tarn test file.
pub fn is_test_file_name(name: &str) -> bool {
    TEST_FILE_SUFFIXES
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

/// `name` without its test file suffix (`users.tarn.yml` → `users`), or
/// `name` unchanged when it has none.
pub fn strip_test_file_suffix(name: &str) -> &str {
    TEST_FILE_SUFFIXES
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
        .unwrap_or(name)
}

/// Resolve command-line inputs — test files, directories (searched
/// recursively) and glob patterns (`'tests/**/*.tarn.yaml'`, expanded
/// here for shells that leave them alone) — into one de-duplicated file
/// list in argument order. A file named explicitly is taken whatever its
/// name; directories yield only test files.
pub fn discover_inputs(
    inputs: &[String],
    opts: &DiscoveryOptions,
) -> Result<DiscoveryReport, TarnError> {
    let mut files: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut excluded: Vec<String> = Vec::new();
    let mut duplicate_test_trees: Vec<String> = Vec::new();
    let mut roots: Vec<PathBuf> = Vec::new();

    for input in inputs {
        for path in expand_input(input)? {
            if path.is_file() {
                roots.push(
                    path.parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| PathBuf::from(".")),
                );
                let file = path.display().to_string();
                if seen.insert(file.clone()) {
                    files.push(file);
                }
            } else {
                let report = discover_test_files_with_report(&path, opts)?;
                roots.push(report.root);
                for file in report.files {
                    if seen.insert(file.clone()) {
                        files.push(file);
                    }
                }
                excluded.extend(report.excluded_roots);
                duplicate_test_trees.extend(report.duplicate_test_trees);
            }
        }
    }
    excluded.sort();
    excluded.dedup();
    duplicate_test_trees.sort();
    duplicate_test_trees.dedup();

    Ok(DiscoveryReport {
        root: common_ancestor(&roots),
        files,
        excluded_roots: excluded,
        duplicate_test_trees,
    })
}

/// The existing paths one input stands for: itself, or the matches of a
/// glob pattern.
fn expand_input(input: &str) -> Result<Vec<PathBuf>, TarnError> {
    let path = Path::new(input);
    if path.exists() {
        return Ok(vec![path.to_path_buf()]);
    }
    if !input.contains(['*', '?', '[']) {
        return Err(TarnError::Config(format!("Path not found: {}", input)));
    }
    let pattern = glob::glob(input)
        .map_err(|e| TarnError::Config(format!("Invalid glob pattern '{}': {}", input, e)))?;
    let mut matches: Vec<PathBuf> = pattern.filter_map(Result::ok).collect();
    matches.sort();
    if matches.is_empty() {
        return Err(TarnError::Config(format!("No files match '{}'", input)));
    }
    Ok(matches)
}

/// Deepest directory containing every path in `roots` ("." when they
/// share none, e.g. a relative and an absolute path).
fn common_ancestor(roots: &[PathBuf]) -> PathBuf {
    let Some((first, rest)) = roots.split_first() else {
        return PathBuf::from(".");
    };
    let mut common: Vec<std::path::Component<'_>> = first.components().collect();
    for root in rest {
        let shared = common
            .iter()
            .zip(root.components())
            .take_while(|(a, b)| *a == b)
            .count();
        common.truncate(shared);
    }
    if common.is_empty() {
        PathBuf::from(".")
    } else {
        common.iter().collect()
    }
}

/// Discover `.tarn.yaml` files recursively under `dir`, applying the
/// default ignore rules. Equivalent to
/// `discover_test_files_with_report(dir, &DiscoveryOptions::default())?.files`
/// — kept as a stable entry point for embedders (tarn-mcp, the LSP crate,
/// and existing tests) that do not need the summary data.
pub fn discover_test_files(dir: &Path) -> Result<Vec<String>, TarnError> {
    let report = discover_test_files_with_report(dir, &DiscoveryOptions::default())?;
    Ok(report.files)
}

/// Recursively discover `.tarn.yaml` files under `dir`, honoring
/// `opts.ignored_dirs`, and return a summary the CLI can print before the
/// run starts. The walker does not follow symlinked directories, so a
/// symlink that loops back to `dir` does not cause an infinite walk.
pub fn discover_test_files_with_report(
    dir: &Path,
    opts: &DiscoveryOptions,
) -> Result<DiscoveryReport, TarnError> {
    let mut files: Vec<String> = Vec::new();
    let mut excluded: Vec<String> = Vec::new();

    // DFS with an explicit stack avoids recursion blowing the stack on
    // deeply nested test fixtures and keeps ordering deterministic.
    let mut stack: Vec<PathBuf> = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries = match std::fs::read_dir(&current) {
            Ok(rd) => rd,
            Err(e) => {
                return Err(TarnError::Config(format!(
                    "Failed to read directory {}: {}",
                    current.display(),
                    e
                )));
            }
        };

        for entry in entries.flatten() {
            let path = entry.path();
            // Don't traverse symlinks to directories — they can create
            // cycles and rarely point to something a caller wants in the
            // default recursive scan.
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(_) => continue,
            };

            if file_type.is_dir() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if opts
                    .ignored_dirs
                    .iter()
                    .any(|ig| ig.as_str() == name_str.as_ref())
                {
                    excluded.push(path.display().to_string());
                    continue;
                }
                stack.push(path);
            } else if file_type.is_file() {
                let name = entry.file_name();
                if is_test_file_name(&name.to_string_lossy()) {
                    files.push(path.display().to_string());
                }
            }
        }
    }

    files.sort();
    excluded.sort();

    let duplicate_test_trees = detect_duplicate_test_trees(dir, &files);

    Ok(DiscoveryReport {
        root: dir.to_path_buf(),
        files,
        excluded_roots: excluded,
        duplicate_test_trees,
    })
}

/// Find ancestor directories named `tests` that contain at least one
/// discovered file. Returns them only when there is more than one, so
/// callers can warn the user that the run is pulling from separate
/// fixture trees (typically a sign of stale copies in a worktree).
fn detect_duplicate_test_trees(root: &Path, files: &[String]) -> Vec<String> {
    use std::collections::BTreeSet;
    let mut tests_ancestors: BTreeSet<String> = BTreeSet::new();
    for file in files {
        let path = Path::new(file);
        for ancestor in path.ancestors().skip(1) {
            if !ancestor.starts_with(root) {
                break;
            }
            if ancestor.file_name().map(|n| n == "tests").unwrap_or(false) {
                tests_ancestors.insert(ancestor.display().to_string());
                // Don't break — record every `tests` ancestor on the path.
                // `tests/unit/foo` and `tests/unit` both count, and the
                // duplicate-tree check looks at the unique set.
            }
        }
    }
    if tests_ancestors.len() >= 2 {
        tests_ancestors.into_iter().collect()
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The result of a step its condition skips.
    fn condition_skip(
        step: &Step,
        captures: &HashMap<String, serde_json::Value>,
        optional_unset: &HashSet<String>,
    ) -> Option<StepResult> {
        evaluate_step_condition(step, || {
            Context::with_values(HashMap::new(), captures.clone(), optional_unset.clone())
        })
    }

    /// [`prepare_request`] with nothing set from outside the step.
    fn prepared(
        step: &Step,
        env: &HashMap<String, String>,
        captures: &HashMap<String, serde_json::Value>,
        optional_unset: &HashSet<String>,
        test_file: &TestFile,
        cookie_jar: Option<&CookieJar>,
        base_dir: &Path,
    ) -> PreparedRequest {
        prepare_request(
            step,
            RequestScope {
                env,
                captures,
                optional_unset,
                test_file,
                cookie_jar,
                base_dir,
                run_id: &RunId::default(),
                compressed: false,
                row: None,
            },
        )
    }

    #[test]
    fn discover_inputs_merges_files_dirs_and_globs_without_duplicates() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("api/users")).unwrap();
        for file in [
            "api/a.tarn.yaml",
            "api/users/b.tarn.yml",
            "api/notes.yaml",
            "c.tarn.yaml",
        ] {
            std::fs::write(root.join(file), "").unwrap();
        }
        let p = |rel: &str| root.join(rel).display().to_string();
        let report = discover_inputs(
            &[
                p("c.tarn.yaml"),
                p("api"),
                // A quoted glob the shell left alone; its match was
                // already found through `api` and is not repeated.
                p("api/*.tarn.yaml"),
            ],
            &DiscoveryOptions::default(),
        )
        .unwrap();
        // Files found by walking a directory carry the platform's
        // separator (`api\a.tarn.yaml` on Windows).
        let native = |rel: &str| {
            rel.split('/')
                .fold(root.to_path_buf(), |path, part| path.join(part))
                .display()
                .to_string()
        };
        assert_eq!(
            report.files,
            vec![
                native("c.tarn.yaml"),
                native("api/a.tarn.yaml"),
                native("api/users/b.tarn.yml")
            ]
        );
        assert_eq!(report.root, root.to_path_buf());
    }

    #[test]
    fn discover_inputs_reports_missing_paths_and_empty_globs() {
        let dir = tempfile::TempDir::new().unwrap();
        let missing = dir.path().join("nope.tarn.yaml").display().to_string();
        let err = discover_inputs(std::slice::from_ref(&missing), &DiscoveryOptions::default())
            .unwrap_err()
            .to_string();
        assert!(err.contains(&format!("Path not found: {missing}")), "{err}");

        let pattern = dir.path().join("*.tarn.yaml").display().to_string();
        let err = discover_inputs(std::slice::from_ref(&pattern), &DiscoveryOptions::default())
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(&format!("No files match '{pattern}'")),
            "{err}"
        );
    }

    #[test]
    fn explicit_file_is_taken_whatever_its_name() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("smoke.yaml");
        std::fs::write(&file, "").unwrap();
        let input = file.display().to_string();
        let report =
            discover_inputs(std::slice::from_ref(&input), &DiscoveryOptions::default()).unwrap();
        assert_eq!(report.files, vec![input]);
        assert_eq!(report.root, dir.path().to_path_buf());
    }

    #[test]
    fn test_file_names_cover_both_extensions() {
        assert!(is_test_file_name("users.tarn.yaml"));
        assert!(is_test_file_name("dir/users.tarn.yml"));
        assert!(!is_test_file_name("users.yaml"));
        assert!(!is_test_file_name("tarn.config.yaml"));
        assert_eq!(strip_test_file_suffix("users.tarn.yml"), "users");
        assert_eq!(strip_test_file_suffix("users.tarn.yaml"), "users");
        assert_eq!(strip_test_file_suffix("users.yaml"), "users.yaml");
    }

    #[test]
    fn common_ancestor_of_inputs() {
        let paths = |items: &[&str]| items.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            common_ancestor(&paths(&["a/b", "a/c/d"])),
            PathBuf::from("a")
        );
        assert_eq!(common_ancestor(&paths(&["a/b"])), PathBuf::from("a/b"));
        assert_eq!(common_ancestor(&paths(&["a", "/abs"])), PathBuf::from("."));
        assert_eq!(common_ancestor(&[]), PathBuf::from("."));
    }

    #[test]
    fn discover_test_files_in_temp_dir() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        std::fs::write(dir.path().join("a.tarn.yaml"), "").unwrap();
        std::fs::write(sub.join("b.tarn.yaml"), "").unwrap();
        std::fs::write(dir.path().join("not_a_test.yaml"), "").unwrap();

        let files = discover_test_files(dir.path()).unwrap();
        assert_eq!(files.len(), 2);
        assert!(files[0].ends_with("a.tarn.yaml"));
        assert!(files[1].ends_with("b.tarn.yaml"));
    }

    #[test]
    fn discover_test_files_empty_dir() {
        let dir = tempfile::tempdir().unwrap();
        let files = discover_test_files(dir.path()).unwrap();
        assert!(files.is_empty());
    }

    #[test]
    fn discover_test_files_scales_to_large_suites() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..250 {
            std::fs::write(dir.path().join(format!("test-{i}.tarn.yaml")), "name: t\nsteps:\n  - name: s\n    request:\n      method: GET\n      url: http://localhost\n").unwrap();
        }

        let files = discover_test_files(dir.path()).unwrap();
        assert_eq!(files.len(), 250);
        assert!(files.first().unwrap().ends_with("test-0.tarn.yaml"));
    }

    #[test]
    fn discover_skips_default_ignored_dirs() {
        let dir = tempfile::tempdir().unwrap();
        for ignored in &[
            ".git",
            ".worktrees/head-baseline/tests",
            "node_modules/pkg",
            ".venv/lib",
            "dist/snapshot",
            "build/cache",
            "target/debug/fixtures",
            "tmp",
            ".tarn/cache",
        ] {
            let sub = dir.path().join(ignored);
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("stale.tarn.yaml"), "name: stale\n").unwrap();
        }

        let kept = dir.path().join("tests");
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::write(kept.join("real.tarn.yaml"), "name: real\n").unwrap();

        let report =
            discover_test_files_with_report(dir.path(), &DiscoveryOptions::default()).unwrap();

        assert_eq!(report.files.len(), 1);
        assert!(report.files[0].ends_with("real.tarn.yaml"));
        // Every top-level ignored directory should be listed in
        // excluded_roots so the summary can name them.
        for name in &[".git", ".worktrees", "node_modules", ".venv", "target"] {
            assert!(
                report
                    .excluded_roots
                    .iter()
                    .any(|r| r.ends_with(name) || r.contains(&format!("/{}", name))),
                "expected exclusion of {name} in {:?}",
                report.excluded_roots
            );
        }
    }

    #[test]
    fn discover_with_empty_ignores_recurses_everywhere() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join(".worktrees/head-baseline/tests");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("stale.tarn.yaml"), "name: stale\n").unwrap();

        let report = discover_test_files_with_report(
            dir.path(),
            &DiscoveryOptions {
                ignored_dirs: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(report.files.len(), 1);
        assert!(report.excluded_roots.is_empty());
    }

    #[test]
    fn discover_flags_duplicate_tests_trees() {
        // Simulate what EQHUB hit: a legitimate tests/ tree and a stale
        // copy inside a non-ignored directory so the duplicate-tree check
        // can still fire even after default excludes.
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("tests");
        let stale = dir.path().join("baseline/tests");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(real.join("a.tarn.yaml"), "").unwrap();
        std::fs::write(stale.join("b.tarn.yaml"), "").unwrap();

        let report =
            discover_test_files_with_report(dir.path(), &DiscoveryOptions::default()).unwrap();
        assert_eq!(report.files.len(), 2);
        assert_eq!(report.duplicate_test_trees.len(), 2);
    }

    #[test]
    fn run_file_returns_failed_step_on_connection_error() {
        let yaml = r#"
name: Runtime failure
steps:
  - name: GET missing server
    request:
      method: GET
      url: "http://127.0.0.1:1/health"
    timeout: 50
    assert:
      status: 200
"#;
        let test_file: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();

        let result = run_file(
            &test_file,
            "runtime.tarn.yaml",
            &HashMap::new(),
            &[],
            &RunOptions::default(),
        )
        .unwrap();

        let step = &result.test_results[0].step_results[0];
        assert!(!step.passed);
        // On Windows, connecting to a closed port may timeout instead of
        // returning connection refused due to OS-level TCP differences.
        assert!(
            step.error_category == Some(FailureCategory::ConnectionError)
                || step.error_category == Some(FailureCategory::Timeout)
        );
        assert_eq!(
            step.request_info.as_ref().unwrap().url,
            "http://127.0.0.1:1/health"
        );
        assert!(step.response_info.is_none());
    }

    // --- Tag filtering ---

    #[test]
    fn matches_tags_empty_filter_matches_all() {
        assert!(matches_tags(&["a".into(), "b".into()], &[]));
        assert!(matches_tags(&[], &[]));
    }

    #[test]
    fn matches_tags_single_tag() {
        assert!(matches_tags(
            &["smoke".into(), "crud".into()],
            &["smoke".into()]
        ));
    }

    #[test]
    fn matches_tags_and_logic() {
        assert!(matches_tags(
            &["smoke".into(), "crud".into(), "users".into()],
            &["smoke".into(), "crud".into()]
        ));
    }

    #[test]
    fn matches_tags_missing_tag() {
        assert!(!matches_tags(&["smoke".into()], &["crud".into()]));
    }

    #[test]
    fn matches_tags_excludes_bang_tags() {
        let tags = |list: &[&str]| list.iter().map(|t| t.to_string()).collect::<Vec<_>>();
        let filter = tags(&["smoke", "!slow"]);
        assert!(matches_tags(&tags(&["smoke"]), &filter));
        assert!(!matches_tags(&tags(&["smoke", "slow"]), &filter));
        assert!(!matches_tags(&tags(&["slow"]), &tags(&["!slow"])));
        assert!(matches_tags(&[], &tags(&["!slow"])));
        assert!(
            !matches_tags(&[], &filter),
            "an include still needs its tag"
        );
    }

    #[test]
    fn matches_tags_partial_match_fails() {
        assert!(!matches_tags(
            &["smoke".into()],
            &["smoke".into(), "crud".into()]
        ));
    }

    #[test]
    fn parse_tag_filter_single() {
        assert_eq!(parse_tag_filter("smoke"), vec!["smoke"]);
    }

    #[test]
    fn parse_tag_filter_multiple() {
        assert_eq!(parse_tag_filter("crud,users"), vec!["crud", "users"]);
    }

    #[test]
    fn parse_tag_filter_with_spaces() {
        assert_eq!(
            parse_tag_filter("crud , users , smoke"),
            vec!["crud", "users", "smoke"]
        );
    }

    #[test]
    fn parse_tag_filter_empty() {
        let result = parse_tag_filter("");
        assert!(result.is_empty());
    }

    // --- Delay parsing ---

    #[test]
    fn parse_delay_milliseconds() {
        assert_eq!(parse_delay("500ms"), Some(500));
    }

    #[test]
    fn retry_wait_takes_the_step_then_the_defaults_then_100ms_linear() {
        use crate::model::RetryBackoff;
        let file = |defaults: &str| -> TestFile {
            serde_yaml::from_str(&format!(
                "name: f\n{defaults}steps:\n  - name: s\n    request: {{ method: GET, url: http://x }}\n"
            ))
            .unwrap()
        };
        let step = |extra: &str| -> Step {
            serde_yaml::from_str(&format!(
                "name: s\nrequest: {{ method: GET, url: http://x }}\n{extra}"
            ))
            .unwrap()
        };
        let wait = |step: &Step, file: &TestFile| {
            let wait = RetryWait::of(step, file);
            (wait.delay_ms, wait.backoff)
        };
        assert_eq!(wait(&step(""), &file("")), (100, RetryBackoff::Linear));
        let with_defaults = file("defaults:\n  retry_delay: 2s\n  retry_backoff: exponential\n");
        assert_eq!(
            wait(&step(""), &with_defaults),
            (2000, RetryBackoff::Exponential)
        );
        assert_eq!(
            wait(
                &step("retry_delay: 50ms\nretry_backoff: constant\n"),
                &with_defaults
            ),
            (50, RetryBackoff::Constant)
        );
        assert_eq!(
            wait(&step("retry_delay: 50ms\n"), &with_defaults),
            (50, RetryBackoff::Exponential)
        );
    }

    #[test]
    fn poll_limits_name_every_bound() {
        let poll: crate::model::PollConfig = serde_yaml::from_str(
            "until: { status: 200 }\ninterval: 2s\nmax_attempts: 10\ntimeout: 30s\n",
        )
        .unwrap();
        assert_eq!(
            poll_limits(&poll),
            "interval: 2s, max_attempts: 10, timeout: 30s"
        );
        let poll: crate::model::PollConfig =
            serde_yaml::from_str("until: { status: 200 }\ninterval: 2s\ntimeout: 30s\n").unwrap();
        assert_eq!(poll_limits(&poll), "interval: 2s, timeout: 30s");
    }

    #[test]
    fn parse_delay_seconds() {
        assert_eq!(parse_delay("2s"), Some(2000));
    }

    #[test]
    fn parse_delay_plain_number() {
        assert_eq!(parse_delay("100"), Some(100));
    }

    #[test]
    fn parse_delay_with_whitespace() {
        assert_eq!(parse_delay("  300ms  "), Some(300));
    }

    #[test]
    fn parse_delay_invalid() {
        assert_eq!(parse_delay("abc"), None);
    }

    #[test]
    fn format_transport_renders_combined_values() {
        assert_eq!(
            format_transport(http::RequestTransportOptions {
                timeout_ms: Some(5000),
                connect_timeout_ms: Some(250),
                ..http::RequestTransportOptions::default()
            }),
            "5000ms, connect=250ms"
        );
        assert_eq!(
            format_transport(http::RequestTransportOptions {
                timeout_ms: None,
                connect_timeout_ms: Some(250),
                ..http::RequestTransportOptions::default()
            }),
            "connect=250ms"
        );
    }

    #[test]
    fn collect_redacted_env_values_uses_named_vars() {
        let env = HashMap::from([
            ("base_url".to_string(), "https://example.com".to_string()),
            ("api_token".to_string(), "env-secret".to_string()),
        ]);
        let redaction = RedactionConfig {
            env_vars: vec!["api_token".into()],
            ..RedactionConfig::default()
        };

        let values = collect_redacted_env_values(&env, &redaction);
        assert_eq!(values.into_iter().collect::<Vec<_>>(), vec!["env-secret"]);
    }

    #[test]
    fn record_redacted_capture_candidates_harvests_named_capture_values() {
        let response = http::HttpResponse {
            status: 200,
            method: "GET".into(),
            certificate: None,
            url: "http://example.com/final".to_string(),
            redirect_count: 0,
            headers: HashMap::new(),
            raw_headers: vec![],
            body_bytes: vec![],
            wire_bytes: 0,
            body: serde_json::json!({"token": "captured-secret"}),
            duration_ms: 0,
            timings: http::ResponseTimings::default(),
        };
        let capture_map = IndexMap::from([(
            "session".to_string(),
            crate::model::CaptureSpec::JsonPath("$.token".into()),
        )]);
        let redaction = RedactionConfig {
            captures: vec!["session".into()],
            ..RedactionConfig::default()
        };
        let mut values = BTreeSet::new();

        record_redacted_capture_candidates(
            &response,
            &capture_map,
            &redaction,
            &mut values,
            &Context::new(),
        );

        assert_eq!(
            values.into_iter().collect::<Vec<_>>(),
            vec!["captured-secret".to_string()]
        );
    }

    // --- Step cookies / named jars ---

    #[test]
    fn resolve_jar_name_default() {
        let yaml = r#"
name: test
steps:
  - name: step
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(resolve_jar_name(&tf.steps[0]), Some("default".to_string()));
    }

    #[test]
    fn resolve_jar_name_explicit_false() {
        let yaml = r#"
name: test
steps:
  - name: step
    cookies: false
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(resolve_jar_name(&tf.steps[0]), None);
    }

    #[test]
    fn resolve_jar_name_explicit_true() {
        let yaml = r#"
name: test
steps:
  - name: step
    cookies: true
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(resolve_jar_name(&tf.steps[0]), Some("default".to_string()));
    }

    #[test]
    fn resolve_jar_name_named() {
        let yaml = r#"
name: test
steps:
  - name: step
    cookies: "admin"
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(resolve_jar_name(&tf.steps[0]), Some("admin".to_string()));
    }

    // --- effective_cookie_mode ---

    #[test]
    fn effective_cookie_mode_default_is_auto() {
        assert_eq!(effective_cookie_mode(None, false), CookieMode::Auto);
    }

    #[test]
    fn effective_cookie_mode_off_file_beats_cli_per_test() {
        // Explicit `cookies: off` in the file disables cookies entirely.
        // The CLI --cookie-jar-per-test flag must not re-enable them.
        assert_eq!(
            effective_cookie_mode(Some(CookieMode::Off), true),
            CookieMode::Off
        );
    }

    #[test]
    fn effective_cookie_mode_cli_upgrades_auto_to_per_test() {
        assert_eq!(
            effective_cookie_mode(Some(CookieMode::Auto), true),
            CookieMode::PerTest
        );
        assert_eq!(effective_cookie_mode(None, true), CookieMode::PerTest);
    }

    #[test]
    fn effective_cookie_mode_file_per_test_without_cli() {
        assert_eq!(
            effective_cookie_mode(Some(CookieMode::PerTest), false),
            CookieMode::PerTest
        );
    }

    #[test]
    fn prepare_request_only_injects_matching_cookies() {
        let yaml = r#"
name: test
steps:
  - name: step
    request:
      method: GET
      url: "https://api.example.com/users"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let mut jar = CookieJar::new();
        jar.capture_from_response(
            "https://example.com/login",
            &[("set-cookie".to_string(), "session=abc123".to_string())],
        );
        jar.capture_from_response(
            "https://example.com/login",
            &[(
                "set-cookie".to_string(),
                "tenant=acme; Domain=example.com; Path=/".to_string(),
            )],
        );

        let request = prepared(
            &tf.steps[0],
            &HashMap::new(),
            &HashMap::new(),
            &HashSet::new(),
            &tf,
            Some(&jar),
            Path::new("."),
        );

        assert_eq!(
            request.headers.get("Cookie"),
            Some(&"tenant=acme".to_string())
        );
    }

    #[test]
    fn prepare_request_builds_form_body_and_content_type() {
        let yaml = r#"
name: test
steps:
  - name: submit form
    request:
      method: POST
      url: "https://api.example.com/login"
      form:
        email: "{{ env.email }}"
        password: "{{ capture.password }}"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::from([("email".to_string(), "user@example.com".to_string())]),
            &HashMap::from([("password".to_string(), serde_json::json!("secret"))]),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );

        assert_eq!(
            request.headers.get("Content-Type"),
            Some(&"application/x-www-form-urlencoded".to_string())
        );
        assert_eq!(
            request.body,
            Some(serde_json::json!({
                "email": "user@example.com",
                "password": "secret"
            }))
        );
        assert_eq!(
            request.form,
            Some(IndexMap::from([
                ("email".to_string(), "user@example.com".to_string()),
                ("password".to_string(), "secret".to_string()),
            ]))
        );
    }

    #[test]
    fn prepare_request_preserves_explicit_form_content_type_override() {
        let yaml = r#"
name: test
steps:
  - name: submit form
    request:
      method: POST
      url: "https://api.example.com/login"
      headers:
        Content-Type: "application/x-www-form-urlencoded; charset=utf-8"
      form:
        email: "user@example.com"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::new(),
            &HashMap::new(),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );

        assert_eq!(
            request.headers.get("Content-Type"),
            Some(&"application/x-www-form-urlencoded; charset=utf-8".to_string())
        );
    }

    #[test]
    fn prepare_request_injects_bearer_auth_when_header_missing() {
        let yaml = r#"
name: auth
steps:
  - name: get profile
    request:
      method: GET
      url: "https://api.example.com/me"
      auth:
        bearer: "{{ env.token }}"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::from([("token".to_string(), "secret-token".to_string())]),
            &HashMap::new(),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );

        assert_eq!(
            request.headers.get("Authorization").map(String::as_str),
            Some("Bearer secret-token")
        );
    }

    #[test]
    fn prepare_request_sends_an_api_key_where_auth_names_unless_the_step_sets_it() {
        let prepare = |auth: &str, request_extra: &str| {
            let yaml = format!(
                "name: auth\nsteps:\n  - name: s\n    request:\n      method: GET\n      url: \"https://api.example.com/me?x=1\"\n{request_extra}      auth:\n        api_key: {auth}\n"
            );
            let tf: crate::model::TestFile = serde_yaml::from_str(&yaml).unwrap();
            prepared(
                &tf.steps[0],
                &HashMap::from([("key".to_string(), "k/1 2".to_string())]),
                &HashMap::new(),
                &HashSet::new(),
                &tf,
                None,
                Path::new("."),
            )
        };

        let request = prepare("{ header: X-Api-Key, value: \"{{ env.key }}\" }", "");
        assert_eq!(request.headers["X-Api-Key"], "k/1 2");
        assert_eq!(request.url, "https://api.example.com/me?x=1");
        assert_eq!(request.secrets, vec!["k/1 2"]);
        assert!(!request.headers.contains_key("Authorization"));

        let request = prepare(
            "{ header: X-Api-Key, value: \"{{ env.key }}\" }",
            "      headers:\n        x-api-key: mine\n",
        );
        assert_eq!(request.headers["x-api-key"], "mine");
        assert!(!request.headers.contains_key("X-Api-Key"));
        assert!(request.secrets.is_empty());

        let request = prepare("{ query: api_key, value: \"{{ env.key }}\" }", "");
        assert_eq!(
            request.url,
            "https://api.example.com/me?x=1&api_key=k%2F1%202"
        );
        assert_eq!(request.secrets, vec!["k/1 2", "k%2F1%202"]);

        let request = prepare(
            "{ query: api_key, value: \"{{ env.key }}\" }",
            "      query:\n        api_key: mine\n",
        );
        assert_eq!(request.url, "https://api.example.com/me?x=1&api_key=mine");
        assert!(request.secrets.is_empty());

        let request = prepare("{ query: api_key, value: plain }", "");
        assert_eq!(request.secrets, vec!["plain"]);
    }

    #[test]
    fn credentials_and_cookies_are_never_read_as_templates() {
        let yaml = r#"
name: auth
steps:
  - name: s
    request:
      method: GET
      url: "https://api.example.com/me"
      auth:
        bearer: "{{ capture.token }}"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::new(),
            &HashMap::from([("token".to_string(), serde_json::json!("a{{ b }}"))]),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );
        assert_eq!(request.headers["Authorization"], "Bearer a{{ b }}");
        assert!(request.unresolved.is_empty(), "{:?}", request.unresolved);
    }

    #[test]
    fn prepare_request_keeps_explicit_authorization_header() {
        let yaml = r#"
name: auth
steps:
  - name: get profile
    request:
      method: GET
      url: "https://api.example.com/me"
      headers:
        Authorization: "ApiKey raw-header-wins"
      auth:
        bearer: "{{ env.token }}"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::from([("token".to_string(), "secret-token".to_string())]),
            &HashMap::new(),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );

        assert_eq!(
            request.headers.get("Authorization").map(String::as_str),
            Some("ApiKey raw-header-wins")
        );
    }

    #[test]
    fn prepare_request_loads_json_body_from_body_file() {
        let dir = tempfile::tempdir().unwrap();
        // Templated payload: a string capture and a type-preserved numeric
        // capture, proving body_file goes through the same interpolation as
        // an inline body.
        std::fs::write(
            dir.path().join("payload.json"),
            r#"{"name": "{{ env.who }}", "count": "{{ capture.n }}"}"#,
        )
        .unwrap();

        let yaml = r#"
name: body file
steps:
  - name: create
    request:
      method: POST
      url: "https://api.example.com/items"
      body_file: "payload.json"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::from([("who".to_string(), "Jane".to_string())]),
            &HashMap::from([("n".to_string(), serde_json::json!(5))]),
            &HashSet::new(),
            &tf,
            None,
            dir.path(),
        );

        assert!(request.body_error.is_none());
        assert_eq!(
            request.body,
            Some(serde_json::json!({ "name": "Jane", "count": 5 }))
        );
    }

    /// Prepare the first step of `yaml` with `who = Jane`, `ct = text/csv`
    /// in env and the capture `n = 5`, resolving files against `dir`.
    fn prepare_first_step(yaml: &str, dir: &Path) -> PreparedRequest {
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        prepared(
            &tf.steps[0],
            &HashMap::from([
                ("who".to_string(), "Jane".to_string()),
                ("ct".to_string(), "text/csv".to_string()),
            ]),
            &HashMap::from([("n".to_string(), serde_json::json!(5))]),
            &HashSet::new(),
            &tf,
            None,
            dir,
        )
    }

    #[test]
    fn schema_files_are_read_once_and_replace_schema_file_after_templates() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("user.json"),
            r#"{"type": "object", "properties": {"note": {"const": "{{ not a template }}"}}}"#,
        )
        .unwrap();
        let step: Step = serde_yaml::from_str(
            r#"
name: s
request: { method: GET, url: "http://x" }
assert:
  body:
    "$": { schema_file: user.json }
    "$.id": { eq: "{{ capture.id }}" }
poll:
  until:
    body:
      "$.user": { schema_file: user.json }
  interval: 1ms
  max_attempts: 1
"#,
        )
        .unwrap();
        let files = SchemaFiles::load(&step, dir.path()).unwrap();
        assert_eq!(files.0.len(), 1);

        let ctx = Context::with_values(
            HashMap::new(),
            HashMap::from([("id".to_string(), serde_json::json!(7))]),
            HashSet::new(),
        );
        let applied = files.apply(interpolate_assertion(
            step.assertions.as_ref().unwrap(),
            &ctx,
        ));
        let body = applied.body.unwrap();
        let root = body["$"].as_mapping().unwrap();
        assert_eq!(root.get("schema_file"), None);
        // The file is used as it is: its text is not a template.
        assert_eq!(
            root["schema"]["properties"]["note"]["const"],
            serde_yaml::Value::from("{{ not a template }}")
        );
        assert_eq!(body["$.id"]["eq"], serde_yaml::Value::from(7));
        let until = files.apply(step.poll.as_ref().unwrap().until.clone());
        assert!(until.body.unwrap()["$.user"].get("schema").is_some());

        let err = SchemaFiles::load(&step, &dir.path().join("elsewhere"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("Failed to read schema_file"), "{err}");
        assert!(err.contains("user.json"), "{err}");
        std::fs::write(dir.path().join("user.json"), "{ \"type\": [").unwrap();
        let err = SchemaFiles::load(&step, dir.path())
            .unwrap_err()
            .to_string();
        assert!(err.contains("is not JSON or YAML"), "{err}");
    }

    #[test]
    fn mark_skip_reason_names_skip_and_only() {
        let tf: crate::model::TestFile = serde_yaml::from_str(
            r#"
name: marks
tests:
  plain: { steps: [] }
  flagged: { skip: true, steps: [] }
  reasoned: { skip: "  waiting on #42 ", steps: [] }
"#,
        )
        .unwrap();
        let reason = |name: &str| mark_skip_reason(&tf, &tf.tests[name]);
        assert_eq!(reason("plain"), None);
        assert_eq!(
            reason("flagged").as_deref(),
            Some("the test is marked `skip`")
        );
        assert_eq!(
            reason("reasoned").as_deref(),
            Some("the test is marked `skip`: waiting on #42")
        );

        let mut focused = tf.clone();
        focused.tests.get_mut("plain").unwrap().only = true;
        let reason = |name: &str| mark_skip_reason(&focused, &focused.tests[name]);
        assert_eq!(reason("plain"), None);
        // `skip:` wins over `only:` for the test it marks.
        assert_eq!(
            reason("flagged").as_deref(),
            Some("the test is marked `skip`")
        );
        focused.tests.get_mut("reasoned").unwrap().skip = None;
        assert_eq!(
            mark_skip_reason(&focused, &focused.tests["reasoned"]).as_deref(),
            Some("another test in this file is marked `only`")
        );
    }

    #[test]
    fn query_params_are_resolved_encoded_and_appended() {
        let request = prepare_first_step(
            r#"
name: query
steps:
  - name: search
    request:
      method: GET
      url: "https://api.example.com/users?sort=asc#list"
      query:
        q: "{{ env.who }} & co/ü"
        page: "{{ capture.n }}"
        tag: [a b, c]
"#,
            Path::new("."),
        );
        assert_eq!(
            request.url,
            "https://api.example.com/users?sort=asc&q=Jane%20%26%20co%2F%C3%BC&page=5&tag=a%20b&tag=c#list"
        );
        assert!(request.unresolved.is_empty());
    }

    #[test]
    fn an_unresolved_template_in_a_query_param_is_still_found() {
        let request = prepare_first_step(
            "name: q\nsteps:\n  - name: s\n    request:\n      method: GET\n      url: http://x/\n      query:\n        \"{{ env.key_name }}\": \"{{ capture.missing }}\"\n",
            Path::new("."),
        );
        assert_eq!(
            request.unresolved,
            vec!["env.key_name".to_string(), "capture.missing".to_string()]
        );
    }

    #[test]
    fn a_string_body_under_a_text_type_is_its_interpolated_text() {
        let request = prepare_first_step(
            r#"
name: text
steps:
  - name: send
    request:
      method: POST
      url: "https://api.example.com/notes"
      headers:
        Content-Type: text/plain
      body: "{{ capture.n }}"
"#,
            Path::new("."),
        );
        // The whole-string template stays text instead of becoming the number 5.
        assert_eq!(request.body, Some(serde_json::json!("5")));
        let verbatim = request.verbatim.expect("text body is sent as it is");
        assert_eq!(verbatim.bytes, b"5");
        assert_eq!(verbatim.file, None);
    }

    #[test]
    fn the_content_type_may_come_from_defaults_or_a_template() {
        for headers in [
            "defaults:\n  headers:\n    Content-Type: application/xml\n",
            "defaults:\n  headers:\n    Content-Type: \"{{ env.ct }}\"\n",
        ] {
            let yaml = format!(
                "name: d\n{headers}steps:\n  - name: s\n    request:\n      method: POST\n      url: http://x/\n      body: \"<a>{{{{ env.who }}}}</a>\"\n"
            );
            let request = prepare_first_step(&yaml, Path::new("."));
            assert_eq!(
                request.verbatim.map(|v| v.bytes),
                Some(b"<a>Jane</a>".to_vec()),
                "{headers}"
            );
        }
    }

    #[test]
    fn a_body_under_a_json_type_or_none_and_a_non_string_body_stay_json() {
        for (headers, body) in [
            ("", "\"hello\""),
            (
                "      headers:\n        Content-Type: application/problem+json\n",
                "\"hello\"",
            ),
            (
                "      headers:\n        Content-Type: text/plain\n",
                "{ a: 1 }",
            ),
        ] {
            let yaml = format!(
                "name: j\nsteps:\n  - name: s\n    request:\n      method: POST\n      url: http://x/\n{headers}      body: {body}\n"
            );
            let request = prepare_first_step(&yaml, Path::new("."));
            assert!(request.verbatim.is_none(), "{headers}{body}");
            assert!(request.body.is_some());
        }
    }

    #[test]
    fn a_body_file_under_a_non_json_type_is_read_byte_for_byte() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = b"\x00\xff{{ capture.n }}";
        std::fs::write(dir.path().join("blob.bin"), bytes).unwrap();
        let request = prepare_first_step(
            r#"
name: file
steps:
  - name: upload
    request:
      method: PUT
      url: "https://api.example.com/blob"
      headers:
        Content-Type: application/octet-stream
      body_file: blob.bin
"#,
            dir.path(),
        );
        assert!(request.body_error.is_none());
        assert_eq!(request.body, None);
        assert!(request.unresolved.is_empty());
        let verbatim = request.verbatim.expect("file is sent as it is");
        // Never interpolated: the template text is part of the bytes.
        assert_eq!(verbatim.bytes, bytes);
        assert_eq!(verbatim.file, Some(dir.path().join("blob.bin")));
    }

    #[test]
    fn a_missing_verbatim_body_file_sets_body_error() {
        let dir = tempfile::tempdir().unwrap();
        let request = prepare_first_step(
            "name: f\nsteps:\n  - name: s\n    request:\n      method: PUT\n      url: http://x/\n      headers:\n        Content-Type: image/png\n      body_file: nope.png\n",
            dir.path(),
        );
        assert!(request.verbatim.is_none());
        let err = request.body_error.expect("missing file is an error");
        assert!(
            err.to_string().contains("Failed to read body_file"),
            "{err}"
        );
    }

    #[test]
    fn prepare_request_body_file_missing_sets_body_error() {
        let dir = tempfile::tempdir().unwrap();
        let yaml = r#"
name: body file
steps:
  - name: create
    request:
      method: POST
      url: "https://api.example.com/items"
      body_file: "does-not-exist.json"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::new(),
            &HashMap::new(),
            &HashSet::new(),
            &tf,
            None,
            dir.path(),
        );

        assert!(request.body.is_none());
        let err = request.body_error.expect("missing body_file should error");
        assert!(matches!(err, TarnError::Config(_)));
        assert!(err.to_string().contains("does-not-exist.json"));
    }

    #[test]
    fn prepare_request_body_file_invalid_json_sets_body_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("broken.json"), "{ not valid json").unwrap();

        let yaml = r#"
name: body file
steps:
  - name: create
    request:
      method: POST
      url: "https://api.example.com/items"
      body_file: "broken.json"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::new(),
            &HashMap::new(),
            &HashSet::new(),
            &tf,
            None,
            dir.path(),
        );

        assert!(request.body.is_none());
        let err = request.body_error.expect("invalid JSON should error");
        assert!(matches!(err, TarnError::Config(_)));
        assert!(err.to_string().contains("not valid JSON"));
    }

    // --- NAZ-470: multipart field template resolution ---

    /// The headline regression from NAZ-470: captures (incl. numeric ones
    /// coerced to string), env vars, and builtins must all resolve inside
    /// multipart field values, not ship as literal `{{ ... }}` placeholders.
    #[test]
    fn prepare_request_resolves_multipart_field_values() {
        let yaml = r#"
name: upload
steps:
  - name: create doc
    request:
      method: POST
      url: "https://api.example.com/docs"
      multipart:
        fields:
          - name: "manufacturerId"
            value: "{{ capture.mfg_id }}"
          - name: "tenant"
            value: "{{ env.tenant }}"
          - name: "documentNumber"
            value: "UC04-DOC-{{ $random_hex(8) }}"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::from([("tenant".to_string(), "acme".to_string())]),
            // numeric capture, exactly like an ID extracted from a JSON response
            &HashMap::from([("mfg_id".to_string(), serde_json::json!(4271))]),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );

        let mp = request.multipart.expect("multipart should be prepared");
        assert_eq!(mp.fields[0].value, "4271");
        assert_eq!(mp.fields[1].value, "acme");
        // builtin resolved: prefix kept, 8 hex chars appended, no placeholder left
        assert!(mp.fields[2].value.starts_with("UC04-DOC-"));
        assert_eq!(mp.fields[2].value.len(), "UC04-DOC-".len() + 8);
        assert!(!mp.fields[2].value.contains("{{"));
    }

    #[test]
    fn prepare_request_sends_escaped_braces_and_template_like_values_as_written() {
        let yaml = r#"
name: templates
steps:
  - name: save
    request:
      method: POST
      url: "https://api.example.com/t?{{ '{{' }}q}}=1"
      headers:
        X-Doc: "{{ capture.doc }}"
      body:
        template: "Hello {{ \"{{\" }} user.name }}!"
        stored: "{{ capture.doc }}"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::new(),
            &HashMap::from([("doc".to_string(), serde_json::json!("{{ x }}"))]),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );
        assert!(request.unresolved.is_empty(), "{:?}", request.unresolved);
        assert_eq!(
            request.body,
            Some(serde_json::json!({
                "template": "Hello {{ user.name }}!",
                "stored": "{{ x }}"
            }))
        );
        assert_eq!(request.headers["X-Doc"], "{{ x }}");
        assert_eq!(request.url, "https://api.example.com/t?{{q}}=1");
    }

    /// Field names go through interpolation too, mirroring `form` keys, so a
    /// templated field name resolves instead of being sent literally.
    #[test]
    fn prepare_request_resolves_multipart_field_names() {
        let yaml = r#"
name: upload
steps:
  - name: create
    request:
      method: POST
      url: "https://api.example.com/docs"
      multipart:
        fields:
          - name: "{{ env.field_key }}"
            value: "static"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::from([("field_key".to_string(), "manufacturerId".to_string())]),
            &HashMap::new(),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );

        let mp = request.multipart.expect("multipart should be prepared");
        assert_eq!(mp.fields[0].name, "manufacturerId");
        assert_eq!(mp.fields[0].value, "static");
    }

    /// File metadata (path, filename, content_type) are strings too and must
    /// resolve so fixtures can live under a templated directory and be sent
    /// with a dynamic filename.
    #[test]
    fn prepare_request_resolves_multipart_file_metadata() {
        let yaml = r#"
name: upload
steps:
  - name: create
    request:
      method: POST
      url: "https://api.example.com/docs"
      multipart:
        files:
          - name: "{{ env.file_field }}"
            path: "{{ env.fixtures }}/report.pdf"
            filename: "report-{{ capture.run_id }}.pdf"
            content_type: "{{ env.ct }}"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::from([
                ("file_field".to_string(), "document".to_string()),
                ("fixtures".to_string(), "assets".to_string()),
                ("ct".to_string(), "application/pdf".to_string()),
            ]),
            &HashMap::from([("run_id".to_string(), serde_json::json!("9f3"))]),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );

        let mp = request.multipart.expect("multipart should be prepared");
        assert_eq!(mp.files[0].name, "document");
        assert_eq!(mp.files[0].path, "assets/report.pdf");
        assert_eq!(mp.files[0].filename.as_deref(), Some("report-9f3.pdf"));
        assert_eq!(mp.files[0].content_type.as_deref(), Some("application/pdf"));
    }

    /// Plain literal fields must pass through byte-for-byte — interpolation
    /// only touches `{{ ... }}` placeholders, so non-templated multipart
    /// tests keep working unchanged.
    #[test]
    fn prepare_request_leaves_literal_multipart_fields_untouched() {
        let yaml = r#"
name: upload
steps:
  - name: create
    request:
      method: POST
      url: "https://api.example.com/docs"
      multipart:
        fields:
          - name: "title"
            value: "My Photo"
        files:
          - name: "photo"
            path: "./fixtures/test.jpg"
            content_type: "image/jpeg"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::new(),
            &HashMap::new(),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );

        let mp = request.multipart.expect("multipart should be prepared");
        assert_eq!(mp.fields[0].name, "title");
        assert_eq!(mp.fields[0].value, "My Photo");
        assert_eq!(mp.files[0].name, "photo");
        assert_eq!(mp.files[0].path, "./fixtures/test.jpg");
        assert_eq!(mp.files[0].content_type.as_deref(), Some("image/jpeg"));
    }

    /// The resolved field values must reach the report (`RequestInfo`) too,
    /// so JSON output and the `--format curl` exporter show what was actually
    /// sent rather than the raw templates.
    #[test]
    fn build_request_info_carries_resolved_multipart() {
        let yaml = r#"
name: upload
steps:
  - name: create
    request:
      method: POST
      url: "https://api.example.com/docs"
      multipart:
        fields:
          - name: "manufacturerId"
            value: "{{ capture.mfg_id }}"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::new(),
            &HashMap::from([("mfg_id".to_string(), serde_json::json!(4271))]),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );

        let info = build_request_info(&tf.steps[0], &request, Path::new("."));
        let mp = info.multipart.expect("report should carry multipart");
        assert_eq!(mp.fields[0].value, "4271");
    }

    /// A multipart field referencing a missing variable should surface a
    /// pre-flight unresolved-template failure, exactly like an unresolved
    /// URL/header/body/form reference — not silently send `{{ ... }}`.
    #[test]
    fn unresolved_template_step_flags_unresolved_multipart_field() {
        let yaml = r#"
name: upload
steps:
  - name: create
    request:
      method: POST
      url: "https://api.example.com/docs"
      multipart:
        fields:
          - name: "manufacturerId"
            value: "{{ capture.missing_id }}"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::new(),
            &HashMap::new(),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );
        let info = build_request_info(&tf.steps[0], &request, Path::new("."));

        let result = unresolved_template_step(&tf.steps[0], &request, &info, &request.ctx)
            .expect("unresolved multipart field should fail the step");
        assert!(!result.passed);
        assert_eq!(
            result.error_category,
            Some(FailureCategory::UnresolvedTemplate)
        );
        assert!(result.assertion_results[0]
            .message
            .contains("capture.missing_id"));
    }

    /// And the inverse: once every multipart template resolves, the
    /// pre-flight check must pass the step through (return `None`).
    #[test]
    fn unresolved_template_step_passes_resolved_multipart() {
        let yaml = r#"
name: upload
steps:
  - name: create
    request:
      method: POST
      url: "https://api.example.com/docs"
      multipart:
        fields:
          - name: "manufacturerId"
            value: "{{ capture.mfg_id }}"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::new(),
            &HashMap::from([("mfg_id".to_string(), serde_json::json!(4271))]),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );
        let info = build_request_info(&tf.steps[0], &request, Path::new("."));

        assert!(unresolved_template_step(&tf.steps[0], &request, &info, &request.ctx).is_none());
    }

    /// An unresolved `{{ capture.* }}` inside an assertion used to be
    /// compared as literal text, so `not_eq` passed silently.
    #[test]
    fn unresolved_template_step_fails_on_unresolved_assertion_value() {
        let yaml = r#"
name: t
steps:
  - name: check
    request:
      method: GET
      url: "https://api.example.com/x"
    assert:
      body:
        "$.id": { not_eq: "{{ capture.typo }}" }
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::new(),
            &HashMap::new(),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );
        let info = build_request_info(&tf.steps[0], &request, Path::new("."));
        let result = unresolved_template_step(&tf.steps[0], &request, &info, &request.ctx)
            .expect("unresolved assertion value must fail the step");
        assert_eq!(
            result.error_category,
            Some(FailureCategory::UnresolvedTemplate)
        );
        assert!(result.assertion_results[0].message.contains("capture.typo"));
    }

    #[test]
    fn interpolate_assertion_keeps_capture_types() {
        let assertion: Assertion = serde_yaml::from_str(
            r#"
body:
  "$.id": "{{ capture.id }}"
  "$.active": { eq: "{{ capture.active }}" }
  "$.label": "user-{{ capture.id }}"
"#,
        )
        .unwrap();
        let ctx = Context::with_values(
            HashMap::new(),
            HashMap::from([
                ("id".to_string(), serde_json::json!(42)),
                ("active".to_string(), serde_json::json!(true)),
            ]),
            HashSet::new(),
        );
        let body = interpolate_assertion(&assertion, &ctx).body.unwrap();
        assert_eq!(body["$.id"], serde_yaml::Value::from(42));
        assert_eq!(body["$.active"]["eq"], serde_yaml::Value::Bool(true));
        // Mixed text stays text.
        assert_eq!(body["$.label"], serde_yaml::Value::from("user-42"));

        let response_body = serde_json::json!({"id": 42, "active": true, "label": "user-42"});
        let results = crate::assert::body::assert_body(
            &response_body,
            response_body.to_string().as_bytes(),
            &body,
        );
        assert!(results.iter().all(|r| r.passed), "{results:?}");
    }

    // --- Model deserializes new fields ---

    #[test]
    fn step_with_retries_and_timeout() {
        let yaml = r#"
name: Retry test
steps:
  - name: Flaky endpoint
    request:
      method: GET
      url: "http://localhost:3000/flaky"
    retries: 3
    timeout: 2000
    connect_timeout: 300
    follow_redirects: false
    max_redirs: 2
    delay: "500ms"
    assert:
      status: 200
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let step = &tf.steps[0];
        assert_eq!(step.retries, Some(3));
        assert_eq!(step.timeout, Some(2000));
        assert_eq!(step.connect_timeout, Some(300));
        assert_eq!(step.follow_redirects, Some(false));
        assert_eq!(step.max_redirs, Some(2));
        assert_eq!(step.delay, Some("500ms".to_string()));
    }

    #[test]
    fn defaults_with_retries() {
        let yaml = r#"
name: Default retries
defaults:
  retries: 2
  timeout: 5000
  connect_timeout: 250
  follow_redirects: false
  max_redirs: 1
steps:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let defaults = tf.defaults.unwrap();
        assert_eq!(defaults.retries, Some(2));
        assert_eq!(defaults.timeout, Some(5000));
        assert_eq!(defaults.connect_timeout, Some(250));
        assert_eq!(defaults.follow_redirects, Some(false));
        assert_eq!(defaults.max_redirs, Some(1));
    }

    #[test]
    fn step_without_new_fields_defaults_to_none() {
        let yaml = r#"
name: Basic
steps:
  - name: simple
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let step = &tf.steps[0];
        assert_eq!(step.retries, None);
        assert_eq!(step.timeout, None);
        assert_eq!(step.connect_timeout, None);
        assert_eq!(step.follow_redirects, None);
        assert_eq!(step.max_redirs, None);
        assert_eq!(step.delay, None);
    }

    #[test]
    fn connect_timeout_supports_hyphen_alias() {
        let yaml = r#"
name: Alias
defaults:
  connect-timeout: 111
  follow-redirects: false
  max-redirs: 9
steps:
  - name: simple
    connect-timeout: 222
    follow-redirects: true
    max-redirs: 3
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let defaults = tf.defaults.unwrap();
        assert_eq!(defaults.connect_timeout, Some(111));
        assert_eq!(defaults.follow_redirects, Some(false));
        assert_eq!(defaults.max_redirs, Some(9));
        assert_eq!(tf.steps[0].connect_timeout, Some(222));
        assert_eq!(tf.steps[0].follow_redirects, Some(true));
        assert_eq!(tf.steps[0].max_redirs, Some(3));
    }

    // --- NAZ-242: inline if: / unless: truthy semantics ---

    fn build_step_with_condition(run_if: Option<&str>, unless: Option<&str>) -> Step {
        let yaml = r#"
name: Gate
steps:
  - name: step
    request:
      method: GET
      url: "http://localhost:3000"
"#;
        let mut tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let step = &mut tf.steps[0];
        step.run_if = run_if.map(str::to_string);
        step.unless = unless.map(str::to_string);
        step.clone()
    }

    #[test]
    fn is_truthy_rules_match_spec() {
        for falsy in ["", "   ", "false", "FALSE", "0", "null", "Null"] {
            assert!(!is_truthy(falsy), "expected {:?} to be falsy", falsy);
        }
        for truthy in ["true", "1", "ok", " anything ", "00", "false-but-not"] {
            assert!(is_truthy(truthy), "expected {:?} to be truthy", truthy);
        }
    }

    #[test]
    fn a_condition_that_is_one_unresolved_template_is_falsy() {
        let ctx = Context::with_values(
            HashMap::from([("flag".to_string(), "yes".to_string())]),
            HashMap::from([("open".to_string(), serde_json::json!("{{ x }}"))]),
            HashSet::new(),
        );
        for falsy in ["{{ capture.missing }}", " {{env.unset}} ", "{{ \"\" }}"] {
            assert!(!condition_is_truthy(falsy, &ctx), "{falsy:?}");
        }
        // Text around an unresolved template, a resolved one, and a
        // value that itself reads like a template are all truthy.
        for truthy in [
            "x{{ capture.missing }}",
            "{{ env.flag }}",
            "{{ capture.open }}",
            "{{ \"{{\" }}",
        ] {
            assert!(condition_is_truthy(truthy, &ctx), "{truthy:?}");
        }
    }

    #[test]
    fn if_expression_truthy_runs_the_step() {
        let step = build_step_with_condition(Some("{{ capture.request_uuid }}"), None);
        let mut captures = HashMap::new();
        captures.insert("request_uuid".into(), serde_json::json!("abc-123"));
        assert!(condition_skip(&step, &captures, &HashSet::new()).is_none());
    }

    #[test]
    fn if_expression_falsy_unset_skips_the_step() {
        let step = build_step_with_condition(Some("{{ capture.request_uuid }}"), None);
        let result = condition_skip(&step, &HashMap::new(), &HashSet::new())
            .expect("falsy condition must produce a skip");
        assert!(result.passed, "skip-by-condition is not a failure");
        assert_eq!(
            result.error_category,
            Some(FailureCategory::SkippedByCondition)
        );
        assert_eq!(result.error_code(), None);
    }

    #[test]
    fn if_expression_falsy_optional_unset_skips_the_step() {
        let step = build_step_with_condition(Some("{{ capture.maybe }}"), None);
        let mut optional_unset = HashSet::new();
        optional_unset.insert("maybe".to_string());
        let result = condition_skip(&step, &HashMap::new(), &optional_unset)
            .expect("falsy optional-unset must produce a skip");
        assert_eq!(
            result.error_category,
            Some(FailureCategory::SkippedByCondition)
        );
    }

    #[test]
    fn unless_is_the_inverse_of_if() {
        let step = build_step_with_condition(None, Some("{{ capture.request_uuid }}"));
        let mut captures = HashMap::new();
        captures.insert("request_uuid".into(), serde_json::json!("abc-123"));
        let skipped =
            condition_skip(&step, &captures, &HashSet::new()).expect("truthy unless must skip");
        assert_eq!(
            skipped.error_category,
            Some(FailureCategory::SkippedByCondition)
        );

        assert!(condition_skip(&step, &HashMap::new(), &HashSet::new()).is_none());
    }

    #[test]
    fn no_condition_means_no_short_circuit() {
        let step = build_step_with_condition(None, None);
        assert!(condition_skip(&step, &HashMap::new(), &HashSet::new()).is_none());
    }

    // ---- NAZ-249 Scheduler: plan_schedule + SchedulingMetadata ----

    fn meta(file: &str, serial_only: bool, group: Option<&str>) -> SchedulingMetadata {
        SchedulingMetadata {
            file: file.to_string(),
            serial_only,
            group: group.map(|g| g.to_string()),
        }
    }

    #[test]
    fn plan_schedule_partitions_serial_only_files_onto_serial_bucket() {
        let metadata = vec![
            meta("a.tarn.yaml", false, None),
            meta("b.tarn.yaml", true, None),
            meta("c.tarn.yaml", false, None),
            meta("d.tarn.yaml", true, None),
        ];

        let plan = plan_schedule(&metadata, 3);

        assert_eq!(plan.serial, vec!["b.tarn.yaml", "d.tarn.yaml"]);
        assert_eq!(plan.parallel_buckets.len(), 2);
        let parallel_files: BTreeSet<String> =
            plan.parallel_buckets.iter().flatten().cloned().collect();
        assert_eq!(
            parallel_files,
            BTreeSet::from(["a.tarn.yaml".into(), "c.tarn.yaml".into()])
        );
    }

    #[test]
    fn plan_schedule_groups_same_group_onto_single_bucket() {
        let metadata = vec![
            meta("pg1.tarn.yaml", false, Some("pg")),
            meta("other.tarn.yaml", false, None),
            meta("pg2.tarn.yaml", false, Some("pg")),
            meta("another.tarn.yaml", false, None),
            meta("pg3.tarn.yaml", false, Some("pg")),
        ];

        let plan = plan_schedule(&metadata, 4);

        assert!(plan.serial.is_empty());
        let pg_bucket = plan
            .parallel_buckets
            .iter()
            .find(|b| b.iter().any(|f| f == "pg1.tarn.yaml"))
            .expect("pg bucket should exist");
        assert_eq!(
            pg_bucket,
            &vec![
                "pg1.tarn.yaml".to_string(),
                "pg2.tarn.yaml".to_string(),
                "pg3.tarn.yaml".to_string()
            ]
        );
        assert!(!pg_bucket.iter().any(|f| f == "other.tarn.yaml"));
        assert!(!pg_bucket.iter().any(|f| f == "another.tarn.yaml"));
    }

    #[test]
    fn plan_schedule_separate_groups_parallelize_across_buckets() {
        let metadata = vec![
            meta("pg1.tarn.yaml", false, Some("pg")),
            meta("pg2.tarn.yaml", false, Some("pg")),
            meta("s3a.tarn.yaml", false, Some("s3")),
            meta("s3b.tarn.yaml", false, Some("s3")),
        ];

        let plan = plan_schedule(&metadata, 2);
        assert!(plan.serial.is_empty());

        assert_eq!(plan.parallel_buckets.len(), 2);
        for bucket in &plan.parallel_buckets {
            let all_pg = bucket.iter().all(|f| f.starts_with("pg"));
            let all_s3 = bucket.iter().all(|f| f.starts_with("s3"));
            assert!(all_pg || all_s3, "bucket must not mix groups: {:?}", bucket);
        }
    }

    #[test]
    fn plan_schedule_single_worker_collapses_buckets() {
        let metadata = vec![
            meta("a.tarn.yaml", false, None),
            meta("b.tarn.yaml", false, None),
            meta("c.tarn.yaml", false, Some("pg")),
            meta("d.tarn.yaml", false, Some("pg")),
        ];

        let plan = plan_schedule(&metadata, 1);
        assert!(plan.serial.is_empty());
        assert_eq!(plan.parallel_buckets.len(), 1);
        assert_eq!(plan.parallel_buckets[0].len(), 4);
    }

    #[test]
    fn plan_schedule_zero_jobs_is_treated_as_one() {
        let metadata = vec![meta("a.tarn.yaml", false, None)];
        let plan = plan_schedule(&metadata, 0);
        assert_eq!(plan.parallel_buckets.len(), 1);
        assert_eq!(plan.parallel_buckets[0], vec!["a.tarn.yaml".to_string()]);
    }

    #[test]
    fn plan_schedule_empty_input_returns_empty_plan() {
        let plan = plan_schedule(&[], 4);
        assert!(plan.parallel_buckets.is_empty());
        assert!(plan.serial.is_empty());
    }

    #[test]
    fn plan_schedule_all_serial_only_leaves_parallel_empty() {
        let metadata = vec![
            meta("a.tarn.yaml", true, None),
            meta("b.tarn.yaml", true, Some("pg")),
        ];
        let plan = plan_schedule(&metadata, 4);
        assert!(plan.parallel_buckets.is_empty());
        assert_eq!(plan.serial, vec!["a.tarn.yaml", "b.tarn.yaml"]);
    }

    #[test]
    fn plan_schedule_serial_only_preserves_input_order() {
        let metadata = vec![
            meta("z.tarn.yaml", true, None),
            meta("a.tarn.yaml", true, None),
            meta("m.tarn.yaml", true, None),
        ];
        let plan = plan_schedule(&metadata, 2);
        assert_eq!(
            plan.serial,
            vec!["z.tarn.yaml", "a.tarn.yaml", "m.tarn.yaml"]
        );
    }

    #[test]
    fn scheduling_metadata_from_test_file_detects_file_level_serial_only() {
        let yaml = r#"
name: Ser
serial_only: true
steps:
  - name: s
    request:
      method: GET
      url: http://localhost
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let md = SchedulingMetadata::from_test_file("f.tarn.yaml", &tf);
        assert!(md.serial_only);
        assert_eq!(md.group, None);
    }

    #[test]
    fn scheduling_metadata_escalates_when_any_test_is_serial_only() {
        let yaml = r#"
name: Escalate
tests:
  fast:
    steps:
      - name: s
        request:
          method: GET
          url: http://localhost
  slow:
    serial_only: true
    steps:
      - name: s
        request:
          method: GET
          url: http://localhost
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let md = SchedulingMetadata::from_test_file("f.tarn.yaml", &tf);
        assert!(md.serial_only);
    }

    #[test]
    fn scheduling_metadata_reads_group() {
        let yaml = r#"
name: Grouped
group: postgres
steps:
  - name: s
    request:
      method: GET
      url: http://localhost
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let md = SchedulingMetadata::from_test_file("f.tarn.yaml", &tf);
        assert!(!md.serial_only);
        assert_eq!(md.group.as_deref(), Some("postgres"));
    }

    #[test]
    fn scheduling_metadata_defaults_when_unset() {
        let yaml = r#"
name: Default
steps:
  - name: s
    request:
      method: GET
      url: http://localhost
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let md = SchedulingMetadata::from_test_file("f.tarn.yaml", &tf);
        assert!(!md.serial_only);
        assert_eq!(md.group, None);
    }

    // --- NAZ-256: --test-filter / --step-filter shorthand flags ---

    #[test]
    fn build_filter_selector_requires_at_least_one_filter() {
        assert!(build_filter_selector(None, None).is_err());
    }

    #[test]
    fn build_filter_selector_accepts_test_only() {
        let sel = build_filter_selector(Some("login"), None).unwrap();
        assert_eq!(sel.test.as_deref(), Some("login"));
        assert!(sel.step.is_none());
    }

    #[test]
    fn build_filter_selector_maps_numeric_step_to_index() {
        let sel = build_filter_selector(Some("login"), Some("2")).unwrap();
        assert_eq!(sel.step, Some(crate::selector::StepSelector::Index(2)));
    }

    #[test]
    fn build_filter_selector_maps_named_step() {
        let sel = build_filter_selector(Some("login"), Some("bye")).unwrap();
        assert_eq!(
            sel.step,
            Some(crate::selector::StepSelector::Name("bye".into()))
        );
    }

    #[test]
    fn build_filter_selector_rejects_empty_step_value() {
        assert!(build_filter_selector(None, Some("   ")).is_err());
    }

    #[test]
    fn build_filter_selector_produces_wildcard_file() {
        let sel = build_filter_selector(Some("login"), None).unwrap();
        assert!(sel.matches_file("any/path/foo.tarn.yaml"));
        assert!(sel.matches_file("another/bar.tarn.yaml"));
    }

    // --- NAZ-256: run_test_steps callback API ---
    //
    // These tests drive `run_test_steps` against a dry-run test file so
    // no HTTP server is needed. The callback interception runs on every
    // step regardless of whether it actually hit the network; dry-run
    // short-circuits inside `run_step` but still produces a StepResult.

    /// B8: a dry run must not fail on captures (they only exist after a
    /// real response), must not send poll requests, must not sleep for
    /// `delay:`, and must still catch a misspelled env key.
    #[test]
    fn dry_run_handles_chains_polls_and_delays_without_sending() {
        let yaml = r#"
name: dry
steps:
  - name: login
    delay: 5s
    request:
      method: POST
      url: "http://127.0.0.1:1/login"
    capture:
      token: "$.token"
  - name: use token
    request:
      method: GET
      url: "http://127.0.0.1:1/me"
      headers:
        Authorization: "Bearer {{ capture.token }}"
  - name: poll
    poll:
      until: { status: 200 }
      interval: 1s
      max_attempts: 5
    request:
      method: GET
      url: "http://127.0.0.1:1/jobs"
  - name: typo
    request:
      method: GET
      url: "{{ env.bae_url }}/x"
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let started = std::time::Instant::now();
        let result = run_file(
            &tf,
            "dry.tarn.yaml",
            &HashMap::new(),
            &[],
            &RunOptions {
                dry_run: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "delay and poll interval must not run in a dry run"
        );
        let steps = &result.test_results[0].step_results;
        let names: Vec<(&str, bool)> = steps.iter().map(|s| (s.name.as_str(), s.passed)).collect();
        assert_eq!(
            names,
            vec![
                ("login", true),
                ("use token", true),
                ("poll", true),
                ("typo", false)
            ]
        );
        // Port 1 is closed: a sent request would have been a connection error.
        assert!(steps[..3].iter().all(|s| s.error_category.is_none()));
        assert_eq!(
            steps[1].request_info.as_ref().unwrap().headers["Authorization"],
            "Bearer {{ capture.token }}"
        );
        assert_eq!(
            steps[3].error_category,
            Some(FailureCategory::UnresolvedTemplate)
        );
    }

    #[test]
    fn render_dry_run_request_redacts_and_lists_pending_captures() {
        let yaml = r#"
name: dry
steps:
  - name: create
    request:
      method: POST
      url: "http://api/users?key=s3cret"
      headers:
        Authorization: "Bearer abc"
        X-Trace: "t-1"
      body: { password: "s3cret", name: "{{ capture.name }}" }
"#;
        let tf: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let request = prepared(
            &tf.steps[0],
            &HashMap::new(),
            &HashMap::new(),
            &HashSet::new(),
            &tf,
            None,
            Path::new("."),
        );
        let info = build_request_info(&tf.steps[0], &request, Path::new("."));
        let redaction = RedactionConfig {
            headers: vec!["authorization".into()],
            ..RedactionConfig::default()
        };
        let out = render_dry_run_request(
            &tf.steps[0],
            &request,
            &info,
            &redaction,
            &["s3cret".to_string()],
            &["capture.name".to_string(), "capture.name".to_string()],
        );
        assert!(out.contains("POST http://api/users?key=***"), "{out}");
        assert!(out.contains("Authorization: ***"), "{out}");
        assert!(out.contains("X-Trace: t-1"), "{out}");
        assert!(out.contains("\"password\": \"***\""), "{out}");
        assert!(!out.contains("s3cret"), "{out}");
        assert!(out.contains("(set at run time: capture.name)\n"), "{out}");
    }

    #[test]
    fn render_dry_run_request_shows_text_and_file_bodies_as_sent() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.bin"), [1u8, 2, 3]).unwrap();
        let tf: crate::model::TestFile = serde_yaml::from_str(
            r#"
name: dry
steps:
  - name: xml
    request:
      method: POST
      url: "http://api/x"
      headers: { Content-Type: application/xml }
      body: "<a>\n  <b/>\n</a>"
  - name: file
    request:
      method: PUT
      url: "http://api/x"
      headers: { Content-Type: application/octet-stream }
      body_file: a.bin
"#,
        )
        .unwrap();
        let render = |index: usize| {
            let step = &tf.steps[index];
            let request = prepared(
                step,
                &HashMap::new(),
                &HashMap::new(),
                &HashSet::new(),
                &tf,
                None,
                dir.path(),
            );
            let info = build_request_info(step, &request, dir.path());
            render_dry_run_request(step, &request, &info, &RedactionConfig::default(), &[], &[])
        };
        let xml = render(0);
        assert!(
            xml.contains("    body:\n      <a>\n        <b/>\n      </a>\n"),
            "{xml}"
        );
        let file = render(1);
        let expected = format!(
            "    body_file: {} (3 bytes, sent as is)\n",
            dir.path().join("a.bin").display()
        );
        assert!(file.contains(&expected), "{file}");
        assert!(!file.contains("body:"), "{file}");
    }

    fn dry_run_test_file() -> crate::model::TestFile {
        let yaml = r#"
name: Debug callback fixture
tests:
  scenario:
    steps:
      - name: s1
        request:
          method: GET
          url: "http://127.0.0.1:1/health"
      - name: s2
        request:
          method: GET
          url: "http://127.0.0.1:1/health"
      - name: s3
        request:
          method: GET
          url: "http://127.0.0.1:1/health"
"#;
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn run_test_steps_continue_runs_every_step_in_order() {
        let tf = dry_run_test_file();
        let mut names = Vec::new();
        let opts = StepByStepOptions {
            run: RunOptions {
                dry_run: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let report = run_test_steps(
            &tf,
            "dry.tarn.yaml",
            &HashMap::new(),
            "scenario",
            &opts,
            |outcome| {
                names.push(outcome.result.name.clone());
                StepControl::Continue
            },
        )
        .unwrap();
        assert_eq!(names, vec!["s1", "s2", "s3"]);
        assert_eq!(report.test_results.len(), 3);
        assert!(!report.aborted);
    }

    #[test]
    fn run_test_steps_stop_short_circuits_remaining() {
        let tf = dry_run_test_file();
        let mut names = Vec::new();
        let opts = StepByStepOptions {
            run: RunOptions {
                dry_run: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let report = run_test_steps(
            &tf,
            "dry.tarn.yaml",
            &HashMap::new(),
            "scenario",
            &opts,
            |outcome| {
                names.push(outcome.result.name.clone());
                if outcome.result.name == "s1" {
                    StepControl::Stop
                } else {
                    StepControl::Continue
                }
            },
        )
        .unwrap();
        assert_eq!(names, vec!["s1"]);
        assert!(report.aborted);
        assert_eq!(report.test_results.len(), 1);
    }

    #[test]
    fn run_test_steps_retry_reruns_current_step_without_advancing() {
        let tf = dry_run_test_file();
        let mut attempts: HashMap<String, u32> = HashMap::new();
        let opts = StepByStepOptions {
            run: RunOptions {
                dry_run: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let report = run_test_steps(
            &tf,
            "dry.tarn.yaml",
            &HashMap::new(),
            "scenario",
            &opts,
            |outcome| {
                let name = outcome.result.name.clone();
                let counter = attempts.entry(name.clone()).or_insert(0);
                *counter += 1;
                if name == "s2" && *counter < 3 {
                    StepControl::Retry
                } else {
                    StepControl::Continue
                }
            },
        )
        .unwrap();

        // Every step runs at least once; s2 runs 3 times (2 retries + 1 final).
        assert_eq!(attempts["s1"], 1);
        assert_eq!(attempts["s2"], 3);
        assert_eq!(attempts["s3"], 1);
        // The final report only records the advancing result — retries
        // are discarded so the final view shows one row per step.
        assert_eq!(report.test_results.len(), 3);
    }

    #[test]
    fn run_test_steps_runs_the_test_teardown_with_its_captures_then_the_file_teardown() {
        let tf = crate::parser::parse_str(
            r#"
name: Debug teardown
setup:
  - name: seed
    command:
      run: "echo seed=S1"
      capture:
        seed: { stdout_regex: "seed=(\\S+)" }
tests:
  scenario:
    steps:
      - name: create
        command:
          run: "echo id=42"
          capture:
            id: { stdout_regex: "id=(\\d+)" }
    teardown:
      - name: delete
        command:
          run: "echo deleted {{ capture.id }}"
teardown:
  - name: sweep
    command:
      run: "echo sweep {{ capture.seed }}"
"#,
            Path::new("debug.tarn.yaml"),
        )
        .unwrap();
        let opts = StepByStepOptions {
            run: RunOptions {
                allow_exec: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut seen = Vec::new();
        let report = run_test_steps(
            &tf,
            "debug.tarn.yaml",
            &HashMap::new(),
            "scenario",
            &opts,
            |outcome| {
                let mut names: Vec<String> = outcome.captures.keys().cloned().collect();
                names.sort();
                seen.push((outcome.phase, outcome.result.name.clone(), names));
                StepControl::Continue
            },
        )
        .unwrap();
        let ids = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(
            seen,
            [
                (StepPhase::Setup, "seed".to_string(), ids(&["seed"])),
                (StepPhase::Test, "create".to_string(), ids(&["id", "seed"])),
                (
                    StepPhase::TestTeardown,
                    "delete".to_string(),
                    ids(&["id", "seed"])
                ),
                // The file's teardown works on the setup's captures, as
                // in a full run.
                (StepPhase::Teardown, "sweep".to_string(), ids(&["seed"])),
            ]
        );
        assert!(report.test_teardown_results[0].passed);
        assert_eq!(report.teardown_results.len(), 1);
        assert_eq!(report.captures["id"], serde_json::json!("42"));
    }

    #[test]
    fn run_test_steps_unknown_test_returns_config_error() {
        let tf = dry_run_test_file();
        let opts = StepByStepOptions::default();
        let err = run_test_steps(
            &tf,
            "dry.tarn.yaml",
            &HashMap::new(),
            "does_not_exist",
            &opts,
            |_| StepControl::Continue,
        )
        .unwrap_err();
        assert!(err.to_string().contains("no test named"));
    }

    // --- Progress counter & planning ---

    #[test]
    fn progress_counter_advance_is_sequential() {
        let counter = ProgressCounter::new(5);
        assert_eq!(counter.total(), 5);
        assert_eq!(counter.advance(), 1);
        assert_eq!(counter.advance(), 2);
        assert_eq!(counter.advance(), 3);
    }

    #[test]
    fn progress_counter_advance_is_thread_safe() {
        use std::collections::BTreeSet;
        use std::sync::Arc;

        let counter = Arc::new(ProgressCounter::new(200));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let c = Arc::clone(&counter);
            handles.push(std::thread::spawn(move || {
                let mut out = Vec::with_capacity(25);
                for _ in 0..25 {
                    out.push(c.advance());
                }
                out
            }));
        }
        let mut all: Vec<u32> = Vec::new();
        for h in handles {
            all.extend(h.join().unwrap());
        }
        all.sort();
        let unique: BTreeSet<u32> = all.iter().copied().collect();
        assert_eq!(unique.len(), 200, "advance must hand out unique indices");
        assert_eq!(*unique.iter().next().unwrap(), 1);
        assert_eq!(*unique.iter().next_back().unwrap(), 200);
    }

    /// Records the step hooks a run fires, in order.
    #[derive(Default)]
    struct StepRecorder(std::sync::Mutex<Vec<String>>);

    impl ProgressReporter for StepRecorder {
        fn file_started(&self, _: &str, _: &str) {}
        fn step_started(&self, step: &StepStart<'_>) {
            self.0.lock().unwrap().push(format!(
                "start {} {} #{} {} {:?}",
                step.phase.as_str(),
                step.test,
                step.step_index,
                step.step,
                step.position
            ));
        }
        fn step_finished(&self, step: &StepStart<'_>, result: &StepResult) {
            self.0.lock().unwrap().push(format!(
                "end {} #{} passed={} at {:?}",
                step.step, step.step_index, result.passed, result.progress_index
            ));
        }
        fn setup_finished(&self, _: &[StepResult], _: &ReportContext) {}
        fn test_finished(&self, _: &TestResult, _: &ReportContext) {}
        fn teardown_finished(&self, _: &[StepResult], _: &ReportContext) {}
        fn file_finished(&self, _: &FileResult) {}
    }

    fn named_step(name: &str) -> Step {
        serde_yaml::from_str(&format!(
            "name: {name}\nrequest: {{ method: GET, url: 'http://x' }}"
        ))
        .unwrap()
    }

    #[test]
    fn step_watch_announces_steps_and_stamps_their_run_position() {
        use std::sync::Arc;

        let counter = Arc::new(ProgressCounter::new(7));
        let recorder = StepRecorder::default();
        let watch = StepWatch {
            file_path: "a.tarn.yaml",
            phase: StepPhase::Test,
            test_name: "login",
            first_index: 0,
            counter: Some(&counter),
            progress: Some(&recorder),
            events: None,
        };
        for (index, name) in ["ping", "pong"].into_iter().enumerate() {
            let step = named_step(name);
            let position = watch.start(index, &step);
            let mut result = StepResult {
                passed: index == 0,
                ..Default::default()
            };
            watch.finish(index, &step, &mut result, position);
            assert_eq!(result.progress_index, Some(index as u32 + 1));
            assert_eq!(result.progress_total, Some(7));
        }
        assert_eq!(
            *recorder.0.lock().unwrap(),
            [
                "start test login #0 ping Some((1, 7))",
                "end ping #0 passed=true at Some(1)",
                "start test login #1 pong Some((2, 7))",
                "end pong #1 passed=false at Some(2)",
            ]
        );
    }

    #[test]
    fn an_unobserved_step_watch_stamps_no_position() {
        let watch = StepWatch::unobserved("a.tarn.yaml", StepPhase::Setup, "setup");
        let step = named_step("ping");
        let position = watch.start(0, &step);
        assert_eq!(position, None);
        let mut result = StepResult::default();
        watch.finish(0, &step, &mut result, position);
        assert_eq!(result.progress_index, None);
        assert_eq!(result.progress_total, None);
    }

    fn parse_test_file(yaml: &str) -> crate::model::TestFile {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn count_planned_handles_flat_format() {
        let file = parse_test_file(
            r#"
name: flat
steps:
  - name: s1
    request:
      method: GET
      url: http://x/1
  - name: s2
    request:
      method: GET
      url: http://x/2
"#,
        );
        let parsed = vec![("flat.tarn.yaml".to_string(), file)];
        assert_eq!(count_planned_test_steps(&parsed, &[], &[]), 2);
    }

    #[test]
    fn count_planned_sums_named_test_groups() {
        let file = parse_test_file(
            r#"
name: named
tests:
  alpha:
    steps:
      - name: a1
        request:
          method: GET
          url: http://x/a1
      - name: a2
        request:
          method: GET
          url: http://x/a2
  beta:
    steps:
      - name: b1
        request:
          method: GET
          url: http://x/b1
"#,
        );
        let parsed = vec![("named.tarn.yaml".to_string(), file)];
        assert_eq!(count_planned_test_steps(&parsed, &[], &[]), 3);
    }

    #[test]
    fn count_planned_excludes_setup_and_teardown() {
        let file = parse_test_file(
            r#"
name: with-setup
setup:
  - name: login
    request:
      method: GET
      url: http://x/login
tests:
  t1:
    steps:
      - name: real
        request:
          method: GET
          url: http://x/real
teardown:
  - name: cleanup
    request:
      method: GET
      url: http://x/cleanup
"#,
        );
        let parsed = vec![("with-setup.tarn.yaml".to_string(), file)];
        // Only `t1.real` is a test-phase step; setup/teardown are excluded.
        assert_eq!(count_planned_test_steps(&parsed, &[], &[]), 1);
    }

    #[test]
    fn count_planned_respects_tag_filter() {
        let file = parse_test_file(
            r#"
name: tagged
tests:
  alpha:
    tags: [smoke]
    steps:
      - name: a1
        request:
          method: GET
          url: http://x/a1
      - name: a2
        request:
          method: GET
          url: http://x/a2
  beta:
    tags: [slow]
    steps:
      - name: b1
        request:
          method: GET
          url: http://x/b1
"#,
        );
        let parsed = vec![("tagged.tarn.yaml".to_string(), file)];
        let smoke = parse_tag_filter("smoke");
        assert_eq!(count_planned_test_steps(&parsed, &smoke, &[]), 2);
        let slow = parse_tag_filter("slow");
        assert_eq!(count_planned_test_steps(&parsed, &slow, &[]), 1);
    }

    #[test]
    fn count_planned_sums_across_multiple_files() {
        let a = parse_test_file(
            r#"
name: a
steps:
  - name: s1
    request: { method: GET, url: http://x/1 }
  - name: s2
    request: { method: GET, url: http://x/2 }
"#,
        );
        let b = parse_test_file(
            r#"
name: b
tests:
  t1:
    steps:
      - name: s1
        request: { method: GET, url: http://x/3 }
"#,
        );
        let parsed = vec![
            ("a.tarn.yaml".to_string(), a),
            ("b.tarn.yaml".to_string(), b),
        ];
        assert_eq!(count_planned_test_steps(&parsed, &[], &[]), 3);
    }

    #[test]
    fn dry_run_file_stamps_global_progress_indices() {
        use std::sync::Arc;

        // Two named tests with two steps each — under dry-run mode the
        // runner still produces `StepResult`s, so the counter must
        // assign indices 1..=4 in order.
        let yaml = r#"
name: dry
tests:
  alpha:
    steps:
      - name: a1
        request: { method: GET, url: http://x/a1 }
      - name: a2
        request: { method: GET, url: http://x/a2 }
  beta:
    steps:
      - name: b1
        request: { method: GET, url: http://x/b1 }
      - name: b2
        request: { method: GET, url: http://x/b2 }
setup:
  - name: setup-step
    request: { method: GET, url: http://x/setup }
teardown:
  - name: teardown-step
    request: { method: GET, url: http://x/teardown }
"#;
        let test_file: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let parsed = vec![("dry.tarn.yaml".to_string(), test_file.clone())];
        let total = count_planned_test_steps(&parsed, &[], &[]);
        assert_eq!(total, 4);

        let counter = Arc::new(ProgressCounter::new(total));
        let observers = RunObservers::new().with_progress_counter(Some(&counter));
        let opts = RunOptions {
            dry_run: true,
            ..RunOptions::default()
        };
        let mut jars = HashMap::new();
        let result = run_file_with_observers(
            &test_file,
            "dry.tarn.yaml",
            &HashMap::new(),
            Selection {
                tags: &[],
                selectors: &[],
            },
            &opts,
            &mut jars,
            &observers,
        )
        .unwrap();

        let indices: Vec<Option<u32>> = result
            .test_results
            .iter()
            .flat_map(|t| t.step_results.iter())
            .map(|s| s.progress_index)
            .collect();
        assert_eq!(
            indices,
            vec![Some(1), Some(2), Some(3), Some(4)],
            "test steps must be numbered 1..=N in order"
        );
        for tr in &result.test_results {
            for s in &tr.step_results {
                assert_eq!(s.progress_total, Some(4));
            }
        }
        // Setup and teardown are NOT counted.
        assert!(result
            .setup_results
            .iter()
            .all(|s| s.progress_index.is_none()));
        assert!(result
            .teardown_results
            .iter()
            .all(|s| s.progress_index.is_none()));
    }

    #[test]
    fn dry_run_without_counter_leaves_progress_unset() {
        let yaml = r#"
name: dry
tests:
  alpha:
    steps:
      - name: a1
        request: { method: GET, url: http://x/a1 }
"#;
        let test_file: crate::model::TestFile = serde_yaml::from_str(yaml).unwrap();
        let observers = RunObservers::new();
        let opts = RunOptions {
            dry_run: true,
            ..RunOptions::default()
        };
        let mut jars = HashMap::new();
        let result = run_file_with_observers(
            &test_file,
            "dry.tarn.yaml",
            &HashMap::new(),
            Selection {
                tags: &[],
                selectors: &[],
            },
            &opts,
            &mut jars,
            &observers,
        )
        .unwrap();
        let step = &result.test_results[0].step_results[0];
        assert!(step.progress_index.is_none());
        assert!(step.progress_total.is_none());
    }
}
