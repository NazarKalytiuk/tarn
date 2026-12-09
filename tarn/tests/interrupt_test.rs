//! An interrupted run stops starting steps, but still cleans up: the
//! step in flight finishes, a started test runs its teardown, a test not
//! yet started is reported skipped without its teardown, and the file's
//! teardown runs (see `tarn::interrupt`).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use tarn::assert::types::{FailureCategory, StepResult};
use tarn::interrupt::Interrupt;
use tarn::runner::{self, RunOptions};

/// An API that records the path of every request and, for `hold`, calls
/// `on_hold` before answering. Every answer is `200 {}`.
struct Api {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Api {
    fn start(hold: &'static str, on_hold: impl Fn() + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut line = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                // Drain the headers.
                let mut header = String::new();
                while reader.read_line(&mut header).is_ok() && header != "\r\n" {
                    header.clear();
                }
                let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                recorded.lock().unwrap().push(path.clone());
                if path == hold {
                    on_hold();
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
            }
        });
        Self { base, seen }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

/// A file with a setup, a teardown, and two tests with their own
/// teardowns.
fn suite(base: &str) -> String {
    let step = |indent: &str, name: &str| {
        format!(
            "{indent}- name: {name}\n{indent}  request:\n{indent}    method: GET\n{indent}    url: \"{base}/{name}\"\n"
        )
    };
    let (file, test) = ("  ", "      ");
    format!(
        "name: interrupt\nsetup:\n{}teardown:\n{}tests:\n  a:\n    steps:\n{}{}    teardown:\n{}  b:\n    steps:\n{}    teardown:\n{}",
        step(file, "setup"),
        step(file, "file-teardown"),
        step(test, "a1"),
        step(test, "a2"),
        step(test, "a-teardown"),
        step(test, "b1"),
        step(test, "b-teardown"),
    )
}

fn names_and_categories(steps: &[StepResult]) -> Vec<(String, Option<FailureCategory>)> {
    steps
        .iter()
        .map(|s| (s.name.clone(), s.error_category))
        .collect()
}

#[test]
fn an_interrupt_mid_test_skips_what_has_not_started_and_still_cleans_up() {
    let interrupt = Interrupt::new();
    let requested = interrupt.clone();
    // The interrupt arrives while `a1` is in flight.
    let api = Api::start("/a1", move || requested.request());
    let path = std::env::temp_dir().join("interrupt.tarn.yaml");
    let test_file = tarn::parser::parse_str(&suite(&api.base), &path).unwrap();
    let opts = RunOptions {
        interrupt,
        ..RunOptions::default()
    };

    let result = runner::run_file(
        &test_file,
        "interrupt.tarn.yaml",
        &HashMap::new(),
        &[],
        &opts,
    )
    .unwrap();

    assert_eq!(
        api.seen(),
        ["/setup", "/a1", "/a-teardown", "/file-teardown"],
        "a2, b1 and b's teardown never ran"
    );
    let [a, b] = &result.test_results[..] else {
        panic!("two tests: {:?}", result.test_results);
    };
    assert_eq!(
        names_and_categories(&a.step_results),
        [
            ("a1".to_owned(), None),
            (
                "a2".to_owned(),
                Some(FailureCategory::SkippedDueToInterrupt)
            )
        ]
    );
    assert!(a.step_results[0].passed && !a.step_results[1].passed);
    assert_eq!(a.teardown_results.len(), 1, "a started, so it cleans up");
    assert!(a.teardown_results[0].passed);
    assert_eq!(
        names_and_categories(&b.step_results),
        [(
            "b1".to_owned(),
            Some(FailureCategory::SkippedDueToInterrupt)
        )]
    );
    assert!(b.teardown_results.is_empty(), "b never started");
    assert_eq!(result.teardown_results.len(), 1, "the file cleans up");
    assert!(!result.passed, "an interrupted run did not pass");
}

#[test]
fn an_interrupt_before_the_file_starts_runs_nothing() {
    let api = Api::start("/never", || {});
    let path = std::env::temp_dir().join("interrupt.tarn.yaml");
    let test_file = tarn::parser::parse_str(&suite(&api.base), &path).unwrap();
    let opts = RunOptions::default();
    opts.interrupt.request();

    let result = runner::run_file(
        &test_file,
        "interrupt.tarn.yaml",
        &HashMap::new(),
        &[],
        &opts,
    )
    .unwrap();

    assert!(api.seen().is_empty(), "{:?}", api.seen());
    assert_eq!(
        names_and_categories(&result.setup_results),
        [(
            "setup".to_owned(),
            Some(FailureCategory::SkippedDueToInterrupt)
        )]
    );
    assert!(result.test_results.is_empty(), "the setup did not run");
    assert!(result.teardown_results.is_empty(), "nothing to tear down");
    assert!(!result.passed);
}

/// The CLI: SIGINT stops the run gracefully, exit code 130, and the
/// report says what did not run.
#[cfg(unix)]
#[test]
fn sigint_stops_tarn_run_gracefully() {
    use std::process::{Command, Stdio};

    let (arrived_tx, arrived) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let api = Api::start("/a1", move || {
        arrived_tx.send(()).unwrap();
        release_rx.lock().unwrap().recv().unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("interrupt.tarn.yaml");
    std::fs::write(&file, suite(&api.base)).unwrap();
    let report = dir.path().join("report.json");

    let mut child = Command::new(env!("CARGO_BIN_EXE_tarn"))
        .current_dir(dir.path())
        .arg("run")
        .arg(&file)
        .arg("--format")
        .arg(format!("json={}", report.display()))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    arrived
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("a1 reached the API");

    // SIGINT, then wait for tarn to acknowledge it before letting a1
    // finish, so the interrupt is in force when tarn looks for it.
    let pid = child.id() as libc::pid_t;
    assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    while !line.starts_with("Interrupted:") {
        line.clear();
        assert_ne!(stderr.read_line(&mut line).unwrap(), 0, "stderr closed");
    }
    release.send(()).unwrap();
    let mut rest = String::new();
    stderr.read_to_string(&mut rest).unwrap();
    let status = child.wait().unwrap();

    assert_eq!(status.code(), Some(130), "{rest}");
    assert_eq!(
        api.seen(),
        ["/setup", "/a1", "/a-teardown", "/file-teardown"]
    );
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
    let tests = &report["files"][0]["tests"];
    assert_eq!(
        tests[0]["steps"][1]["failure_category"],
        "skipped_due_to_interrupt"
    );
    assert_eq!(tests[0]["steps"][1]["error_code"], "interrupted");
    assert_eq!(
        tests[1]["steps"][0]["failure_category"],
        "skipped_due_to_interrupt"
    );
    assert_eq!(report["summary"]["status"], "FAILED");
}
