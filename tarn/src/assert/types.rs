use crate::model::{Location, MultipartBody, RedactionConfig};
use crate::report::shape_diagnosis::ShapeMismatchDiagnosis;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Category of failure for structured error reporting.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum FailureCategory {
    AssertionFailed,
    ConnectionError,
    Timeout,
    ParseError,
    CaptureError,
    UnresolvedTemplate,
    /// The step's asserted or captured JSONPath missed on a JSON object
    /// response whose shape differs from the expected path in a way
    /// that the [`crate::report::shape_diagnosis`] heuristic could
    /// explain with a high-confidence replacement (NAZ-415). This is
    /// set *only* when the diagnosis yielded at least one `High`
    /// candidate; lower-confidence drift is left as `AssertionFailed`
    /// / `CaptureError` with a `response_shape_mismatch` hint attached,
    /// so we never downgrade a real assertion failure silently.
    ResponseShapeMismatch,
    /// The step was not executed because a capture referenced in its
    /// request failed in an earlier step of the same test. Carrying a
    /// distinct category (rather than re-emitting `UnresolvedTemplate`)
    /// lets reports collapse cascade fallout under the root cause
    /// without misrepresenting the later step as a fresh failure.
    SkippedDueToFailedCapture,
    /// The step was not executed because `fail_fast_within_test` is on
    /// and an earlier step in the same test already failed.
    SkippedDueToFailFast,
    /// The step was not executed because its inline `if:` / `unless:`
    /// predicate evaluated falsy / truthy respectively. Distinct from
    /// the other skipped categories because there is no underlying
    /// failure — the skip is a feature, not fallout. Steps carrying
    /// this category are reported with `passed: true` so tests don't
    /// fail when a conditional branch legitimately skips.
    SkippedByCondition,
    /// A `command:` step (NAZ-464) was not executed because the run
    /// did not opt in to shell execution. Steps in this state carry
    /// `passed: true` — the skip is a security default, not fallout —
    /// and the report carries a one-line note pointing the user at
    /// `--allow-exec` / `tarn.config.yaml: allow_exec: true`.
    SkippedByPolicy,
    /// The step's test was not run because it is marked `skip:`, or
    /// because another test of its file is marked `only:`. Reported with
    /// `passed: true`: the author chose the skip.
    SkippedByMark,
    /// The step was not run because the run was interrupted (SIGINT /
    /// SIGTERM, see [`crate::interrupt`]) before it started. Reported
    /// with `passed: false`: it did not pass, though nothing failed.
    SkippedDueToInterrupt,
    /// A `command:` step exited non-zero, was terminated by a signal,
    /// or its stdout regex capture missed without `optional: true`.
    /// Distinct from `AssertionFailed` because the failure is rooted
    /// in the child process result, not an HTTP response, and from
    /// `Timeout` because the runner does not currently impose its own
    /// time bound on child processes.
    CommandFailed,
    /// The request was not sent: its `auth: { oauth2: ... }` got no
    /// token, because the token endpoint refused or its answer has none.
    /// (An endpoint that does not answer is a `ConnectionError`.)
    AuthFailed,
}

impl FailureCategory {
    /// Every category.
    pub const ALL: [FailureCategory; 15] = [
        FailureCategory::AssertionFailed,
        FailureCategory::ConnectionError,
        FailureCategory::Timeout,
        FailureCategory::ParseError,
        FailureCategory::CaptureError,
        FailureCategory::UnresolvedTemplate,
        FailureCategory::ResponseShapeMismatch,
        FailureCategory::SkippedDueToFailedCapture,
        FailureCategory::SkippedDueToFailFast,
        FailureCategory::SkippedByCondition,
        FailureCategory::SkippedByPolicy,
        FailureCategory::SkippedByMark,
        FailureCategory::SkippedDueToInterrupt,
        FailureCategory::CommandFailed,
        FailureCategory::AuthFailed,
    ];

    /// Whether the step did not run at all.
    pub fn is_skip(self) -> bool {
        matches!(
            self,
            FailureCategory::SkippedDueToFailedCapture
                | FailureCategory::SkippedDueToFailFast
                | FailureCategory::SkippedByCondition
                | FailureCategory::SkippedByPolicy
                | FailureCategory::SkippedByMark
                | FailureCategory::SkippedDueToInterrupt
        )
    }

