//! `tarn bench` against an API that logs what it gets.

use crate::support::{read, Bed, COMPRESSED_LEN};
use serde_json::{json, Value};
use std::time::Duration;

/// A file with one flat step.
fn one_step(path: &str, more: &str) -> String {
    format!(
        "name: one\nsteps:\n  - name: only\n    request: {{ method: GET, url: 'BASE{path}' }}\n{more}"
    )
}

/// Time from the first request the API got to the last.
fn spread(bed: &Bed) -> Duration {
    let log = bed.log();
    log.last().unwrap().at - log[0].at
}

fn names(steps: &Value) -> Vec<&str> {
    let steps = steps.as_array().unwrap();
    steps
        .iter()
        .map(|s| s["step_name"].as_str().unwrap())
        .collect()
}

// ---- #54, #55, #56: what was wrong ----

#[test]
fn a_ramp_up_spreads_the_workers_over_its_time() {
    // The delays used to add up: 20 workers took 9.5 seconds.
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &one_step("/ok", ""));
    let (code, report) = bed.json(&["bench", &file, "-n", "20", "-c", "20", "--ramp-up", "1s"]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["total_requests"], 20);
    let spread = spread(&bed);
    assert!(
        spread >= Duration::from_millis(900) && spread < Duration::from_secs(3),
        "{spread:?}"
    );
}

#[test]
fn throughput_leaves_the_ramp_up_out() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &one_step("/sleep/20", ""));
    let args = ["-c", "4", "--ramp-up", "400ms", "--duration", "1s"];
    let (_, report) = bed.json(&[&["bench", &file][..], &args].concat());
    assert_eq!(report["throughput_after_ramp_up"], true, "{report}");
    let whole = report["total_requests"].as_f64().unwrap()
        / (report["total_duration_ms"].as_f64().unwrap() / 1000.0);
    assert!(
        report["throughput_rps"].as_f64().unwrap() > whole,
        "{whole} {report}"
    );
}

#[test]
fn an_error_rate_gate_decides_whether_failed_requests_fail_the_run() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &one_step("/flaky/10", ""));
    for (gate, expected) in [(None, 1), (Some("5"), 1), (Some("10"), 0)] {
        let mut args = vec!["bench", &file, "-n", "20", "-c", "2"];
        args.extend(
            gate.iter()
                .flat_map(|limit| ["--fail-above-error-rate", limit]),
        );
        let (code, report) = bed.json(&args);
        assert_eq!(code, expected, "{gate:?}: {report}");
        assert_eq!(report["failed"], 2);
        assert_eq!(report["passed"], expected == 0);
    }
}

#[test]
fn requests_that_time_out_are_timed_and_fail_a_latency_gate() {
    let bed = Bed::new();
    let file = bed.file(
        "a.tarn.yaml",
        &one_step("/sleep/3000", "    timeout: 150\n"),
    );
    let (code, report) = bed.json(&[
        "bench",
        &file,
        "-n",
        "3",
        "--fail-above-p95-ms",
        "1000",
        "--fail-above-error-rate",
        "100",
    ]);
    assert_eq!(code, 1, "{report}");
    let shortest = report["failed_latency"]["min_ms"].as_u64().unwrap();
    assert!((140..2000).contains(&shortest), "{report}");
    let gates = report["gates"].as_array().unwrap();
    let latency = gates
        .iter()
        .find(|g| g["name"] == "latency_p95_ms")
        .unwrap();
    assert_eq!(latency["actual"], "no data");
    assert_eq!(latency["passed"], false);
}

// ---- #57: every step ----

