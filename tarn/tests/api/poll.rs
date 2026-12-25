//! `poll: { fail_when: ... }`: a poll that stops at a state `until`
//! cannot be reached from any more.

use crate::support::Bed;
use serde_json::Value;

/// A file with one polling step; `poll` is the inside of its `poll:`.
fn file(bed: &Bed, path: &str, poll: &str) -> String {
    let content = format!(
        r#"
name: poll
steps:
  - name: wait
    request: {{ method: GET, url: "BASE{path}" }}
    capture: {{ state: "$.state" }}
    poll:
      interval: 1ms
      max_attempts: 5
{poll}
"#
    );
    bed.file("a.tarn.yaml", &content)
}

fn step(report: &Value) -> &Value {
    &report["files"][0]["tests"][0]["steps"][0]
}

/// The `polling_timeout` events of the only run in `bed`.
fn polling_timeouts(bed: &Bed) -> Vec<Value> {
    let runs = std::fs::read_dir(bed.path(".tarn/runs")).unwrap();
    let runs: Vec<_> = runs.map(|run| run.unwrap().path()).collect();
    assert_eq!(runs.len(), 1, "{runs:?}");
    let events = std::fs::read_to_string(runs[0].join("events.jsonl")).unwrap();
    let events: Vec<Value> = events
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.last().unwrap()["event"], "run_completed");
    events
        .into_iter()
        .filter(|event| event["event"] == "polling_timeout")
        .collect()
}

const DONE_OR_FAILED: &str = r#"
      until: { body: { "$.state": done } }
      fail_when: { body: { "$.state": failed } }
"#;

#[test]
fn a_poll_stops_at_the_first_response_that_meets_fail_when() {
    let bed = Bed::new();
    let file = file(&bed, "/job/queued,running,failed", DONE_OR_FAILED);
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    assert_eq!(bed.take_lines().len(), 3);
    let step = step(&report);
    // An answer of the system under test, not a timeout.
    assert_eq!(step["failure_category"], "assertion_failed", "{step}");
    assert_eq!(step["error_code"], "assertion_mismatch");
    assert_eq!(step["response"]["body"]["state"], "failed");
    let failures = step["assertions"]["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 2, "{failures:?}");
    assert_eq!(failures[0]["assertion"], "poll");
    assert_eq!(failures[0]["actual"], "met on attempt 3");
    let message = failures[0]["message"].as_str().unwrap();
    assert!(
        message.starts_with("Polling stopped on attempt 3 after "),
        "{message}"
    );
    assert!(
        message.contains(
            "`fail_when` is met (body $.state is \"failed\"). Last response: HTTP 200 OK: "
        ),
        "{message}"
    );
    // What `until` was waiting for.
    assert_eq!(failures[1]["assertion"], "poll final: body $.state");
    assert_eq!(failures[1]["expected"], "\"done\"");
    assert_eq!(failures[1]["actual"], "\"failed\"");
}

#[test]
fn a_poll_passes_when_fail_when_is_never_met() {
    let bed = Bed::new();
    let file = file(&bed, "/job/queued,running,done", DONE_OR_FAILED);
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(bed.take_lines().len(), 3);
}

#[test]
fn a_poll_that_meets_neither_condition_still_times_out() {
    let bed = Bed::new();
    let file = file(&bed, "/job/running", DONE_OR_FAILED);
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    assert_eq!(bed.take_lines().len(), 5);
    assert_eq!(step(&report)["error_code"], "poll_condition_not_met");
}

#[test]
fn the_polling_timeout_event_counts_the_attempts() {
    for (max_attempts, last_status) in [(0, Value::Null), (1, 200.into()), (4, 200.into())] {
        let bed = Bed::new();
        let file = bed.file(
            "a.tarn.yaml",
            &format!(
                r#"
name: poll
steps:
  - name: wait
    request: {{ method: GET, url: "BASE/job/running" }}
    poll: {{ until: {{ body: {{ "$.state": done }} }}, interval: 1ms, max_attempts: {max_attempts} }}
"#
            ),
        );
        let (code, report) = bed.json(&["run", &file]);
        assert_eq!(code, 1, "{report}");
        assert_eq!(bed.take_lines().len(), max_attempts);
        let events = polling_timeouts(&bed);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0]["attempts"], max_attempts, "{events:?}");
        assert_eq!(events[0]["last_status"], last_status, "{events:?}");
    }
}

#[test]
fn a_poll_stopped_by_fail_when_is_no_polling_timeout_event() {
    let bed = Bed::new();
    let file = file(&bed, "/job/running,failed", DONE_OR_FAILED);
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    assert_eq!(polling_timeouts(&bed), Vec::<Value>::new());
}