    /// The category's name in reports and events, as serde writes it.
    pub fn as_str(self) -> &'static str {
        match self {
            FailureCategory::AssertionFailed => "assertion_failed",
            FailureCategory::ConnectionError => "connection_error",
            FailureCategory::Timeout => "timeout",
            FailureCategory::ParseError => "parse_error",
            FailureCategory::CaptureError => "capture_error",
            FailureCategory::UnresolvedTemplate => "unresolved_template",
            FailureCategory::ResponseShapeMismatch => "response_shape_mismatch",
            FailureCategory::SkippedDueToFailedCapture => "skipped_due_to_failed_capture",
            FailureCategory::SkippedDueToFailFast => "skipped_due_to_fail_fast",
            FailureCategory::SkippedByCondition => "skipped_by_condition",
            FailureCategory::SkippedByPolicy => "skipped_by_policy",
            FailureCategory::SkippedByMark => "skipped_by_mark",
            FailureCategory::SkippedDueToInterrupt => "skipped_due_to_interrupt",
            FailureCategory::CommandFailed => "command_failed",
            FailureCategory::AuthFailed => "auth_failed",
        }
    }
}

/// Stable machine-readable failure code for programmatic handling.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    AssertionMismatch,
    CaptureExtractionFailed,
    PollConditionNotMet,
    RequestTimedOut,
    ConnectionRefused,
    DnsResolutionFailed,
    TlsVerificationFailed,
    RedirectLimitExceeded,
    NetworkError,
    InterpolationFailed,
    ValidationFailed,
    ConfigurationError,
    ParseError,
    /// Paired with `SkippedDueToFailedCapture` / `SkippedDueToFailFast`
    /// so consumers can filter cascade fallout from primary failures.
    SkippedDependency,
    /// A `command:` step exited non-zero, was killed by a signal, or
    /// failed a stdout regex capture. Paired with
    /// `FailureCategory::CommandFailed`.
    CommandFailed,
    /// Paired with `FailureCategory::AuthFailed`.
    AuthFailed,
    /// Paired with `FailureCategory::SkippedDueToInterrupt`: the run was
    /// stopped before the step started.
    Interrupted,
}

/// Result of a single assertion check.
#[derive(Debug, Clone)]
pub struct AssertionResult {
    /// What was asserted (e.g., "status", "body $.name", "header content-type")
    pub assertion: String,
    /// Whether it passed
    pub passed: bool,
    /// Expected value (for display)
    pub expected: String,
    /// Actual value (for display)
    pub actual: String,
    /// Human-readable message
    pub message: String,
    /// Optional unified diff for whole-body mismatches
    pub diff: Option<String>,
    /// Source location of the assertion operator key in the originating
    /// YAML file. Optional for backwards compatibility and because not
    /// every assertion originates from a YAML node (e.g. the synthetic
    /// `runtime`/`interpolation` assertions manufactured by the runner).
    pub location: Option<Location>,
    /// Structured response-shape drift hint (NAZ-415). Populated when a
    /// body-assertion JSONPath missed on an object response whose shape
    /// the heuristic could describe; the runner lifts this to the
    /// step-level `response_shape_mismatch` field for reporting.
    pub response_shape_mismatch: Option<ShapeMismatchDiagnosis>,
}

/// Assertions that record how a step ended rather than compare a value:
/// their `actual` is a fixed label (`runtime error`, `extraction failed`)
/// and the cause is only in `message`.
const OUTCOME_ASSERTIONS: &[&str] = &["runtime", "file", "capture", "script"];

impl AssertionResult {
    /// Whether this records an outcome (see [`OUTCOME_ASSERTIONS`]), so
    /// `message`, not `expected` / `actual`, says what went wrong.
    pub fn is_outcome(&self) -> bool {
        OUTCOME_ASSERTIONS.contains(&self.assertion.as_str())
    }

    pub fn pass(
        assertion: impl Into<String>,
        expected: impl Into<String>,
        actual: impl Into<String>,
    ) -> Self {
        let assertion = assertion.into();
        let expected = expected.into();
        let actual = actual.into();
        Self {
            message: format!("{}: OK", assertion),
            assertion,
            passed: true,
            expected,
            actual,
            diff: None,
            location: None,
            response_shape_mismatch: None,
        }
    }