/// Two files, one in a subdirectory, with all that `--all` meets.
fn suite(bed: &Bed) {
    bed.file(
        "suite/shop.tarn.yaml",
        r#"
name: shop
tags: [shop]
setup:
  - name: login
    request: { method: POST, url: "BASE/login" }
    capture: { token: "$.token" }
teardown:
  - name: bye
    request: { method: POST, url: "BASE/bye" }
tests:
  read:
    tags: [fast]
    steps:
      - name: me
        request: { method: GET, url: "BASE/me/{{ capture.token }}" }
        assert: { status: 200 }
      - name: gated
        unless: "{{ capture.token }}"
        request: { method: GET, url: "BASE/gated" }
  write:
    steps:
      - name: create
        request: { method: POST, url: "BASE/orders" }
        capture: { id: "$.id" }
      - name: delete
        request: { method: DELETE, url: "BASE/orders/{{ capture.id }}" }
      - name: wait
        request: { method: GET, url: "BASE/ok" }
        poll: { until: { status: 200 }, interval: 10ms, max_attempts: 2 }
"#,
    );
    bed.file("suite/deep/status.tarn.yaml", &one_step("/ok", ""));
}

#[test]
fn all_steps_run_one_after_another_with_one_setup_per_file() {
    let bed = Bed::new();
    suite(&bed);
    let csv = bed.path("out.csv");
    let export = format!("csv={}", csv.display());
    let args = ["bench", "suite", "--all", "-n", "4", "-c", "2", "--export"];
    let (code, report) = bed.json(&[&args[..], &[&export]].concat());
    assert_eq!(code, 0, "{report}");
    let mut steps = names(&report["steps"]);
    steps.sort_unstable();
    assert_eq!(steps, ["create", "me", "only"]);
    let me = report["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["step_name"] == "me")
        .unwrap();
    assert_eq!(me["test"], "read");
    assert!(me["file"]
        .as_str()
        .unwrap()
        .ends_with("suite/shop.tarn.yaml"));

    let skipped = &report["skipped"];
    assert_eq!(names(skipped), ["wait", "gated", "delete"], "{skipped}");
    assert!(skipped[0]["reason"].as_str().unwrap().contains("poll"));
    assert!(skipped[2]["reason"]
        .as_str()
        .unwrap()
        .contains("capture.id from an earlier step"));

    let lines = bed.take_lines();
    let count = |line: &str| lines.iter().filter(|l| *l == line).count();
    assert_eq!(count("POST /login"), 1);
    assert_eq!(count("POST /bye"), 1);
    assert_eq!(count("GET /me/t1"), 4);
    let table = std::fs::read_to_string(csv).unwrap();
    assert_eq!(table.lines().count(), 4, "{table}");
}

#[test]
fn tags_and_selectors_choose_the_steps() {
    let bed = Bed::new();
    suite(&bed);
    let (code, report) = bed.json(&["bench", "suite", "--tag", "fast", "-n", "1"]);
    assert_eq!((code, names(&report["steps"])), (0, vec!["me"]));
    let select = "suite/shop.tarn.yaml::write::create";
    let (code, report) = bed.json(&["bench", "suite", "--select", select, "-n", "1"]);
    assert_eq!((code, names(&report["steps"])), (0, vec!["create"]));

    let (code, _, stderr) = bed.tarn(&["bench", "suite", "--tag", "nope"]);
    assert_eq!(code, 2);
    assert!(stderr.contains("no step matches"), "{stderr}");
    let select = "suite/shop.tarn.yaml::write::wait";
    let (code, _, stderr) = bed.tarn(&["bench", "suite", "--select", select]);
    assert_eq!(code, 2);
    assert!(stderr.contains("poll"), "{stderr}");
}

#[test]
fn a_directory_needs_all() {
    let bed = Bed::new();
    suite(&bed);
    let (code, _, stderr) = bed.tarn(&["bench", "suite"]);
    assert_eq!(code, 2);
    assert!(stderr.contains("--all"), "{stderr}");
    assert!(bed.log().is_empty());
}

#[test]
fn one_bad_file_or_step_does_not_stop_the_others() {
    let bed = Bed::new();
    bed.file("s/a.tarn.yaml", "name: a\nsteps: 5\n");
    bed.file(
        "s/b.tarn.yaml",
        &one_step("/ok", "    timeout: 5000\n  - name: bad\n    request: { method: POST, url: 'BASE/x', headers: { X: '{{ env.nope }}' } }\n"),
    );
    bed.file("s/c.tarn.yaml", &one_step("/status/500", ""));
    let (code, report) = bed.json(&["bench", "s", "--all", "-n", "2"]);
    assert_eq!(code, 2, "{report}");
    assert_eq!(report["passed"], false);
    assert_eq!(names(&report["steps"]), ["only", "only"]);
    let errors = report["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 2, "{report}");
    assert!(errors[1]["message"].as_str().unwrap().contains("env.nope"));
    let (_, table, _) = bed.tarn(&["bench", "s", "--all", "-n", "2"]);
    for part in ["Requests", "only", "FAIL", "HTTP 500", "env.nope"] {
        assert!(table.contains(part), "{part} in {table}");
    }
}

// ---- #58: settings in the file ----

const CONFIGURED: &str = r#"
name: configured
defaults:
  bench: { requests: 8, concurrency: 2, error_rate: "< 1%" }
steps:
  - name: own
    request: { method: GET, url: "BASE/ok" }
    bench: { requests: 6, p95: "< 5s" }
  - name: defaults
    request: { method: GET, url: "BASE/ok" }
"#;

#[test]
fn settings_come_from_the_flag_then_the_step_then_the_defaults() {
    let bed = Bed::new();
    bed.file(
        "tarn.config.yaml",
        "defaults: { bench: { warmup: 1, requests: 50 } }\n",
    );
    let file = bed.file("a.tarn.yaml", CONFIGURED);
    let (code, report) = bed.json(&["bench", &file, "--all"]);
    assert_eq!(code, 0, "{report}");
    let steps = &report["steps"];
    assert_eq!(steps[0]["total_requests"], 6);
    assert_eq!(steps[1]["total_requests"], 8);
    assert_eq!(steps[0]["concurrency"], 2);
    assert_eq!(steps[0]["warmup"]["requests"], 1);
    let gates = |step: &Value| step["gates"].as_array().unwrap().len();
    assert_eq!((gates(&steps[0]), gates(&steps[1])), (2, 1));

    let (_, report) = bed.json(&["bench", &file, "-n", "3", "-c", "1", "--warmup", "0"]);
    assert_eq!(report["total_requests"], 3);
    assert_eq!(report["concurrency"], 1);
    assert!(report.get("warmup").is_none(), "{report}");
}

#[test]
fn run_ignores_the_bench_block_and_validate_checks_it() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", CONFIGURED);
    assert_eq!(bed.json(&["run", &file]).0, 0);
    assert_eq!(bed.log().len(), 2);
    assert_eq!(bed.tarn(&["validate", &file]).0, 0);
    for (block, problem) in [
        ("requsts: 5", "requsts"),
        ("p95: 800ms", "bench.p95"),
        ("requests: 5, duration: 5s", "bench.duration"),
        ("mix: { a: 1 }", "defaults"),
        ("data: { file: gone.csv }", "gone.csv"),
        ("data: { path: x.csv }", "path"),
    ] {
        let step = one_step("/ok", &format!("    bench: {{ {block} }}\n"));
        let file = bed.file("bad.tarn.yaml", &step);
        let (code, stdout, stderr) = bed.tarn(&["validate", &file]);
        assert_eq!(code, 2, "{block}");
        assert!(
            format!("{stdout}{stderr}").contains(problem),
            "{block}: {stdout}{stderr}"
        );
    }
}

#[test]
fn a_bad_flag_is_an_error_before_anything_is_sent() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &one_step("/ok", ""));
    for args in [
        &["--duration", "0s"][..],
        &["--duration", "1s", "-n", "5"],
        &["--rate", "fast"],
        &["--rate", "5/s", "--ramp-up", "1s"],
        &["--warmup", "soon"],
        &["--interval", "10ms"],
        &["--fail-on-regression", "20%"],
        &["--baseline", "gone.json"],
        &["--mix"],
        &["--mix=only=0"],
        &["--scenario", "nope"],
        &["--export", "xml=out.xml"],
        &["--export", "raw"],
        &["--all", "--step", "1"],
    ] {
        let (code, _, stderr) = bed.tarn(&[&["bench", &file][..], args].concat());
        assert_eq!(code, 2, "{args:?}: {stderr}");
    }
    assert!(bed.log().is_empty());
}

