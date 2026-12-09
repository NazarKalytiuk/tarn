use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One NDJSON event emitted by `tarn run --ndjson`. The schema mirrors
/// the upstream stream exactly; new event kinds added in tarn appear
/// here as `TarnEvent::Other` until the desktop app explicitly handles
/// them. This keeps forward-compat painless.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum TarnEvent {
    FileStarted(FileStarted),
    StepFinished(StepFinished),
    TestFinished(TestFinished),
    FileFinished(FileFinished),
    Done(RunDone),

    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileStarted {
    pub file: String,
    pub file_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepFinished {
    pub file: String,
    pub test: Option<String>,
    pub step: String,
    pub step_index: u32,
    pub status: String,
    pub duration_ms: u64,
    pub phase: Option<String>,
    pub progress: Option<Progress>,
    #[serde(default)]
    pub assertion_failures: Vec<Value>,
    pub error_code: Option<String>,
    pub failure_category: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Progress {
    pub index: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestFinished {
    pub file: String,
    pub test: String,
    pub status: String,
    pub duration_ms: u64,
    pub steps: StepCounts,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepCounts {
    pub total: u32,
    pub passed: u32,
    pub failed: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileFinished {
    pub file: String,
    pub file_name: Option<String>,
    pub status: String,
    pub duration_ms: u64,
    pub summary: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunDone {
    pub duration_ms: u64,
    pub summary: Value,
    /// The run's id in the project's `.tarn/runs/`, when it was archived.
    /// Sent to the frontend as `archive_run_id`: the event travels in a
    /// wrapper whose `run_id` is Studio's own id for the run.
    #[serde(default, rename(deserialize = "run_id", serialize = "archive_run_id"))]
    pub archive_run_id: Option<String>,
    /// Absolute path of the run's `report.json`, complete once tarn has
    /// exited; absent when the run was not archived.
    #[serde(default)]
    pub report: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn done_names_the_report_when_the_run_was_archived() {
        let line = r#"{"event":"done","duration_ms":4,"summary":{"status":"FAILED"},"run_id":"20261209-1","report":"/p/.tarn/runs/20261209-1/report.json"}"#;
        let TarnEvent::Done(done) = serde_json::from_str(line).unwrap() else {
            panic!("a done event");
        };
        assert_eq!(
            done.report.as_deref(),
            Some("/p/.tarn/runs/20261209-1/report.json")
        );
        assert_eq!(done.archive_run_id.as_deref(), Some("20261209-1"));

        let older = r#"{"event":"done","duration_ms":4,"summary":{}}"#;
        let TarnEvent::Done(done) = serde_json::from_str(older).unwrap() else {
            panic!("a done event");
        };
        assert_eq!(done.report, None);
    }
}