    pub fn fail(
        assertion: impl Into<String>,
        expected: impl Into<String>,
        actual: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            assertion: assertion.into(),
            passed: false,
            expected: expected.into(),
            actual: actual.into(),
            message: message.into(),
            diff: None,
            location: None,
            response_shape_mismatch: None,
        }
    }

    pub fn fail_with_diff(
        assertion: impl Into<String>,
        expected: impl Into<String>,
        actual: impl Into<String>,
        message: impl Into<String>,
        diff: impl Into<String>,
    ) -> Self {
        Self {
            assertion: assertion.into(),
            passed: false,
            expected: expected.into(),
            actual: actual.into(),
            message: message.into(),
            diff: Some(diff.into()),
            location: None,
            response_shape_mismatch: None,
        }
    }

    /// Attach a source location to this assertion result. Used by the
    /// runner to stamp each assertion with the position of its YAML
    /// operator key so downstream consumers can anchor failures on
    /// the exact source range.
    pub fn with_location(mut self, location: Option<Location>) -> Self {
        self.location = location;
        self
    }

    /// Attach a [`ShapeMismatchDiagnosis`] to a failing assertion. The
    /// diagnosis is lifted to the step's `response_shape_mismatch`
    /// field when the runner assembles the [`StepResult`], and the
    /// step's category is upgraded to
    /// [`FailureCategory::ResponseShapeMismatch`] only when the
    /// diagnosis is high confidence — see
    /// [`crate::report::shape_diagnosis`] for the heuristic.
    pub fn with_shape_diagnosis(mut self, diagnosis: ShapeMismatchDiagnosis) -> Self {
        self.response_shape_mismatch = Some(diagnosis);
        self
    }
}

/// Result of executing a single step.
///
/// `Default` is derived so test fixtures and runner helpers can
/// construct a [`StepResult`] with `..Default::default()` and only
/// override the fields they care about. New fields therefore do not
/// have to be added to every literal across the codebase.
#[derive(Debug, Clone, Default)]
pub struct StepResult {
    pub name: String,
    /// Optional human-readable description carried over from `Step.description`.
    /// Included in the JSON report and rendered in the human formatter.
    pub description: Option<String>,
    /// Mirrors `Step.debug` so renderers can decide whether to embed
    /// request/response for this step even when it passes (NAZ-244).
    pub debug: bool,
    pub passed: bool,
    pub duration_ms: u64,
    pub assertion_results: Vec<AssertionResult>,
    /// HTTP request details (included in JSON output for failed steps)
    pub request_info: Option<RequestInfo>,
    /// HTTP response details (included in JSON output for failed steps)
    pub response_info: Option<ResponseInfo>,
    /// Category of failure (for structured error taxonomy in JSON output)
    pub error_category: Option<FailureCategory>,
    /// HTTP response status code (available for all executed steps)
    pub response_status: Option<u16>,
    /// Brief summary of the response (e.g., "200 OK", "Array[3] items")
    pub response_summary: Option<String>,
    /// Names of captures set by this step
    pub captures_set: Vec<String>,
    /// How many requests a `poll:` that failed on its conditions made.
    pub poll_attempts: Option<u32>,
    /// Source location of the step's `name:` node in the originating
    /// YAML file. Optional for backwards compatibility (e.g. steps
    /// expanded from an `include:` directive do not carry locations in
    /// the first iteration of this feature).
    pub location: Option<Location>,
    /// Structured response-shape drift hint (NAZ-415). Populated when a
    /// body-assertion or capture JSONPath missed on a JSON object
    /// response and the shape-diagnosis heuristic produced at least
    /// one observation (keys + type) — candidate fixes may be empty if
    /// the heuristic couldn't suggest anything, but the observed shape
    /// is still carried for agent consumption.
    pub response_shape_mismatch: Option<ShapeMismatchDiagnosis>,
    /// The OpenAPI operation the request belongs to, when the file has a
    /// document and the request was answered.
    pub openapi: Option<crate::openapi::contract::ObservedOperation>,
    /// 1-based global progress index across the whole run. Stamped by
    /// [`crate::runner::run_steps`] only on test-phase steps when a
    /// shared [`crate::runner::ProgressCounter`] is attached via
    /// [`crate::runner::RunObservers`]. `None` for setup/teardown steps
    /// and for library callers that did not pre-compute a total.
    pub progress_index: Option<u32>,
    /// Total number of test-phase steps planned for the run (after tag
    /// and selector filtering). Carried alongside [`Self::progress_index`]
    /// so renderers can display `[X/Y]` without consulting external state.
    pub progress_total: Option<u32>,
}