// ---- #59: baseline ----

#[test]
fn a_regression_against_the_baseline_fails_the_run() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &one_step("/sleep/{{ env.ms }}", ""));
    let bench = |ms: &str, more: &[&str]| {
        let ms = format!("ms={ms}");
        bed.json(
            &[
                &["bench", &file, "--all", "-n", "4", "--var", &ms][..],
                more,
            ]
            .concat(),
        )
    };
    assert_eq!(bench("20", &["--export", "json=before.json"]).0, 0);
    let limit = ["--baseline", "before.json", "--fail-on-regression", "50%"];
    let (code, report) = bench("300", &limit);
    assert_eq!(code, 1, "{report}");
    let comparison = &report["comparison"];
    assert_eq!(comparison["passed"], false);
    let p50 = &comparison["steps"][0]["metrics"][0];
    assert_eq!(p50["name"], "latency_p50_ms");
    assert_eq!(p50["regressed"], true, "{comparison}");

    let only_shown = bench("300", &["--baseline", "before.json"]);
    assert_eq!(only_shown.0, 0, "{}", only_shown.1);
    let floor = [&limit[..], &["--regression-floor", "5s"]].concat();
    assert_eq!(bench("300", &floor).0, 0);
    let (code, text, _) =
        bed.tarn(&[&["bench", &file, "-n", "4", "--var", "ms=300"][..], &limit].concat());
    assert_eq!(code, 1);
    assert!(text.contains("Compared with"), "{text}");
}

