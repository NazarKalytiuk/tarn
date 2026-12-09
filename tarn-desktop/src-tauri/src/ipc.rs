use crate::error::{AppError, AppResult};
use crate::sidecar::{self, RunSpec};
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, State};
use uuid::Uuid;

/// Result of `discover_tests` — the raw `tarn list --format json`
/// payload, parsed once on the backend and forwarded as a typed value.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverResult {
    pub files: Vec<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RunSelector {
    /// `FILE[::TEST[::STEP]]` selectors, repeated; mirrors `tarn run --select`.
    #[serde(default)]
    pub selectors: Vec<String>,
    pub env: Option<String>,
    pub tag: Option<String>,
    #[serde(default)]
    pub vars: Vec<KeyValue>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KeyValue {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunStartedResponse {
    pub run_id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct OkResponse {
    pub ok: bool,
}

/// A named environment, as `tarn env --json` lists it: a config profile
/// or a `tarn.env.<name>.yaml` file. Running without one uses the
/// default env file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Environment {
    pub name: String,
    pub source_file: String,
}

#[derive(Debug, Deserialize)]
struct EnvList {
    environments: Vec<Environment>,
}

/// One archived run, as `tarn runs --format json` lists it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunEntry {
    pub run_id: String,
    pub started_at: String,
    pub duration_ms: u64,
    pub exit_code: i32,
    pub totals: Counts,
    pub failed: Counts,
    /// Absolute path of the run's `report.json`.
    pub report: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Counts {
    pub files: u64,
    pub tests: u64,
    pub steps: u64,
}

#[derive(Debug, Deserialize)]
struct RunList {
    runs: Vec<RunEntry>,
}

/// The `tarn` binary Studio runs.
#[derive(Debug, Clone, Serialize)]
pub struct BinaryInfo {
    pub path: String,
    /// `tarn --version`, e.g. `tarn 0.14.1`.
    pub version: String,
    /// Whether it was chosen in Settings rather than found.
    pub chosen: bool,
}

#[tauri::command]
pub async fn discover_tests(
    state: State<'_, AppState>,
    project: String,
) -> AppResult<DiscoverResult> {
    let raw = sidecar::tarn_output(
        &state.tarn()?,
        Path::new(&project),
        &["list", "--format", "json"],
    )
    .await?;
    Ok(serde_json::from_str(&raw)?)
}

#[tauri::command]
pub async fn run_tests(
    app: AppHandle,
    state: State<'_, AppState>,
    project: String,
    selector: RunSelector,
) -> AppResult<RunStartedResponse> {
    let run_id = Uuid::new_v4().to_string();
    let spec = RunSpec {
        selectors: selector.selectors,
        env: selector.env,
        tag: selector.tag,
        vars: selector
            .vars
            .into_iter()
            .map(|kv| (kv.key, kv.value))
            .collect(),
    };
    sidecar::run_tests(app, &state, Path::new(&project), run_id.clone(), spec).await?;
    Ok(RunStartedResponse { run_id })
}

/// Cancel a run: the first call stops it gracefully, the next at once.
#[tauri::command]
pub async fn cancel_run(state: State<'_, AppState>, run_id: String) -> AppResult<OkResponse> {
    let cancelled = state
        .runs
        .get(&run_id)
        .map(|run| run.cancel())
        .unwrap_or(false);
    if !cancelled {
        return Err(AppError::RunNotFound(run_id));
    }
    Ok(OkResponse { ok: true })
}

/// The environments `tarn run --env` accepts in `project`.
#[tauri::command]
pub async fn list_environments(
    state: State<'_, AppState>,
    project: String,
) -> AppResult<Vec<Environment>> {
    let raw = sidecar::tarn_output(&state.tarn()?, Path::new(&project), &["env", "--json"]).await?;
    parse_environments(&raw)
}

/// The project's most recent archived runs, newest first.
#[tauri::command]
pub async fn list_runs(
    state: State<'_, AppState>,
    project: String,
    limit: usize,
) -> AppResult<Vec<RunEntry>> {
    let limit = limit.to_string();
    let raw = sidecar::tarn_output(
        &state.tarn()?,
        Path::new(&project),
        &["runs", "--format", "json", "--limit", &limit],
    )
    .await?;
    parse_runs(&raw)
}

/// A run's report, at the path `list_runs` gave.
#[tauri::command]
pub async fn read_run_report(report: String) -> AppResult<Value> {
    sidecar::read_report(Path::new(&report)).await
}

/// The `tarn` binary Studio runs, and its version.
#[tauri::command]
pub async fn get_tarn_binary(state: State<'_, AppState>) -> AppResult<BinaryInfo> {
    let chosen = state
        .chosen_binary
        .read()
        .expect("binary setting lock poisoned")
        .is_some();
    binary_info(&state.tarn()?, chosen).await
}

/// Run `path` as `tarn` from now on — once it answers `--version` — or,
/// with `None`, the binary Studio finds itself.
#[tauri::command]
pub async fn set_tarn_binary(
    state: State<'_, AppState>,
    path: Option<String>,
) -> AppResult<BinaryInfo> {
    let info = match &path {
        Some(path) => binary_info(Path::new(path), true).await?,
        None => binary_info(&sidecar::binary::resolve_tarn(None)?, false).await?,
    };
    *state
        .chosen_binary
        .write()
        .expect("binary setting lock poisoned") = path.map(PathBuf::from);
    Ok(info)
}

async fn binary_info(binary: &Path, chosen: bool) -> AppResult<BinaryInfo> {
    if !binary.is_file() {
        return Err(AppError::BinaryOverrideMissing(binary.to_path_buf()));
    }
    let version = sidecar::tarn_output(binary, &std::env::temp_dir(), &["--version"]).await?;
    Ok(BinaryInfo {
        path: binary.display().to_string(),
        version: version.trim().to_owned(),
        chosen,
    })
}

fn parse_environments(raw: &str) -> AppResult<Vec<Environment>> {
    Ok(serde_json::from_str::<EnvList>(raw)?.environments)
}

fn parse_runs(raw: &str) -> AppResult<Vec<RunEntry>> {
    Ok(serde_json::from_str::<RunList>(raw)?.runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environments_come_from_tarn_env_json() {
        let raw = r#"{
            "default_env_file": "tarn.env.yaml",
            "environments": [
                {"name": "local", "source_file": "tarn.env.local-dev.yaml", "vars": {}},
                {"name": "staging", "source_file": "envs/staging.yaml", "vars": {"token": "***"}}
            ],
            "project_root": "/p"
        }"#;
        assert_eq!(
            parse_environments(raw).unwrap(),
            [
                Environment {
                    name: "local".into(),
                    source_file: "tarn.env.local-dev.yaml".into()
                },
                Environment {
                    name: "staging".into(),
                    source_file: "envs/staging.yaml".into()
                },
            ]
        );
        assert!(parse_environments("{}").is_err());
    }

    #[test]
    fn runs_come_from_tarn_runs_json() {
        let raw = r#"{"schema_version": 1, "runs": [{
            "run_id": "20261209-053113-821215-2c8473",
            "started_at": "2026-12-09T05:31:13.821338+00:00",
            "ended_at": "2026-12-09T05:31:13.824216+00:00",
            "duration_ms": 2,
            "exit_code": 3,
            "totals": {"files": 1, "tests": 1, "steps": 1},
            "failed": {"files": 1, "tests": 1, "steps": 1},
            "failed_files": ["/p/api/a.tarn.yaml"],
            "report": "/p/.tarn/runs/20261209-053113-821215-2c8473/report.json"
        }]}"#;
        let runs = parse_runs(raw).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].exit_code, 3);
        assert_eq!(runs[0].failed.steps, 1);
        assert_eq!(
            runs[0].report,
            "/p/.tarn/runs/20261209-053113-821215-2c8473/report.json"
        );
    }

    #[tokio::test]
    async fn binary_info_rejects_a_missing_file() {
        let err = binary_info(Path::new("/no/such/tarn"), true)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::BinaryOverrideMissing(_)));
    }
}