impl StepResult {
    /// A `poll:` step whose `until` condition never held. It shares the
    /// `timeout` category with a request timeout but is an outcome of
    /// the system under test, not a transport failure.
    pub fn is_poll_timeout(&self) -> bool {
        self.error_category == Some(FailureCategory::Timeout)
            && self.assertion_results.iter().any(|a| a.assertion == "poll")
    }

    /// The step failed because the request never got a response
    /// (connection refused, DNS, TLS, too many redirects, request
    /// timeout). These — and only these — make a run exit with code 3.
    pub fn is_transport_failure(&self) -> bool {
        match self.error_category {
            Some(FailureCategory::ConnectionError) => true,
            Some(FailureCategory::Timeout) => !self.is_poll_timeout(),
            _ => false,
        }
    }

    /// Why the step was not run, if it was skipped: its `if:` /
    /// `unless:` chose to, it is a `command:` step without
    /// `--allow-exec`, an earlier failure in its test (a failed
    /// capture, `fail_fast_within_test`) made it moot, or the run was
    /// interrupted.
    pub fn skip_reason(&self) -> Option<&str> {
        match self.error_category? {
            FailureCategory::SkippedByCondition
            | FailureCategory::SkippedByPolicy
            | FailureCategory::SkippedByMark => Some(
                self.assertion_results
                    .first()
                    .map_or("skipped", |a| a.actual.as_str()),
            ),
            FailureCategory::SkippedDueToFailedCapture
            | FailureCategory::SkippedDueToFailFast
            | FailureCategory::SkippedDueToInterrupt => Some(
                self.assertion_results
                    .iter()
                    .find(|a| !a.passed)
                    .map_or("skipped", |a| a.message.as_str()),
            ),
            _ => None,
        }
    }

    pub fn total_assertions(&self) -> usize {
        self.assertion_results.len()
    }

    pub fn passed_assertions(&self) -> usize {
        self.assertion_results.iter().filter(|a| a.passed).count()
    }

    pub fn failed_assertions(&self) -> usize {
        self.assertion_results.iter().filter(|a| !a.passed).count()
    }

    pub fn failures(&self) -> Vec<&AssertionResult> {
        self.assertion_results
            .iter()
            .filter(|a| !a.passed)
            .collect()
    }

    pub fn error_code(&self) -> Option<ErrorCode> {
        let message = self.primary_failure_message().unwrap_or_default();
        let lower = message.to_ascii_lowercase();

        match self.error_category {
            Some(FailureCategory::AssertionFailed) => Some(ErrorCode::AssertionMismatch),
            // Drift is a specific kind of assertion miss — surfaces the
            // same `AssertionMismatch` code so callers that only filter
            // by code see no regression, while the category distinguishes.
            Some(FailureCategory::ResponseShapeMismatch) => Some(ErrorCode::AssertionMismatch),
            Some(FailureCategory::CaptureError) => Some(ErrorCode::CaptureExtractionFailed),
            Some(FailureCategory::Timeout) => {
                if self.is_poll_timeout() {
                    Some(ErrorCode::PollConditionNotMet)
                } else {
                    Some(ErrorCode::RequestTimedOut)
                }
            }
            Some(FailureCategory::UnresolvedTemplate) => Some(ErrorCode::InterpolationFailed),
            Some(FailureCategory::SkippedDueToFailedCapture)
            | Some(FailureCategory::SkippedDueToFailFast) => Some(ErrorCode::SkippedDependency),
            // `SkippedByCondition` is an intentional, non-failure skip.
            // Steps in this state carry `passed: true` and return no
            // error code — downstream consumers should treat them as
            // observational, not as cascade fallout.
            Some(FailureCategory::SkippedByCondition) => None,
            // `SkippedByPolicy` is the same shape: a `command:` step
            // legitimately skipped because the run was not granted
            // `--allow-exec`. No error code, `passed: true`.
            Some(FailureCategory::SkippedByPolicy) => None,
            // So is a test marked `skip:` or left out by `only:`.
            Some(FailureCategory::SkippedByMark) => None,
            Some(FailureCategory::CommandFailed) => Some(ErrorCode::CommandFailed),
            Some(FailureCategory::AuthFailed) => Some(ErrorCode::AuthFailed),
            Some(FailureCategory::SkippedDueToInterrupt) => Some(ErrorCode::Interrupted),
            Some(FailureCategory::ParseError) => {
                if lower.contains("interpolation") {
                    Some(ErrorCode::InterpolationFailed)
                } else if lower.contains("validation") {
                    Some(ErrorCode::ValidationFailed)
                } else if lower.contains("config") {
                    Some(ErrorCode::ConfigurationError)
                } else {
                    Some(ErrorCode::ParseError)
                }
            }
            Some(FailureCategory::ConnectionError) => {
                if lower.contains("tls verification failed") {
                    Some(ErrorCode::TlsVerificationFailed)
                } else if lower.contains("too many redirects") {
                    Some(ErrorCode::RedirectLimitExceeded)
                } else if lower.contains("connection refused") {
                    Some(ErrorCode::ConnectionRefused)
                } else if lower.contains("failed to lookup")
                    || lower.contains("dns")
                    || lower.contains("no such host")
                    || lower.contains("name or service not known")
                {
                    Some(ErrorCode::DnsResolutionFailed)
                } else {
                    Some(ErrorCode::NetworkError)
                }
            }
            None => None,
        }
    }