// ---- #60: warm-up ----

#[test]
fn warm_up_requests_are_sent_but_not_measured() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &one_step("/ok", ""));
    let (code, report) = bed.json(&["bench", &file, "-n", "5", "--warmup", "7"]);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["warmup"]["requests"], 7);
    assert_eq!(report["warmup"]["failed"], 0);
    assert_eq!(report["total_requests"], 5);
    assert_eq!(bed.take_lines().len(), 12);

    let (_, report) = bed.json(&["bench", &file, "-n", "5", "--warmup", "300ms"]);
    let warmup = report["warmup"]["requests"].as_u64().unwrap();
    assert!(warmup > 0, "{report}");
    assert_eq!(bed.take_lines().len() as u64, warmup + 5);
}

#[test]
fn a_warm_up_that_only_fails_stops_the_benchmark() {
    let bed = Bed::new();
    let file = bed.file(
        "a.tarn.yaml",
        &one_step(
            "/status/503",
            "teardown:\n  - name: bye\n    request: { method: POST, url: 'BASE/bye' }\n",
        ),
    );
    let (code, _, stderr) = bed.tarn(&["bench", &file, "-n", "50", "--warmup", "3"]);
    assert_eq!(code, 3);
    assert!(stderr.contains("all 3 warm-up requests failed"), "{stderr}");
    assert!(stderr.contains("HTTP 503"), "{stderr}");
    let lines = bed.take_lines();
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(lines[3], "POST /bye", "the teardown still runs");
}

// ---- #61: compression ----

