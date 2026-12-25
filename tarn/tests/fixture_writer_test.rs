//! Integration tests for the per-step fixture writer (NAZ-252).
//!
//! Drives `runner::run_file_with_cookie_jars` against a small in-process
//! server so we can assert the end-to-end shape of the fixture files
//! without mocking the HTTP layer.

use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use tarn::assert::types::{FileResult, StepResult, TestResult};
use tarn::fixtures::{file_path_hash, slugify_name};
use tarn::model::TestFile;
use tarn::report::fixture_writer::{self, FixtureWriteConfig};
use tarn::report::progress::{ProgressReporter, ReportContext};
use tarn::runner::{self, RunObservers, RunOptions, Selection};
use tempfile::TempDir;

struct AppState {
    counter: Mutex<u32>,
    fail_every: u32,
}

async fn handler_list() -> Json<Value> {
    Json(json!({"items": [{"id": 1, "name": "alpha"}]}))
}

async fn handler_create(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> (axum::http::StatusCode, Json<Value>) {
    let mut count = state.counter.lock().unwrap();
    *count += 1;
    if state.fail_every > 0 && *count % state.fail_every == 0 {
        return (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "forced failure"})),
        );
    }
    let id = *count as i64;
    (
        axum::http::StatusCode::CREATED,
        Json(json!({"id": id, "echo": body})),
    )
}

/// Bind an in-process server on a free port; return the base URL. The
/// server keeps running for the duration of the test.
/// Serve the test API on a port the OS picks. The listener stays bound
/// from here on, so requests sent before axum starts accepting wait in its
/// backlog instead of racing another process for the port.
fn start_server(fail_every: u32) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());

    let state = Arc::new(AppState {
        counter: Mutex::new(0),
        fail_every,
    });

    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let app = Router::new()
                .route("/users", post(handler_create))
                .route("/users", get(handler_list))
                .with_state(state);

            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });

    base_url
}

fn mk_options(root: &Path, enabled: bool, retention: usize) -> RunOptions {
    RunOptions {
        fixtures: FixtureWriteConfig {
            enabled,
            workspace_root: root.to_path_buf(),
            retention,
        },
        ..RunOptions::default()
    }
}

fn write_test_file(dir: &Path, base_url: &str) -> (std::path::PathBuf, TestFile) {
    let file_path = dir.join("tests/users.tarn.yaml");
    std::fs::create_dir_all(file_path.parent().unwrap()).unwrap();
    let yaml = format!(
        r#"
name: Users
env:
  base_url: "{base_url}"
tests:
  happy:
    steps:
      - name: list users
        request:
          method: GET
          url: "{{{{ env.base_url }}}}/users"
        assert:
          status: 200
"#
    );
    std::fs::write(&file_path, &yaml).unwrap();
    let tf: TestFile = serde_yaml::from_str(&yaml).unwrap();
    (file_path, tf)
}

#[test]
fn run_writes_fixture_under_dot_tarn_fixtures() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    let base = start_server(0);
    let (file_path, tf) = write_test_file(&root, &base);

    let opts = mk_options(&root, true, 5);
    let env = HashMap::from([("base_url".to_string(), base.clone())]);
    let file_path_str = file_path.to_string_lossy().into_owned();

    let result = runner::run_file(&tf, &file_path_str, &env, &[], &opts).unwrap();
    assert!(result.passed, "run must pass: {:?}", result);

    let hash = file_path_hash(&root, &file_path);
    let step_dir = root
        .join(".tarn/fixtures")
        .join(&hash)
        .join(slugify_name("happy"))
        .join("0");
    assert!(step_dir.is_dir(), "expected {}", step_dir.display());

    let latest = step_dir.join("latest-passed.json");
    assert!(latest.is_file(), "latest-passed.json missing");

    let raw = std::fs::read_to_string(&latest).unwrap();
    let doc: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(doc["passed"], json!(true));
    assert_eq!(doc["request"]["method"], json!("GET"));
    let resp = &doc["response"];
    assert_eq!(resp["status"], json!(200));
    let body = &resp["body"];
    assert!(body.is_object(), "expected JSON body, got {body}");
}

#[test]
fn run_with_disabled_fixtures_writes_nothing() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    let base = start_server(0);
    let (file_path, tf) = write_test_file(&root, &base);

    let opts = mk_options(&root, false, 5);
    let env = HashMap::from([("base_url".to_string(), base.clone())]);
    let file_path_str = file_path.to_string_lossy().into_owned();
    let result = runner::run_file(&tf, &file_path_str, &env, &[], &opts).unwrap();
    assert!(result.passed);

    let base_dir = root.join(".tarn").join("fixtures");
    assert!(
        !base_dir.exists(),
        "fixtures directory should not exist when --no-fixtures is set"
    );
}