    fn primary_failure_message(&self) -> Option<&str> {
        self.assertion_results
            .iter()
            .find(|assertion| !assertion.passed)
            .map(|assertion| assertion.message.as_str())
    }
}

/// HTTP request info for reporting.
#[derive(Debug, Clone)]
pub struct RequestInfo {
    pub method: String,
    pub url: String,
    pub headers: HashMap<String, String>,
    pub body: Option<serde_json::Value>,
    pub multipart: Option<MultipartBody>,
    /// Set when the body was a `body_file` sent byte for byte (under a
    /// non-JSON Content-Type); `body` is then `None`.
    pub body_file: Option<RequestBodyFile>,
}

/// A `body_file` a request sent as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestBodyFile {
    /// The file's path, resolved against the test file's directory.
    pub path: String,
    /// Its size in bytes.
    pub bytes: u64,
}

/// HTTP response info for reporting.
#[derive(Debug, Clone)]
pub struct ResponseInfo {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Option<serde_json::Value>,
}

/// Result of a named test group.
#[derive(Debug, Clone)]
pub struct TestResult {
    pub name: String,
    pub description: Option<String>,
    pub passed: bool,
    pub duration_ms: u64,
    pub step_results: Vec<StepResult>,
    /// All captured values at the end of this test group
    pub captures: HashMap<String, serde_json::Value>,
    /// The test's own `teardown:` steps, run after `step_results`
    /// however they ended. Their failures fail the test.
    pub teardown_results: Vec<StepResult>,
    /// For a case of a parameterized test, the name the test is written
    /// under (`name` is the case's own, `BASE [k=v]`).
    pub case_of: Option<String>,
}

impl TestResult {
    /// The test's steps, then its teardown steps.
    pub fn all_steps(&self) -> impl Iterator<Item = &StepResult> {
        self.step_results.iter().chain(&self.teardown_results)
    }

    pub fn total_steps(&self) -> usize {
        self.step_results.len() + self.teardown_results.len()
    }

    pub fn passed_steps(&self) -> usize {
        self.all_steps().filter(|s| s.passed).count()
    }

    pub fn failed_steps(&self) -> usize {
        self.all_steps().filter(|s| !s.passed).count()
    }
}

/// Result of running an entire test file.
#[derive(Debug, Clone)]
pub struct FileResult {
    pub file: String,
    pub name: String,
    pub passed: bool,
    pub duration_ms: u64,
    pub redaction: RedactionConfig,
    pub redacted_values: Vec<String>,
    pub setup_results: Vec<StepResult>,
    pub test_results: Vec<TestResult>,
    pub teardown_results: Vec<StepResult>,
}

impl FileResult {
    pub fn total_steps(&self) -> usize {
        self.setup_results.len()
            + self
                .test_results
                .iter()
                .map(|t| t.total_steps())
                .sum::<usize>()
            + self.teardown_results.len()
    }