#[test]
fn compressed_responses_are_decoded_before_assertions() {
    let bed = Bed::new();
    let body = "    assert: { status: 200, body: { '$.status': compressed } }\n";
    for encoding in ["gzip", "br"] {
        let path = format!("/compressed/{encoding}");
        let plain = bed.file("plain.tarn.yaml", &one_step(&path, body));
        let size = |report: &Value, kind: &str| {
            report["response_size"][kind]["max_bytes"].as_u64().unwrap()
        };
        assert_eq!(bed.json(&["run", &plain, "--compressed"]).0, 0);
        let (code, report) = bed.json(&["bench", &plain, "-n", "2", "--compressed"]);
        assert_eq!(code, 0, "{report}");
        assert!(size(&report, "wire") < 200, "{report}");
        assert_eq!(size(&report, "decoded"), COMPRESSED_LEN);

        // Off unless asked for; the step has the last word.
        let (_, report) = bed.json(&["bench", &plain, "-n", "2"]);
        assert_eq!(size(&report, "wire"), COMPRESSED_LEN);
        let off = format!("{body}    compressed: false\n");
        let off = bed.file("off.tarn.yaml", &one_step(&path, &off));
        let (_, report) = bed.json(&["bench", &off, "-n", "2", "--compressed"]);
        assert_eq!(size(&report, "wire"), COMPRESSED_LEN);
        let on = format!("{body}defaults: {{ compressed: true }}\n");
        let on = bed.file("on.tarn.yaml", &one_step(&path, &on));
        let (_, report) = bed.json(&["bench", &on, "-n", "2"]);
        assert!(size(&report, "wire") < 200, "{report}");
    }
}

#[test]
fn a_body_that_does_not_decode_fails_the_step() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &one_step("/compressed/broken", ""));
    let (code, report) = bed.json(&["run", &file, "--compressed"]);
    assert_eq!(code, 3, "{report}");
    assert!(
        report.to_string().contains("Failed to decode the gzip"),
        "{report}"
    );
}

// ---- #62: data ----

#[test]
fn each_request_takes_the_next_row() {
    let bed = Bed::new();
    bed.file("data/products.csv", "id,name\n1,a\n2,b\n3,c\n");
    let data = "    bench: { data: { file: ./data/products.csv } }\n";
    let file = bed.file("a.tarn.yaml", &one_step("/item/{{ data.id }}", data));
    assert_eq!(bed.json(&["bench", &file, "-n", "7", "-c", "1"]).0, 0);
    let ids: Vec<String> = bed.take_lines();
    let expected = [1, 2, 3, 1, 2, 3, 1].map(|id| format!("GET /item/{id}"));
    assert_eq!(ids, expected);

    // Outside a benchmark the first row is used.
    assert_eq!(bed.json(&["run", &file]).0, 0);
    assert_eq!(bed.take_lines(), ["GET /item/1"]);
}

#[test]
fn a_seed_repeats_the_random_rows() {
    let bed = Bed::new();
    let rows: Vec<Value> = (0..50).map(|id| json!({ "id": id })).collect();
    bed.file("rows.json", &json!(rows).to_string());
    let data = "defaults: { bench: { data: { file: rows.json, order: random } } }\n";
    let file = bed.file("a.tarn.yaml", &one_step("/item/{{ data.id }}", data));
    let draw = |seed: &str| {
        let mut command = bed.command(&["bench", &file, "-n", "10", "-c", "1"]);
        let (code, _, stderr) = read(command.env("TARN_FAKER_SEED", seed).output().unwrap());
        assert_eq!(code, 0, "{stderr}");
        bed.take_lines()
    };
    let first = draw("1");
    assert_eq!(first, draw("1"));
    assert_ne!(first, draw("2"));
}

