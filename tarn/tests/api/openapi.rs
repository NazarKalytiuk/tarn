//! `openapi:`: responses checked against a document, and `tarn coverage`.

use crate::support::Bed;
use serde_json::{json, Value};

const DOCUMENT: &str = r#"
openapi: 3.0.3
servers: [{ url: https://api.example.com/v1 }]
paths:
  /ok:
    get:
      operationId: ok
      responses:
        200:
          description: ok
          content:
            application/json:
              schema:
                type: object
                required: [path]
                properties: { path: { type: string } }
  /status/{code}:
    get:
      operationId: status
      responses: { 204: { description: none }, 404: { description: missing } }
  /never:
    get: { operationId: never, responses: { 200: { description: ok } } }
"#;

const FILE: &str = r#"
name: contract
openapi: openapi.yaml
defaults: { openapi: true }
steps:
  - name: ok
    request: { method: GET, url: "BASE/ok" }
  - name: status
    request: { method: GET, url: "BASE/status/404" }
"#;

fn bed() -> Bed {
    let bed = Bed::new();
    bed.file("openapi.yaml", DOCUMENT);
    bed
}

fn steps(report: &Value) -> &Vec<Value> {
    report["files"][0]["tests"][0]["steps"].as_array().unwrap()
}

/// The message of the only failure of step `index`.
fn failure(report: &Value, index: usize) -> (&str, &str, u64) {
    let failures = steps(report)[index]["assertions"]["failures"]
        .as_array()
        .unwrap();
    assert_eq!(failures.len(), 1, "{failures:?}");
    (
        failures[0]["assertion"].as_str().unwrap(),
        failures[0]["message"].as_str().unwrap(),
        failures[0]["location"]["line"].as_u64().unwrap_or(0),
    )
}

#[test]
fn defaults_check_every_response_and_the_report_names_the_operation() {
    let bed = bed();
    let file = bed.file("a.tarn.yaml", FILE);
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 0, "{report}");
    let steps = steps(&report);
    assert_eq!(steps[0]["assertions"]["total"], 1);
    assert_eq!(steps[0]["openapi"]["operation"], "GET /ok");
    assert_eq!(steps[0]["openapi"]["operation_id"], "ok");
    assert_eq!(steps[0]["openapi"]["documented"], true);
    assert_eq!(steps[1]["openapi"]["operation"], "GET /status/{code}");
}

#[test]
fn a_broken_contract_fails_the_step() {
    let bed = bed();
    bed.file(
        "openapi.yaml",
        &DOCUMENT.replace("type: string", "type: integer"),
    );
    let file = bed.file(
        "a.tarn.yaml",
        &FILE.replace("BASE/status/404", "BASE/status/500"),
    );
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    assert_eq!(
        failure(&report, 0),
        (
            "openapi",
            "GET /ok: the body of the 200 response does not match its schema: /path: \"/ok\" is not of type \"integer\"",
            0
        )
    );
    assert_eq!(
        failure(&report, 1).1,
        "GET /status/{code}: status 500 is not documented, only 204, 404"
    );
    assert_eq!(steps(&report)[0]["failure_category"], "assertion_failed");
}

#[test]
fn a_step_decides_for_itself() {
    let bed = bed();
    let file = bed.file(
        "a.tarn.yaml",
        r#"
name: contract
openapi: openapi.yaml
defaults: { openapi: true }
steps:
  - name: left out
    request: { method: GET, url: "BASE/status/500" }
    assert: { openapi: false }
  - name: unknown to the document, by default
    request: { method: GET, url: "BASE/sleep/1" }
  - name: unknown to the document, asked for
    request: { method: GET, url: "BASE/sleep/1" }
    assert:
      openapi: true
  - name: wrong method
    request: { method: POST, url: "BASE/ok" }
    assert: { openapi: true }
  - name: by operation
    request: { method: GET, url: "BASE/status/204" }
    assert: { openapi: status }
  - name: by the wrong operation
    request: { method: GET, url: "BASE/status/204" }
    assert: { openapi: ok }
"#,
    );
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    let statuses: Vec<&str> = steps(&report)
        .iter()
        .map(|s| s["status"].as_str().unwrap())
        .collect();
    assert_eq!(
        statuses,
        ["PASSED", "PASSED", "FAILED", "FAILED", "PASSED", "FAILED"]
    );
    assert_eq!(
        failure(&report, 2),
        (
            "openapi",
            "GET /sleep/1: openapi.yaml has no such path; if a gateway changes it, name the operation: `openapi: OPERATION_ID`",
            14
        )
    );
    assert_eq!(
        failure(&report, 3).1,
        "POST /ok: openapi.yaml documents this path only for GET"
    );
    assert_eq!(
        failure(&report, 5).1,
        "GET /ok: status 204 is not documented, only 200"
    );
}

#[test]
fn the_project_names_the_document_for_its_files() {
    let bed = bed();
    bed.file(
        "tarn.config.yaml",
        "openapi: openapi.yaml\ndefaults: { openapi: true }\n",
    );
    let file = bed.file(
        "deep/er/a.tarn.yaml",
        "name: f\nsteps:\n  - name: s\n    request: { method: GET, url: BASE/status/500 }\n",
    );
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    assert_eq!(failure(&report, 0).0, "openapi");
}

#[test]
fn a_document_or_operation_that_is_not_there_stops_the_file_before_it_sends() {
    for (from, to, expected) in [
        ("openapi: openapi.yaml", "openapi: none.yaml", "none.yaml: cannot be read"),
        (
            "openapi: openapi.yaml\n",
            "",
            "defaults asks for an OpenAPI check, but no document is named",
        ),
        (
            "  - name: ok\n",
            "  - name: ok\n    assert: { openapi: statu }\n",
            "step 'ok' names operation 'statu', which",
        ),
        (
            "  - name: ok\n",
            "  - name: ok\n    poll: { until: { openapi: nope }, interval: 1ms, max_attempts: 1 }\n",
            "names operation 'nope'",
        ),
    ] {
        let bed = bed();
        let file = bed.file("a.tarn.yaml", &FILE.replacen(from, to, 1));
        let (code, report) = bed.json(&["run", &file]);
        assert_eq!(code, 2, "{report}");
        assert!(report.to_string().contains(expected), "{report}");
        assert!(bed.take_lines().is_empty());

        let (code, stdout, stderr) = bed.tarn(&["validate", &file]);
        let output = format!("{stdout}{stderr}");
        assert_eq!(code, 2, "{output}");
        let expected = expected.trim_start_matches("step 'ok' ");
        let expected = expected.trim_start_matches("defaults ");
        assert!(output.contains(expected), "{output}");
    }
}

#[test]
fn a_poll_can_wait_for_the_contract() {
    let bed = bed();
    let file = bed.file(
        "a.tarn.yaml",
        r#"
name: poll
openapi: openapi.yaml
steps:
  - name: wait
    request: { method: GET, url: "BASE/status/500" }
    poll: { until: { openapi: true }, interval: 1ms, max_attempts: 2 }
  - name: got it
    request: { method: GET, url: "BASE/ok" }
    poll: { until: { openapi: true }, interval: 1ms, max_attempts: 2 }
"#,
    );
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    assert_eq!(steps(&report)[0]["status"], "FAILED");
    assert_eq!(steps(&report)[0]["openapi"]["operation_id"], "status");
    assert_eq!(steps(&report)[1]["status"], "PASSED");
    assert_eq!(
        bed.take_lines(),
        ["GET /status/500", "GET /status/500", "GET /ok"]
    );
}

#[test]
fn a_benchmark_checks_the_contract() {
    let bed = bed();
    let file = bed.file("a.tarn.yaml", &FILE.replace("name: status", "name: s2"));
    let (code, report) = bed.json(&["bench", &file, "--step", "0", "-n", "4"]);
    assert_eq!(code, 0, "{report}");
    bed.file("openapi.yaml", &DOCUMENT.replace("[path]", "[path, more]"));
    let (code, report) = bed.json(&["bench", &file, "--step", "0", "-n", "4"]);
    assert_eq!(code, 1, "{report}");
    assert!(
        report
            .to_string()
            .contains("\\\"more\\\" is a required property"),
        "{report}"
    );
}

#[test]
fn coverage_reads_the_archived_run() {
    let bed = bed();
    bed.file("tarn.config.yaml", "openapi: openapi.yaml\n");
    let (code, _, stderr) = bed.tarn(&["coverage"]);
    assert_eq!(code, 2, "{stderr}");

    let file = bed.file(
        "a.tarn.yaml",
        r#"
name: f
steps:
  - name: ok
    request: { method: GET, url: "BASE/ok" }
  - name: status
    request: { method: GET, url: "BASE/status/500" }
  - name: other
    request: { method: GET, url: "BASE/sleep/1" }
"#,
    );
    assert_eq!(bed.json(&["run", &file]).0, 0);
    bed.take_lines();

    let (code, coverage) = bed.json(&["coverage"]);
    assert_eq!(code, 0, "{coverage}");
    assert_eq!(
        coverage["operations"],
        json!({ "covered": 2, "total": 3, "percent": 66.6 })
    );
    let document = &coverage["documents"][0];
    assert_eq!(document["spec"], "openapi.yaml");
    assert_eq!(document["undocumented_requests"], json!(["GET /sleep/1"]));
    let status = &document["details"][2];
    assert_eq!(status["undocumented_statuses"], json!([500]));
    assert_eq!(status["uncovered_responses"], json!(["204", "404"]));

    let (code, stdout, stderr) = bed.tarn(&["coverage", "--fail-under", "66.6"]);
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("Operations  2/3 (66.6%)"), "{stdout}");
    assert!(stdout.contains("    GET /never (never)"), "{stdout}");
    let (code, _, stderr) = bed.tarn(&["coverage", "--fail-under", "70", "--run", "last"]);
    assert_eq!(code, 1);
    assert!(stderr.contains("66.6% of the operations"), "{stderr}");
    for bad in [
        ["--fail-under", "101"],
        ["--fail-under", "x"],
        ["--format", "xml"],
        ["--run", "nope"],
    ] {
        let (code, _, _) = bed.tarn(&["coverage", bad[0], bad[1]]);
        assert_eq!(code, 2, "{bad:?}");
    }
    assert!(bed.take_lines().is_empty(), "coverage sends nothing");
}

#[test]
fn a_secret_in_an_undocumented_path_is_masked() {
    let bed = bed();
    let file = bed.file(
        "a.tarn.yaml",
        r#"
name: f
openapi: openapi.yaml
env: { key: k3yk3y }
redaction: { env: [key] }
steps:
  - name: s
    request: { method: GET, url: "BASE/echo/{{ env.key }}" }
"#,
    );
    let (_, report) = bed.json(&["run", &file]);
    assert_eq!(steps(&report)[0]["openapi"]["operation"], "GET /echo/***");
}