    pub fn passed_steps(&self) -> usize {
        self.setup_results.iter().filter(|s| s.passed).count()
            + self
                .test_results
                .iter()
                .map(|t| t.passed_steps())
                .sum::<usize>()
            + self.teardown_results.iter().filter(|s| s.passed).count()
    }

    pub fn failed_steps(&self) -> usize {
        self.total_steps() - self.passed_steps()
    }

    /// Every step in run order: setup, each test's steps, teardown.
    pub fn all_steps(&self) -> impl Iterator<Item = &StepResult> {
        self.setup_results
            .iter()
            .chain(self.test_results.iter().flat_map(TestResult::all_steps))
            .chain(&self.teardown_results)
    }
}

/// Top-level run result.
#[derive(Debug, Clone)]
pub struct RunResult {
    pub file_results: Vec<FileResult>,
    pub duration_ms: u64,
}

impl RunResult {
    pub fn passed(&self) -> bool {
        self.file_results.iter().all(|f| f.passed)
    }

    pub fn total_files(&self) -> usize {
        self.file_results.len()
    }

    pub fn total_steps(&self) -> usize {
        self.file_results.iter().map(|f| f.total_steps()).sum()
    }

    pub fn passed_steps(&self) -> usize {
        self.file_results.iter().map(|f| f.passed_steps()).sum()
    }

    pub fn failed_steps(&self) -> usize {
        self.file_results.iter().map(|f| f.failed_steps()).sum()
    }