#[test]
fn a_missing_column_is_an_error_before_any_request() {
    let bed = Bed::new();
    bed.file("rows.json", r#"[{"id": 1, "sku": "x"}, {"id": 2}]"#);
    let data = "    bench: { data: { file: rows.json } }\n";
    let file = bed.file("a.tarn.yaml", &one_step("/item/{{ data.sku }}", data));
    let (code, _, stderr) = bed.tarn(&["bench", &file]);
    assert_eq!(code, 2);
    assert!(stderr.contains("data.sku"), "{stderr}");
    assert!(stderr.contains("every row"), "{stderr}");
    assert!(bed.log().is_empty());
}

// ---- #63: duration and Ctrl-C ----

#[test]
fn a_timed_run_ends_on_time_and_counts_requests_in_flight() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &one_step("/sleep/300", ""));
    let args = ["bench", &file, "--duration", "500ms", "-c", "2"];
    let (code, report) = bed.json(&args);
    assert_eq!(code, 0, "{report}");
    // Two at 0 ms and two at 300 ms, which end after the time is up.
    assert_eq!(report["total_requests"], 4, "{report}");
    assert_eq!(report["successful"], 4);
    assert!(report["total_duration_ms"].as_u64().unwrap() >= 590);
    assert!(spread(&bed) < Duration::from_millis(500));
}

#[cfg(unix)]
#[test]
fn an_interrupt_reports_what_was_measured_and_runs_the_teardown() {
    let bed = Bed::new();
    let teardown = "teardown:\n  - name: bye\n    request: { method: POST, url: 'BASE/bye' }\n";
    let file = bed.file("a.tarn.yaml", &one_step("/sleep/10", teardown));
    let args = ["bench", &file, "--duration", "5m", "--format", "json"];
    let child = bed
        .command(&args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while bed.log().len() < 20 {
        assert!(std::time::Instant::now() < deadline, "no requests came");
        std::thread::sleep(Duration::from_millis(10));
    }
    let signalled = std::process::Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(signalled.success());
    let (code, stdout, stderr) = read(child.wait_with_output().unwrap());
    assert_eq!(code, 130, "{stderr}");
    let report: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["interrupted"], true);
    assert!(report["total_requests"].as_u64().unwrap() >= 10, "{report}");
    assert_eq!(report["failed"], 0);
    assert_eq!(bed.take_lines().last().unwrap(), "POST /bye");
}

// ---- #64: fixed rate ----

#[test]
fn a_fixed_rate_is_kept_while_the_server_keeps_up() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &one_step("/ok", ""));
    let (code, report) = bed.json(&["bench", &file, "--rate", "20/s", "-n", "10"]);
    assert_eq!(code, 0, "{report}");
    let spread = spread(&bed);
    assert!(
        spread > Duration::from_millis(400) && spread < Duration::from_secs(2),
        "{spread:?}"
    );
    assert_eq!(report["rate"]["target_rps"], 20.0);
    assert_eq!(report["rate"]["dropped"], 0);
}

#[test]
fn a_slow_server_shows_as_late_requests_and_growing_latency() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &one_step("/sleep/200", ""));
    let args = ["--rate", "10/s", "-c", "1", "--duration", "1s"];
    let (_, report) = bed.json(&[&["bench", &file][..], &args].concat());
    // Ten are due; one at a time, each 200 ms, makes at most five.
    let rate = &report["rate"];
    let sent = report["total_requests"].as_u64().unwrap();
    assert!((3..=5).contains(&sent), "{report}");
    assert_eq!(rate["late"].as_u64().unwrap(), sent - 1, "{rate}");
    assert_eq!(rate["dropped"].as_u64().unwrap(), 10 - sent, "{rate}");
    assert!(rate["achieved_rps"].as_f64().unwrap() < 8.0, "{rate}");
    let waited = report["latency"]["max_ms"].as_u64().unwrap();
    let served = report["timings"]["total"]["median_ms"].as_u64().unwrap();
    assert!(waited >= served + 150, "{report}");
}

// ---- #65: scenarios ----

const SCENARIO: &str = r#"
name: scenario
defaults:
  bench: { concurrency: 3, mix: { buy: 1, look: 3 } }
after_each:
  - name: log out
    request: { method: POST, url: "BASE/logout/{{ capture.token }}" }
