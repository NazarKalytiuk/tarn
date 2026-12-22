//! `after_each:`, `defer:` and `{{ $run_id }}`: what cleans up, in which
//! order, and with which values.

use crate::support::Bed;
use serde_json::Value;

/// `name status` of each step in a list of the report.
fn steps(list: &Value) -> Vec<String> {
    let steps = list.as_array().unwrap_or_else(|| panic!("no list: {list}"));
    steps
        .iter()
        .map(|s| {
            format!(
                "{} {}",
                s["name"].as_str().unwrap(),
                s["status"].as_str().unwrap()
            )
        })
        .collect()
}

const ORDERS: &str = r#"
name: orders
setup:
  - name: login
    request: { method: POST, url: "BASE/login" }
    capture: { token: "$.token" }
    defer:
      - name: log out
        request: { method: POST, url: "BASE/logout/{{ capture.token }}" }
after_each:
  - name: sweep
    request: { method: POST, url: "BASE/sweep/{{ capture.token }}" }
teardown:
  - name: bye
    request: { method: POST, url: "BASE/bye" }
tests:
  two orders:
    steps:
      - name: first
        request: { method: POST, url: "BASE/orders" }
        capture: { id: "$.id" }
        defer:
          - name: cancel first
            request: { method: DELETE, url: "BASE/orders/{{ capture.id }}" }
          - name: check first
            request: { method: GET, url: "BASE/orders/{{ capture.id }}" }
      - name: second
        request: { method: POST, url: "BASE/orders" }
        capture: { id: "$.id" }
        defer:
          - name: cancel second
            request: { method: DELETE, url: "BASE/orders/{{ capture.id }}" }
    teardown:
      - name: own
        request: { method: POST, url: "BASE/own/{{ capture.id }}" }
  nothing deferred:
    steps:
      - name: look
        request: { method: GET, url: "BASE/ok" }
"#;

#[test]
fn clean_up_runs_the_last_registered_first_with_the_captures_of_its_time() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", ORDERS);
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(
        bed.take_lines(),
        [
            "POST /login",
            "POST /orders",
            "POST /orders",
            "DELETE /orders/2",
            "DELETE /orders/1",
            "GET /orders/1",
            "POST /own/2",
            "POST /sweep/t1",
            "GET /ok",
            "POST /sweep/t1",
            "POST /logout/t1",
            "POST /bye",
        ]
    );
    let file = &report["files"][0];
    assert_eq!(
        steps(&file["tests"][0]["teardown"]),
        [
            "cancel second PASSED",
            "cancel first PASSED",
            "check first PASSED",
            "own PASSED",
            "sweep PASSED"
        ]
    );
    assert_eq!(steps(&file["tests"][1]["teardown"]), ["sweep PASSED"]);
    assert_eq!(steps(&file["teardown"]), ["log out PASSED", "bye PASSED"]);
}

#[test]
fn clean_up_is_registered_only_by_a_step_that_did_something() {
    let bed = Bed::new();
    let file = bed.file(
        "a.tarn.yaml",
        r#"
name: registration
tests:
  t:
    steps:
      - name: no capture
        request: { method: POST, url: "BASE/orders" }
        capture: { missing: "$.nope" }
        defer: [{ name: a, request: { method: DELETE, url: "BASE/a" } }]
      - name: skipped
        if: ""
        request: { method: POST, url: "BASE/orders" }
        defer: [{ name: b, request: { method: DELETE, url: "BASE/b" } }]
      - name: no response
        request: { method: GET, url: "http://127.0.0.1:9/" }
        defer: [{ name: c, request: { method: DELETE, url: "BASE/c" } }]
      - name: failed after creating
        request: { method: POST, url: "BASE/orders" }
        assert: { status: 200 }
        defer: [{ name: d, request: { method: DELETE, url: "BASE/d" } }]
      - name: passed
        request: { method: POST, url: "BASE/orders" }
        capture: { id: "$.id" }
        defer: [{ name: e, request: { method: DELETE, url: "BASE/e/{{ capture.id }}" } }]
"#,
    );
    let (_, report) = bed.json(&["run", &file]);
    let teardown = steps(&report["files"][0]["tests"][0]["teardown"]);
    assert_eq!(teardown, ["e PASSED", "d PASSED"], "{report}");
}

#[test]
fn a_failure_in_the_clean_up_fails_the_test_and_the_rest_runs() {
    let bed = Bed::new();
    let file = bed.file(
        "a.tarn.yaml",
        r#"
name: failing
after_each:
  - name: broken
    request: { method: GET, url: "BASE/status/500" }
    assert: { status: 200 }
  - name: still runs
    request: { method: GET, url: "BASE/ok" }
tests:
  one:
    steps:
      - name: create
        request: { method: POST, url: "BASE/orders" }
        defer:
          - name: refused
            request: { method: DELETE, url: "BASE/status/409" }
            assert: { status: 204 }
"#,
    );
    let (code, report) = bed.json(&["run", &file, "--fail-fast-within-test"]);
    assert_eq!(code, 1);
    let test = &report["files"][0]["tests"][0];
    assert_eq!(test["status"], "FAILED");
    assert_eq!(steps(&test["steps"]), ["create PASSED"]);
    assert_eq!(
        steps(&test["teardown"]),
        ["refused FAILED", "broken FAILED", "still runs PASSED"]
    );

    // Every format names the phase.
    let (_, llm, _) = bed.tarn(&["run", &file, "--format", "llm"]);
    assert!(llm.contains("::one::<teardown>::refused"), "{llm}");
    assert!(llm.contains("::one::<teardown>::broken"), "{llm}");
    for format in ["human", "compact"] {
        let (_, shown, _) = bed.tarn(&["run", &file, "--format", format]);
        assert!(shown.contains("refused"), "{format}: {shown}");
        assert!(shown.contains("broken"), "{format}: {shown}");
    }
    let (_, events, _) = bed.tarn(&["run", &file, "--ndjson"]);
    let cleaned: Vec<(String, u64)> = events
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|e| e["event"] == "step_finished" && e["phase"] == "test_teardown")
        .map(|e| {
            (
                e["step"].as_str().unwrap().to_string(),
                e["step_index"].as_u64().unwrap(),
            )
        })
        .collect();
    // Deferred steps are numbered after the ones listed in the file.
    assert_eq!(
        cleaned,
        [
            ("refused".to_string(), 2),
            ("broken".to_string(), 0),
            ("still runs".to_string(), 1)
        ]
    );
}

