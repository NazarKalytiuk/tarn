//! `auth: { oauth2: ... }`: one token for the run, never in a report.

use crate::support::Bed;

const SECURED: &str = r#"
name: secured
env: { secret: s3cret }
defaults:
  auth:
    oauth2:
      token_url: BASE/token/3600
      client_id: app
      client_secret: "{{ env.secret }}"
steps:
  - name: first
    request: { method: GET, url: "BASE/secured/1" }
    assert: { status: 200 }
  - name: second
    request: { method: GET, url: "BASE/secured/2" }
    assert: { status: 200 }
  - name: own header
    request:
      method: GET
      url: "BASE/secured/3"
      headers: { Authorization: "Bearer mine" }
    assert: { status: 401 }
"#;

#[test]
fn the_steps_of_a_file_share_one_token() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", SECURED);
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 0, "{report}");
    let log: Vec<(String, String)> = bed
        .log()
        .into_iter()
        .map(|l| (l.line, l.authorization))
        .collect();
    let expected = [
        // app:s3cret
        ("POST /token/3600", "Basic YXBwOnMzY3JldA=="),
        ("GET /secured/1", "Bearer token-1"),
        ("GET /secured/2", "Bearer token-1"),
        ("GET /secured/3", "Bearer mine"),
    ]
    .map(|(line, authorization)| (line.to_string(), authorization.to_string()));
    assert_eq!(log, expected);
}

#[test]
fn files_run_in_parallel_share_the_token_too() {
    let bed = Bed::new();
    for name in ["t/a.tarn.yaml", "t/b.tarn.yaml", "t/c.tarn.yaml"] {
        bed.file(name, SECURED);
    }
    let (code, _, stderr) = bed.tarn(&["run", "t", "--parallel", "--jobs", "3"]);
    assert_eq!(code, 0, "{stderr}");
    let tokens = bed
        .take_lines()
        .iter()
        .filter(|l| l.contains("/token/"))
        .count();
    assert_eq!(tokens, 1);
}

#[test]
fn the_token_and_the_secret_are_in_no_report() {
    let bed = Bed::new();
    let file = bed.file(
        "a.tarn.yaml",
        &SECURED.replace("status: 200", "status: 418"),
    );
    let (code, stdout, stderr) = bed.tarn(&[
        "run",
        &file,
        "-v",
        "--format",
        "json=out.json",
        "--format",
        "curl-all=out.sh",
        "--format",
        "html=out.html",
        "--format",
        "human",
    ]);
    assert_eq!(code, 1, "{stdout}{stderr}");
    let mut texts = vec![stdout, stderr];
    for name in ["out.json", "out.sh", "out.html", ".tarn/last-run.json"] {
        if let Ok(text) = std::fs::read_to_string(bed.path(name)) {
            texts.push(text);
        }
    }
    assert!(texts.len() >= 5, "reports are missing: {}", texts.len());
    for text in texts {
        assert!(!text.contains("token-1"), "{text}");
        assert!(!text.contains("s3cret"), "{text}");
    }
}

#[test]
fn a_refused_token_fails_the_step_without_sending_it() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &SECURED.replace("/token/3600", "/refuse"));
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    let step = &report["files"][0]["tests"][0]["steps"][0];
    assert_eq!(step["failure_category"], "auth_failed");
    assert_eq!(step["error_code"], "auth_failed");
    let message = step["assertions"]["failures"][0]["message"]
        .as_str()
        .unwrap();
    assert!(
        message.ends_with("/refuse: HTTP 401: invalid_client (not ***)"),
        "{message}"
    );
    assert_eq!(
        bed.take_lines(),
        ["POST /refuse", "POST /refuse", "GET /secured/3"]
    );
}

#[test]
fn a_token_endpoint_that_is_down_is_a_connection_error() {
    let bed = Bed::new();
    let file = bed.file(
        "a.tarn.yaml",
        &SECURED.replace("BASE/token/3600", "http://127.0.0.1:1/token"),
    );
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 3, "{report}");
    let step = &report["files"][0]["tests"][0]["steps"][0];
    assert_eq!(step["failure_category"], "connection_error");
}

#[test]
fn an_unset_credential_is_reported_before_anything_is_sent() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &SECURED.replace("env.secret", "env.other"));
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 2, "{report}");
    let step = &report["files"][0]["tests"][0]["steps"][0];
    assert_eq!(step["failure_category"], "unresolved_template");
    assert!(step.to_string().contains("env.other"), "{step}");
    assert_eq!(bed.take_lines(), ["GET /secured/3"]);
}

#[test]
fn a_dry_run_asks_for_no_token() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", SECURED);
    let (code, stdout, stderr) = bed.tarn(&["run", &file, "--dry-run"]);
    assert_eq!(code, 0, "{stdout}{stderr}");
    assert!(
        stderr.contains("Authorization: Bearer <token from http://127.0.0.1:"),
        "{stderr}"
    );
    assert!(bed.take_lines().is_empty());
}

#[test]
fn a_polled_step_is_authorized_on_every_attempt() {
    let bed = Bed::new();
    let file = bed.file(
        "a.tarn.yaml",
        r#"
name: poll
steps:
  - name: wait
    request:
      method: GET
      url: "BASE/secured/1"
      auth: { oauth2: { token_url: BASE/token/0, client_id: app } }
    poll:
      until: { body: { "$.ready": true } }
      interval: 1ms
      max_attempts: 2
"#,
    );
    let (code, _) = bed.json(&["run", &file]);
    assert_eq!(code, 1);
    let sent: Vec<String> = bed.log().into_iter().map(|l| l.authorization).collect();
    // The token is over at once, so the second attempt gets a new one.
    assert_eq!(sent, ["", "Bearer token-1", "", "Bearer token-2"]);
}

#[test]
fn a_benchmark_gets_one_token_and_renews_it_when_it_expires() {
    let bed = Bed::new();
    let step = |seconds: u32| {
        format!("name: b\nsteps:\n  - name: s\n    request:\n      method: GET\n      url: BASE/secured/1\n      auth: {{ oauth2: {{ token_url: BASE/token/{seconds}, client_id: app }} }}\n")
    };
    let tokens = |bed: &Bed| {
        let lines = bed.take_lines();
        lines.iter().filter(|l| l.contains("/token/")).count()
    };

    let file = bed.file("a.tarn.yaml", &step(3600));
    let (code, report) = bed.json(&["bench", &file, "-n", "20", "-c", "5"]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(tokens(&bed), 1);

    let file = bed.file("b.tarn.yaml", &step(0));
    let (code, report) = bed.json(&["bench", &file, "-n", "3", "-c", "1"]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(tokens(&bed), 4, "one to check the step, one per request");

    let file = bed.file("c.tarn.yaml", &step(1).replace("/token/1", "/refuse"));
    let (code, _, stderr) = bed.tarn(&["bench", &file, "-n", "3"]);
    assert_ne!(code, 0);
    assert!(stderr.contains("HTTP 401: invalid_client"), "{stderr}");
    assert_eq!(bed.take_lines(), ["POST /refuse"]);
}