tests:
  buy:
    steps:
      - name: login
        request: { method: POST, url: "BASE/login" }
        capture: { token: "$.token" }
      - name: me
        request: { method: GET, url: "BASE/me/{{ capture.token }}" }
        assert: { status: 200 }
      - name: order
        request: { method: POST, url: "BASE/orders" }
        capture: { id: "$.id" }
        defer:
          - name: cancel
            request: { method: DELETE, url: "BASE/orders/{{ capture.id }}" }
  look:
    steps:
      - name: visit
        request: { method: POST, url: "BASE/login" }
        capture: { token: "$.token" }
"#;

#[test]
fn each_virtual_user_has_its_own_captures_and_cookies() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", SCENARIO);
    let (code, report) = bed.json(&["bench", &file, "--scenario", "buy", "-n", "9"]);
    // `/me` answers 200 only when the cookie goes with the token.
    assert_eq!(code, 0, "{report}");
    assert_eq!(names(&report["steps"]), ["login", "me", "order"]);
    assert!(report["steps"]
        .as_array()
        .unwrap()
        .iter()
        .all(|s| s["successful"] == 9));
    let scenario = &report["scenarios"][0];
    assert_eq!(
        (&scenario["runs"], &scenario["completed"]),
        (&json!(9), &json!(9))
    );
    assert!(scenario.get("cleanup_errors").is_none(), "{scenario}");
    assert_eq!(
        report["total"]["total_requests"], 27,
        "clean-up is not measured"
    );

    let lines = bed.take_lines();
    for id in 1..=9 {
        assert!(lines.contains(&format!("DELETE /orders/{id}")), "{id}");
        assert!(lines.contains(&format!("POST /logout/t{id}")), "{id}");
    }
}

#[test]
fn what_a_benchmarked_step_defers_runs_for_each_request() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", SCENARIO);
    let args = [
        "bench", &file, "--test", "buy", "--step", "order", "-n", "5",
    ];
    let (code, report) = bed.json(&args);
    assert_eq!(code, 0, "{report}");
    assert_eq!(report["total_requests"], 5);
    let mut cancelled: Vec<String> = bed.take_lines();
    cancelled.retain(|line| line.starts_with("DELETE"));
    cancelled.sort_unstable();
    let expected = [1, 2, 3, 4, 5].map(|id| format!("DELETE /orders/{id}"));
    assert_eq!(cancelled, expected);

    // A clean-up that fails is reported once and changes no number.
    let failing = SCENARIO.replace("BASE/orders/{{ capture.id }}", "BASE/status/500");
    let file = bed.file("b.tarn.yaml", &failing);
    let args = [
        "bench", &file, "--test", "buy", "--step", "order", "-n", "5",
    ];
    let (code, report) = bed.json(&args);
    assert_eq!((code, &report["failed"]), (0, &json!(0)), "{report}");
    let errors = report["teardown_errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{report}");
    assert!(errors[0].as_str().unwrap().contains("'cancel'"), "{report}");
    let (_, report) = bed.json(&["bench", &file, "--all", "-n", "2"]);
    let shown = report["teardown_errors"].to_string();
    assert!(shown.contains("b.tarn.yaml: step 'cancel'"), "{report}");
}

