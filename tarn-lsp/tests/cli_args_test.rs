//! The binary answers `--version` and `--help` without waiting for a
//! client, and serves for any other argument.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_tarn-lsp");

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
            concat!("tarn-lsp ", env!("CARGO_PKG_VERSION"), "\n")
        );
    }
}

#[test]
fn help_explains_how_the_server_is_started() {
    for flag in ["--help", "-h"] {
        let (code, stdout) = run(&[flag], "");
        assert_eq!(code, Some(0));
        assert!(stdout.starts_with("tarn-lsp: "), "{stdout}");
        assert!(
            stdout.contains("Usage: tarn-lsp [--version | --help]"),
            "{stdout}"
        );
    }
}

#[test]
fn other_arguments_still_start_the_server() {
    // VS Code passes `--stdio`.
    let (code, stdout) = run(&["--stdio"], &lsp_session());
    assert_eq!(code, Some(0));
    assert!(stdout.contains("\"capabilities\""), "{stdout}");
}

/// initialize, initialized, shutdown and exit, framed for stdio.
fn lsp_session() -> String {
    [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"capabilities":{}}}"#,
        r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"shutdown"}"#,
        r#"{"jsonrpc":"2.0","method":"exit"}"#,
    ]
    .iter()
    .map(|body| format!("Content-Length: {}\r\n\r\n{body}", body.len()))
    .collect()
}