#[test]
fn retention_caps_history_to_configured_value() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    let base = start_server(0);
    let (file_path, tf) = write_test_file(&root, &base);

    let opts = mk_options(&root, true, 2);
    let env = HashMap::from([("base_url".to_string(), base.clone())]);
    let file_path_str = file_path.to_string_lossy().into_owned();

    // Run the file five times — each run writes one fixture to the
    // same step directory, exercising the retention pruner.
    for _ in 0..5 {
        let r = runner::run_file(&tf, &file_path_str, &env, &[], &opts).unwrap();
        assert!(r.passed);
    }

    let hash = file_path_hash(&root, &file_path);
    let step_dir = root
        .join(".tarn/fixtures")
        .join(&hash)
        .join(slugify_name("happy"))
        .join("0");
    let entries: Vec<String> = std::fs::read_dir(&step_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "latest-passed.json")
        .collect();
    assert_eq!(
        entries.len(),
        2,
        "retention=2 cap should yield 2 rolling entries, got {entries:?}"
    );
}

#[test]
fn failing_step_is_readable_via_latest_fixture_reader() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    // Every request fails — exercises the failure-capture path of the
    // writer and the fallback to the newest history entry inside
    // `read_latest_fixture` when `latest-passed.json` is absent.
    let base = start_server(1);

    let yaml = format!(
        r#"
name: Fails
env:
  base_url: "{base}"
tests:
  bad:
    steps:
      - name: create user
        request:
          method: POST
          url: "{{{{ env.base_url }}}}/users"
          body:
            name: leaky-secret
        assert:
          status: 201
"#
    );
    let file_path = root.join("tests/fails.tarn.yaml");
    std::fs::create_dir_all(file_path.parent().unwrap()).unwrap();
    std::fs::write(&file_path, &yaml).unwrap();
    let tf: TestFile = serde_yaml::from_str(&yaml).unwrap();

    let opts = mk_options(&root, true, 5);
    let env = HashMap::from([("base_url".to_string(), base.clone())]);
    let file_path_str = file_path.to_string_lossy().into_owned();
    let r = runner::run_file(&tf, &file_path_str, &env, &[], &opts).unwrap();
    assert!(!r.passed);

    let fixture = fixture_writer::read_latest_fixture(&root, &file_path, "bad", 0)
        .expect("failed step must still persist a fixture");
    assert!(!fixture.passed);
    assert!(
        fixture
            .failure_message
            .as_deref()
            .unwrap_or("")
            .to_lowercase()
            .contains("status"),
        "failure_message should reflect the status assertion: {:?}",
        fixture.failure_message
    );
    assert_eq!(
        fixture.response.as_ref().map(|r| r.status),
        Some(500),
        "fixture must retain the 500 status"
    );
}

/// Looks for the fixtures of every step when it hears that the file is
/// finished, as an editor that follows a run does.
struct ReadsFixturesAtTheEnd {
    root: std::path::PathBuf,
    found: Mutex<Vec<(&'static str, usize, bool)>>,
}

impl ProgressReporter for ReadsFixturesAtTheEnd {
    fn file_started(&self, _: &str, _: &str) {}
    fn setup_finished(&self, _: &[StepResult], _: &ReportContext) {}
    fn test_finished(&self, _: &TestResult, _: &ReportContext) {}
    fn teardown_finished(&self, _: &[StepResult], _: &ReportContext) {}
    fn file_finished(&self, file: &FileResult) {
        for (test, step) in [
            ("setup", 0),
            ("t", 0),
            ("t", 49),
            ("t <teardown>", 0),
            ("teardown", 0),
        ] {
            let path = Path::new(&file.file);
            let there = fixture_writer::read_newest_fixture(&self.root, path, test, step).is_some();
            self.found.lock().unwrap().push((test, step, there));
        }
    }
}

#[test]
fn fixtures_of_every_phase_are_on_disk_when_the_file_is_finished() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    let step = format!(
        "{{ name: s, request: {{ method: GET, url: \"{}/users\" }} }}",
        start_server(0)
    );
    let yaml = format!(
        "name: x\nsetup: [{step}]\nteardown: [{step}]\ntests:\n  t:\n    teardown: [{step}]\n    steps: [{}]\n",
        vec![step.as_str(); 50].join(", ")
    );
    let file = root.join("a.tarn.yaml");
    std::fs::write(&file, &yaml).unwrap();
    let test_file: TestFile = serde_yaml::from_str(&yaml).unwrap();
    let reporter = ReadsFixturesAtTheEnd {
        root: root.clone(),
        found: Mutex::default(),
    };

    runner::run_file_with_observers(
        &test_file,
        &file.to_string_lossy(),
        &HashMap::new(),
        Selection::default(),
        &mk_options(&root, true, 5),
        &mut HashMap::new(),
        &RunObservers::new().with_progress(Some(&reporter)),
    )
    .unwrap();

    assert_eq!(
        *reporter.found.lock().unwrap(),
        [
            ("setup", 0, true),
            ("t", 0, true),
            ("t", 49, true),
            ("t <teardown>", 0, true),
            ("teardown", 0, true),
        ]
    );
}

#[test]
fn a_dry_run_records_nothing() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    let (file_path, tf) = write_test_file(&root, "http://127.0.0.1:1");
    let opts = RunOptions {
        dry_run: true,
        ..mk_options(&root, true, 5)
    };
    let env = HashMap::from([("base_url".to_string(), "http://127.0.0.1:1".to_string())]);
    runner::run_file(&tf, &file_path.to_string_lossy(), &env, &[], &opts).unwrap();
    assert!(!root.join(".tarn").exists());
}
