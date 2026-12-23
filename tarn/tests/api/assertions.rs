//! `ttfb:` and `certificate:` assertions against real responses.

use crate::support::Bed;
use serde_json::Value;

/// `assertion passed` for each assertion of the only step.
fn outcomes(report: &Value) -> Vec<(String, bool)> {
    let step = &report["files"][0]["tests"][0]["steps"][0];
    step["assertions"]["details"]
        .as_array()
        .unwrap_or_else(|| panic!("no details: {report}"))
        .iter()
        .map(|a| {
            (
                a["assertion"].as_str().unwrap().to_string(),
                a["passed"].as_bool().unwrap(),
            )
        })
        .collect()
}

#[test]
fn ttfb_fails_a_slow_answer_at_its_line() {
    let bed = Bed::new();
    let file = bed.file(
        "a.tarn.yaml",
        r#"
name: ttfb
env: { budget: 100ms }
steps:
  - name: slow
    request: { method: GET, url: "BASE/sleep/150" }
    assert:
      status: 200
      ttfb: "< {{ env.budget }}"
"#,
    );
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    let failure = &report["files"][0]["tests"][0]["steps"][0]["assertions"]["failures"][0];
    assert_eq!(failure["assertion"], "ttfb");
    assert_eq!(failure["expected"], "< 100ms");
    assert_eq!(failure["location"]["line"], 9);
}

const CERTIFICATE: &str = r#"
name: certificate
steps:
  - name: look
    request: { method: GET, url: "BASE/ok" }
    assert:
      certificate:
        expires_in: ">= 30d"
        subject: 'contains "tarn"'
        issuer: "CN=tarn test"
        dns_name: localhost
"#;

#[test]
fn a_certificate_is_checked_over_a_trusted_connection() {
    let bed = Bed::https(60);
    let file = bed.file("a.tarn.yaml", CERTIFICATE);
    let (code, report) = bed.json(&["run", &file, "--cacert", "ca.pem"]);
    assert_eq!(code, 0, "{report}");
    let expected = ["expires_in", "subject", "issuer", "dns_name"]
        .map(|check| (format!("certificate.{check}"), true));
    assert_eq!(outcomes(&report), expected);
}

#[test]
fn a_certificate_that_expires_soon_fails_even_when_it_is_not_verified() {
    let bed = Bed::https(5);
    let file = bed.file("a.tarn.yaml", CERTIFICATE);
    let (code, report) = bed.json(&["run", &file, "--insecure"]);
    assert_eq!(code, 1, "{report}");
    let failures = &report["files"][0]["tests"][0]["steps"][0]["assertions"]["failures"];
    assert_eq!(failures.as_array().unwrap().len(), 1, "{failures}");
    assert_eq!(
        failures[0]["message"],
        "The certificate expires in 5d 0h; expected >= 30d"
    );
    assert_eq!(failures[0]["location"]["line"], 8);
}

#[test]
fn there_is_no_certificate_over_plain_http() {
    let bed = Bed::new();
    let file = bed.file("a.tarn.yaml", CERTIFICATE);
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    assert!(outcomes(&report).iter().all(|(_, passed)| !passed));
}

#[test]
fn a_benchmark_checks_the_certificate_and_ttfb_too() {
    let bed = Bed::https(5);
    let file = bed.file("a.tarn.yaml", CERTIFICATE);
    let (code, report) = bed.json(&["bench", &file, "--insecure", "-n", "3"]);
    assert_eq!(code, 1, "{report}");
    assert!(report.to_string().contains("expires in 5d 0h"), "{report}");
}