#[test]
fn a_selected_step_is_cleaned_up_after() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", ORDERS);
    let select = "a.tarn.yaml::two orders::first";
    let (code, report) = bed.json(&["run", &file, "--select", select]);
    assert_eq!(code, 0, "{report}");
    let test = &report["files"][0]["tests"][0];
    assert_eq!(steps(&test["steps"]), ["first PASSED"]);
    assert_eq!(
        steps(&test["teardown"]),
        [
            "cancel first PASSED",
            "check first PASSED",
            "own PASSED",
            "sweep PASSED"
        ]
    );
}

#[test]
fn flat_steps_are_cleaned_up_like_a_test() {
    let bed = Bed::new();
    let file = bed.file(
        "a.tarn.yaml",
        r#"
name: flat
after_each:
  - name: sweep
    request: { method: POST, url: "BASE/sweep" }
steps:
  - name: create
    request: { method: POST, url: "BASE/orders" }
    capture: { id: "$.id" }
    defer:
      - name: cancel
        request: { method: DELETE, url: "BASE/orders/{{ capture.id }}" }
"#,
    );
    assert_eq!(bed.json(&["run", &file]).0, 0);
    assert_eq!(
        bed.take_lines(),
        ["POST /orders", "DELETE /orders/1", "POST /sweep"]
    );
}

#[test]
fn clean_up_keeps_the_cookies_of_its_test_in_parallel() {
    let bed = Bed::new();
    // `/me` answers 200 only with the cookie that goes with the token.
    for name in ["a", "b", "c", "d"] {
        bed.file(
            &format!("suite/{name}.tarn.yaml"),
            r#"
name: session
after_each:
  - name: still logged in
    request: { method: GET, url: "BASE/me/{{ capture.token }}" }
    assert: { status: 200 }
tests:
  one:
    steps:
      - name: login
        request: { method: POST, url: "BASE/login" }
        capture: { token: "$.token" }
        defer:
          - name: deferred too
            request: { method: GET, url: "BASE/me/{{ capture.token }}" }
            assert: { status: 200 }
"#,
        );
    }
    let args = ["run", "suite", "--parallel", "--jobs", "4"];
    let (code, report) = bed.json(&args);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["files"].as_array().unwrap().len(), 4);
    assert_eq!(bed.log().len(), 12);
}

#[test]
fn the_run_id_is_one_per_file_run() {
    let bed = Bed::new();
    let content = r#"
name: ids
env: { prefix: "e2e-{{ $run_id }}" }
setup:
  - name: a
    request: { method: GET, url: "BASE/{{ $run_id }}" }
teardown:
  - name: c
    request: { method: GET, url: "BASE/{{ $run_id }}" }
tests:
  t:
    steps:
      - name: b
        request: { method: GET, url: "BASE/{{ $run_id }}" }
"#;
    let first = bed.file("first.tarn.yaml", content);
    let second = bed.file("second.tarn.yaml", content);
    let ids = |file: &str| {
        assert_eq!(bed.json(&["run", file]).0, 0);
        let mut lines = bed.take_lines();
        assert_eq!(lines.len(), 3);
        lines.dedup();
        assert_eq!(lines.len(), 1, "one id for all steps: {lines:?}");
        let id = lines[0].trim_start_matches("GET /").to_string();
        assert_eq!(id.len(), 12, "{id}");
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()), "{id}");
        id
    };
    let one = ids(&first);
    assert_ne!(one, ids(&second));
    assert_ne!(one, ids(&first), "another run, another id");
}

#[test]
fn list_shows_after_each() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", ORDERS);
    let (code, report) = bed.json(&["list", "--file", &file]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["files"][0]["after_each"][0]["name"], "sweep");
    let (_, shown, _) = bed.tarn(&["list", "--file", &file]);
    assert!(shown.contains("after_each: 1 step(s)"), "{shown}");
}

#[test]
fn clean_up_that_cannot_be_registered_does_not_validate() {
    let bed = Bed::new();
    let nested = "[{ name: x, request: { method: GET, url: BASE/x }, defer: [{ name: y, request: { method: GET, url: BASE/y } }] }]";
    for list in ["teardown", "after_each"] {
        let content = format!(
            "name: n\n{list}: {nested}\nsteps: [{{ name: s, request: {{ method: GET, url: BASE/s }} }}]\n"
        );
        let file = bed.file("a.tarn.yaml", &content);
        let (code, stdout, stderr) = bed.tarn(&["validate", &file]);
        assert_eq!(code, 2, "{list}");
        let shown = format!("{stdout}{stderr}");
        assert!(shown.contains(&format!("root.{list} is")), "{shown}");
        assert!(shown.contains("clean-up itself"), "{shown}");
    }
}
