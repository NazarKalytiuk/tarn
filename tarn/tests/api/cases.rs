//! Parameterized tests with their rows in a CSV or JSON file.

use crate::support::Bed;

const STATUSES: &str = r#"
name: statuses
tests:
  status:
    cases: { file: data/statuses.csv }
    steps:
      - name: "GET {{ params.path }}"
        request: { method: GET, url: "BASE/status/{{ params.path }}" }
        assert: { status: "{{ params.code | to_int }}" }
"#;

#[test]
fn each_row_of_the_file_is_a_test() {
    let bed = Bed::new();
    bed.file(
        "data/statuses.csv",
        "path,code\n204,204\n404,404\n500,200\n",
    );
    let file = bed.file("a.tarn.yaml", STATUSES);
    let (code, report) = bed.json(&["run", &file]);
    assert_eq!(code, 1, "{report}");
    let tests: Vec<String> = report["files"][0]["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            format!(
                "{} {}",
                t["name"].as_str().unwrap(),
                t["status"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        tests,
        [
            "status [path=204, code=204] PASSED",
            "status [path=404, code=404] PASSED",
            "status [path=500, code=200] FAILED",
        ]
    );
    assert_eq!(
        bed.take_lines(),
        ["GET /status/204", "GET /status/404", "GET /status/500"]
    );
}

#[test]
fn a_row_is_selected_by_the_name_of_its_test() {
    let bed = Bed::new();
    bed.file("data/statuses.csv", "path,code\n204,204\n404,404\n");
    let file = bed.file("a.tarn.yaml", STATUSES);
    let selector = format!("{file}::status [path=404, code=404]");
    let (code, _) = bed.json(&["run", &file, "--select", &selector]);
    assert_eq!(code, 0);
    assert_eq!(bed.take_lines(), ["GET /status/404"]);
}

#[test]
fn validate_reports_a_bad_row_at_the_file_key() {
    let bed = Bed::new();
    bed.file("data/statuses.csv", "path,code\n204,none\n");
    let file = bed.file("a.tarn.yaml", STATUSES);
    let (code, stdout, stderr) = bed.tarn(&["validate", &file]);
    let output = format!("{stdout}{stderr}");
    assert_eq!(code, 2, "{output}");
    assert!(output.contains("row 1 of data/statuses.csv"), "{output}");
    assert!(output.contains(":5:"), "{output}");
}