    /// Steps that did not run by intent (`if:` / `unless:`, `skip:` /
    /// `only:`, a `command:` step without `--allow-exec`). They count as
    /// passed in [`Self::passed_steps`].
    pub fn skipped_steps(&self) -> usize {
        self.file_results
            .iter()
            .flat_map(FileResult::all_steps)
            .filter(|s| s.passed && s.skip_reason().is_some())
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_str_is_the_serde_name_of_every_category() {
        // `ALL` misses no variant: this match fails to compile when one
        // is added without being listed.
        for category in FailureCategory::ALL {
            match category {
                FailureCategory::AssertionFailed
                | FailureCategory::ConnectionError
                | FailureCategory::Timeout
                | FailureCategory::ParseError
                | FailureCategory::CaptureError
                | FailureCategory::UnresolvedTemplate
                | FailureCategory::ResponseShapeMismatch
                | FailureCategory::SkippedDueToFailedCapture
                | FailureCategory::SkippedDueToFailFast
                | FailureCategory::SkippedByCondition
                | FailureCategory::SkippedByPolicy
                | FailureCategory::SkippedByMark
                | FailureCategory::SkippedDueToInterrupt
                | FailureCategory::CommandFailed
                | FailureCategory::AuthFailed => {}
            }
            assert_eq!(
                serde_json::to_value(category).unwrap(),
                serde_json::json!(category.as_str())
            );
        }
        let distinct: std::collections::HashSet<_> = FailureCategory::ALL.iter().collect();
        assert_eq!(distinct.len(), FailureCategory::ALL.len());
    }

    #[test]
    fn assertion_result_pass() {
        let r = AssertionResult::pass("status", "200", "200");
        assert!(r.passed);
        assert_eq!(r.assertion, "status");
        assert_eq!(r.expected, "200");
        assert_eq!(r.actual, "200");
        assert_eq!(r.diff, None);
    }

    #[test]
    fn assertion_result_fail() {
        let r = AssertionResult::fail("status", "200", "404", "Expected 200, got 404");
        assert!(!r.passed);
        assert_eq!(r.message, "Expected 200, got 404");
        assert_eq!(r.diff, None);
    }

    #[test]
    fn assertion_result_fail_with_diff() {
        let r = AssertionResult::fail_with_diff("body $", "a", "b", "mismatch", "--- expected");
        assert!(!r.passed);
        assert_eq!(r.diff.as_deref(), Some("--- expected"));
    }

    #[test]
    fn step_result_counts() {
        let sr = StepResult {
            name: "test".into(),
            description: None,
            debug: false,
            passed: false,
            duration_ms: 100,
            assertion_results: vec![
                AssertionResult::pass("status", "200", "200"),
                AssertionResult::fail("body $.name", "\"Alice\"", "\"Bob\"", "mismatch"),
                AssertionResult::pass("body $.age", "30", "30"),
            ],
            request_info: None,
            response_info: None,
            error_category: None,
            response_status: None,
            response_summary: None,
            captures_set: vec![],
            location: None,
            response_shape_mismatch: None,
            ..Default::default()
        };
        assert_eq!(sr.total_assertions(), 3);
        assert_eq!(sr.passed_assertions(), 2);
        assert_eq!(sr.failed_assertions(), 1);
        assert_eq!(sr.failures().len(), 1);
        assert_eq!(sr.failures()[0].assertion, "body $.name");
    }

    #[test]
    fn step_result_error_code_uses_timeout_subtypes() {
        let poll_timeout = StepResult {
            name: "poll".into(),
            description: None,
            debug: false,
            passed: false,
            duration_ms: 0,
            assertion_results: vec![AssertionResult::fail(
                "poll",
                "condition met",
                "not met",
                "Polling timed out",
            )],
            request_info: None,
            response_info: None,
            error_category: Some(FailureCategory::Timeout),
            response_status: None,
            response_summary: None,
            captures_set: vec![],
            location: None,
            response_shape_mismatch: None,
            ..Default::default()
        };
        assert_eq!(
            poll_timeout.error_code(),
            Some(ErrorCode::PollConditionNotMet)
        );

        let request_timeout = StepResult {
            name: "http".into(),
            description: None,
            debug: false,
            passed: false,
            duration_ms: 0,
            assertion_results: vec![AssertionResult::fail(
                "runtime",
                "ok",
                "timeout",
                "Request to https://example.com timed out",
            )],
            request_info: None,
            response_info: None,
            error_category: Some(FailureCategory::Timeout),
            response_status: None,
            response_summary: None,
            captures_set: vec![],
            location: None,
            response_shape_mismatch: None,
            ..Default::default()
        };
        assert_eq!(
            request_timeout.error_code(),
            Some(ErrorCode::RequestTimedOut)
        );
    }

    #[test]
    fn step_result_error_code_uses_connection_subtypes() {
        let refused = StepResult {
            name: "refused".into(),
            description: None,
            debug: false,
            passed: false,
            duration_ms: 0,
            assertion_results: vec![AssertionResult::fail(
                "runtime",
                "ok",
                "error",
                "Connection refused to http://127.0.0.1:1",
            )],
            request_info: None,
            response_info: None,
            error_category: Some(FailureCategory::ConnectionError),
            response_status: None,
            response_summary: None,
            captures_set: vec![],
            location: None,
            response_shape_mismatch: None,
            ..Default::default()
        };
        assert_eq!(refused.error_code(), Some(ErrorCode::ConnectionRefused));

        let tls = StepResult {
            name: "tls".into(),
            description: None,
            debug: false,
            passed: false,
            duration_ms: 0,
            assertion_results: vec![AssertionResult::fail(
                "runtime",
                "ok",
                "error",
                "TLS verification failed for https://example.com",
            )],
            request_info: None,
            response_info: None,
            error_category: Some(FailureCategory::ConnectionError),
            response_status: None,
            response_summary: None,
            captures_set: vec![],
            location: None,
            response_shape_mismatch: None,
            ..Default::default()
        };
        assert_eq!(tls.error_code(), Some(ErrorCode::TlsVerificationFailed));
    }

    #[test]
    fn step_result_error_code_unresolved_template() {
        let sr = StepResult {
            name: "unresolved".into(),
            description: None,
            debug: false,
            passed: false,
            duration_ms: 0,
            assertion_results: vec![AssertionResult::fail(
                "interpolation",
                "all templates resolved",
                "unresolved: capture.id",
                "Unresolved template variables: capture.id",
            )],
            request_info: None,
            response_info: None,
            error_category: Some(FailureCategory::UnresolvedTemplate),
            response_status: None,
            response_summary: None,
            captures_set: vec![],
            location: None,
            response_shape_mismatch: None,
            ..Default::default()
        };
        assert_eq!(sr.error_code(), Some(ErrorCode::InterpolationFailed));
    }

    #[test]
    fn test_result_counts() {
        let tr = TestResult {
            name: "crud".into(),
            description: Some("CRUD test".into()),
            passed: false,
            duration_ms: 500,
            step_results: vec![
                StepResult {
                    name: "create".into(),
                    description: None,
                    debug: false,
                    passed: true,
                    duration_ms: 200,
                    assertion_results: vec![AssertionResult::pass("status", "201", "201")],
                    request_info: None,
                    response_info: None,
                    error_category: None,
                    response_status: None,
                    response_summary: None,
                    captures_set: vec![],
                    location: None,
                    response_shape_mismatch: None,
                    ..Default::default()
                },
                StepResult {
                    name: "verify".into(),
                    description: None,
                    debug: false,
                    passed: false,
                    duration_ms: 100,
                    assertion_results: vec![AssertionResult::fail(
                        "status",
                        "200",
                        "404",
                        "not found",
                    )],
                    request_info: None,
                    response_info: None,
                    error_category: None,
                    response_status: None,
                    response_summary: None,
                    captures_set: vec![],
                    location: None,
                    response_shape_mismatch: None,
                    ..Default::default()
                },
            ],
            captures: HashMap::new(),
            teardown_results: vec![],
            case_of: None,
        };
        assert_eq!(tr.total_steps(), 2);
        assert_eq!(tr.passed_steps(), 1);
        assert_eq!(tr.failed_steps(), 1);
    }

    #[test]
    fn file_result_counts() {
        let fr = FileResult {
            file: "test.tarn.yaml".into(),
            name: "Test".into(),
            passed: true,
            duration_ms: 1000,
            redaction: RedactionConfig::default(),
            redacted_values: vec![],
            setup_results: vec![StepResult {
                name: "setup".into(),
                description: None,
                debug: false,
                passed: true,
                duration_ms: 50,
                assertion_results: vec![],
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
            test_results: vec![TestResult {
                name: "t1".into(),
                description: None,
                passed: true,
                duration_ms: 800,
                step_results: vec![
                    StepResult {
                        name: "s1".into(),
                        description: None,
                        debug: false,
                        passed: true,
                        duration_ms: 400,
                        assertion_results: vec![],
                        request_info: None,
                        response_info: None,
                        error_category: None,
                        response_status: None,
                        response_summary: None,
                        captures_set: vec![],
                        location: None,
                        response_shape_mismatch: None,
                        ..Default::default()
                    },
                    StepResult {
                        name: "s2".into(),
                        description: None,
                        debug: false,
                        passed: true,
                        duration_ms: 400,
                        assertion_results: vec![],
                        request_info: None,
                        response_info: None,
                        error_category: None,
                        response_status: None,
                        response_summary: None,
                        captures_set: vec![],
                        location: None,
                        response_shape_mismatch: None,
                        ..Default::default()
                    },
                ],
                captures: HashMap::new(),
                teardown_results: vec![],
                case_of: None,
            }],
            teardown_results: vec![],
        };
        assert_eq!(fr.total_steps(), 3);
        assert_eq!(fr.passed_steps(), 3);
        assert_eq!(fr.failed_steps(), 0);
    }

    #[test]
    fn run_result_aggregation() {
        let rr = RunResult {
            file_results: vec![
                FileResult {
                    file: "a.tarn.yaml".into(),
                    name: "A".into(),
                    passed: true,
                    duration_ms: 100,
                    redaction: RedactionConfig::default(),
                    redacted_values: vec![],
                    setup_results: vec![],
                    test_results: vec![TestResult {
                        name: "t".into(),
                        description: None,
                        passed: true,
                        duration_ms: 100,
                        step_results: vec![StepResult {
                            name: "s".into(),
                            description: None,
                            debug: false,
                            passed: true,
                            duration_ms: 100,
                            assertion_results: vec![],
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
                    }],
                    teardown_results: vec![],
                },
                FileResult {
                    file: "b.tarn.yaml".into(),
                    name: "B".into(),
                    passed: false,
                    duration_ms: 200,
                    redaction: RedactionConfig::default(),
                    redacted_values: vec![],
                    setup_results: vec![],
                    test_results: vec![TestResult {
                        name: "t".into(),
                        description: None,
                        passed: false,
                        duration_ms: 200,
                        step_results: vec![StepResult {
                            name: "s".into(),
                            description: None,
                            debug: false,
                            passed: false,
                            duration_ms: 200,
                            assertion_results: vec![],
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
                    }],
                    teardown_results: vec![],
                },
            ],
            duration_ms: 300,
        };
        assert!(!rr.passed());
        assert_eq!(rr.total_files(), 2);
        assert_eq!(rr.total_steps(), 2);
        assert_eq!(rr.passed_steps(), 1);
        assert_eq!(rr.failed_steps(), 1);
    }
}