#[test]
fn a_failed_step_ends_the_run_of_its_scenario() {
    let bed = Bed::new();
    let content = SCENARIO.replace("BASE/me/{{ capture.token }}", "BASE/status/500");
    let file = bed.file("a.tarn.yaml", &content);
    let (code, report) = bed.json(&["bench", &file, "--scenario", "buy", "-n", "4"]);
    assert_eq!(code, 1);
    let counts: Vec<_> = report["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["total_requests"].as_u64().unwrap())
        .collect();
    assert_eq!(counts, [4, 4, 0], "{report}");
    assert_eq!(report["scenarios"][0]["failed"], 4);
    assert_eq!(report["scenarios"][0]["completed"], 0);
}

#[test]
fn a_mix_shares_the_runs_by_weight() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", SCENARIO);
    let runs = |args: &[&str]| {
        let (code, report) = bed.json(&[&["bench", &file, "-n", "20"][..], args].concat());
        assert_eq!(code, 0, "{report}");
        let scenarios = report["scenarios"].as_array().unwrap();
        scenarios
            .iter()
            .map(|s| (s["name"].to_string(), s["runs"].as_u64().unwrap()))
            .collect::<Vec<_>>()
    };
    let named = |name: &str, runs| (format!("\"{name}\""), runs);
    assert_eq!(runs(&["--mix"]), [named("buy", 5), named("look", 15)]);
    assert_eq!(
        runs(&["--mix=look=30,buy=70"]),
        [named("look", 6), named("buy", 14)]
    );
}

#[test]
fn a_mix_of_unknown_tests_does_not_validate() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &SCENARIO.replace("look: 3", "lok: 3"));
    let (code, stdout, stderr) = bed.tarn(&["validate", &file]);
    assert_eq!(code, 2);
    assert!(
        format!("{stdout}{stderr}").contains("no test 'lok'"),
        "{stdout}{stderr}"
    );
}

// ---- #66: percentiles, time series, raw results ----

#[test]
fn results_come_with_a_time_series_and_a_line_per_request() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &one_step("/sleep/40", ""));
    let (code, report) = bed.json(&[
        "bench",
        &file,
        "--duration",
        "600ms",
        "-c",
        "2",
        "--interval",
        "200ms",
        "--export",
        "raw=out/raw.csv",
    ]);
    assert_eq!(code, 0, "{report}");
    let total = report["total_requests"].as_u64().unwrap();
    let intervals = report["intervals"].as_array().unwrap();
    assert!(intervals.len() >= 3, "{report}");
    let sum: u64 = intervals
        .iter()
        .map(|i| i["requests"].as_u64().unwrap())
        .sum();
    assert_eq!(sum, total);
    assert_eq!(intervals[1]["start_ms"], 200);
    assert!(intervals[1]["p95_ms"].as_u64().unwrap() >= 40);
    assert!(report["latency"]["p90_ms"].as_u64().unwrap() >= 40);
    assert!(
        report["latency"].get("p999_ms").is_none(),
        "too few requests"
    );

    let raw = std::fs::read_to_string(bed.path("out/raw.csv")).unwrap();
    let mut lines = raw.lines();
    assert!(lines
        .next()
        .unwrap()
        .starts_with("elapsed_ms,file,test,step,status,"));
    assert_eq!(lines.clone().count() as u64, total);
    assert!(lines.all(|line| line.contains(",only,200,true,")), "{raw}");
}

#[test]
fn many_requests_give_the_999th_percentile() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", &one_step("/ok", ""));
    let (_, report) = bed.json(&["bench", &file, "-n", "1000", "-c", "20"]);
    let latency = &report["latency"];
    assert!(latency["p999_ms"].as_u64() >= latency["p99_ms"].as_u64());
    assert!(latency["p999_ms"].is_u64(), "{latency}");
}

#[test]
fn results_do_not_show_secrets() {
    let bed = Bed::new();
    let file = bed.file(
        "a.tarn.yaml",
        r#"
name: x
redaction: { env: [pin] }
env: { pin: p1n }
steps:
  - name: only
    request:
      method: GET
      url: "http://127.0.0.1:9/{{ env.pin }}"
      auth: { api_key: { query: key, value: s3cret } }
"#,
    );
    let (code, report) = bed.json(&["bench", &file, "-n", "1"]);
    assert_eq!(code, 1, "{report}");
    assert_eq!(report["url"], "http://127.0.0.1:9/***?key=***");
    let shown = report.to_string();
    assert!(shown.contains("Connection refused"), "{shown}");
    assert!(
        !shown.contains("s3cret") && !shown.contains("p1n"),
        "{shown}"
    );
}