#[test]
fn a_response_that_meets_both_conditions_fails() {
    let bed = Bed::new();
    let poll = r#"
      until: { status: 200 }
      fail_when: { body: { "$.state": failed } }
"#;
    let file = file(&bed, "/job/failed", poll);
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    assert_eq!(bed.take_lines().len(), 1);
    let failures = step(&report)["assertions"]["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1, "{failures:?}");
}

#[test]
fn fail_when_needs_all_of_its_conditions() {
    let bed = Bed::new();
    let poll = r#"
      until: { body: { "$.state": done } }
      fail_when: { status: 200, body: { "$.state": { matches: "^(failed|cancelled)$" }, "$.attempt": { gte: 3 } } }
"#;
    let file = file(&bed, "/job/failed,running,running,cancelled", poll);
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    assert_eq!(bed.take_lines().len(), 4);
    let failure = &step(&report)["assertions"]["failures"][0];
    assert_eq!(failure["actual"], "met on attempt 4");
}

#[test]
fn a_status_in_fail_when_works_without_a_body() {
    let bed = Bed::new();
    let poll = r#"
      until: { status: 200 }
      fail_when: { status: "5xx" }
"#;
    let file = file(&bed, "/status/503", poll);
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    assert_eq!(bed.take_lines().len(), 1);
    assert_eq!(step(&report)["response_status"], 503);
}

/// It would be compared as text: `fail_when` would never be met, and
/// `until: { not_eq: ... }` always.
#[test]
fn an_unknown_variable_in_a_condition_fails_the_step_before_the_request() {
    for poll in [
        r#"
      until: { body: { "$.state": done } }
      fail_when: { body: { "$.state": "{{ capture.typo }}" } }
"#,
        r#"
      until: { body: { "$.state": { not_eq: "{{ capture.typo }}" } } }
"#,
    ] {
        let bed = Bed::new();
        let file = file(&bed, "/job/running", poll);
        let (code, report) = bed.json(&["run", &file]);
        assert_eq!(code, 2, "{report}");
        assert_eq!(bed.take_lines().len(), 0);
        let step = step(&report);
        assert_eq!(step["failure_category"], "unresolved_template", "{step}");
        assert!(step.to_string().contains("capture.typo"), "{step}");
    }
}

#[test]
fn fail_when_takes_variables_schema_files_and_the_contract() {
    let bed = Bed::new();
    bed.file(
        "failed.json",
        r#"{ "properties": { "state": { "const": "failed" } } }"#,
    );
    bed.file(
        "openapi.yaml",
        r#"
openapi: 3.1.0
info: { title: jobs, version: "1" }
paths:
  /job/{states}:
    get:
      operationId: job
      responses: { "200": { description: ok } }
"#,
    );
    for condition in [
        r#"{ body: { "$.state": "{{ env.bad }}" } }"#,
        r#"{ body: { "$": { schema_file: failed.json } } }"#,
        "{ openapi: job }",
    ] {
        let file = bed.file(
            "a.tarn.yaml",
            &format!(
                r#"
name: poll
openapi: openapi.yaml
env: {{ bad: failed }}
steps:
  - name: wait
    request: {{ method: GET, url: "BASE/job/failed" }}
    poll:
      until: {{ body: {{ "$.state": done }} }}
      fail_when: {condition}
      interval: 1ms
      max_attempts: 3
"#
            ),
        );
        let (code, report) = bed.json(&["run", &file]);
        assert_eq!(code, 1, "{condition}: {report}");
        assert_eq!(bed.take_lines().len(), 1, "{condition}");
    }
}

#[test]
fn validate_checks_what_fail_when_refers_to() {
    let bed = Bed::new();
    for (condition, expected) in [
        ("{}", "poll.fail_when checks nothing"),
        (
            r#"{ body: { "$.a": { matches: "(" } } }"#,
            "invalid regex '('",
        ),
        (r#"{ body: { "$": { schema_file: no.json } } }"#, "no.json"),
        ("{ openapi: true }", "poll.fail_when.openapi"),
    ] {
        let poll = format!("      until: {{ status: 200 }}\n      fail_when: {condition}");
        let file = file(&bed, "/ok", &poll);
        let (code, stdout, stderr) = bed.tarn(&["validate", &file]);
        assert_eq!(code, 2, "{condition}: {stdout}{stderr}");
        let output = format!("{stdout}{stderr}");
        assert!(output.contains(expected), "{condition}: {output}");
    }
}
