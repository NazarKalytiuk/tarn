//! The binary answers `--version` and `--help` without waiting for a
//! client, and serves for any other argument.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_tarn-mcp");

/// Run the binary with `args` and `stdin`; stdin is closed after it, so
/// a server stops at EOF. Panics if it does not exit in 20 s.
fn run(args: &[&str], stdin: &str) -> (Option<i32>, String) {
    let mut child = Command::new(BIN)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // `--version` may exit before reading stdin: ignore a broken pipe.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "{args:?} did not exit"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn version_prints_the_crate_version() {
    for flag in ["--version", "-V"] {
        let (code, stdout) = run(&[flag], "");
        assert_eq!(code, Some(0));
        assert_eq!(
            stdout,
            concat!("tarn-mcp ", env!("CARGO_PKG_VERSION"), "\n")
        );
    }
}

#[test]
fn help_explains_how_the_server_is_started() {
    for flag in ["--help", "-h"] {
        let (code, stdout) = run(&[flag], "");
        assert_eq!(code, Some(0));
        assert!(stdout.starts_with("tarn-mcp: "), "{stdout}");
        assert!(
            stdout.contains("Usage: tarn-mcp [--version | --help]"),
            "{stdout}"
        );
    }
}

#[test]
fn other_arguments_still_start_the_server() {
    let (code, stdout) = run(
        &["--anything"],
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
    );
    assert_eq!(code, Some(0));
    assert!(stdout.contains("\"tarn_run\""), "{stdout}");
}

#[test]
fn the_server_answers_each_request_on_its_own_line_and_notifications_not_at_all() {
    let (code, stdout) = run(
        &[],
        concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
            "\n",
            "not json\n",
        ),
    );
    assert_eq!(code, Some(0));
    let replies: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replies.len(), 3, "{stdout}");
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(
        replies[1],
        serde_json::json!({ "jsonrpc": "2.0", "id": 2, "result": {} })
    );
    assert_eq!(replies[2]["error"]["code"], -32700);
}
