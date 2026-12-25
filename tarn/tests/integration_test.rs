use assert_cmd::Command;
use axum::{routing::get, Json, Router};
use axum_server::tls_rustls::RustlsConfig;
use predicates::prelude::*;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command as StdCommand, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;
use tarn::assert::types::{
    AssertionResult, FailureCategory, FileResult, RequestInfo, ResponseInfo, RunResult, StepResult,
    TestResult,
};
use tarn::model::RedactionConfig;
use tempfile::TempDir;

/// Bind a localhost listener on an OS-chosen port without a drop gap.
///
/// Returns the bound listener and its port. A port found free and released
/// before the server binds it can be taken in between by a parallel test or
/// an outbound socket, so in-process servers bind through this instead.
fn bind_ephemeral_listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// Start the demo server on a port the OS picks.
///
/// The server binds port 0 itself and prints the address it bound, so no
/// other process can take the port between choosing and binding it. Returns
/// the child, its stdout (kept open, since the server writes to it) and the
/// port. The socket is listening once the address is printed, so requests
/// sent from then on wait in its backlog until the server accepts them.
fn start_demo_server() -> (Child, BufReader<ChildStdout>, u16) {
    static BUILD_DEMO_SERVER: OnceLock<()> = OnceLock::new();
    BUILD_DEMO_SERVER.get_or_init(|| {
        let status = StdCommand::new("cargo")
            .args(["build", "-q", "-p", "demo-server"])
            .status()
            .expect("Failed to build demo-server");
        assert!(status.success(), "demo-server build failed");
    });

    let demo_bin = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("target")
        .join("debug")
        .join(format!("demo-server{}", std::env::consts::EXE_SUFFIX));

    let mut child = StdCommand::new(&demo_bin)
        .env("PORT", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("Failed to start demo-server");

    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut banner = String::new();
    let read = stdout.read_line(&mut banner);
    let port = banner
        .trim()
        .rsplit(':')
        .next()
        .and_then(|port| port.parse::<u16>().ok());
    match (read, port) {
        (Ok(_), Some(port)) => (child, stdout, port),
        (read, _) => {
            let _ = child.kill();
            let _ = child.wait();
            panic!("demo-server did not report its address: {read:?}, {banner:?}");
        }
    }
}

struct DemoServer {
    child: Child,
    _stdout: BufReader<ChildStdout>,
    port: u16,
}

impl DemoServer {
    fn start() -> Self {
        let (child, stdout, port) = start_demo_server();
        Self {
            child,
            _stdout: stdout,
            port,
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for DemoServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct SelfSignedHttpsServer {
    _cert_dir: TempDir,
    cert_path: PathBuf,
    handle: axum_server::Handle<std::net::SocketAddr>,
    thread: Option<thread::JoinHandle<()>>,
    port: u16,
}

impl SelfSignedHttpsServer {
    fn start() -> Self {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

        let cert_dir = TempDir::new().unwrap();
        let cert_path = cert_dir.path().join("cert.pem");
        let key_path = cert_dir.path().join("key.pem");

        let cert = rcgen::generate_simple_self_signed(vec![
            "localhost".to_string(),
            "127.0.0.1".to_string(),
        ])
        .unwrap();
        fs::write(&cert_path, cert.cert.pem()).unwrap();
        fs::write(&key_path, cert.signing_key.serialize_pem()).unwrap();

        let (listener, port) = bind_ephemeral_listener();
        let handle = axum_server::Handle::new();
        let handle_clone = handle.clone();
        let cert_path_for_thread = cert_path.clone();
        let key_path_for_thread = key_path.clone();

        let thread = thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async move {
                let config = RustlsConfig::from_pem_file(cert_path_for_thread, key_path_for_thread)
                    .await
                    .unwrap();
                let app = Router::new()
                    .route("/health", get(|| async { Json(json!({ "status": "ok" })) }));

                axum_server::from_tcp_rustls(listener, config)
                    .unwrap()
                    .handle(handle_clone)
                    .serve(app.into_make_service())
                    .await
                    .unwrap();
            });
        });

        let client = reqwest::blocking::Client::builder()
            .danger_accept_invalid_certs(true)
            .timeout(Duration::from_millis(200))
            .build()
            .unwrap();
        let health_url = format!("https://127.0.0.1:{}/health", port);
        for _ in 0..50 {
            if let Ok(resp) = client.get(&health_url).send() {
                if resp.status().is_success() {
                    return Self {
                        _cert_dir: cert_dir,
                        cert_path,
                        handle,
                        thread: Some(thread),
                        port,
                    };
                }
            }
            thread::sleep(Duration::from_millis(100));
        }

        panic!("HTTPS test server failed to start on port {}", port);
    }

    fn base_url(&self) -> String {
        format!("https://127.0.0.1:{}", self.port)
    }

    fn cert_path(&self) -> &std::path::Path {
        &self.cert_path
    }
}

impl Drop for SelfSignedHttpsServer {
    fn drop(&mut self) {
        self.handle.graceful_shutdown(Some(Duration::from_secs(1)));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct ProxyServer {
    port: u16,
    requests: Arc<Mutex<Vec<String>>>,
    running: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl ProxyServer {
    fn start() -> Self {
        let (listener, port) = bind_ephemeral_listener();
        listener.set_nonblocking(true).unwrap();

        let requests = Arc::new(Mutex::new(Vec::new()));
        let running = Arc::new(AtomicBool::new(true));
        let requests_for_thread = Arc::clone(&requests);
        let running_for_thread = Arc::clone(&running);

        let thread = thread::spawn(move || {
            while running_for_thread.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut buffer = Vec::new();
                        let mut chunk = [0_u8; 1024];

                        loop {
                            match stream.read(&mut chunk) {
                                Ok(0) => break,
                                Ok(n) => {
                                    buffer.extend_from_slice(&chunk[..n]);
                                    if buffer.windows(4).any(|w| w == b"\r\n\r\n") {
                                        break;
                                    }
                                }
                                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                                    thread::sleep(Duration::from_millis(10));
                                }
                                Err(_) => break,
                            }
                        }

                        requests_for_thread
                            .lock()
                            .unwrap()
                            .push(String::from_utf8_lossy(&buffer).into_owned());

                        let body = r#"{"proxied":true}"#;
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(response.as_bytes());
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            port,
            requests,
            running,
            thread: Some(thread),
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    fn first_request(&self) -> Option<String> {
        self.requests.lock().unwrap().first().cloned()
    }
}

impl Drop for ProxyServer {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn write_test_file(dir: &TempDir, name: &str, content: &str) -> String {
    let path = dir.path().join(name);
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(content.as_bytes()).unwrap();
    path.display().to_string()
}

fn tarn() -> Command {
    Command::cargo_bin("tarn").unwrap()
}

/// Accepts either the legacy human summary (`"N passed"`) or the new
/// llm summary (`"PASS N/M steps"`) — `tarn run` now auto-selects llm
/// when stdout is piped (assert_cmd captures stdout, so every test
/// subcommand runs without a TTY). Tests that care about a specific
/// format still pass `--format human` explicitly.
fn passed_summary_predicate(count: usize) -> predicates::BoxPredicate<str> {
    let human = format!("{} passed", count);
    let llm = format!("PASS {}/", count);
    predicates::BoxPredicate::new(predicate::str::contains(human).or(predicate::str::contains(llm)))
}

/// Companion of [`passed_summary_predicate`] for the `FAILED` summary
/// line. Accepts either the legacy human trailer (`"N failed"`) or the
/// grep-friendly llm line (`"tarn: FAIL ..., N failed"`).
fn failed_summary_predicate(count: usize) -> predicates::BoxPredicate<str> {
    let human = format!("{} failed", count);
    let llm = format!(", {} failed", count);
    predicates::BoxPredicate::new(predicate::str::contains(human).or(predicate::str::contains(llm)))
}

fn write_nested_test_file(root: &std::path::Path, relative: &str, content: &str) -> PathBuf {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut file = std::fs::File::create(&path).unwrap();
    file.write_all(content.as_bytes()).unwrap();
    path
}

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
}

fn read_golden(name: &str) -> String {
    fs::read_to_string(golden_dir().join(name))
        .unwrap()
        .trim_end_matches('\n')
        .to_string()
}

fn golden_run_result() -> RunResult {
    let request_headers = HashMap::from([
        (
            "Authorization".to_string(),
            "Bearer env-secret-123".to_string(),
        ),
        ("X-Session".to_string(), "capture-secret-456".to_string()),
    ]);
    let response_headers = HashMap::from([
        (
            "Set-Cookie".to_string(),
            "session=capture-secret-456; HttpOnly".to_string(),
        ),
        ("Content-Type".to_string(), "application/json".to_string()),
    ]);

    RunResult {
        duration_ms: 321,
        file_results: vec![FileResult {
            file: "tests/report-golden.tarn.yaml".into(),
            name: "Reporter Golden".into(),
            passed: false,
            duration_ms: 321,
            redaction: RedactionConfig {
                headers: vec!["authorization".into(), "set-cookie".into()],
                replacement: "[hidden]".into(),
                env_vars: vec!["api_token".into()],
                captures: vec!["session_id".into()],
            },
            redacted_values: vec!["env-secret-123".into(), "capture-secret-456".into()],
            setup_results: vec![StepResult {
                name: "Authenticate".into(),
                description: None,
                debug: false,
                passed: true,
                duration_ms: 12,
                assertion_results: vec![AssertionResult::pass("status", "200", "200")],
                request_info: None,
                response_info: None,
                error_category: None,
                response_status: None,
                response_summary: None,
                captures_set: vec![],
                location: None,
                response_shape_mismatch: None,
                ..Default::default()
            }],
            test_results: vec![TestResult {
                name: "smoke".into(),
                description: Some("Primary flow".into()),
                passed: false,
                duration_ms: 290,
                step_results: vec![
                    StepResult {
                        name: "Create item".into(),
                        description: None,
                        debug: false,
                        passed: true,
                        duration_ms: 34,
                        assertion_results: vec![
                            AssertionResult::pass("status", "201", "201"),
                            AssertionResult::pass("body $.id", "\"it_123\"", "\"it_123\""),
                        ],
                        request_info: None,
                        response_info: None,
                        error_category: None,
                        response_status: None,
                        response_summary: None,
                        captures_set: vec![],
                        location: None,
                        response_shape_mismatch: None,
                        ..Default::default()
                    },
                    StepResult {
                        name: "Fetch item".into(),
                        description: None,
                        debug: false,
                        passed: false,
                        duration_ms: 56,
                        assertion_results: vec![
                            AssertionResult::pass("status", "200", "200"),
                            AssertionResult::fail_with_diff(
                                "body $",
                                "{\"id\":\"it_123\",\"token\":\"capture-secret-456\"}",
                                "{\"id\":\"it_123\",\"token\":\"wrong-token\"}",
                                "body mismatch: expected env-secret-123 to match capture-secret-456",
                                "--- expected\n+++ actual\n-  \"token\": \"capture-secret-456\"\n+  \"token\": \"wrong-token\"\n",
                            ),
                        ],
                        request_info: Some(RequestInfo {
                            method: "GET".into(),
                            url: "https://api.example.test/items/it_123?token=env-secret-123"
                                .into(),
                            headers: request_headers,
                            body: Some(json!({
                                "trace": "capture-secret-456"
                            })),
                            multipart: None,
                            body_file: None,
                        }),
                        response_info: Some(ResponseInfo {
                            status: 200,
                            headers: response_headers,
                            body: Some(json!({
                                "id": "it_123",
                                "token": "wrong-token",
                                "debug": "env-secret-123"
                            })),
                        }),
                        error_category: Some(FailureCategory::AssertionFailed),
                        response_status: None,
                        response_summary: None,
                        captures_set: vec![],
                        location: None,
                        response_shape_mismatch: None,
                        ..Default::default()
                    },
                ],
                captures: HashMap::new(),
                teardown_results: vec![],
                case_of: None,
            }],
            teardown_results: vec![StepResult {
                name: "Cleanup".into(),
                description: None,
                debug: false,
                passed: true,
                duration_ms: 8,
                assertion_results: vec![],
                request_info: None,
                response_info: None,
                error_category: None,
                response_status: None,
                response_summary: None,
                captures_set: vec![],
                location: None,
                response_shape_mismatch: None,
                ..Default::default()
            }],
        }],
    }
}

fn normalize_json_report(output: &str) -> String {
    let mut value: serde_json::Value = serde_json::from_str(output).unwrap();
    value["timestamp"] = json!("<timestamp>");
    serde_json::to_string_pretty(&value).unwrap()
}

fn normalize_html_report(output: &str) -> String {
    let prefix = "const DATA = ";
    let start = output.find(prefix).unwrap() + prefix.len();
    let end = start + output[start..].find(";\n</script>").unwrap();
    let normalized_json = normalize_json_report(&output[start..end]);
    format!("{}{}{}", &output[..start], normalized_json, &output[end..])
}

fn normalize_text_report(output: &str) -> String {
    output.trim_end_matches('\n').to_string()
}

// ============================================================
// Tests
// ============================================================

#[test]
fn health_check_passes() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "health.tarn.yaml",
        &format!(
            r#"
name: Health check
steps:
  - name: GET /health
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 200
      body:
        "$.status": "ok"
"#,
            server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .success()
        .stdout(passed_summary_predicate(1));
}

#[test]
fn failing_assertion_exits_with_1() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "fail.tarn.yaml",
        &format!(
            r#"
name: Should fail
steps:
  - name: Wrong status
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 404
"#,
            server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .code(1)
        .stdout(failed_summary_predicate(1));
}

#[test]
fn json_output_is_valid() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "json.tarn.yaml",
        &format!(
            r#"
name: JSON output test
steps:
  - name: health
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 200
"#,
            server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file, "--format", "json"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["summary"]["status"], "PASSED");
    assert_eq!(json["summary"]["steps"]["total"], 1);
}

#[test]
fn json_output_reports_runtime_failures() {
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "runtime-json.tarn.yaml",
        r#"
name: Runtime JSON output test
steps:
  - name: connect failure
    request:
      method: GET
      url: "http://127.0.0.1:1/not-running"
    assert:
      status: 200
"#,
    );

    let output = tarn()
        .args(["run", &test_file, "--format", "json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let step = &json["files"][0]["tests"][0]["steps"][0];
    assert_eq!(step["failure_category"], "connection_error");
    assert_eq!(step["request"]["url"], "http://127.0.0.1:1/not-running");
    assert!(step.get("response").is_none());
}

#[test]
fn tarn_faker_seed_makes_interpolation_byte_identical_across_processes() {
    // Two invocations of the tarn binary with the same TARN_FAKER_SEED
    // should produce the exact same interpolated URLs. The test
    // deliberately uses a dead-letter host so the step fails fast —
    // the JSON report then exposes `request.url` for the failed step,
    // which is where we read the interpolated faker value back out.
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "faker-seed.tarn.yaml",
        r#"
name: Faker seed determinism
steps:
  - name: faker interpolated URL
    request:
      method: GET
      url: "http://127.0.0.1:1/{{ $email }}/{{ $uuid_v4 }}/{{ $random_int(1, 1000000) }}/{{ $slug }}/{{ $choice(red, green, blue) }}"
    assert:
      status: 200
"#,
    );

    let capture_url = |seed: &str| -> String {
        let output = tarn()
            .args(["run", &test_file, "--format", "json"])
            .env("TARN_FAKER_SEED", seed)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(3));
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        json["files"][0]["tests"][0]["steps"][0]["request"]["url"]
            .as_str()
            .expect("failed step should carry request.url")
            .to_owned()
    };

    let run_a = capture_url("42");
    let run_b = capture_url("42");
    assert_eq!(
        run_a, run_b,
        "same seed must produce byte-identical interpolated URLs"
    );

    let run_c = capture_url("999");
    assert_ne!(
        run_a, run_c,
        "different seeds should normally produce different URLs"
    );
}

#[test]
fn capture_and_chaining_works() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "chain.tarn.yaml",
        &format!(
            r#"
name: Capture chain
defaults:
  headers:
    Content-Type: "application/json"
steps:
  - name: Login
    request:
      method: POST
      url: "{base}/auth/login"
      body:
        email: "admin@example.com"
        password: "password123"
    capture:
      token: "$.token"
    assert:
      status: 200

  - name: Create user
    request:
      method: POST
      url: "{base}/users"
      headers:
        Authorization: "Bearer {{{{ capture.token }}}}"
      body:
        name: "Test User"
        email: "test_{{{{ $random_hex(6) }}}}@example.com"
        role: "viewer"
    capture:
      user_id: "$.id"
    assert:
      status: 201

  - name: Get user
    request:
      method: GET
      url: "{base}/users/{{{{ capture.user_id }}}}"
      headers:
        Authorization: "Bearer {{{{ capture.token }}}}"
    assert:
      status: 200
      body:
        "$.name": "Test User"
"#,
            base = server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .success()
        .stdout(passed_summary_predicate(3));
}

#[test]
fn status_capture_can_be_reused_in_following_steps() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "status-capture.tarn.yaml",
        &format!(
            r#"
name: Status capture
steps:
  - name: Capture health status
    request:
      method: GET
      url: "{base}/health"
    capture:
      status_code:
        status: true
    assert:
      status: 200

  - name: Reuse status in URL
    request:
      method: GET
      url: "{base}/slow?ms={{{{ capture.status_code }}}}"
    assert:
      status: 200
      body:
        "$.slept_ms": 200
"#,
            base = server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .success()
        .stdout(passed_summary_predicate(2));
}

#[test]
fn cookie_and_body_regex_captures_can_be_reused() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "cookie-body-capture.tarn.yaml",
        &format!(
            r#"
name: Cookie and body captures
steps:
  - name: Capture cookies from response
    request:
      method: GET
      url: "{base}/cookies/set"
    capture:
      session_cookie:
        cookie: "session"
      area_cookie:
        header: "set-cookie"
        regex: "area=([^;]+)"
    assert:
      status: 200

  - name: Capture from full text body
    request:
      method: GET
      url: "{base}/plain-text"
    capture:
      body_word:
        body: true
        regex: "plain (text)"
    assert:
      status: 200

  - name: Reuse captured values
    request:
      method: POST
      url: "{base}/form-echo"
      form:
        session: "{{{{ capture.session_cookie }}}}"
        area: "{{{{ capture.area_cookie }}}}"
        word: "{{{{ capture.body_word }}}}"
    assert:
      status: 200
      body:
        "$.fields.session": "abc123"
        "$.fields.area": "dashboard"
        "$.fields.word": "text"
"#,
            base = server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .success()
        .stdout(passed_summary_predicate(3));
}

#[test]
fn capture_transforms_can_be_used_in_interpolation() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "capture-transforms.tarn.yaml",
        &format!(
            r#"
name: Capture transforms
defaults:
  headers:
    Content-Type: "application/json"
steps:
  - name: Login
    request:
      method: POST
      url: "{base}/auth/login"
      body:
        email: "admin@example.com"
        password: "password123"
    capture:
      token: "$.token"
    assert:
      status: 200

  - name: Create tagged user
    request:
      method: POST
      url: "{base}/users"
      headers:
        Authorization: "Bearer {{{{ capture.token }}}}"
      body:
        name: "Transform User"
        email: "transform_{{{{ $random_hex(6) }}}}@example.com"
        role: "viewer"
        tags: ["alpha", "beta", "gamma"]
    capture:
      tags: "$.tags"
    assert:
      status: 201

  - name: Reuse transformed captures
    request:
      method: POST
      url: "{base}/form-echo"
      form:
        first_tag: "{{{{ capture.tags | first }}}}"
        last_tag: "{{{{ capture.tags | last }}}}"
        tag_count: "{{{{ capture.tags | count }}}}"
        joined_tags: "{{{{ capture.tags | join('|') }}}}"
    assert:
      status: 200
      body:
        "$.fields.first_tag": "alpha"
        "$.fields.last_tag": "gamma"
        "$.fields.tag_count": "3"
        "$.fields.joined_tags": "alpha|beta|gamma"
"#,
            base = server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .success()
        .stdout(passed_summary_predicate(3));
}

#[test]
fn additional_capture_transforms_can_be_chained_in_interpolation() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "capture-transforms-2.tarn.yaml",
        &format!(
            r#"
name: Additional capture transforms
steps:
  - name: Capture plain text body
    request:
      method: GET
      url: "{base}/plain-text"
    capture:
      body_text:
        body: true
    assert:
      status: 200

  - name: Capture numeric text
    request:
      method: GET
      url: "{base}/slow?ms=204"
    capture:
      delay_text:
        jsonpath: "$.slept_ms"
        regex: "(\\d+)"
      status_text:
        status: true
        regex: "(\\d+)"
    assert:
      status: 200

  - name: Reuse additional transforms
    request:
      method: POST
      url: "{base}/form-echo"
      form:
        first_word: "{{{{ capture.body_text | split(' ') | first }}}}"
        word_count: "{{{{ capture.body_text | split(' ') | count }}}}"
        normalized: "{{{{ capture.body_text | replace(' response', '') }}}}"
        delay_ms: "{{{{ capture.delay_text | to_int | to_string }}}}"
        status_code: "{{{{ capture.status_text | to_int | to_string }}}}"
    assert:
      status: 200
      body:
        "$.fields.first_word": "plain"
        "$.fields.word_count": "3"
        "$.fields.normalized": "plain text"
        "$.fields.delay_ms": "204"
        "$.fields.status_code": "200"
"#,
            base = server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .success()
        .stdout(passed_summary_predicate(3));
}

#[test]
fn validate_command_checks_yaml() {
    let dir = TempDir::new().unwrap();

    let good_file = write_test_file(
        &dir,
        "good.tarn.yaml",
        r#"
name: Valid
steps:
  - name: test
    request:
      method: GET
      url: "http://localhost:3000"
"#,
    );

    tarn().args(["validate", &good_file]).assert().success();

    let bad_file = write_test_file(&dir, "bad.tarn.yaml", "not valid yaml: [");

    tarn().args(["validate", &bad_file]).assert().code(2);
}

#[test]
fn dry_run_does_not_send_requests() {
    // No server running — dry run should not fail
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "dryrun.tarn.yaml",
        r#"
name: Dry run
steps:
  - name: This would fail without dry-run
    request:
      method: GET
      url: "http://127.0.0.1:1/this-port-is-not-open"
    assert:
      status: 200
"#,
    );

    tarn()
        .args(["run", &test_file, "--dry-run"])
        .assert()
        .success();
}

#[test]
fn tag_filter_skips_unmatched_tests() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "tags.tarn.yaml",
        &format!(
            r#"
name: Tag test
tests:
  smoke_test:
    tags: [smoke]
    steps:
      - name: Smoke
        request:
          method: GET
          url: "{}/health"
        assert:
          status: 200
  slow_test:
    tags: [slow]
    steps:
      - name: Slow
        request:
          method: GET
          url: "{}/health"
        assert:
          status: 200
"#,
            server.base_url(),
            server.base_url()
        ),
    );

    // Run only smoke tests
    let output = tarn()
        .args(["run", &test_file, "--tag", "smoke", "--format", "json"])
        .output()
        .unwrap();

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    // Only 1 test should run (smoke), not 2
    assert_eq!(json["summary"]["steps"]["total"], 1);
}

// NAZ-465 regression: when --tag matches no test groups in a full-format
// file, the file's setup must NOT execute. Previously the file-level skip
// only fired for simple-format files, so setup steps ran for every
// discovered file even when every test group was filtered out.
#[test]
fn tag_filter_skips_setup_when_no_groups_match() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "tag-skip-setup.tarn.yaml",
        &format!(
            r#"
name: Tag-skip setup test
setup:
  - name: setup_should_not_run
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 200
tests:
  smoke_test:
    tags: [smoke]
    steps:
      - name: smoke_step
        request:
          method: GET
          url: "{}/health"
        assert:
          status: 200
"#,
            server.base_url(),
            server.base_url()
        ),
    );

    // A filter that selects nothing is an error by default (B3)...
    let output = tarn()
        .args(["run", &test_file, "--tag", "missing", "--format", "json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no tests matched --tag missing"),
        "{stderr}"
    );
    assert!(output.stdout.is_empty(), "nothing may run");

    // ...and with --pass-with-no-tests the file is neither run (no
    // setup) nor reported as a passed file.
    let output = tarn()
        .args([
            "run",
            &test_file,
            "--tag",
            "missing",
            "--pass-with-no-tests",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["summary"]["steps"]["total"], 0);
    assert_eq!(json["files"].as_array().expect("files array").len(), 0);
}

#[test]
fn filtered_out_files_are_not_run_or_reported() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let base = server.base_url();
    write_test_file(
        &dir,
        "a-smoke.tarn.yaml",
        &format!(
            "name: smoke\ntags: [smoke]\nsteps:\n  - name: ok\n    request: {{ method: GET, url: \"{base}/health\" }}\n"
        ),
    );
    write_test_file(
        &dir,
        "b-slow.tarn.yaml",
        &format!(
            "name: slow\ntags: [slow]\nsetup:\n  - name: must not run\n    request: {{ method: GET, url: \"{base}/health\" }}\nsteps:\n  - name: s\n    request: {{ method: GET, url: \"{base}/health\" }}\n"
        ),
    );
    let output = tarn()
        .args([
            "run",
            dir.path().to_str().unwrap(),
            "--tag",
            "smoke",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let files = json["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{json}");
    assert_eq!(files[0]["name"], "smoke");
    assert_eq!(json["summary"]["files"], 1);
    assert_eq!(json["summary"]["steps"]["total"], 1);
}

#[test]
fn junit_output_is_valid_xml() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "junit.tarn.yaml",
        &format!(
            r#"
name: JUnit test
steps:
  - name: health
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 200
"#,
            server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file, "--format", "junit"])
        .assert()
        .success()
        .stdout(predicate::str::starts_with("<?xml version=\"1.0\""));
}

#[test]
fn tap_output_format() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "tap.tarn.yaml",
        &format!(
            r#"
name: TAP test
steps:
  - name: health
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 200
"#,
            server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file, "--format", "tap"])
        .assert()
        .success()
        .stdout(predicate::str::starts_with("TAP version 13"));
}

#[test]
fn unauthorized_without_token() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "unauth.tarn.yaml",
        &format!(
            r#"
name: Auth test
steps:
  - name: No token
    request:
      method: GET
      url: "{}/users"
    assert:
      status: 401
      body:
        "$.error": "unauthorized"
"#,
            server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .success()
        .stdout(passed_summary_predicate(1));
}

#[test]
fn setup_and_teardown_lifecycle() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "lifecycle.tarn.yaml",
        &format!(
            r#"
name: Lifecycle test
defaults:
  headers:
    Content-Type: "application/json"
setup:
  - name: Login
    request:
      method: POST
      url: "{base}/auth/login"
      body:
        email: "admin@example.com"
        password: "password123"
    capture:
      token: "$.token"
    assert:
      status: 200
teardown:
  - name: Cleanup
    request:
      method: POST
      url: "{base}/test/cleanup"
tests:
  create_user:
    steps:
      - name: Create
        request:
          method: POST
          url: "{base}/users"
          headers:
            Authorization: "Bearer {{{{ capture.token }}}}"
          body:
            name: "Test"
            email: "t@t.com"
        assert:
          status: 201
"#,
            base = server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file, "--format", "human"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Setup"))
        .stdout(predicate::str::contains("Teardown"));
}

#[test]
fn missing_file_exits_with_error() {
    tarn()
        .args(["run", "/nonexistent/file.tarn.yaml"])
        .assert()
        .code(2);
}

#[test]
fn completions_generates_output() {
    tarn()
        .args(["completions", "bash"])
        .assert()
        .success()
        .stdout(predicate::str::contains("tarn"));
}

#[test]
fn plain_text_response_asserts_on_root_value() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "plain-text.tarn.yaml",
        &format!(
            r#"
name: Plain text
steps:
  - name: Plain text root body
    request:
      method: GET
      url: "{}/plain-text"
    assert:
      status: 200
      body:
        "$": "plain text response"
"#,
            server.base_url()
        ),
    );

    tarn().args(["run", &test_file]).assert().success();
}

#[test]
fn empty_response_can_assert_null_body() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "empty.tarn.yaml",
        &format!(
            r#"
name: Empty response
steps:
  - name: Empty body
    request:
      method: GET
      url: "{}/empty"
    assert:
      status: 204
      body:
        "$": null
"#,
            server.base_url()
        ),
    );

    tarn().args(["run", &test_file]).assert().success();
}

#[test]
fn form_requests_are_sent_as_urlencoded_payloads() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "form.tarn.yaml",
        &format!(
            r#"
name: Form request
steps:
  - name: Submit form
    request:
      method: POST
      url: "{}/form-echo"
      form:
        email: "user@example.com"
        redirect: "/dashboard home"
    assert:
      status: 200
      body:
        "$.fields.email": "user@example.com"
        "$.fields.redirect": "/dashboard home"
        "$.content_type": {{ contains: "application/x-www-form-urlencoded" }}
"#,
            server.base_url()
        ),
    );

    tarn().args(["run", &test_file]).assert().success();
}

#[test]
fn redirects_are_followed_automatically() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "redirect.tarn.yaml",
        &format!(
            r#"
name: Redirect
steps:
  - name: Follow redirect
    request:
      method: GET
      url: "{}/redirect-health"
    assert:
      status: 200
      body:
        "$.status": "ok"
"#,
            server.base_url()
        ),
    );

    tarn().args(["run", &test_file]).assert().success();
}

#[test]
fn final_url_capture_tracks_redirect_target() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "redirect-final-url.tarn.yaml",
        &format!(
            r#"
name: Redirect final url
steps:
  - name: Follow redirect and capture final url
    request:
      method: GET
      url: "{}/redirect-health"
    capture:
      final_url:
        url: true
    assert:
      status: 200

  - name: Reuse final url directly
    request:
      method: GET
      url: "{{{{ capture.final_url }}}}"
    assert:
      status: 200
      body:
        "$.status": "ok"
"#,
            server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .success()
        .stdout(passed_summary_predicate(2));
}

#[test]
fn redirects_can_be_disabled_per_step() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "redirect-disabled.tarn.yaml",
        &format!(
            r#"
name: Redirect disabled
steps:
  - name: Do not follow redirect
    follow_redirects: false
    request:
      method: GET
      url: "{}/redirect-health"
    assert:
      status: 307
"#,
            server.base_url()
        ),
    );

    tarn().args(["run", &test_file]).assert().success();
}

#[test]
fn redirects_respect_max_redirs_limit() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "redirect-max-redirs.tarn.yaml",
        &format!(
            r#"
name: Redirect max redirs
steps:
  - name: Redirect chain stops early
    max_redirs: 1
    request:
      method: GET
      url: "{}/redirect-chain?hops=2"
    assert:
      status: 200
"#,
            server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file, "--format", "json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let step = &json["files"][0]["tests"][0]["steps"][0];
    assert_eq!(step["failure_category"], "connection_error");
    assert_eq!(
        step["request"]["url"],
        format!("{}/redirect-chain?hops=2", server.base_url())
    );
    assert!(step["assertions"]["failures"][0]["message"]
        .as_str()
        .unwrap()
        .contains("Too many redirects"));
}

#[test]
fn redirect_assertions_check_final_url_and_count() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "redirect-assertions.tarn.yaml",
        &format!(
            r#"
name: Redirect assertions
steps:
  - name: Follow redirect chain
    request:
      method: GET
      url: "{}/redirect-chain?hops=2"
    assert:
      status: 200
      redirect:
        url: "{}/health"
        count: 3
"#,
            server.base_url(),
            server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .success()
        .stdout(passed_summary_predicate(1));
}

#[test]
fn cookies_are_persisted_and_path_scoped() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "cookies-path-scoped.tarn.yaml",
        &format!(
            r#"
name: Cookies path scoping
steps:
  - name: Issue cookies
    request:
      method: GET
      url: "{}/cookies/set"
    assert:
      status: 200
      body:
        "$.issued": true

  - name: Root path only sees root cookie
    request:
      method: GET
      url: "{}/cookies/check"
    assert:
      status: 200
      body:
        "$.session": "abc123"
        "$.area": null

  - name: Nested path sees both cookies
    request:
      method: GET
      url: "{}/cookies/area/check"
    assert:
      status: 200
      body:
        "$.session": "abc123"
        "$.area": "dashboard"
"#,
            server.base_url(),
            server.base_url(),
            server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .success()
        .stdout(passed_summary_predicate(3));
}

#[test]
fn cookies_can_be_disabled_per_step() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "cookies-disabled-step.tarn.yaml",
        &format!(
            r#"
name: Cookies disabled per step
steps:
  - name: Issue cookies
    request:
      method: GET
      url: "{}/cookies/set"
    assert:
      status: 200

  - name: Explicitly skip cookies
    cookies: false
    request:
      method: GET
      url: "{}/cookies/check"
    assert:
      status: 200
      body:
        "$.session": null
        "$.area": null
"#,
            server.base_url(),
            server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .success()
        .stdout(passed_summary_predicate(2));
}

/// Build a named-test file that (1) sets a session cookie in test A and
/// (2) asserts in test B that the session cookie is *absent*. The
/// assertion only holds when the default cookie jar is reset between
/// named tests.
fn per_test_cookies_fixture(base_url: &str, mode_line: &str) -> String {
    format!(
        r#"
name: Per-test cookie isolation
{mode_line}
tests:
  login:
    steps:
      - name: Issue session cookie
        request:
          method: GET
          url: "{base}/cookies/set"
        assert:
          status: 200
          body:
            "$.issued": true
      - name: Same test still sees the cookie
        request:
          method: GET
          url: "{base}/cookies/check"
        assert:
          status: 200
          body:
            "$.session": "abc123"
  isolated:
    steps:
      - name: Second test must not see the login session
        request:
          method: GET
          url: "{base}/cookies/check"
        assert:
          status: 200
          body:
            "$.session": null
            "$.area": null
"#,
        base = base_url,
        mode_line = mode_line,
    )
}

#[test]
fn cookies_leak_between_named_tests_by_default() {
    // Baseline: without per-test mode the session cookie from `login`
    // leaks into `isolated` and the isolation assertion fails. This
    // proves the new mode is doing real work.
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "cookies-default-leaks.tarn.yaml",
        &per_test_cookies_fixture(&server.base_url(), ""),
    );

    tarn().args(["run", &test_file]).assert().failure().stdout(
        passed_summary_predicate(1)
            .or(predicate::str::contains("failed"))
            .or(predicate::str::contains("FAIL ")),
    );
}

#[test]
fn cookies_per_test_mode_isolates_named_tests() {
    // `cookies: per-test` in the file clears the default jar between
    // named tests, so the session set in `login` never reaches
    // `isolated`. Both tests pass.
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "cookies-per-test.tarn.yaml",
        &per_test_cookies_fixture(&server.base_url(), "cookies: \"per-test\""),
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .success()
        .stdout(passed_summary_predicate(3));
}

#[test]
fn cookie_jar_per_test_cli_flag_overrides_file_default() {
    // The `--cookie-jar-per-test` CLI flag must override a file that
    // does not declare per-test mode.
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "cookies-cli-per-test.tarn.yaml",
        &per_test_cookies_fixture(&server.base_url(), ""),
    );

    tarn()
        .args(["run", &test_file, "--cookie-jar-per-test"])
        .assert()
        .success()
        .stdout(passed_summary_predicate(3));
}

#[test]
fn cookies_off_wins_over_cookie_jar_per_test_cli_flag() {
    // `cookies: "off"` is a hard disable and must not be silently
    // re-enabled by --cookie-jar-per-test. With cookies off, the
    // session is never captured, so the isolated test naturally sees
    // no session cookie — the whole file passes.
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "cookies-off-vs-cli.tarn.yaml",
        &format!(
            r#"
name: Cookies off wins
cookies: "off"
tests:
  login:
    steps:
      - name: Issue session cookie
        request:
          method: GET
          url: "{}/cookies/set"
        assert:
          status: 200
      - name: Cookies are off so nothing is seen
        request:
          method: GET
          url: "{}/cookies/check"
        assert:
          status: 200
          body:
            "$.session": null
  isolated:
    steps:
      - name: Second test also sees nothing
        request:
          method: GET
          url: "{}/cookies/check"
        assert:
          status: 200
          body:
            "$.session": null
"#,
            server.base_url(),
            server.base_url(),
            server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file, "--cookie-jar-per-test"])
        .assert()
        .success()
        .stdout(passed_summary_predicate(3));
}

#[test]
fn cookies_per_test_rejects_invalid_mode() {
    // An unknown cookies mode must be a parse-time validation error, not
    // a silent fallback to auto. Guards future additions to the enum.
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "cookies-invalid.tarn.yaml",
        r#"
name: Bad cookies value
cookies: "sometimes"
steps:
  - name: noop
    request:
      method: GET
      url: "http://127.0.0.1:1/"
"#,
    );

    tarn()
        .args(["run", &test_file])
        .assert()
        .failure()
        .stderr(predicate::str::contains("per-test"));
}

#[test]
fn timeout_failures_are_reported_in_json() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "timeout-json.tarn.yaml",
        &format!(
            r#"
name: Timeout report
steps:
  - name: Slow endpoint
    timeout: 50
    request:
      method: GET
      url: "{}/slow?ms=200"
    assert:
      status: 200
"#,
            server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file, "--format", "json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let step = &json["files"][0]["tests"][0]["steps"][0];
    assert_eq!(step["failure_category"], "timeout");
    assert_eq!(
        step["request"]["url"],
        format!("{}/slow?ms=200", server.base_url())
    );
    assert!(step["assertions"]["failures"][0]["message"]
        .as_str()
        .unwrap()
        .to_ascii_lowercase()
        .contains("timed out"));
}

#[test]
fn unicode_json_bodies_are_assertable() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "unicode.tarn.yaml",
        &format!(
            r#"
name: Unicode
steps:
  - name: Unicode body
    request:
      method: GET
      url: "{}/unicode"
    assert:
      status: 200
      body:
        "$.message": "Привіт, Tarn 👋"
        "$.emoji": "🌍"
"#,
            server.base_url()
        ),
    );

    tarn().args(["run", &test_file]).assert().success();
}

#[test]
fn large_json_responses_can_be_asserted() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "large.tarn.yaml",
        &format!(
            r#"
name: Large body
steps:
  - name: Large response
    request:
      method: GET
      url: "{}/large"
    assert:
      status: 200
      body:
        "$.size": 1048576
        "$.blob": {{ type: string, length: 1048576 }}
"#,
            server.base_url()
        ),
    );

    tarn().args(["run", &test_file]).assert().success();
}

#[test]
fn invalid_ssl_certificate_returns_actionable_error() {
    let server = SelfSignedHttpsServer::start();
    let client = tarn::http::HttpClient::new(&tarn::model::HttpTransportConfig::default()).unwrap();
    let error = tarn::http::execute_request(
        &client,
        "GET",
        &format!("{}/health", server.base_url()),
        &HashMap::new(),
        None,
        tarn::http::RequestTransportOptions {
            timeout_ms: Some(1000),
            ..tarn::http::RequestTransportOptions::default()
        },
    )
    .unwrap_err();

    let message = error.to_string().to_ascii_lowercase();
    assert!(
        message.contains("certificate")
            || message.contains("tls")
            || message.contains("ssl")
            || message.contains("unknown issuer"),
        "expected TLS-related message, got: {}",
        message
    );
}

#[test]
fn insecure_flag_allows_self_signed_https() {
    let server = SelfSignedHttpsServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "insecure.tarn.yaml",
        &format!(
            r#"
name: Insecure TLS
steps:
  - name: Self-signed health
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 200
      body:
        "$.status": "ok"
"#,
            server.base_url()
        ),
    );

    tarn()
        .args(["run", &test_file, "--insecure"])
        .assert()
        .success();
}

#[test]
fn cacert_allows_trusting_self_signed_https() {
    let server = SelfSignedHttpsServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "cacert.tarn.yaml",
        &format!(
            r#"
name: Custom CA
steps:
  - name: Trusted self-signed health
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 200
      body:
        "$.status": "ok"
"#,
            server.base_url()
        ),
    );

    tarn()
        .args([
            "run",
            &test_file,
            "--cacert",
            server.cert_path().to_str().unwrap(),
        ])
        .assert()
        .success();
}

// NAZ-466 regression: `insecure: true` in `tarn.config.yaml` was being
// read into the project config but the per-file `RunOptions.http` was
// rebuilt from a stale base, so the flag never reached the reqwest
// `ClientBuilder` and TLS verification still aborted self-signed
// requests.
#[test]
fn insecure_in_project_config_allows_self_signed_https() {
    let server = SelfSignedHttpsServer::start();
    let dir = TempDir::new().unwrap();

    write_test_file(
        &dir,
        "tarn.config.yaml",
        "test_dir: \".\"\ninsecure: true\n",
    );

    let test_file = write_test_file(
        &dir,
        "insecure-config.tarn.yaml",
        &format!(
            r#"
name: Insecure TLS via config
steps:
  - name: Self-signed health
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 200
"#,
            server.base_url()
        ),
    );

    tarn()
        .current_dir(dir.path())
        .args(["run", &test_file])
        .assert()
        .success();
}

// NAZ-466 regression: `insecure: true` from `tarn.config.yaml` must
// also reach setup/test/teardown steps in full-format files. The
// run-files path rebuilds `RunOptions.http` per file and previously
// dropped project TLS settings on full-format inputs.
#[test]
fn insecure_in_project_config_full_format_with_setup() {
    let server = SelfSignedHttpsServer::start();
    let dir = TempDir::new().unwrap();

    write_test_file(
        &dir,
        "tarn.config.yaml",
        "test_dir: \".\"\ninsecure: true\n",
    );

    let test_file = write_test_file(
        &dir,
        "insecure-full.tarn.yaml",
        &format!(
            r#"
name: Insecure full-format
setup:
  - name: setup_health
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 200
tests:
  smoke:
    steps:
      - name: smoke_health
        request:
          method: GET
          url: "{}/health"
        assert:
          status: 200
"#,
            server.base_url(),
            server.base_url()
        ),
    );

    tarn()
        .current_dir(dir.path())
        .args(["run", &test_file])
        .assert()
        .success();
}

// NAZ-466 regression: parallel execution must also pick up project
// TLS settings. The parallel executor rebuilds `RunOptions.http` per
// file just like the sequential path; if it accidentally drops the
// project config, every parallel run against an HTTPS server with a
// self-signed cert fails.
#[test]
fn insecure_in_project_config_parallel_mode() {
    let server = SelfSignedHttpsServer::start();
    let dir = TempDir::new().unwrap();

    write_test_file(
        &dir,
        "tarn.config.yaml",
        "test_dir: \".\"\ninsecure: true\n",
    );

    let test_file = write_test_file(
        &dir,
        "insecure-parallel.tarn.yaml",
        &format!(
            r#"
name: Insecure parallel
steps:
  - name: Self-signed health
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 200
"#,
            server.base_url()
        ),
    );

    tarn()
        .current_dir(dir.path())
        .args(["run", &test_file, "--parallel", "--no-parallel-warning"])
        .assert()
        .success();
}

// NAZ-466 regression: project config in a subdirectory of CWD must
// still be discovered. The user runs `tarn run tests/foo.tarn.yaml`
// from the project root; `tarn.config.yaml` sits next to `tests/`.
#[test]
fn insecure_in_project_config_with_nested_test_file() {
    let server = SelfSignedHttpsServer::start();
    let dir = TempDir::new().unwrap();

    write_test_file(
        &dir,
        "tarn.config.yaml",
        "test_dir: \"tests\"\ninsecure: true\n",
    );

    std::fs::create_dir(dir.path().join("tests")).unwrap();
    let test_file_path = dir.path().join("tests").join("nested.tarn.yaml");
    std::fs::write(
        &test_file_path,
        format!(
            r#"
name: Nested insecure
steps:
  - name: Self-signed health
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 200
"#,
            server.base_url()
        ),
    )
    .unwrap();

    tarn()
        .current_dir(dir.path())
        .args(["run", "tests/nested.tarn.yaml"])
        .assert()
        .success();
}

// NAZ-466 regression: `cacert: <path>` in `tarn.config.yaml` was loaded
// into the project config but never reached the reqwest client.
#[test]
fn cacert_in_project_config_allows_self_signed_https() {
    let server = SelfSignedHttpsServer::start();
    let dir = TempDir::new().unwrap();

    write_test_file(
        &dir,
        "tarn.config.yaml",
        &format!(
            "test_dir: \".\"\ncacert: '{}'\n",
            server.cert_path().display()
        ),
    );

    let test_file = write_test_file(
        &dir,
        "cacert-config.tarn.yaml",
        &format!(
            r#"
name: Custom CA via config
steps:
  - name: Trusted self-signed health
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 200
"#,
            server.base_url()
        ),
    );

    tarn()
        .current_dir(dir.path())
        .args(["run", &test_file])
        .assert()
        .success();
}

#[test]
fn run_uses_explicit_proxy() {
    let proxy = ProxyServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "proxy.tarn.yaml",
        r#"
name: Proxy test
steps:
  - name: Through proxy
    request:
      method: GET
      url: "http://example.invalid/proxy-check"
    assert:
      status: 200
      body:
        "$.proxied": true
"#,
    );

    tarn()
        .args(["run", &test_file, "--proxy", &proxy.base_url()])
        .assert()
        .success();

    assert_eq!(proxy.request_count(), 1);
    let request = proxy.first_request().unwrap();
    assert!(request.contains("GET http://example.invalid/proxy-check HTTP/1.1"));
}

#[test]
fn run_supports_custom_http_methods() {
    let proxy = ProxyServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "custom-method.tarn.yaml",
        r#"
name: Custom method
steps:
  - name: Purge through proxy
    request:
      method: PURGE
      url: "http://example.invalid/cache"
    assert:
      status: 200
      body:
        "$.proxied": true
"#,
    );

    tarn()
        .args(["run", &test_file, "--proxy", &proxy.base_url()])
        .assert()
        .success();

    assert_eq!(proxy.request_count(), 1);
    let request = proxy.first_request().unwrap();
    assert!(request.contains("PURGE http://example.invalid/cache HTTP/1.1"));
}

#[test]
fn no_proxy_bypasses_explicit_proxy() {
    let server = DemoServer::start();
    let proxy = ProxyServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "no-proxy.tarn.yaml",
        &format!(
            r#"
name: No proxy bypass
steps:
  - name: Direct localhost
    request:
      method: GET
      url: "{}/health"
    assert:
      status: 200
      body:
        "$.status": "ok"
"#,
            server.base_url()
        ),
    );

    tarn()
        .args([
            "run",
            &test_file,
            "--proxy",
            &proxy.base_url(),
            "--no-proxy",
            "127.0.0.1",
        ])
        .assert()
        .success();

    assert_eq!(proxy.request_count(), 0);
}

#[test]
fn large_suites_can_run_in_parallel_dry_run_mode() {
    let dir = TempDir::new().unwrap();
    let tests_dir = dir.path().join("tests");

    for i in 0..120 {
        write_nested_test_file(
            &tests_dir,
            &format!("suite/test_{i:03}.tarn.yaml"),
            &format!(
                r#"
name: Dry run {i}
steps:
  - name: Dry run {i}
    request:
      method: GET
      url: "http://127.0.0.1:1/dry-run-{i}"
    assert:
      status: 200
"#
            ),
        );
    }

    let output = tarn()
        .current_dir(dir.path())
        .args([
            "run",
            "--dry-run",
            "--parallel",
            "--jobs",
            "4",
            "--format",
            "json",
        ])
        .output()
        .unwrap();

    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["summary"]["status"], "PASSED");
    assert_eq!(json["summary"]["steps"]["total"], 120);
}

#[test]
fn json_report_matches_golden() {
    let actual = normalize_json_report(&tarn::report::json::render(&golden_run_result()));
    let expected = read_golden("report.json.golden");
    assert_eq!(actual, expected);
}

#[test]
fn junit_report_matches_golden() {
    let actual = normalize_text_report(&tarn::report::junit::render(&golden_run_result()));
    let expected = read_golden("report.junit.golden");
    assert_eq!(actual, expected);
}

#[test]
fn tap_report_matches_golden() {
    let actual = normalize_text_report(&tarn::report::tap::render(&golden_run_result()));
    let expected = read_golden("report.tap.golden");
    assert_eq!(actual, expected);
}

#[test]
fn html_report_matches_golden() {
    let actual = normalize_html_report(&tarn::report::html::render(&golden_run_result()));
    let expected = read_golden("report.html.golden");
    assert_eq!(actual, expected);
}

#[test]
fn only_failed_hides_passing_tests_in_human_output() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "mixed.tarn.yaml",
        &format!(
            r#"
name: Mixed suite
tests:
  happy_path:
    steps:
      - name: healthy request
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
  broken_path:
    steps:
      - name: wrong status expected
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 418
"#,
            base = server.base_url()
        ),
    );

    let output = tarn()
        .args([
            "run",
            &test_file,
            "--format",
            "human",
            "--only-failed",
            "--no-progress",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("healthy request"),
        "passing step should be hidden: {}",
        stdout
    );
    assert!(
        stdout.contains("wrong status expected"),
        "failing step should be visible: {}",
        stdout
    );
    assert!(
        stdout.contains("1 passed"),
        "summary should still report totals: {}",
        stdout
    );
    assert!(
        stdout.contains("1 failed"),
        "summary should still report totals: {}",
        stdout
    );
}

#[test]
fn only_failed_prunes_passing_entries_from_json_output() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "mixed_json.tarn.yaml",
        &format!(
            r#"
name: Mixed JSON suite
tests:
  ok:
    steps:
      - name: healthy
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
  nope:
    steps:
      - name: wrong status
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 500
"#,
            base = server.base_url()
        ),
    );

    let output = tarn()
        .args([
            "run",
            &test_file,
            "--format",
            "json",
            "--only-failed",
            "--no-progress",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let files = parsed["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    let tests = files[0]["tests"].as_array().unwrap();
    assert_eq!(tests.len(), 1, "only the failing test should remain");
    assert_eq!(tests[0]["name"], "nope");
    let steps = tests[0]["steps"].as_array().unwrap();
    assert!(
        steps.iter().all(|s| s["status"] == "FAILED"),
        "expected only failed steps, got {:?}",
        steps
    );

    let summary = &parsed["summary"]["steps"];
    assert_eq!(summary["passed"], 1);
    assert_eq!(summary["failed"], 1);
}

#[test]
fn streaming_progress_emits_to_stderr_when_json_is_on_stdout() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "stream.tarn.yaml",
        &format!(
            r#"
name: Stream suite
tests:
  first:
    steps:
      - name: stream step one
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
"#,
            base = server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file, "--format", "json"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("stream step one"),
        "progress should stream on stderr, got stderr={}",
        stderr
    );
    // stdout should remain parseable JSON (streaming must not pollute it).
    let _: serde_json::Value = serde_json::from_slice(&output.stdout)
        .expect("stdout should still be pure JSON when streaming to stderr");
}

#[test]
fn no_progress_suppresses_stderr_streaming() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "nostream.tarn.yaml",
        &format!(
            r#"
name: Quiet suite
tests:
  first:
    steps:
      - name: silent step
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
"#,
            base = server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file, "--format", "json", "--no-progress"])
        .output()
        .unwrap();

    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("silent step"),
        "with --no-progress stderr should stay quiet, got: {}",
        stderr
    );
}

#[test]
#[ignore]
fn dump_report_goldens() {
    println!("=== report.json.golden ===");
    println!(
        "{}",
        normalize_json_report(&tarn::report::json::render(&golden_run_result()))
    );
    println!("=== report.junit.golden ===");
    println!("{}", tarn::report::junit::render(&golden_run_result()));
    println!("=== report.tap.golden ===");
    println!("{}", tarn::report::tap::render(&golden_run_result()));
    println!("=== report.html.golden ===");
    println!(
        "{}",
        normalize_html_report(&tarn::report::html::render(&golden_run_result()))
    );
}

// ============================================================================
// T51: --select FILE[::TEST[::STEP]]
// ============================================================================

fn select_fixture_file(dir: &TempDir, base_url: &str) -> String {
    write_test_file(
        dir,
        "select.tarn.yaml",
        &format!(
            r#"
name: Select fixture
tests:
  login:
    tags: [auth]
    steps:
      - name: step one
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
      - name: step two
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
  logout:
    tags: [auth]
    steps:
      - name: bye
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
  admin:
    tags: [admin]
    steps:
      - name: admin only
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
"#,
            base = base_url
        ),
    )
}

#[test]
fn select_test_runs_only_the_selected_test() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = select_fixture_file(&dir, &server.base_url());

    let output = tarn()
        .args([
            "run",
            &file,
            "--select",
            "select.tarn.yaml::login",
            "--format",
            "json",
            "--no-progress",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let tests = parsed["files"][0]["tests"].as_array().unwrap();
    assert_eq!(tests.len(), 1, "only login should run: {:?}", tests);
    assert_eq!(tests[0]["name"], "login");
    let steps = tests[0]["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 2, "login has two steps");
}

#[test]
fn select_step_runs_only_the_selected_step() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = select_fixture_file(&dir, &server.base_url());

    let output = tarn()
        .args([
            "run",
            &file,
            "--select",
            "select.tarn.yaml::login::step two",
            "--format",
            "json",
            "--no-progress",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let tests = parsed["files"][0]["tests"].as_array().unwrap();
    assert_eq!(tests.len(), 1);
    assert_eq!(tests[0]["name"], "login");
    let steps = tests[0]["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 1, "only step two should run: {:?}", steps);
    assert_eq!(steps[0]["name"], "step two");
}

#[test]
fn select_step_by_numeric_index() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = select_fixture_file(&dir, &server.base_url());

    let output = tarn()
        .args([
            "run",
            &file,
            "--select",
            "select.tarn.yaml::login::0",
            "--format",
            "json",
            "--no-progress",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let steps = parsed["files"][0]["tests"][0]["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0]["name"], "step one");
}

#[test]
fn multiple_selectors_union() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = select_fixture_file(&dir, &server.base_url());

    let output = tarn()
        .args([
            "run",
            &file,
            "--select",
            "select.tarn.yaml::login",
            "--select",
            "select.tarn.yaml::admin",
            "--format",
            "json",
            "--no-progress",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let tests = parsed["files"][0]["tests"].as_array().unwrap();
    let names: Vec<&str> = tests.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["login", "admin"]);
}

#[test]
fn select_and_tag_filter_and_together() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = select_fixture_file(&dir, &server.base_url());

    // --select picks login and admin, --tag auth keeps only login
    let output = tarn()
        .args([
            "run",
            &file,
            "--select",
            "select.tarn.yaml::login",
            "--select",
            "select.tarn.yaml::admin",
            "--tag",
            "auth",
            "--format",
            "json",
            "--no-progress",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let tests = parsed["files"][0]["tests"].as_array().unwrap();
    let names: Vec<&str> = tests.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["login"], "auth tag should keep only login");
}

#[test]
fn malformed_selector_exits_with_code_two() {
    let dir = TempDir::new().unwrap();
    // Any .tarn.yaml will do since we expect to fail before running.
    let file = write_test_file(
        &dir,
        "x.tarn.yaml",
        r#"
name: stub
tests:
  t:
    steps:
      - name: s
        request:
          method: GET
          url: "http://127.0.0.1:0/"
"#,
    );

    let output = tarn()
        .args(["run", &file, "--select", "::broken", "--no-progress"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid --select"),
        "expected parse error, got: {}",
        stderr
    );
}

#[test]
fn selector_file_mismatch_skips_file() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = select_fixture_file(&dir, &server.base_url());

    // Selector targets a different file that is not in the run set.
    let output = tarn()
        .args([
            "run",
            &file,
            "--select",
            "nonexistent.tarn.yaml::login",
            "--format",
            "json",
            "--no-progress",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no tests matched --select nonexistent.tarn.yaml::login"),
        "{stderr}"
    );
}

#[test]
fn test_filter_without_match_fails_unless_allowed() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = select_fixture_file(&dir, &server.base_url());

    let output = tarn()
        .args(["run", &file, "--test-filter", "Nope", "--no-progress"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--pass-with-no-tests"));

    let output = tarn()
        .args([
            "run",
            &file,
            "--test-filter",
            "Nope",
            "--pass-with-no-tests",
            "--format",
            "json",
            "--no-progress",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(parsed["files"].as_array().unwrap().is_empty());
}

// ============================================================================
// T53: --ndjson streaming reporter
// ============================================================================

#[test]
fn ndjson_streams_events_to_stdout_and_emits_done() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "ndjson.tarn.yaml",
        &format!(
            r#"
name: NDJSON fixture
tests:
  good:
    steps:
      - name: health
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
  bad:
    steps:
      - name: wrong status
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 418
"#,
            base = server.base_url()
        ),
    );

    let output = tarn().args(["run", &file, "--ndjson"]).output().unwrap();

    assert_eq!(output.status.code(), Some(1), "suite has a failing test");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let events: Vec<serde_json::Value> = stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str(l).expect("every ndjson line must parse"))
        .collect();

    let names: Vec<&str> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();

    assert!(
        names.contains(&"file_started"),
        "missing file_started: {:?}",
        names
    );
    assert!(
        names.contains(&"step_finished"),
        "missing step_finished: {:?}",
        names
    );
    assert!(
        names.contains(&"test_finished"),
        "missing test_finished: {:?}",
        names
    );
    assert!(
        names.contains(&"file_finished"),
        "missing file_finished: {:?}",
        names
    );
    assert_eq!(
        names.last().copied(),
        Some("done"),
        "done must be the final event: {:?}",
        names
    );

    let done = events.iter().find(|e| e["event"] == "done").unwrap();
    assert_eq!(done["summary"]["status"], "FAILED");
    assert_eq!(done["summary"]["files"], 1);
    assert_eq!(done["summary"]["steps"]["total"], 2);
    assert_eq!(done["summary"]["steps"]["passed"], 1);
    assert_eq!(done["summary"]["steps"]["failed"], 1);

    // Failed step carries failure category and assertion details.
    let failing_step = events
        .iter()
        .find(|e| e["event"] == "step_finished" && e["status"] == "FAILED")
        .expect("missing failed step_finished event");
    assert_eq!(failing_step["test"], "bad");
    assert_eq!(failing_step["failure_category"], "assertion_failed");
    assert_eq!(failing_step["error_code"], "assertion_mismatch");
    let failures = failing_step["assertion_failures"].as_array().unwrap();
    assert_eq!(failures[0]["assertion"], "status");
}

/// `tarn runs` lists the project's finished runs, newest first, with the
/// path of each report, from anywhere in the project.
#[test]
fn runs_lists_archived_runs_newest_first() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("tarn.config.yaml"), "test_dir: api\n").unwrap();
    let sub = dir.path().join("api");
    fs::create_dir(&sub).unwrap();
    let runs = |args: &[&str]| {
        let output = tarn()
            .current_dir(&sub)
            .arg("runs")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };

    let empty: serde_json::Value = serde_json::from_str(&runs(&["--format", "json"])).unwrap();
    assert_eq!(
        empty,
        serde_json::json!({ "schema_version": 1, "runs": [] })
    );
    assert!(runs(&[]).starts_with("No runs archived under "));

    fs::write(sub.join("ok.tarn.yaml"), "name: ok\nsteps:\n  - name: s\n    request:\n      method: GET\n      url: http://127.0.0.1:1/\n").unwrap();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let output = tarn()
            .current_dir(&sub)
            .args(["run", "--ndjson"])
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let done: serde_json::Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
        ids.push(done["run_id"].as_str().unwrap().to_owned());
    }

    let listed: serde_json::Value = serde_json::from_str(&runs(&["--format", "json"])).unwrap();
    let listed = listed["runs"].as_array().unwrap();
    let listed_ids: Vec<&str> = listed
        .iter()
        .map(|r| r["run_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        listed_ids,
        [ids[1].as_str(), ids[0].as_str()],
        "newest first"
    );
    assert_eq!(listed[0]["exit_code"], 3);
    assert_eq!(listed[0]["totals"]["steps"], 1);
    let report = std::path::Path::new(listed[0]["report"].as_str().unwrap());
    assert!(report.is_file(), "{}", report.display());

    let limited: serde_json::Value =
        serde_json::from_str(&runs(&["--format", "json", "--limit", "1"])).unwrap();
    assert_eq!(limited["runs"].as_array().unwrap().len(), 1);
    let human = runs(&[]);
    assert!(
        human.lines().next().unwrap().starts_with(&ids[1]),
        "{human}"
    );
    assert!(human.contains("FAILED  exit 3"), "{human}");

    let bad = tarn()
        .current_dir(&sub)
        .args(["runs", "--format", "xml"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
}

/// Run from a folder below the project root, `done` names the report the
/// run archived under the root's `.tarn/runs/`, so a consumer need not
/// know where the root is.
#[test]
fn ndjson_done_names_the_archived_report_from_a_subfolder() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("tarn.config.yaml"), "test_dir: api\n").unwrap();
    let sub = dir.path().join("api");
    fs::create_dir(&sub).unwrap();
    fs::write(
        sub.join("dry.tarn.yaml"),
        "name: dry\nsteps:\n  - name: closed port\n    request:\n      method: GET\n      url: http://127.0.0.1:1/\n",
    )
    .unwrap();

    let output = tarn()
        .current_dir(&sub)
        .args(["run", "--ndjson"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let done: serde_json::Value =
        serde_json::from_str(stdout.lines().last().expect("a done line")).unwrap();
    assert_eq!(done["event"], "done", "{stdout}");

    let run_id = done["run_id"].as_str().expect("run_id");
    let report = std::path::PathBuf::from(done["report"].as_str().expect("report"));
    let runs = dir.path().join(".tarn").join("runs");
    assert_eq!(
        report.canonicalize().unwrap(),
        runs.join(run_id)
            .join("report.json")
            .canonicalize()
            .unwrap()
    );
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&report).unwrap()).unwrap();
    assert_eq!(parsed["summary"]["status"], "FAILED");
    assert!(
        !sub.join(".tarn").exists(),
        "nothing archived in the subfolder"
    );

    // `--no-last-run-json` archives nothing, and `done` names nothing.
    let output = tarn()
        .current_dir(&sub)
        .args(["run", "--ndjson", "--no-last-run-json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let done: serde_json::Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert!(
        done.get("report").is_none() && done.get("run_id").is_none(),
        "{done}"
    );
}

#[test]
fn ndjson_conflicts_with_non_human_stdout_format() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "x.tarn.yaml",
        r#"
name: Stub
tests:
  t:
    steps:
      - name: s
        request:
          method: GET
          url: "http://127.0.0.1:1/"
"#,
    );

    // --ndjson + --format json on stdout is a hard conflict — two
    // different structured streams cannot share stdout. Expect exit 2.
    let output = tarn()
        .args(["run", &file, "--ndjson", "--format", "json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--ndjson") && stderr.contains("stdout"),
        "expected stdout-conflict error, got: {}",
        stderr
    );
}

#[test]
fn ndjson_silently_suppresses_default_human_on_stdout() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "default_human.tarn.yaml",
        &format!(
            r#"
name: Default human
tests:
  t:
    steps:
      - name: ping
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
"#,
            base = server.base_url()
        ),
    );

    let output = tarn().args(["run", &file, "--ndjson"]).output().unwrap();
    assert_eq!(output.status.code(), Some(0));

    let stdout = String::from_utf8(output.stdout).unwrap();
    // Every non-empty line must be a JSON object.
    for line in stdout.lines().filter(|l| !l.is_empty()) {
        serde_json::from_str::<serde_json::Value>(line)
            .unwrap_or_else(|e| panic!("non-JSON line leaked into stdout: {} ({})", line, e));
    }
}

#[test]
fn ndjson_composes_with_file_bound_json_format() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "compose.tarn.yaml",
        &format!(
            r#"
name: Compose
tests:
  t:
    steps:
      - name: ping
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
"#,
            base = server.base_url()
        ),
    );
    let report_path = dir.path().join("run.json");
    let output = tarn()
        .args([
            "run",
            &file,
            "--ndjson",
            "--format",
            &format!("json={}", report_path.display()),
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));

    // stdout should be NDJSON.
    let stdout = String::from_utf8(output.stdout).unwrap();
    let events: Vec<serde_json::Value> = stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(events.iter().any(|e| e["event"] == "done"));

    // Final JSON report should still be written to the file.
    let report = std::fs::read_to_string(&report_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&report).unwrap();
    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["summary"]["status"], "PASSED");
}

// ============================================================================
// T52: tarn validate --format json
// ============================================================================

#[test]
fn validate_json_reports_all_files_as_valid_when_no_errors() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "ok.tarn.yaml",
        r#"
version: "1"
name: OK
tests:
  t:
    steps:
      - name: ping
        request:
          method: GET
          url: "http://localhost/"
        assert:
          status: 200
"#,
    );

    let output = tarn()
        .args(["validate", &file, "--format", "json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let files = parsed["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["valid"], true);
    assert_eq!(files[0]["errors"].as_array().unwrap().len(), 0);
}

#[test]
fn validate_json_reports_yaml_parse_error_with_line_and_column() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "broken.tarn.yaml",
        r#"name: "Broken
tests:
  t:
    steps:
      - name: unclosed
"#,
    );

    let output = tarn()
        .args(["validate", &file, "--format", "json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let file_entry = &parsed["files"][0];
    assert_eq!(file_entry["valid"], false);
    let errors = file_entry["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0]["line"].as_u64().is_some(),
        "expected line number, got: {}",
        errors[0]
    );
    assert!(
        errors[0]["column"].as_u64().is_some(),
        "expected column number, got: {}",
        errors[0]
    );
    assert!(errors[0]["message"].as_str().unwrap().contains("quoted"));
}

#[test]
fn validate_json_reports_unknown_field_error() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "unknown.tarn.yaml",
        r#"
name: Unknown field
tests:
  t:
    steps:
      - name: bad
        requestt:
          method: GET
          url: "http://localhost/"
"#,
    );

    let output = tarn()
        .args(["validate", &file, "--format", "json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let file_entry = &parsed["files"][0];
    assert_eq!(file_entry["valid"], false);
    let errors = file_entry["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1);
    let msg = errors[0]["message"].as_str().unwrap();
    assert!(
        msg.to_ascii_lowercase().contains("unknown field"),
        "expected unknown-field message, got: {}",
        msg
    );
    assert!(
        msg.contains("requestt"),
        "expected the offending field name in the message, got: {}",
        msg
    );
}

#[test]
fn validate_json_returns_structured_result_for_mixed_directory() {
    let dir = TempDir::new().unwrap();
    write_test_file(
        &dir,
        "ok.tarn.yaml",
        r#"
name: OK
tests:
  t:
    steps:
      - name: ok
        request:
          method: GET
          url: "http://localhost/"
"#,
    );
    write_test_file(
        &dir,
        "bad.tarn.yaml",
        r#"name: "Bad
tests:
"#,
    );

    let output = tarn()
        .args(["validate", dir.path().to_str().unwrap(), "--format", "json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let files = parsed["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    let mut map: HashMap<String, bool> = HashMap::new();
    for f in files {
        let path = f["file"].as_str().unwrap().to_string();
        let valid = f["valid"].as_bool().unwrap();
        let stem = std::path::Path::new(&path)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        map.insert(stem, valid);
    }
    assert_eq!(map["ok.tarn.yaml"], true);
    assert_eq!(map["bad.tarn.yaml"], false);
}

#[test]
fn validate_json_rejects_unknown_format_value() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "x.tarn.yaml",
        r#"
name: X
tests:
  t:
    steps: []
"#,
    );

    let output = tarn()
        .args(["validate", &file, "--format", "yaml"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unknown validate format"),
        "expected format error, got: {}",
        stderr
    );
}

#[test]
fn validate_human_format_unchanged_by_default() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "ok.tarn.yaml",
        r#"
name: OK
tests:
  t:
    steps:
      - name: ok
        request:
          method: GET
          url: "http://localhost/"
"#,
    );

    let output = tarn().args(["validate", &file]).output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("✓"),
        "expected human checkmark, got: {}",
        stdout
    );
}

// ============================================================================
// T56: tarn env --json
// ============================================================================

fn write_env_fixture(dir: &TempDir, contents: &str) -> std::path::PathBuf {
    let path = dir.path().join("tarn.config.yaml");
    std::fs::write(&path, contents).unwrap();
    dir.path().to_path_buf()
}

#[test]
fn env_json_emits_stable_schema() {
    let dir = TempDir::new().unwrap();
    let root = write_env_fixture(
        &dir,
        r#"
environments:
  staging:
    vars:
      base_url: "https://staging.example.com"
  production:
    vars:
      base_url: "https://prod.example.com"
"#,
    );

    let output = tarn()
        .current_dir(&root)
        .args(["env", "--json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    assert!(parsed["project_root"].is_string(), "project_root missing");
    assert!(
        parsed["default_env_file"].is_string(),
        "default_env_file missing"
    );
    let envs = parsed["environments"].as_array().unwrap();
    assert_eq!(envs.len(), 2, "expected two environments: {:?}", envs);

    for env in envs {
        assert!(env["name"].is_string(), "name missing: {}", env);
        assert!(
            env["source_file"].is_string(),
            "source_file missing: {}",
            env
        );
        assert!(env["vars"].is_object(), "vars missing: {}", env);
    }

    let names: Vec<&str> = envs.iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["production", "staging"], "expected alpha sort");
}

#[test]
fn env_json_redacts_configured_env_var_keys() {
    let dir = TempDir::new().unwrap();
    let root = write_env_fixture(
        &dir,
        r#"
redaction:
  env: [api_token]
environments:
  staging:
    vars:
      base_url: "https://staging.example.com"
      api_token: "super-secret"
      API_TOKEN: "also-secret"
"#,
    );

    let output = tarn()
        .current_dir(&root)
        .args(["env", "--json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let vars = &parsed["environments"][0]["vars"];
    assert_eq!(vars["base_url"], "https://staging.example.com");
    assert_eq!(vars["api_token"], "***");
    assert_eq!(vars["API_TOKEN"], "***", "match should be case-insensitive");
}

#[test]
fn env_json_honors_custom_redaction_replacement() {
    let dir = TempDir::new().unwrap();
    let root = write_env_fixture(
        &dir,
        r#"
redaction:
  env: [api_token]
  replacement: "[hidden]"
environments:
  staging:
    vars:
      api_token: "super-secret"
"#,
    );

    let output = tarn()
        .current_dir(&root)
        .args(["env", "--json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["environments"][0]["vars"]["api_token"], "[hidden]");
}

#[test]
fn env_json_handles_empty_environments_block() {
    let dir = TempDir::new().unwrap();
    let root = write_env_fixture(
        &dir,
        r#"
test_dir: tests
env_file: tarn.env.yaml
"#,
    );

    let output = tarn()
        .current_dir(&root)
        .args(["env", "--json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["environments"].as_array().unwrap().len(), 0);
}

#[test]
fn env_human_output_unchanged_by_default() {
    let dir = TempDir::new().unwrap();
    let root = write_env_fixture(
        &dir,
        r#"
environments:
  staging:
    vars:
      base_url: "https://staging.example.com"
"#,
    );

    let output = tarn().current_dir(&root).args(["env"]).output().unwrap();

    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Named environments:"));
    assert!(stdout.contains("staging"));
}

#[test]
fn env_lists_file_only_environments_too() {
    let dir = TempDir::new().unwrap();
    let root = write_env_fixture(
        &dir,
        r#"
environments:
  staging:
    vars:
      base_url: "https://staging.example.com"
"#,
    );
    std::fs::write(root.join("tarn.env.qa.yaml"), "base_url: http://qa\n").unwrap();
    std::fs::write(root.join("tarn.env.local.yaml"), "token: t\n").unwrap();

    let output = tarn()
        .current_dir(&root)
        .args(["env", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let envs = parsed["environments"].as_array().unwrap();
    let names: Vec<&str> = envs.iter().map(|e| e["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["qa", "staging"]);
    assert_eq!(envs[0]["source_file"], "tarn.env.qa.yaml");
    assert_eq!(envs[0]["vars"], serde_json::json!({}));
}

#[test]
fn run_with_unknown_env_fails_and_lists_known_ones() {
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("tarn.env.yaml"),
        "base_url: http://127.0.0.1:9\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("tarn.env.staging.yaml"),
        "base_url: http://127.0.0.1:9\n",
    )
    .unwrap();
    let file = write_test_file(
        &dir,
        "t.tarn.yaml",
        "name: t\nsteps:\n  - name: s\n    request: { method: GET, url: \"{{ env.base_url }}\" }\n",
    );
    let output = tarn()
        .current_dir(dir.path())
        .args(["run", &file, "--env", "stagin", "--no-last-run-json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unknown environment 'stagin'"), "{stderr}");
    assert!(stderr.contains("Known environments: staging."), "{stderr}");
}

#[test]
fn run_with_unset_shell_placeholder_fails_before_sending() {
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("tarn.env.yaml"),
        "base_url: \"${TARN_IT_UNSET_BASE_URL}\"\nfallback: \"${TARN_IT_UNSET_OTHER:-http://127.0.0.1:9}\"\n",
    )
    .unwrap();
    let file = write_test_file(
        &dir,
        "t.tarn.yaml",
        "name: t\nsteps:\n  - name: s\n    request: { method: GET, url: \"{{ env.base_url }}\" }\n",
    );
    let output = tarn()
        .current_dir(dir.path())
        .env_remove("TARN_IT_UNSET_BASE_URL")
        .args(["run", &file, "--no-last-run-json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("env key 'base_url'"), "{stderr}");
    assert!(stderr.contains("${TARN_IT_UNSET_BASE_URL}"), "{stderr}");

    // --var on the key satisfies it; the `:-` default needs nothing.
    let output = tarn()
        .current_dir(dir.path())
        .env_remove("TARN_IT_UNSET_BASE_URL")
        .args([
            "run",
            &file,
            "--var",
            "base_url=http://127.0.0.1:9",
            "--dry-run",
            "--no-last-run-json",
        ])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// NAZ-260 / T55: every `StepResult` (setup, named test step, teardown)
/// and every `AssertionFailure` must carry a
/// `location: { file, line, column }` object pointing at the YAML node
/// that defined it. The file path must be absolute (or at least match
/// what tarn prints in other report fields), and line/column must be
/// 1-based. The field is optional for backwards compatibility but MUST
/// be present whenever the parser can resolve the source position —
/// which is the case for files without `include:` expansion.
#[test]
fn json_output_includes_source_locations_for_steps_and_assertions() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "locations.tarn.yaml",
        &format!(
            r#"name: Location metadata
setup:
  - name: warm up
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
tests:
  check:
    steps:
      - name: expect failure
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 418
          duration: "< 10000ms"
teardown:
  - name: cool down
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file, "--format", "json"])
        .output()
        .unwrap();

    // At least one assertion fails (status 200 vs expected 418), so
    // the overall exit code is 1 — not 0 — but the JSON payload is
    // still well-formed.
    assert_eq!(output.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    let file = &json["files"][0];
    let setup_step = &file["setup"][0];
    let teardown_step = &file["teardown"][0];
    let test_step = &file["tests"][0]["steps"][0];

    // Every executed step surfaces a location object.
    for (label, step) in [
        ("setup", setup_step),
        ("test", test_step),
        ("teardown", teardown_step),
    ] {
        let loc = &step["location"];
        assert!(
            loc.is_object(),
            "{}: step location should be an object, got {:?}",
            label,
            loc
        );
        assert!(
            loc["file"]
                .as_str()
                .unwrap()
                .ends_with("locations.tarn.yaml"),
            "{}: file should end with locations.tarn.yaml, got {:?}",
            label,
            loc["file"]
        );
        assert!(
            loc["line"].as_u64().unwrap() >= 1,
            "{}: line must be 1-based",
            label
        );
        assert!(
            loc["column"].as_u64().unwrap() >= 1,
            "{}: column must be 1-based",
            label
        );
    }

    // Setup and teardown name nodes live on different source lines.
    let setup_line = setup_step["location"]["line"].as_u64().unwrap();
    let test_line = test_step["location"]["line"].as_u64().unwrap();
    let teardown_line = teardown_step["location"]["line"].as_u64().unwrap();
    assert!(setup_line < test_line);
    assert!(test_line < teardown_line);

    // The failing assertion (status mismatch) must carry a location
    // that points at the `status:` key — which sits on the line after
    // the step's `assert:` key, not the step's `name:` line.
    let failures = test_step["assertions"]["failures"]
        .as_array()
        .expect("failures array");
    assert!(!failures.is_empty(), "expected at least one failure");
    let status_failure = failures
        .iter()
        .find(|f| f["assertion"].as_str() == Some("status"))
        .expect("status failure");
    let status_loc = &status_failure["location"];
    assert!(
        status_loc.is_object(),
        "status failure should have a location object"
    );
    assert!(status_loc["file"]
        .as_str()
        .unwrap()
        .ends_with("locations.tarn.yaml"));
    let status_line = status_loc["line"].as_u64().unwrap();
    assert!(
        status_line > test_line,
        "status assertion should be below its step name line ({} > {})",
        status_line,
        test_line
    );

    // The detailed assertion entries also carry locations for both
    // status and duration (operator keys that the parser recognises).
    let details = test_step["assertions"]["details"]
        .as_array()
        .expect("details array");
    let status_detail = details
        .iter()
        .find(|d| d["assertion"].as_str() == Some("status"))
        .expect("status detail");
    assert!(status_detail["location"].is_object());
    let duration_detail = details
        .iter()
        .find(|d| d["assertion"].as_str() == Some("duration"))
        .expect("duration detail");
    assert!(duration_detail["location"].is_object());
    assert_eq!(
        duration_detail["location"]["line"].as_u64().unwrap(),
        status_line + 1,
        "duration key is one line below status key"
    );
}

// ============================================================================
// T57: tarn list --file PATH --format json
// ============================================================================

#[test]
fn list_file_json_emits_single_file_entry() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "scoped.tarn.yaml",
        r#"
name: Scoped discovery
tags: [smoke, http]
setup:
  - name: warm
    request:
      method: GET
      url: "http://localhost/"
teardown:
  - name: cleanup
    request:
      method: POST
      url: "http://localhost/cleanup"
tests:
  happy:
    description: happy-path user flow
    tags: [critical]
    steps:
      - name: login
        request:
          method: POST
          url: "http://localhost/login"
      - name: fetch_profile
        request:
          method: GET
          url: "http://localhost/me"
    teardown:
      - name: logout
        request:
          method: POST
          url: "http://localhost/logout"
"#,
    );

    let human = tarn().args(["list", "--file", &file]).output().unwrap();
    let human = String::from_utf8_lossy(&human.stdout);
    assert!(
        human.contains(
            "      - fetch_profile\n      teardown: 1 step(s)\n    teardown: 1 step(s)\n"
        ),
        "{human}"
    );

    let output = tarn()
        .args(["list", "--file", &file, "--format", "json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();

    let files = parsed["files"].as_array().expect("files array");
    assert_eq!(files.len(), 1, "scoped listing should cover a single file");

    let entry = &files[0];
    assert_eq!(entry["file"].as_str().unwrap(), file);
    assert_eq!(entry["name"].as_str().unwrap(), "Scoped discovery");

    let tags: Vec<&str> = entry["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(tags, vec!["smoke", "http"]);

    // Setup and teardown carry step names only (shape is minimal).
    let setup = entry["setup"].as_array().unwrap();
    assert_eq!(setup.len(), 1);
    assert_eq!(setup[0]["name"].as_str().unwrap(), "warm");
    let teardown = entry["teardown"].as_array().unwrap();
    assert_eq!(teardown.len(), 1);
    assert_eq!(teardown[0]["name"].as_str().unwrap(), "cleanup");

    // No simple top-level steps.
    let flat_steps = entry["steps"].as_array().unwrap();
    assert!(flat_steps.is_empty());

    // One named test group with its two steps.
    let tests = entry["tests"].as_array().unwrap();
    assert_eq!(tests.len(), 1);
    let happy = &tests[0];
    assert_eq!(happy["name"].as_str().unwrap(), "happy");
    assert_eq!(
        happy["description"].as_str().unwrap(),
        "happy-path user flow"
    );
    let group_tags: Vec<&str> = happy["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(group_tags, vec!["critical"]);

    let group_steps = happy["steps"].as_array().unwrap();
    assert_eq!(group_steps.len(), 2);
    assert_eq!(group_steps[0]["name"].as_str().unwrap(), "login");
    assert_eq!(group_steps[1]["name"].as_str().unwrap(), "fetch_profile");
    assert_eq!(happy["teardown"][0]["name"], "logout");
}

#[test]
fn list_file_json_exits_2_for_unknown_file() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("does_not_exist.tarn.yaml");

    let output = tarn()
        .args([
            "list",
            "--file",
            missing.to_str().unwrap(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(2),
        "unknown --file must exit with config error code 2"
    );

    // Even on config error the JSON wrapper shape is still a files array,
    // so callers do not need a special error path to read stdout.
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(parsed["files"].is_array());
    assert_eq!(parsed["files"].as_array().unwrap().len(), 0);
    let err = parsed["error"].as_str().unwrap();
    assert!(
        err.to_ascii_lowercase().contains("not found"),
        "expected a 'not found' error, got: {}",
        err
    );
}

#[test]
fn list_file_json_resolves_relative_path_outside_current_dir() {
    // Writes a fixture under a subdirectory and asks `tarn list --file`
    // with a path that is relative but does not live in `.` — the
    // scoped listing must still resolve it without requiring the editor
    // to normalise the path first.
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join("nested/tests")).unwrap();
    let nested_path = dir.path().join("nested/tests/api.tarn.yaml");
    std::fs::write(
        &nested_path,
        r#"
name: Nested file
steps:
  - name: ping
    request:
      method: GET
      url: "http://localhost/ping"
"#,
    )
    .unwrap();

    // Drive tarn from `dir` so the argument `nested/tests/api.tarn.yaml`
    // is relative to a working directory different from where the
    // invocation would "naturally" sit, proving that scoped listing
    // does not depend on the workspace glob.
    let output = tarn()
        .current_dir(dir.path())
        .args([
            "list",
            "--file",
            "nested/tests/api.tarn.yaml",
            "--format",
            "json",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let files = parsed["files"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    let entry = &files[0];
    assert_eq!(
        entry["file"].as_str().unwrap(),
        "nested/tests/api.tarn.yaml"
    );
    assert_eq!(entry["name"].as_str().unwrap(), "Nested file");
    let flat_steps = entry["steps"].as_array().unwrap();
    assert_eq!(flat_steps.len(), 1);
    assert_eq!(flat_steps[0]["name"].as_str().unwrap(), "ping");
}

#[test]
fn list_file_human_format_prints_single_file_only() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "scoped_human.tarn.yaml",
        r#"
name: Scoped human
steps:
  - name: ping
    request:
      method: GET
      url: "http://localhost/"
"#,
    );
    // A second file in the same directory must NOT appear in the output
    // when --file targets only the first.
    write_test_file(
        &dir,
        "other.tarn.yaml",
        r#"
name: Other
steps:
  - name: should-not-appear
    request:
      method: GET
      url: "http://localhost/"
"#,
    );

    let output = tarn().args(["list", "--file", &file]).output().unwrap();

    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Scoped human"), "stdout: {}", stdout);
    assert!(stdout.contains("ping"), "stdout: {}", stdout);
    assert!(
        !stdout.contains("should-not-appear"),
        "unrelated file leaked into scoped list: {}",
        stdout
    );
}

#[test]
fn list_rejects_unknown_format_value() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "x.tarn.yaml",
        r#"
name: X
tests:
  t:
    steps: []
"#,
    );

    let output = tarn()
        .args(["list", "--file", &file, "--format", "yaml"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unknown list format"),
        "expected format error, got: {}",
        stderr
    );
}

/// Helper: read the request headers rendered on the only failed step in a
/// JSON run result. Keeps the --redact-header tests concise and single-
/// purpose.
fn failed_step_request_headers(stdout: &[u8]) -> serde_json::Map<String, serde_json::Value> {
    let json: serde_json::Value = serde_json::from_slice(stdout)
        .unwrap_or_else(|e| panic!("invalid json: {e}: {}", String::from_utf8_lossy(stdout)));
    let step = &json["files"][0]["tests"][0]["steps"][0];
    assert_eq!(step["status"], "FAILED", "expected failed step: {step}");
    let request = step
        .get("request")
        .cloned()
        .unwrap_or_else(|| panic!("failed step has no request block: {step}"));
    request["headers"]
        .as_object()
        .cloned()
        .unwrap_or_else(|| panic!("request block has no headers object: {request}"))
}

/// Baseline: headers whose names do not say they carry a credential are
/// NOT redacted without `--redact-header`, while `*-token` ones are.
#[test]
fn redact_header_flag_defaults_leave_custom_headers_unredacted() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "redact-default.tarn.yaml",
        &format!(
            r#"
name: Redact default
steps:
  - name: health
    request:
      method: GET
      url: "{}/health"
      headers:
        X-Custom-Pass: "secret-value"
        X-Refresh-Token: "refresh-value"
        X-Debug: "debug-value"
    assert:
      status: 404
"#,
            server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file, "--format", "json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let headers = failed_step_request_headers(&output.stdout);
    assert_eq!(
        headers.get("X-Custom-Pass").and_then(|v| v.as_str()),
        Some("secret-value"),
        "custom header must appear unredacted by default: {headers:?}"
    );
    assert_eq!(
        headers.get("X-Debug").and_then(|v| v.as_str()),
        Some("debug-value"),
        "x-debug header must appear unredacted by default: {headers:?}"
    );
    assert_eq!(
        headers.get("X-Refresh-Token").and_then(|v| v.as_str()),
        Some("***"),
        "token headers are redacted by default: {headers:?}"
    );
}

/// Core T58 behavior: a single `--redact-header` rewrites the matching
/// header value to the configured replacement. Uses deliberately-mixed
/// casing on both sides to prove matching is case-insensitive.
#[test]
fn redact_header_flag_redacts_custom_header_case_insensitively() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "redact-flag.tarn.yaml",
        &format!(
            r#"
name: Redact flag
steps:
  - name: health
    request:
      method: GET
      url: "{}/health"
      headers:
        X-Custom-Token: "secret-value"
        X-Debug: "debug-value"
    assert:
      status: 404
"#,
            server.base_url()
        ),
    );

    let output = tarn()
        .args([
            "run",
            &test_file,
            "--format",
            "json",
            // Lowercase flag value vs. mixed-case header name on the request.
            "--redact-header",
            "x-custom-token",
            // Uppercase flag value vs. mixed-case header name on the request.
            "--redact-header",
            "X-DEBUG",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let headers = failed_step_request_headers(&output.stdout);
    assert_eq!(
        headers.get("X-Custom-Token").and_then(|v| v.as_str()),
        Some("***"),
        "custom header must be redacted when passed via --redact-header: {headers:?}"
    );
    assert_eq!(
        headers.get("X-Debug").and_then(|v| v.as_str()),
        Some("***"),
        "x-debug must be redacted despite different casing: {headers:?}"
    );
}

/// `--redact-header` MUST merge with — never narrow — the built-in
/// defaults. Passing only a custom header must still redact
/// `Authorization` and other default headers.
#[test]
fn redact_header_flag_never_narrows_default_list() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "redact-merge.tarn.yaml",
        &format!(
            r#"
name: Redact merge
steps:
  - name: health
    request:
      method: GET
      url: "{}/health"
      headers:
        Authorization: "Bearer shhh"
        X-Custom-Token: "secret-value"
    assert:
      status: 404
"#,
            server.base_url()
        ),
    );

    let output = tarn()
        .args([
            "run",
            &test_file,
            "--format",
            "json",
            "--redact-header",
            "x-custom-token",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let headers = failed_step_request_headers(&output.stdout);
    assert_eq!(
        headers.get("Authorization").and_then(|v| v.as_str()),
        Some("***"),
        "default header redaction must still apply: {headers:?}"
    );
    assert_eq!(
        headers.get("X-Custom-Token").and_then(|v| v.as_str()),
        Some("***"),
        "custom header from CLI must be redacted: {headers:?}"
    );
}

/// `--redact-header` MUST merge with — never narrow — any `redaction:`
/// block already declared on the test file. This proves the CLI widens
/// on top of a file-level override that disables the default list.
#[test]
fn redact_header_flag_widens_file_level_redaction_block() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "redact-file-block.tarn.yaml",
        &format!(
            r#"
name: Redact file block
redaction:
  headers:
    - x-file-secret
steps:
  - name: health
    request:
      method: GET
      url: "{}/health"
      headers:
        X-File-Secret: "file-secret-value"
        X-Custom-Token: "secret-value"
    assert:
      status: 404
"#,
            server.base_url()
        ),
    );

    let output = tarn()
        .args([
            "run",
            &test_file,
            "--format",
            "json",
            "--redact-header",
            "X-Custom-Token",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let headers = failed_step_request_headers(&output.stdout);
    assert_eq!(
        headers.get("X-File-Secret").and_then(|v| v.as_str()),
        Some("***"),
        "file-level redaction block must still apply: {headers:?}"
    );
    assert_eq!(
        headers.get("X-Custom-Token").and_then(|v| v.as_str()),
        Some("***"),
        "CLI header must widen the file-level block: {headers:?}"
    );
}

#[test]
fn last_run_json_artifact_is_written_in_human_mode() {
    // Human-mode runs must still leave a machine-readable artifact so
    // failed runs can be inspected programmatically without rerunning.
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "last-run.tarn.yaml",
        r#"
name: Last-run artifact
steps:
  - name: connect failure
    request:
      method: GET
      url: "http://127.0.0.1:1/missing"
    assert:
      status: 200
"#,
    );

    let output = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));

    let artifact = dir.path().join(".tarn").join("last-run.json");
    assert!(
        artifact.is_file(),
        "expected {} to exist after a human-mode run",
        artifact.display()
    );

    let body = fs::read_to_string(&artifact).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("artifact is valid JSON");
    assert_eq!(parsed["summary"]["status"], "FAILED");
    assert_eq!(parsed["summary"]["steps"]["failed"], 1);

    // The terminal names the run and where its artifacts are, once:
    // no line per file the run always writes.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("run id: "), "{stderr}");
    assert!(stderr.contains("run artifacts: "), "{stderr}");
    assert!(!stderr.contains("report saved to"), "{stderr}");

    // A path the user chose is announced.
    let output = tarn()
        .args(["run", &test_file, "--report-json", "custom.json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("json report saved to custom.json"),
        "{stderr}"
    );
    assert!(dir.path().join("custom.json").is_file());
}

#[test]
fn last_run_json_artifact_can_be_disabled() {
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "opt-out.tarn.yaml",
        r#"
name: Opt out
steps:
  - name: connect failure
    request:
      method: GET
      url: "http://127.0.0.1:1/missing"
    assert:
      status: 200
"#,
    );

    let output = tarn()
        .args(["run", &test_file, "--no-last-run-json"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));
    let artifact = dir.path().join(".tarn").join("last-run.json");
    assert!(
        !artifact.exists(),
        "--no-last-run-json must suppress the artifact; found {}",
        artifact.display()
    );
}

#[test]
fn downstream_steps_skip_when_prior_capture_fails() {
    // Classic cascade: first step captures `user_id` from a response
    // that doesn't contain it; every later step that references
    // `{{ capture.user_id }}` should be marked skipped, not flooded
    // with unresolved-template failures (NAZ-342).
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "cascade.tarn.yaml",
        &format!(
            r#"
name: Cascade skip
env:
  base_url: "{}"
steps:
  - name: capture missing id
    request:
      method: GET
      url: "{{{{ env.base_url }}}}/health"
    capture:
      user_id: "$.nonexistent"
    assert:
      status: 200
  - name: uses failed capture
    request:
      method: GET
      url: "{{{{ env.base_url }}}}/users/{{{{ capture.user_id }}}}"
    assert:
      status: 200
  - name: also uses failed capture
    request:
      method: GET
      url: "{{{{ env.base_url }}}}/users/{{{{ capture.user_id }}}}"
    assert:
      status: 200
"#,
            server.base_url(),
        ),
    );

    let output = tarn()
        .args(["run", &test_file, "--format", "json"])
        .output()
        .unwrap();

    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let steps = json["files"][0]["tests"][0]["steps"].as_array().unwrap();

    // Step 1: real capture failure.
    assert_eq!(steps[0]["failure_category"], "capture_error");

    // Steps 2 and 3: cascade fallout.
    for (i, step) in steps.iter().enumerate().skip(1).take(2) {
        assert_eq!(
            step["failure_category"], "skipped_due_to_failed_capture",
            "step {i} should be classified as skip, got {step:#?}"
        );
        assert_eq!(step["error_code"], "skipped_dependency");
        let message = step["assertions"]["failures"][0]["message"]
            .as_str()
            .unwrap_or("");
        assert!(
            message.contains("user_id"),
            "expected message to name the missing capture: {message:?}"
        );
    }

    // A capture miss is a test failure (exit 1); the cascade skips must
    // not escalate the run further.
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn exists_where_asserts_identity_without_array_index() {
    // Hits /users which returns an array with a known set of entries.
    // The test selects by email (a stable identifier) instead of
    // `$[0]`/exact length — the brittleness pattern NAZ-341 targets.
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "exists-where.tarn.yaml",
        &format!(
            r#"
name: Identity-based array assertion
env:
  base_url: "{}"
steps:
  - name: login
    request:
      method: POST
      url: "{{{{ env.base_url }}}}/auth/login"
      headers:
        Content-Type: application/json
      body:
        email: admin@example.com
        password: secret
    assert:
      status: 200
    capture:
      bearer: "$.token"
  - name: create user A
    request:
      method: POST
      url: "{{{{ env.base_url }}}}/users"
      headers:
        Authorization: "Bearer {{{{ capture.bearer }}}}"
        Content-Type: application/json
      body:
        name: Alice
        email: alice@example.com
    assert:
      status: 201
  - name: create user B
    request:
      method: POST
      url: "{{{{ env.base_url }}}}/users"
      headers:
        Authorization: "Bearer {{{{ capture.bearer }}}}"
        Content-Type: application/json
      body:
        name: Bob
        email: bob@example.com
    assert:
      status: 201
  - name: list users
    request:
      method: GET
      url: "{{{{ env.base_url }}}}/users"
      headers:
        Authorization: "Bearer {{{{ capture.bearer }}}}"
    assert:
      status: 200
      body:
        "$.data":
          exists_where:
            email: "alice@example.com"
          not_exists_where:
            email: "ghost@example.com"
"#,
            server.base_url(),
        ),
    );

    let output = tarn()
        .args(["run", &test_file, "--format", "json"])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "expected success; stdout: {stdout}\nstderr: {stderr}"
    );
}

#[test]
fn poll_timeout_includes_final_observed_value() {
    // /users/99999 always 404s — polling for status:200 will exhaust
    // attempts, and the new diagnostic must include the last response's
    // actual status so the operator can tell "stuck" from "progressing
    // but never matches".
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    let test_file = write_test_file(
        &dir,
        "poll-timeout.tarn.yaml",
        &format!(
            r#"
name: Poll timeout diagnostics
steps:
  - name: Poll missing user
    request:
      method: GET
      url: "{}/users/99999"
    poll:
      until:
        status: 200
      interval: 50ms
      max_attempts: 3
    assert:
      status: 200
"#,
            server.base_url(),
        ),
    );

    let output = tarn()
        .args(["run", &test_file, "--format", "json"])
        .output()
        .unwrap();

    // The endpoint answered every attempt, so an unmet condition is a
    // test failure (exit 1), not a transport error (exit 3).
    assert_eq!(output.status.code(), Some(1));

    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let step = &report["files"][0]["tests"][0]["steps"][0];

    assert_eq!(step["failure_category"], "timeout");
    assert_eq!(step["error_code"], "poll_condition_not_met");
    // The step reports the time spent polling: two 50 ms intervals at
    // least (it used to report 0).
    let duration = step["duration_ms"].as_u64().unwrap();
    assert!(duration >= 100, "poll duration_ms = {duration}");
    // Richer diagnostic must carry the final response's status/summary so
    // the JSON consumer (and the human renderer) can tell stuck from
    // brittle. Prior behavior left both fields null on timeout.
    let final_status = step["response_status"]
        .as_u64()
        .expect("final status present");
    assert!(
        (400..500).contains(&final_status),
        "expected a 4xx final status from /users/99999, got {final_status}"
    );
    let summary = step["response_summary"].as_str().unwrap_or("");
    assert!(
        summary.contains(&final_status.to_string()),
        "expected response_summary to echo the final status {}, got {:?}",
        final_status,
        summary
    );

    // The failing `poll.until` predicates must appear alongside the
    // top-level timeout message with their actual observed values.
    let details = step["assertions"]["details"].as_array().unwrap();
    let final_status_str = final_status.to_string();
    let final_state_emitted = details.iter().any(|d| {
        d["assertion"]
            .as_str()
            .map(|s| s.starts_with("poll final:"))
            .unwrap_or(false)
            && d["actual"]
                .as_str()
                .unwrap_or("")
                .contains(&final_status_str)
    });
    assert!(
        final_state_emitted,
        "expected a `poll final:` assertion surfacing the actual status {}, got {:#?}",
        final_status, details
    );
}

#[test]
fn last_run_json_artifact_path_can_be_overridden() {
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "override-path.tarn.yaml",
        r#"
name: Override
steps:
  - name: connect failure
    request:
      method: GET
      url: "http://127.0.0.1:1/missing"
    assert:
      status: 200
"#,
    );

    let custom = dir.path().join("reports").join("custom-run.json");
    let output = tarn()
        .args([
            "run",
            &test_file,
            "--report-json",
            &custom.display().to_string(),
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));
    assert!(custom.is_file(), "expected {} to exist", custom.display());
    // Default path should NOT be created when override is set.
    assert!(!dir.path().join(".tarn").join("last-run.json").exists());
}

// ============================================================
// NAZ-400: immutable per-run artifact directories
// ============================================================

fn write_failing_fixture(dir: &TempDir, name: &str) -> String {
    write_test_file(
        dir,
        name,
        r#"
name: Persistent artifact
steps:
  - name: connect failure
    request:
      method: GET
      url: "http://127.0.0.1:1/missing"
    assert:
      status: 200
"#,
    )
}

/// A fresh run must produce `.tarn/runs/<run_id>/` containing at
/// minimum `report.json` and `state.json`, and both files must carry
/// the same `run_id` that is announced on stderr.
#[test]
fn run_dir_artifacts_are_written_with_stable_run_id() {
    let dir = TempDir::new().unwrap();
    let test_file = write_failing_fixture(&dir, "runs-stable.tarn.yaml");

    let output = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));

    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let run_id = stderr
        .lines()
        .find_map(|line| line.strip_prefix("run id: "))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| panic!("expected `run id:` line on stderr; got: {stderr}"));

    assert!(
        stderr.contains("run artifacts: "),
        "expected `run artifacts:` line on stderr; got: {stderr}"
    );

    let run_dir_path = dir.path().join(".tarn").join("runs").join(&run_id);
    assert!(
        run_dir_path.is_dir(),
        "expected run directory at {}",
        run_dir_path.display()
    );

    let report = run_dir_path.join("report.json");
    let state = run_dir_path.join("state.json");
    assert!(report.is_file(), "expected {} to exist", report.display());
    assert!(state.is_file(), "expected {} to exist", state.display());

    let report_body = fs::read_to_string(&report).unwrap();
    let report_json: serde_json::Value = serde_json::from_str(&report_body).unwrap();
    assert_eq!(
        report_json["run_id"].as_str(),
        Some(run_id.as_str()),
        "report.json must embed the announced run_id"
    );
    assert_eq!(report_json["summary"]["status"], "FAILED");

    let state_body = fs::read_to_string(&state).unwrap();
    let state_json: serde_json::Value = serde_json::from_str(&state_body).unwrap();
    assert_eq!(
        state_json["run_id"].as_str(),
        Some(run_id.as_str()),
        "state.json must embed the same run_id"
    );
    assert_eq!(state_json["last_run"]["exit_code"], 3);
}

/// A second run must not destroy the first run's directory — that is
/// the whole point of the immutable archive.
#[test]
fn run_dir_is_preserved_across_consecutive_runs() {
    let dir = TempDir::new().unwrap();
    let test_file = write_failing_fixture(&dir, "runs-preserved.tarn.yaml");

    let first = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let first_stderr = String::from_utf8_lossy(&first.stderr).to_string();
    let first_run_id = first_stderr
        .lines()
        .find_map(|l| l.strip_prefix("run id: "))
        .unwrap()
        .trim()
        .to_string();

    // Sleep enough to drift past any same-second collision window,
    // though the random suffix also prevents collision.
    std::thread::sleep(std::time::Duration::from_millis(1100));

    let second = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let second_stderr = String::from_utf8_lossy(&second.stderr).to_string();
    let second_run_id = second_stderr
        .lines()
        .find_map(|l| l.strip_prefix("run id: "))
        .unwrap()
        .trim()
        .to_string();

    assert_ne!(first_run_id, second_run_id, "run ids must differ");

    let first_dir = dir.path().join(".tarn").join("runs").join(&first_run_id);
    let second_dir = dir.path().join(".tarn").join("runs").join(&second_run_id);
    assert!(
        first_dir.join("report.json").is_file(),
        "first run's report must survive the second run"
    );
    assert!(
        second_dir.join("report.json").is_file(),
        "second run must have its own report"
    );
}

/// The legacy `.tarn/last-run.json` pointer must always mirror the
/// latest run's `report.json`.
#[test]
fn last_run_pointer_mirrors_most_recent_run_dir() {
    let dir = TempDir::new().unwrap();
    let test_file = write_failing_fixture(&dir, "runs-pointer.tarn.yaml");

    let output = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let run_id = stderr
        .lines()
        .find_map(|l| l.strip_prefix("run id: "))
        .unwrap()
        .trim()
        .to_string();

    let run_report = dir
        .path()
        .join(".tarn")
        .join("runs")
        .join(&run_id)
        .join("report.json");
    let pointer = dir.path().join(".tarn").join("last-run.json");
    assert!(run_report.is_file());
    assert!(pointer.is_file());

    let run_body = fs::read_to_string(&run_report).unwrap();
    let pointer_body = fs::read_to_string(&pointer).unwrap();
    assert_eq!(
        run_body, pointer_body,
        "last-run.json pointer must be a byte-for-byte copy of the archived report"
    );
}

/// `--no-last-run-json` must suppress both the pointer and the
/// immutable archive — the user asked for a transient run.
#[test]
fn no_last_run_json_suppresses_run_dir_and_pointer() {
    let dir = TempDir::new().unwrap();
    let test_file = write_failing_fixture(&dir, "runs-optout.tarn.yaml");

    let output = tarn()
        .args(["run", &test_file, "--no-last-run-json"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(3));
    assert!(
        !dir.path().join(".tarn").join("last-run.json").exists(),
        "pointer must stay suppressed"
    );
    let runs_root = dir.path().join(".tarn").join("runs");
    if runs_root.exists() {
        let mut entries = fs::read_dir(&runs_root).unwrap();
        assert!(
            entries.next().is_none(),
            "runs dir must be empty under --no-last-run-json"
        );
    }
}

// ============================================================
// NAZ-401: summary.json and failures.json triage artifacts
// ============================================================

fn write_passing_fixture(dir: &TempDir, name: &str, base_url: &str) -> String {
    write_test_file(
        dir,
        name,
        &format!(
            r#"
name: Triage passing
tests:
  happy:
    steps:
      - name: health
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
"#,
            base = base_url
        ),
    )
}

fn run_id_from_stderr(stderr: &str) -> String {
    stderr
        .lines()
        .find_map(|l| l.strip_prefix("run id: "))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| panic!("expected `run id:` line on stderr; got: {stderr}"))
}

/// A passing run must still emit `summary.json` (with zero failures) and
/// `failures.json` (with an empty array) so tooling can always find the
/// artifacts without conditional discovery logic.
#[test]
fn summary_and_failures_emitted_on_passing_run() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_passing_fixture(&dir, "triage-pass.tarn.yaml", &server.base_url());

    let output = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));

    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let run_id = run_id_from_stderr(&stderr);
    let run_dir = dir.path().join(".tarn").join("runs").join(&run_id);

    let summary_path = run_dir.join("summary.json");
    let failures_path = run_dir.join("failures.json");
    assert!(summary_path.is_file(), "summary.json must exist in run dir");
    assert!(
        failures_path.is_file(),
        "failures.json must exist in run dir"
    );

    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(&summary_path).unwrap()).unwrap();
    assert_eq!(summary["exit_code"], 0);
    assert_eq!(summary["run_id"].as_str(), Some(run_id.as_str()));
    assert_eq!(summary["failed"]["files"], 0);
    assert_eq!(summary["failed"]["tests"], 0);
    assert_eq!(summary["failed"]["steps"], 0);
    assert!(summary["failed_files"].as_array().unwrap().is_empty());
    assert_eq!(summary["totals"]["files"], 1);
    assert!(summary["totals"]["steps"].as_u64().unwrap() >= 1);

    let failures: serde_json::Value =
        serde_json::from_slice(&fs::read(&failures_path).unwrap()).unwrap();
    assert_eq!(failures["run_id"].as_str(), Some(run_id.as_str()));
    assert!(failures["failures"].as_array().unwrap().is_empty());
}

/// A failing run populates `failures.json` with per-step entries that
/// include request method/url, response status, and a body excerpt —
/// the triage surface required by the acceptance criteria.
#[test]
fn failures_json_carries_request_response_and_counts() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "triage-fail.tarn.yaml",
        &format!(
            r#"
name: Triage failing
tests:
  happy:
    steps:
      - name: health
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 999
"#,
            base = server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));

    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let run_id = run_id_from_stderr(&stderr);
    let run_dir = dir.path().join(".tarn").join("runs").join(&run_id);

    let summary: serde_json::Value =
        serde_json::from_slice(&fs::read(run_dir.join("summary.json")).unwrap()).unwrap();
    assert_eq!(summary["exit_code"], 1);
    assert_eq!(summary["failed"]["files"], 1);
    assert_eq!(summary["failed"]["tests"], 1);
    assert_eq!(summary["failed"]["steps"], 1);
    let failed_files = summary["failed_files"].as_array().unwrap();
    assert_eq!(failed_files.len(), 1);
    assert!(
        failed_files[0]
            .as_str()
            .unwrap()
            .ends_with("triage-fail.tarn.yaml"),
        "failed_files should list the failing test file"
    );

    let failures: serde_json::Value =
        serde_json::from_slice(&fs::read(run_dir.join("failures.json")).unwrap()).unwrap();
    let entries = failures["failures"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry["test"], "happy");
    assert_eq!(entry["step"], "health");
    assert_eq!(entry["failure_category"], "assertion_failed");
    assert_eq!(entry["request"]["method"], "GET");
    assert!(entry["request"]["url"]
        .as_str()
        .unwrap()
        .ends_with("/health"));
    let status = entry["response"]["status"].as_u64().unwrap();
    assert_eq!(status, 200);
    assert!(entry["response"]["body_excerpt"].is_string());
    assert!(
        entry["message"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("status"),
        "message should describe the failure"
    );
}

/// The workspace pointer files must mirror the archive byte-for-byte,
/// same invariant `.tarn/last-run.json` holds for `report.json`.
#[test]
fn summary_and_failures_pointers_mirror_run_dir() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_passing_fixture(&dir, "triage-pointer.tarn.yaml", &server.base_url());

    let output = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));

    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let run_id = run_id_from_stderr(&stderr);
    let run_dir = dir.path().join(".tarn").join("runs").join(&run_id);
    let pointer_dir = dir.path().join(".tarn");

    for name in ["summary.json", "failures.json"] {
        let archive = fs::read(run_dir.join(name)).unwrap();
        let pointer = fs::read(pointer_dir.join(name)).unwrap();
        assert_eq!(
            archive, pointer,
            "{name} pointer must be a byte-for-byte copy of the archived artifact",
        );
    }
}

/// `--no-last-run-json` must suppress `summary.json` and `failures.json`
/// in both the run directory and the workspace pointer, matching the
/// existing behavior for `last-run.json` and the run dir itself.
#[test]
fn no_last_run_json_suppresses_summary_and_failures() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "triage-optout.tarn.yaml",
        &format!(
            r#"
name: Triage opt-out
tests:
  happy:
    steps:
      - name: list
        request:
          method: GET
          url: "{base}/users"
        assert:
          status: 999
"#,
            base = server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file, "--no-last-run-json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));

    assert!(
        !dir.path().join(".tarn").join("summary.json").exists(),
        "pointer summary.json must stay suppressed"
    );
    assert!(
        !dir.path().join(".tarn").join("failures.json").exists(),
        "pointer failures.json must stay suppressed"
    );

    let runs_root = dir.path().join(".tarn").join("runs");
    if runs_root.exists() {
        let mut entries = fs::read_dir(&runs_root).unwrap();
        assert!(
            entries.next().is_none(),
            "runs dir must stay empty under --no-last-run-json",
        );
    }
}

/// Long response bodies must be truncated past ~500 chars with a
/// marker so `failures.json` stays triage-sized.
#[test]
fn failures_json_truncates_long_body_excerpt() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    // /users returns an array large enough to overflow the excerpt cap.
    let test_file = write_test_file(
        &dir,
        "triage-truncate.tarn.yaml",
        &format!(
            r#"
name: Triage truncate
tests:
  happy:
    steps:
      - name: list
        request:
          method: GET
          url: "{base}/large"
        assert:
          status: 999
"#,
            base = server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let run_id = run_id_from_stderr(&stderr);
    let run_dir = dir.path().join(".tarn").join("runs").join(&run_id);

    let failures: serde_json::Value =
        serde_json::from_slice(&fs::read(run_dir.join("failures.json")).unwrap()).unwrap();
    let entries = failures["failures"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    let excerpt = entries[0]["response"]["body_excerpt"]
        .as_str()
        .expect("body_excerpt should be populated");
    assert!(
        excerpt.contains("…[truncated,"),
        "long body must carry truncation marker, got: {}",
        excerpt
    );
}

// ============================================================
// NAZ-240 / NAZ-349 / NAZ-244: compact, llm, verbose-responses
// ============================================================

fn write_mixed_suite(dir: &TempDir, server: &DemoServer) -> String {
    write_test_file(
        dir,
        "mixed.tarn.yaml",
        &format!(
            r#"
name: Mixed suite
tests:
  happy:
    steps:
      - name: healthy
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
  broken:
    steps:
      - name: wrong status
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 418
"#,
            base = server.base_url()
        ),
    )
}

#[test]
fn compact_format_renders_header_and_fail_line() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_mixed_suite(&dir, &server);

    let output = tarn()
        .args(["run", &test_file, "--format", "compact"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("tarn: 1 file, 2 tests, 1/2 steps passed"),
        "header should summarise files/tests/steps: {}",
        stdout
    );
    assert!(
        stdout.contains("FAIL:"),
        "failure line expected in compact output: {}",
        stdout
    );
    // Grouping uses the actual status from the response, so a
    // `status: 418` assertion failing against a real 200 surfaces as
    // `HTTP 200: N`. That is deliberate — readers want to bucket by
    // what the server really did, not what the test expected.
    assert!(
        stdout.contains("HTTP 200: 1"),
        "trailing group summary expected: {}",
        stdout
    );
}

#[test]
fn compact_format_with_only_failed_hides_passing_files() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    // Two files: one fully passing, one failing
    let ok = write_test_file(
        &dir,
        "ok.tarn.yaml",
        &format!(
            r#"
name: ok
steps:
  - name: ping
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );
    let bad = write_test_file(
        &dir,
        "bad.tarn.yaml",
        &format!(
            r#"
name: bad
steps:
  - name: wrong
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 500
"#,
            base = server.base_url()
        ),
    );

    // `tarn run` takes a single path; the directory contains both
    // files, so let discovery pick them up.
    let _ = (ok, bad);
    let output = tarn()
        .args([
            "run",
            dir.path().to_str().unwrap(),
            "--format",
            "compact",
            "--only-failed",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("ok.tarn.yaml"), "got: {}", stdout);
    assert!(stdout.contains("bad.tarn.yaml"), "got: {}", stdout);
}

#[test]
fn llm_format_first_line_is_grep_friendly() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_mixed_suite(&dir, &server);

    let output = tarn()
        .args(["run", &test_file, "--format", "llm"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let first = stdout.lines().next().unwrap();
    assert!(
        first.starts_with("tarn: FAIL 1/2 steps, 1 failed, 1 file,"),
        "first line must be grep-friendly, got: {}",
        first
    );
    assert!(
        stdout.contains("FAIL "),
        "failure block missing in llm output: {}",
        stdout
    );
    assert!(
        stdout.contains("failure summary:"),
        "trailing summary missing: {}",
        stdout
    );
}

#[test]
fn llm_format_auto_selected_when_no_format_and_piped() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "auto.tarn.yaml",
        &format!(
            r#"
name: Auto llm
steps:
  - name: ping
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );

    // assert_cmd always captures stdout, so stdout is not a TTY. Without
    // `--format`, the run must pick `llm`.
    let output = tarn().args(["run", &test_file]).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let first = stdout.lines().next().unwrap();
    assert!(
        first.starts_with("tarn: PASS 1/1 steps"),
        "piped default should be llm, got: {}",
        first
    );
}

#[test]
fn verbose_responses_embeds_body_on_passing_step_in_json() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "vr.tarn.yaml",
        &format!(
            r#"
name: Verbose responses
steps:
  - name: healthy
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );

    let report_path = dir.path().join("out.json");
    let output = tarn()
        .args([
            "run",
            &test_file,
            "--verbose-responses",
            "--format",
            &format!("json={}", report_path.display()),
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));

    let content = fs::read_to_string(&report_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
    // A file written with top-level `steps:` is rendered as a synthetic
    // test whose name is the file name, so the path is
    // files[0].tests[0].steps[0].
    let step = &parsed["files"][0]["tests"][0]["steps"][0];
    assert!(
        step["response"].is_object(),
        "passing step should include response when --verbose-responses is set: {}",
        parsed
    );
    assert!(step["response"]["body"].is_object() || step["response"]["body"].is_string());
}

#[test]
fn step_level_debug_true_embeds_body_without_global_flag() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "debug.tarn.yaml",
        &format!(
            r#"
name: Debug step
tests:
  t:
    steps:
      - name: debug step
        debug: true
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
      - name: plain step
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
"#,
            base = server.base_url()
        ),
    );

    let report_path = dir.path().join("out.json");
    let output = tarn()
        .args([
            "run",
            &test_file,
            "--format",
            &format!("json={}", report_path.display()),
        ])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}\nstdout: {}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );

    let content = fs::read_to_string(&report_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
    let steps = &parsed["files"][0]["tests"][0]["steps"];

    // `debug: true` step retains response_info...
    assert!(
        steps[0]["response"].is_object(),
        "debug:true step should embed response: {}",
        steps
    );
    // ...the plain sibling does not (global flag not set, step not debug).
    assert!(
        steps[1].get("response").is_none(),
        "plain step should not embed response: {}",
        steps
    );
}

#[test]
fn max_body_truncates_response_body_with_marker() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "trunc.tarn.yaml",
        &format!(
            r#"
name: Truncation
steps:
  - name: fat body
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );

    let report_path = dir.path().join("out.json");
    let output = tarn()
        .args([
            "run",
            &test_file,
            "--verbose-responses",
            "--max-body",
            "4",
            "--format",
            &format!("json={}", report_path.display()),
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));

    let content = fs::read_to_string(&report_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
    let body = &parsed["files"][0]["tests"][0]["steps"][0]["response"]["body"];
    // Body must be a string containing the truncation marker once we
    // capped at 4 bytes — /health returns a multi-field JSON object.
    let as_str = body.as_str().unwrap_or_default();
    assert!(
        as_str.contains("<truncated:"),
        "expected truncation marker, got: {:?}",
        body
    );
}

#[test]
fn summary_subcommand_round_trips_last_run_json() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "summary.tarn.yaml",
        &format!(
            r#"
name: Summary round-trip
tests:
  t:
    steps:
      - name: ok
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
      - name: bad
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 418
"#,
            base = server.base_url()
        ),
    );

    let report_path = dir.path().join("run.json");
    let _ = tarn()
        .args([
            "run",
            &test_file,
            "--format",
            &format!("json={}", report_path.display()),
        ])
        .output()
        .unwrap();
    assert!(report_path.is_file());

    let output = tarn()
        .args(["summary", &report_path.display().to_string()])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.starts_with("tarn: FAIL 1/2 steps, 1 failed, 1 file,"),
        "summary should emit llm first line, got: {}",
        stdout
    );
    assert!(
        stdout.contains("failure summary:"),
        "summary block missing: {}",
        stdout
    );
}

#[test]
fn summary_subcommand_accepts_stdin() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "stdin.tarn.yaml",
        &format!(
            r#"
name: stdin summary
steps:
  - name: ok
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );

    // Produce a JSON report.
    let output = tarn()
        .args(["run", &test_file, "--format", "json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let report = String::from_utf8(output.stdout).unwrap();

    let mut child = std::process::Command::new(tarn().get_program())
        .args(["summary", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(report.as_bytes())
        .unwrap();
    let done = child.wait_with_output().unwrap();
    assert_eq!(done.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&done.stdout);
    assert!(
        stdout.starts_with("tarn: PASS 1/1 steps"),
        "stdin summary failed: {}",
        stdout
    );
}

// ============================================================================
// NAZ-256 Req A: --test-filter and --step-filter shorthand flags
// ============================================================================

#[test]
fn test_filter_runs_only_the_named_test() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = select_fixture_file(&dir, &server.base_url());

    let output = tarn()
        .args([
            "run",
            &file,
            "--test-filter",
            "login",
            "--format",
            "json",
            "--no-progress",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let tests = parsed["files"][0]["tests"].as_array().unwrap();
    assert_eq!(tests.len(), 1);
    assert_eq!(tests[0]["name"], "login");
}

#[test]
fn step_filter_by_numeric_index_runs_single_step() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = select_fixture_file(&dir, &server.base_url());

    let output = tarn()
        .args([
            "run",
            &file,
            "--test-filter",
            "login",
            "--step-filter",
            "0",
            "--format",
            "json",
            "--no-progress",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let steps = parsed["files"][0]["tests"][0]["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0]["name"], "step one");
}

#[test]
fn step_filter_by_name_runs_single_step() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = select_fixture_file(&dir, &server.base_url());

    let output = tarn()
        .args([
            "run",
            &file,
            "--test-filter",
            "login",
            "--step-filter",
            "step two",
            "--format",
            "json",
            "--no-progress",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let steps = parsed["files"][0]["tests"][0]["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 1);
    assert_eq!(steps[0]["name"], "step two");
}

#[test]
fn last_run_json_is_augmented_with_args_env_working_directory() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = select_fixture_file(&dir, &server.base_url());

    let output = tarn()
        .current_dir(dir.path())
        .args(["run", &file, "--no-progress"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));

    let artifact = dir.path().join(".tarn").join("last-run.json");
    assert!(artifact.exists(), "last-run.json must exist");
    let raw = std::fs::read_to_string(&artifact).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();

    assert!(parsed["args"].is_array(), "args should be an array");
    assert_eq!(parsed["env_name"], serde_json::Value::Null);
    assert!(
        parsed["working_directory"].is_string(),
        "working_directory should be a string"
    );
    assert!(parsed["start_time"].is_string());
    assert!(parsed["end_time"].is_string());
}

// ============================================================================
// NAZ-402: tarn failures — root-cause grouping and cascade suppression
// ============================================================================

/// Running `tarn failures --format json` after a failing run must
/// group the failures and render the documented envelope.
#[test]
fn failures_subcommand_groups_failures_from_latest_run() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "grouping.tarn.yaml",
        &format!(
            r#"
name: Grouping
tests:
  t:
    steps:
      - name: bad
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 418
"#,
            base = server.base_url()
        ),
    );

    let run = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(1));

    let output = tarn()
        .args(["failures", "--format", "json", "--no-color"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));

    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["total_failures"], 1);
    assert_eq!(parsed["total_cascades"], 0);
    let groups = parsed["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    let fp = groups[0]["fingerprint"].as_str().unwrap();
    assert!(
        fp.starts_with("status:418:200:GET:"),
        "unexpected fingerprint: {}",
        fp
    );
    assert_eq!(groups[0]["occurrences"], 1);
    assert_eq!(groups[0]["root_cause"]["step"], "bad");
}

/// `tarn failures --run <id>` must read `.tarn/runs/<id>/failures.json`
/// directly, so the user can triage any historical run, not just the
/// latest one.
#[test]
fn failures_subcommand_loads_specific_run_by_id() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "by-run.tarn.yaml",
        &format!(
            r#"
name: By run id
steps:
  - name: bad
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 599
"#,
            base = server.base_url()
        ),
    );

    let run = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&run.stderr).to_string();
    let run_id = run_id_from_stderr(&stderr);

    let output = tarn()
        .args([
            "failures",
            "--run",
            &run_id,
            "--format",
            "json",
            "--no-color",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(parsed["run_id"].as_str(), Some(run_id.as_str()));
    assert!(parsed["source"]
        .as_str()
        .unwrap()
        .contains(&format!(".tarn/runs/{}/failures.json", run_id)));
    assert_eq!(parsed["total_failures"], 1);
}

/// A nonexistent `--run` id must exit 2 with a clear message rather
/// than silently falling back to the latest run.
#[test]
fn failures_subcommand_unknown_run_id_exits_two() {
    let dir = TempDir::new().unwrap();
    // Seed `.tarn/` so the workspace is recognized as a tarn project.
    fs::create_dir_all(dir.path().join(".tarn")).unwrap();
    fs::write(dir.path().join("tarn.config.yaml"), "").unwrap();

    let output = tarn()
        .args(["failures", "--run", "does-not-exist", "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("does-not-exist") && stderr.contains("failures.json"),
        "error should reference the missing run and artifact: {}",
        stderr
    );
}

/// A passing run leaves `failures.json` populated with an empty list;
/// `tarn failures` on it must exit 0 and report no failures.
#[test]
fn failures_subcommand_exits_zero_when_no_failures() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "clean.tarn.yaml",
        &format!(
            r#"
name: Clean run
steps:
  - name: ok
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );

    let run = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(0));

    let output = tarn()
        .args(["failures", "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(parsed["total_failures"], 0);
    assert!(parsed["groups"].as_array().unwrap().is_empty());
}

/// A cascade failure must be counted in `total_cascades` and surface
/// as a `blocked_steps` entry on the upstream group rather than as a
/// second occurrence — this is the core promise of the command.
#[test]
fn failures_subcommand_collapses_cascade_fallout_under_root_cause() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "cascade-failures.tarn.yaml",
        &format!(
            r#"
name: Cascade skip
env:
  base_url: "{base}"
steps:
  - name: capture missing id
    request:
      method: GET
      url: "{{{{ env.base_url }}}}/health"
    capture:
      user_id: "$.nonexistent"
    assert:
      status: 200
  - name: uses failed capture
    request:
      method: GET
      url: "{{{{ env.base_url }}}}/users/{{{{ capture.user_id }}}}"
    assert:
      status: 200
  - name: also uses failed capture
    request:
      method: GET
      url: "{{{{ env.base_url }}}}/users/{{{{ capture.user_id }}}}"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );

    let run = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    // Capture error exits with 1; cascade skips do not escalate further.
    assert_eq!(run.status.code(), Some(1));

    let output = tarn()
        .args(["failures", "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert!(
        parsed["total_cascades"].as_u64().unwrap() >= 2,
        "expected at least two cascades, got: {}",
        parsed
    );
    let groups = parsed["groups"].as_array().unwrap();
    // Root cause has exactly one occurrence; cascades do not inflate it.
    let root_group = groups
        .iter()
        .find(|g| g["root_cause"]["step"] == "capture missing id")
        .expect("root-cause group present");
    assert_eq!(root_group["occurrences"], 1);
    let blocked = root_group["blocked_steps"].as_array().unwrap();
    let blocked_names: Vec<&str> = blocked
        .iter()
        .map(|b| b["step"].as_str().unwrap())
        .collect();
    assert!(
        blocked_names.contains(&"uses failed capture")
            && blocked_names.contains(&"also uses failed capture"),
        "both downstream skips must surface as blocked_steps: {:?}",
        blocked_names
    );
}

// ============================================================================
// NAZ-403: tarn rerun — rerun the failing subset of a prior run
// ============================================================================

/// Read the "status" string (PASSED / FAILED) out of a `.tarn/last-run.json`
/// report so tests can assert on the rerun's shape without pulling in the
/// full `RunResult` deserializer.
fn read_last_run_report(dir: &std::path::Path) -> serde_json::Value {
    let path = dir.join(".tarn").join("last-run.json");
    let raw =
        std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read {}: {}", path.display(), e));
    serde_json::from_slice(&raw).unwrap()
}

/// Count failing tests in `.tarn/runs/<run_id>/report.json`.
fn count_executed_tests(report: &serde_json::Value) -> usize {
    report["files"]
        .as_array()
        .map(|files| {
            files
                .iter()
                .map(|f| f["tests"].as_array().map(|t| t.len()).unwrap_or(0))
                .sum()
        })
        .unwrap_or(0)
}

/// Running `tarn rerun --failed` after a mixed pass/fail run reruns only
/// the failing test, announces the selection on stderr, stamps the
/// source run id onto `rerun_source`, and produces a fresh run archive.
#[test]
fn rerun_failed_only_reruns_failing_tests_from_latest_run() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    // Mixed suite: one passing, one failing test in the same file. The
    // rerun must pick up only the failing one.
    let test_file = write_test_file(
        &dir,
        "mixed.tarn.yaml",
        &format!(
            r#"
name: Mixed suite
env:
  base_url: "{base}"
tests:
  happy:
    steps:
      - name: health ok
        request:
          method: GET
          url: "{{{{ env.base_url }}}}/health"
        assert:
          status: 200
  sad:
    steps:
      - name: health bad
        request:
          method: GET
          url: "{{{{ env.base_url }}}}/health"
        assert:
          status: 418
"#,
            base = server.base_url()
        ),
    );

    let first = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(1));
    let first_stderr = String::from_utf8_lossy(&first.stderr).to_string();
    let first_run_id = run_id_from_stderr(&first_stderr);

    let rerun = tarn()
        .args(["rerun", "--failed"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(rerun.status.code(), Some(1));
    let rerun_stderr = String::from_utf8_lossy(&rerun.stderr).to_string();

    assert!(
        rerun_stderr.contains("rerun: selected 1 test from run"),
        "expected announcement header, got: {}",
        rerun_stderr
    );
    assert!(
        rerun_stderr.contains("::sad"),
        "expected `::sad` in selection bullet list, got: {}",
        rerun_stderr
    );
    assert!(
        !rerun_stderr.contains("::happy"),
        "passing test must not be in the rerun selection: {}",
        rerun_stderr
    );

    let new_run_id = run_id_from_stderr(&rerun_stderr);
    assert_ne!(new_run_id, first_run_id, "rerun must mint a fresh run_id");

    // Original archive is preserved.
    assert!(
        dir.path()
            .join(".tarn")
            .join("runs")
            .join(&first_run_id)
            .is_dir(),
        "original run archive must persist across rerun"
    );

    // New archive exists and only executed the failing test.
    let new_report_path = dir
        .path()
        .join(".tarn")
        .join("runs")
        .join(&new_run_id)
        .join("report.json");
    assert!(new_report_path.is_file());
    let new_report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&new_report_path).unwrap()).unwrap();
    assert_eq!(
        count_executed_tests(&new_report),
        1,
        "rerun must execute exactly one test, got: {}",
        new_report
    );

    // rerun_source provenance is stamped onto the report.
    let rerun_src = &new_report["rerun_source"];
    assert_eq!(rerun_src["run_id"].as_str(), Some(first_run_id.as_str()));
    assert_eq!(rerun_src["selected_count"], 1);
    assert!(rerun_src["source_path"]
        .as_str()
        .unwrap()
        .ends_with(".tarn/failures.json"));

    // summary.json also gets the source stamp.
    let summary_path = dir
        .path()
        .join(".tarn")
        .join("runs")
        .join(&new_run_id)
        .join("summary.json");
    let summary: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&summary_path).unwrap()).unwrap();
    assert_eq!(summary["rerun_source"]["run_id"], first_run_id);

    // Pointer at `.tarn/last-run.json` is refreshed to the rerun.
    let pointer = read_last_run_report(dir.path());
    assert_eq!(pointer["run_id"].as_str(), Some(new_run_id.as_str()));
    assert_eq!(pointer["rerun_source"]["run_id"], first_run_id);
}

/// `tarn rerun --failed --run <id>` loads the specified archive instead
/// of the latest pointer, which lets the user replay an older run after
/// a subsequent run has overwritten the pointer.
#[test]
fn rerun_failed_with_explicit_run_id_uses_archive() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let failing = write_test_file(
        &dir,
        "failing.tarn.yaml",
        &format!(
            r#"
name: Failing
steps:
  - name: boom
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 599
"#,
            base = server.base_url()
        ),
    );
    let passing = write_test_file(
        &dir,
        "passing.tarn.yaml",
        &format!(
            r#"
name: Passing
steps:
  - name: ok
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );

    // Run the failing suite first, then the passing one. The latest
    // pointer now points at a clean run, but the failing run's archive
    // must still be reachable via `--run <id>`.
    let first = tarn()
        .args(["run", &failing])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(1));
    let failing_run_id = run_id_from_stderr(&String::from_utf8_lossy(&first.stderr));

    let second = tarn()
        .args(["run", &passing])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(second.status.code(), Some(0));

    let rerun = tarn()
        .args(["rerun", "--failed", "--run", &failing_run_id])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(rerun.status.code(), Some(1));
    let rerun_stderr = String::from_utf8_lossy(&rerun.stderr).to_string();
    assert!(
        rerun_stderr.contains(&format!("from run {}", failing_run_id)),
        "expected explicit run id in announcement, got: {}",
        rerun_stderr
    );

    let new_run_id = run_id_from_stderr(&rerun_stderr);
    let new_report: serde_json::Value = serde_json::from_slice(
        &std::fs::read(
            dir.path()
                .join(".tarn")
                .join("runs")
                .join(&new_run_id)
                .join("report.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(new_report["rerun_source"]["run_id"], failing_run_id);
    assert!(new_report["rerun_source"]["source_path"]
        .as_str()
        .unwrap()
        .contains(&format!(".tarn/runs/{}/failures.json", failing_run_id)));
}

/// An unknown `--run <id>` must exit 2 with a clear error, not silently
/// fall back to the latest run (which could produce surprising reruns).
#[test]
fn rerun_with_unknown_run_id_exits_two() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join(".tarn")).unwrap();
    std::fs::write(dir.path().join("tarn.config.yaml"), "").unwrap();

    let output = tarn()
        .args(["rerun", "--failed", "--run", "does-not-exist"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("does-not-exist") || stderr.contains("failures.json"),
        "error should reference the missing archive: {}",
        stderr
    );
}

/// A source run where every test passed has no failing subset to rerun.
/// The command must exit 0 and MUST NOT create an empty run artifact,
/// so `.tarn/runs/` remains a faithful record of "runs that did work."
#[test]
fn rerun_on_clean_source_exits_zero_without_new_artifacts() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "clean.tarn.yaml",
        &format!(
            r#"
name: Clean
steps:
  - name: ok
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );

    let first = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(0));

    let runs_dir = dir.path().join(".tarn").join("runs");
    let runs_before: Vec<_> = std::fs::read_dir(&runs_dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|d| d.file_name()))
        .collect();
    assert_eq!(runs_before.len(), 1, "exactly one archive after first run");

    let rerun = tarn()
        .args(["rerun", "--failed"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(rerun.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&rerun.stderr);
    assert!(
        stderr.contains("no failing tests to rerun"),
        "expected the 'no failures to rerun' message, got: {}",
        stderr
    );
    assert!(
        !stderr.contains("run id:"),
        "must not create a new run archive: {}",
        stderr
    );

    let runs_after: Vec<_> = std::fs::read_dir(&runs_dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|d| d.file_name()))
        .collect();
    assert_eq!(
        runs_after, runs_before,
        "`.tarn/runs/` must be unchanged when there is nothing to rerun"
    );
}

/// `tarn rerun` without `--failed` is an error: we refuse to silently
/// run the full suite because the subcommand's name implies a subset.
#[test]
fn rerun_without_failed_flag_exits_two() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join(".tarn")).unwrap();
    std::fs::write(dir.path().join("tarn.config.yaml"), "").unwrap();

    let output = tarn()
        .args(["rerun"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--failed"),
        "error must hint at the required flag: {}",
        stderr
    );
}

// ============================================================================
// NAZ-405: tarn inspect + tarn diff — drill-down and run comparison
// ============================================================================

/// Run a mixed pass/fail workload and inspect the resulting archive at
/// the run level. The JSON output must carry the expected counts and
/// list the failing file so a caller can drill down without opening the
/// full report.
#[test]
fn inspect_run_level_json_reports_failed_file_and_counts() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "mixed.tarn.yaml",
        &format!(
            r#"
name: Mixed
env:
  base_url: "{base}"
tests:
  happy:
    steps:
      - name: health_ok
        request:
          method: GET
          url: "{{{{ env.base_url }}}}/health"
        assert:
          status: 200
  sad:
    steps:
      - name: health_bad
        request:
          method: GET
          url: "{{{{ env.base_url }}}}/health"
        assert:
          status: 418
"#,
            base = server.base_url()
        ),
    );

    let first = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(1));
    let run_id = run_id_from_stderr(&String::from_utf8_lossy(&first.stderr));

    let inspect = tarn()
        .args(["inspect", &run_id, "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(inspect.status.code(), Some(0));
    let view: serde_json::Value = serde_json::from_slice(&inspect.stdout).unwrap();
    assert_eq!(view["target"], "run");
    assert_eq!(view["run_id"], run_id);
    assert_eq!(view["failed"]["tests"], 1);
    assert_eq!(view["failed"]["files"], 1);
    let failed_files = view["failed_files"].as_array().unwrap();
    assert_eq!(failed_files.len(), 1);
    assert!(failed_files[0]["file"]
        .as_str()
        .unwrap()
        .ends_with("mixed.tarn.yaml"));
}

/// `tarn inspect <id> FILE::TEST::STEP` must surface the step's
/// request, response, and assertion details — the canonical "open a
/// failing step without parsing the whole report" path from the
/// acceptance criteria.
#[test]
fn inspect_step_level_exposes_request_response_and_assertions() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "bad.tarn.yaml",
        &format!(
            r#"
name: Bad
env:
  base_url: "{base}"
tests:
  sad:
    steps:
      - name: boom
        request:
          method: GET
          url: "{{{{ env.base_url }}}}/health"
        assert:
          status: 418
"#,
            base = server.base_url()
        ),
    );

    let first = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(1));
    let run_id = run_id_from_stderr(&String::from_utf8_lossy(&first.stderr));

    let inspect = tarn()
        .args([
            "inspect",
            &run_id,
            &format!("{}::sad::boom", test_file),
            "--format",
            "json",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(inspect.status.code(), Some(0));
    let view: serde_json::Value = serde_json::from_slice(&inspect.stdout).unwrap();
    assert_eq!(view["target"], "step");
    assert_eq!(view["step"]["status"], "FAILED");
    assert_eq!(view["step"]["request"]["method"], "GET");
    assert_eq!(view["step"]["response"]["status"], 200);
    let asserts = view["step"]["assertions"].as_array().unwrap();
    assert!(asserts.iter().any(|a| a["assertion"] == "status"));
    assert_eq!(view["step"]["failure_category"], "assertion_failed");
}

/// `tarn inspect last` must resolve to the most recent archive so the
/// user can drill down without copy-pasting a run id.
#[test]
fn inspect_last_alias_targets_most_recent_archive() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "ok.tarn.yaml",
        &format!(
            r#"
name: Ok
steps:
  - name: ok
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );
    let run = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(0));
    let run_id = run_id_from_stderr(&String::from_utf8_lossy(&run.stderr));

    let inspect = tarn()
        .args(["inspect", "last", "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(inspect.status.code(), Some(0));
    let view: serde_json::Value = serde_json::from_slice(&inspect.stdout).unwrap();
    assert_eq!(view["run_id"], run_id);
}

/// An unknown run id must exit 2 rather than silently falling back to
/// the latest archive — otherwise automation that passes a stale id
/// would inspect a different run without knowing it.
#[test]
fn inspect_unknown_run_id_exits_two() {
    let dir = TempDir::new().unwrap();
    std::fs::create_dir_all(dir.path().join(".tarn")).unwrap();
    std::fs::write(dir.path().join("tarn.config.yaml"), "").unwrap();
    let output = tarn()
        .args(["inspect", "bogus-id"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("bogus-id") || stderr.contains("unknown run id"),
        "error must point at the bad id: {}",
        stderr
    );
}

/// Given two runs where the 2nd fixes one failure, introduces a new
/// one, and keeps an existing one, `tarn diff` must classify each into
/// the right bucket (new / fixed / persistent). This matches the
/// "improved, regressed, or shifted" acceptance criterion.
#[test]
fn diff_classifies_new_fixed_and_persistent_failures() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();

    // Run A: two tests, one fails on /health (418), one fails asserting
    // a missing JSONPath on /health-ish response.
    let first_yaml = format!(
        r#"
name: A
env:
  base_url: "{base}"
tests:
  persistent_fail:
    steps:
      - name: persistent
        request:
          method: GET
          url: "{{{{ env.base_url }}}}/health"
        assert:
          status: 418
  fixed_later:
    steps:
      - name: soon_fixed
        request:
          method: GET
          url: "{{{{ env.base_url }}}}/health"
        assert:
          status: 419
"#,
        base = server.base_url()
    );
    let path_a = write_test_file(&dir, "suite.tarn.yaml", &first_yaml);
    let a = tarn()
        .args(["run", &path_a])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(a.status.code(), Some(1));
    let run_a = run_id_from_stderr(&String::from_utf8_lossy(&a.stderr));

    // Run B: the `fixed_later` test is now passing, a new failure is
    // introduced under `new_fail`, and `persistent_fail` still fails.
    let second_yaml = format!(
        r#"
name: B
env:
  base_url: "{base}"
tests:
  persistent_fail:
    steps:
      - name: persistent
        request:
          method: GET
          url: "{{{{ env.base_url }}}}/health"
        assert:
          status: 418
  fixed_later:
    steps:
      - name: soon_fixed
        request:
          method: GET
          url: "{{{{ env.base_url }}}}/health"
        assert:
          status: 200
  new_fail:
    steps:
      - name: freshly_broken
        request:
          method: GET
          url: "{{{{ env.base_url }}}}/health"
        assert:
          status: 420
"#,
        base = server.base_url()
    );
    std::fs::write(&path_a, second_yaml).unwrap();
    let b = tarn()
        .args(["run", &path_a])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(b.status.code(), Some(1));
    let run_b = run_id_from_stderr(&String::from_utf8_lossy(&b.stderr));

    let diff = tarn()
        .args(["diff", &run_a, &run_b, "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        diff.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&diff.stderr)
    );
    let view: serde_json::Value = serde_json::from_slice(&diff.stdout).unwrap();
    assert_eq!(view["from"]["run_id"], run_a);
    assert_eq!(view["to"]["run_id"], run_b);

    let new = view["new"].as_array().unwrap();
    let fixed = view["fixed"].as_array().unwrap();
    let persistent = view["persistent"].as_array().unwrap();
    assert_eq!(
        new.len(),
        1,
        "expected exactly one new failure group; view: {}",
        view
    );
    assert_eq!(
        fixed.len(),
        1,
        "expected exactly one fixed failure group; view: {}",
        view
    );
    assert_eq!(
        persistent.len(),
        1,
        "expected exactly one persistent failure group; view: {}",
        view
    );
    assert_eq!(
        view["totals_delta"]["failed_tests"], 0,
        "tests shifted but count stayed at 2 → delta is 0; view: {}",
        view
    );
}

/// `tarn diff last prev` must resolve both aliases against the
/// `.tarn/runs/` directory so users don't have to copy run ids.
#[test]
fn diff_last_prev_aliases_resolve_to_recent_archives() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "simple.tarn.yaml",
        &format!(
            r#"
name: simple
steps:
  - name: ok
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );
    let first = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(0));
    let run_a = run_id_from_stderr(&String::from_utf8_lossy(&first.stderr));

    // The run_id prefix is second-resolution, so back-to-back runs in
    // the same second would tiebreak by the random suffix. Sleep past
    // the boundary so lexical and chronological order agree and the
    // `prev` / `last` aliases map unambiguously to run_a / run_b.
    std::thread::sleep(Duration::from_millis(1100));
    let second = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(second.status.code(), Some(0));
    let run_b = run_id_from_stderr(&String::from_utf8_lossy(&second.stderr));
    assert!(
        run_b > run_a,
        "lexical order must track chronological order: a={} b={}",
        run_a,
        run_b
    );

    let diff = tarn()
        .args(["diff", "prev", "last", "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(diff.status.code(), Some(0));
    let view: serde_json::Value = serde_json::from_slice(&diff.stdout).unwrap();
    assert_eq!(view["from"]["run_id"], run_a);
    assert_eq!(view["to"]["run_id"], run_b);
}

// ============================================================================
// NAZ-404: tarn report — built-in concise rendering of persisted artifacts
// ============================================================================

/// A multi-failure run should exit 1 and the stdout should list each
/// root-cause group. This is the happy path for the "replace
/// parse-results.py" workflow.
#[test]
fn report_subcommand_renders_groups_from_latest_run() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    // Two distinct failures so we exercise group rendering rather than
    // a single-group special case.
    let test_file = write_test_file(
        &dir,
        "report-multi.tarn.yaml",
        &format!(
            r#"
name: Report multi
tests:
  a:
    steps:
      - name: bad1
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 418
  b:
    steps:
      - name: bad2
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 599
"#,
            base = server.base_url()
        ),
    );

    let run = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(1));

    let report = tarn()
        .args(["report", "--no-color"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(report.status.code(), Some(1));
    let stdout = String::from_utf8(report.stdout).unwrap();
    assert!(
        stdout.contains("FAIL") && stdout.contains("failures:"),
        "expected fail verdict + failures section, got: {}",
        stdout
    );
    // Two distinct fingerprints → two `●` group bullets.
    assert!(
        stdout.matches("●").count() >= 2,
        "expected at least two group bullets, got: {}",
        stdout
    );
}

/// `tarn report --run last` and `tarn report --run <id>` must read the
/// same archive and therefore produce identical output up to the
/// run-id label. This is the composition promise with NAZ-400's archive.
#[test]
fn report_subcommand_run_last_matches_explicit_run_id() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "report-by-id.tarn.yaml",
        &format!(
            r#"
name: Report by id
steps:
  - name: bad
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 599
"#,
            base = server.base_url()
        ),
    );

    let run = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(1));
    let run_id = run_id_from_stderr(&String::from_utf8_lossy(&run.stderr));

    let by_alias = tarn()
        .args(["report", "--run", "last", "--format", "json", "--no-color"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(by_alias.status.code(), Some(1));
    let by_id = tarn()
        .args(["report", "--run", &run_id, "--format", "json", "--no-color"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(by_id.status.code(), Some(1));

    assert_eq!(
        String::from_utf8(by_alias.stdout).unwrap(),
        String::from_utf8(by_id.stdout).unwrap(),
        "`--run last` must resolve to the same archive as the explicit run id",
    );
}

/// Passing an unknown run id must exit 2 with a clear message instead
/// of silently falling back to the latest run's artifacts.
#[test]
fn report_subcommand_unknown_run_id_exits_two() {
    let dir = TempDir::new().unwrap();
    // Seed `.tarn/` so the workspace is recognized as a tarn project.
    fs::create_dir_all(dir.path().join(".tarn")).unwrap();
    fs::write(dir.path().join("tarn.config.yaml"), "").unwrap();

    let output = tarn()
        .args(["report", "--run", "does-not-exist"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("does-not-exist"),
        "error should reference the missing run: {}",
        stderr
    );
}

/// A clean run's artifacts must drive a 0-exit concise report with the
/// correct totals and no failures section.
#[test]
fn report_subcommand_passing_run_exits_zero_with_totals_only() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "report-clean.tarn.yaml",
        &format!(
            r#"
name: Clean report
steps:
  - name: ok
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );

    let run = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(0));

    let report = tarn()
        .args(["report", "--format", "json", "--no-color"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(report.status.code(), Some(0));
    let stdout = String::from_utf8(report.stdout).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["exit_code"], 0);
    assert_eq!(parsed["failed"]["steps"], 0);
    assert_eq!(parsed["totals"]["steps"], 1);
    assert!(parsed["groups"].as_array().unwrap().is_empty());
    assert_eq!(parsed["groups_truncated"], false);
}

// --- NAZ-406: tarn lint --------------------------------------------------

/// A file with a TL001 smell (positional capture on a shared list
/// endpoint) must make `tarn lint` exit 1 and surface the rule id
/// in JSON output.
#[test]
fn lint_flags_positional_capture_on_shared_list_endpoint() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "smelly.tarn.yaml",
        r#"
name: smelly
steps:
  - name: list users
    request:
      method: GET
      url: "http://example.com/users"
    capture:
      first_id: "$[0].id"
"#,
    );

    let output = tarn()
        .args(["lint", &file, "--format", "json"])
        .output()
        .unwrap();

    assert_eq!(
        output.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(parsed["schema_version"], 1);
    assert_eq!(parsed["files_scanned"], 1);
    let findings = parsed["findings"].as_array().unwrap();
    assert!(
        findings.iter().any(|f| f["rule_id"] == "TL001"),
        "missing TL001 in {}",
        stdout
    );
}

/// A file whose only findings are `info`-level (TL008 hard-coded URL,
/// for instance) must pass `--severity error` with exit 0, because no
/// finding reaches the error bar.
#[test]
fn lint_exits_zero_when_threshold_is_above_available_findings() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "info-only.tarn.yaml",
        r#"
name: info-only
steps:
  - name: ping
    request:
      method: GET
      url: "https://api.example.com/health"
    assert:
      status: 200
"#,
    );

    tarn()
        .args(["lint", &file, "--severity", "error"])
        .assert()
        .code(0);
}

/// A clean file produces zero findings and exits 0.
#[test]
fn lint_is_silent_on_clean_file() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "clean.tarn.yaml",
        r#"
name: clean
steps:
  - name: ping
    request:
      method: GET
      url: "{{ env.base_url }}/health"
    assert:
      status: 200
"#,
    );

    let output = tarn()
        .args(["lint", &file, "--format", "json"])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(parsed["findings"].as_array().unwrap().len(), 0);
}

/// The JSON schema must round-trip through serde — the contract for
/// MCP / editor integrations downstream. We assert the key fields
/// are present with the expected types.
#[test]
fn lint_json_schema_is_stable() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "schema-check.tarn.yaml",
        r#"
name: schema-check
steps:
  - name: create user
    request:
      method: POST
      url: "http://example.com/users"
      body: { name: x }
    assert:
      body:
        "$.name": "x"
"#,
    );

    let output = tarn()
        .args(["lint", &file, "--format", "json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(parsed["schema_version"], 1);
    let findings = parsed["findings"].as_array().unwrap();
    assert!(!findings.is_empty());
    let f = &findings[0];
    assert!(f["rule_id"].is_string());
    assert!(f["severity"].is_string());
    assert!(f["file"].is_string());
    assert!(f["message"].is_string());
    // `line` and `step_path` are allowed to be null but the keys
    // must exist so downstream tools can key off them unconditionally.
    assert!(f.get("line").is_some());
    assert!(f.get("step_path").is_some());
    assert!(f.get("hint").is_some());
}

// ---------------------------------------------------------------------------
// NAZ-415: response-shape drift detection
// ---------------------------------------------------------------------------

/// Minimal HTTP server that serves the same JSON body for every request.
/// Used by the drift-detection tests so we can craft a specific response
/// shape without standing up the full demo-server.
struct FixedBodyServer {
    port: u16,
    running: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl FixedBodyServer {
    fn start(body: &'static str) -> Self {
        let (listener, port) = bind_ephemeral_listener();
        listener.set_nonblocking(true).unwrap();
        let running = Arc::new(AtomicBool::new(true));
        let running_for_thread = Arc::clone(&running);
        let thread = thread::spawn(move || {
            while running_for_thread.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // Drain the request headers (we ignore body).
                        let mut buf = Vec::new();
                        let mut chunk = [0u8; 1024];
                        loop {
                            match stream.read(&mut chunk) {
                                Ok(0) => break,
                                Ok(n) => {
                                    buf.extend_from_slice(&chunk[..n]);
                                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                        break;
                                    }
                                }
                                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                                    thread::sleep(Duration::from_millis(10));
                                }
                                Err(_) => break,
                            }
                        }
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(response.as_bytes());
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            running,
            thread: Some(thread),
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for FixedBodyServer {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A capture against a drifted server shape must fingerprint as
/// `ResponseShapeMismatch`, carry a `response_shape_mismatch` hint in
/// `failures.json`, and suggest the correct replacement path.
#[test]
fn capture_on_drifted_shape_classifies_as_response_shape_mismatch() {
    let server =
        FixedBodyServer::start(r#"{"request": {"uuid": "abc-123"}, "stageStatus": "pending"}"#);
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "drift.tarn.yaml",
        &format!(
            r#"
name: Drift capture
tests:
  create:
    steps:
      - name: create_stage
        request:
          method: POST
          url: "{base}/stages"
        capture:
          stage_id: "$.uuid"
"#,
            base = server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    // Drift classification downgrades the exit code from 3
    // (`CaptureError` → runtime error) to 1 (test-level failure):
    // a contract change is a test problem, not a runtime one.
    assert_eq!(output.status.code(), Some(1));

    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let run_id = run_id_from_stderr(&stderr);
    let run_dir = dir.path().join(".tarn").join("runs").join(&run_id);

    let failures: serde_json::Value =
        serde_json::from_slice(&fs::read(run_dir.join("failures.json")).unwrap()).unwrap();
    let entries = failures["failures"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry["failure_category"], "response_shape_mismatch");
    let drift = &entry["response_shape_mismatch"];
    assert_eq!(drift["expected_path"], "$.uuid");
    assert_eq!(drift["observed_type"], "object");
    let observed_keys: Vec<&str> = drift["observed_keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(observed_keys.contains(&"request"));
    assert!(observed_keys.contains(&"stageStatus"));
    let top_candidate = &drift["candidate_fixes"][0];
    assert_eq!(top_candidate["path"], "$.request.uuid");
    assert_eq!(top_candidate["confidence"], "high");
}

/// A body-assertion JSONPath miss on a scalar / non-object response
/// stays in the generic `assertion_failed` bucket — drift detection
/// only fires when the response is a JSON object we can describe.
#[test]
fn null_body_does_not_classify_as_shape_drift() {
    let server = FixedBodyServer::start("null");
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "null-body.tarn.yaml",
        &format!(
            r#"
name: Null body
tests:
  probe:
    steps:
      - name: fetch
        request:
          method: GET
          url: "{base}/thing"
        assert:
          body:
            "$.uuid": {{ exists: true }}
"#,
            base = server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let run_id = run_id_from_stderr(&stderr);
    let run_dir = dir.path().join(".tarn").join("runs").join(&run_id);
    let failures: serde_json::Value =
        serde_json::from_slice(&fs::read(run_dir.join("failures.json")).unwrap()).unwrap();
    let entries = failures["failures"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry["failure_category"], "assertion_failed");
    // `response_shape_mismatch` is still populated with observed type
    // so agents see "null body" — but with no candidate fixes, and
    // the category is *not* upgraded to drift.
    let drift = &entry["response_shape_mismatch"];
    assert_eq!(drift["observed_type"], "null");
    assert!(drift["candidate_fixes"].as_array().unwrap().is_empty());
    assert_eq!(drift["high_confidence"], false);
}

/// A drift miss in a capture step that downstream steps depend on
/// should still produce a `root_cause` pointer on the cascaded skip,
/// so `tarn failures` can attribute the skip back to the drift step.
#[test]
fn cascade_step_root_cause_points_back_to_drift_step() {
    let server = FixedBodyServer::start(r#"{"request": {"uuid": "abc-123"}}"#);
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "cascade-drift.tarn.yaml",
        &format!(
            r#"
name: Drift cascade
tests:
  create_then_fetch:
    steps:
      - name: create_stage
        request:
          method: POST
          url: "{base}/stages"
        capture:
          stage_id: "$.uuid"
      - name: fetch_stage
        request:
          method: GET
          url: "{base}/stages/{{{{ capture.stage_id }}}}"
"#,
            base = server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.code().unwrap() != 0);
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let run_id = run_id_from_stderr(&stderr);
    let run_dir = dir.path().join(".tarn").join("runs").join(&run_id);
    let failures: serde_json::Value =
        serde_json::from_slice(&fs::read(run_dir.join("failures.json")).unwrap()).unwrap();
    let entries = failures["failures"].as_array().unwrap();

    let drift_step = entries
        .iter()
        .find(|e| e["step"] == "create_stage")
        .expect("drift step present");
    assert_eq!(drift_step["failure_category"], "response_shape_mismatch");

    let cascade_step = entries
        .iter()
        .find(|e| e["step"] == "fetch_stage")
        .expect("cascade step present");
    assert_eq!(
        cascade_step["failure_category"],
        "skipped_due_to_failed_capture"
    );
    let rc = &cascade_step["root_cause"];
    assert_eq!(rc["step"], "create_stage");
    assert_eq!(rc["test"], "create_then_fetch");
}

/// The `tarn failures --format json` grouping must collapse two
/// separate tests that hit the exact same drift into a single group
/// keyed on the shape-drift fingerprint.
#[test]
fn failures_command_groups_identical_drift_across_files() {
    let server = FixedBodyServer::start(r#"{"request": {"uuid": "abc-123"}}"#);
    let dir = TempDir::new().unwrap();
    let _a = write_test_file(
        &dir,
        "drift-a.tarn.yaml",
        &format!(
            r#"
name: Drift A
tests:
  create:
    steps:
      - name: create_stage
        request:
          method: POST
          url: "{base}/stages"
        capture:
          stage_id: "$.uuid"
"#,
            base = server.base_url()
        ),
    );
    let _b = write_test_file(
        &dir,
        "drift-b.tarn.yaml",
        &format!(
            r#"
name: Drift B
tests:
  create:
    steps:
      - name: create_stage
        request:
          method: POST
          url: "{base}/stages"
        capture:
          stage_id: "$.uuid"
"#,
            base = server.base_url()
        ),
    );

    let run = tarn()
        .args(["run"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(run.status.code().unwrap() != 0);

    let failures = tarn()
        .args(["failures", "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&failures.stdout).to_string();
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let groups = parsed["groups"].as_array().unwrap();
    let drift_group = groups
        .iter()
        .find(|g| {
            g["fingerprint"]
                .as_str()
                .map(|s| s.starts_with("shape_drift:"))
                .unwrap_or(false)
        })
        .expect("drift group present");
    assert_eq!(drift_group["occurrences"], 2);
}

// -----------------------------------------------------------------
// NAZ-413: events.jsonl streaming artifact
// -----------------------------------------------------------------

/// Load every event line from the given events.jsonl.
fn parse_events(path: &std::path::Path) -> Vec<serde_json::Value> {
    let raw = fs::read_to_string(path).unwrap();
    raw.lines()
        .filter(|l| !l.is_empty())
        .map(|l| {
            serde_json::from_str::<serde_json::Value>(l)
                .unwrap_or_else(|e| panic!("bad events.jsonl line {l:?}: {e}"))
        })
        .collect()
}

fn events_kinds(events: &[serde_json::Value]) -> Vec<String> {
    events
        .iter()
        .map(|e| e["event"].as_str().unwrap_or("").to_string())
        .collect()
}

/// Write a two-file suite with a healthy and a failing test so every
/// lifecycle event kind can fire at least once.
fn write_events_suite(dir: &TempDir, base_url: &str) -> (String, String) {
    let a = write_test_file(
        dir,
        "events-a.tarn.yaml",
        &format!(
            r#"
name: Events A
tests:
  happy:
    steps:
      - name: health
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 200
"#,
            base = base_url
        ),
    );
    let b = write_test_file(
        dir,
        "events-b.tarn.yaml",
        &format!(
            r#"
name: Events B
tests:
  sad:
    steps:
      - name: boom
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 500
"#,
            base = base_url
        ),
    );
    (a, b)
}

/// `.tarn/runs/<run_id>/events.jsonl` must exist, start with a
/// `run_started` envelope, end with `run_completed`, and cover every
/// intermediate lifecycle kind. This is the headline acceptance
/// criterion from NAZ-413: a consumer can reconstruct progress by
/// tailing the file line-by-line.
#[test]
fn events_jsonl_contains_full_lifecycle_under_run_directory() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let (a, b) = write_events_suite(&dir, &server.base_url());

    // `tarn run` takes a single path (file or directory). Point at
    // the tempdir so both .tarn.yaml files in the suite are discovered.
    let _ = (&a, &b);
    let suite_dir = dir.path().display().to_string();
    let output = tarn()
        .args(["run", &suite_dir])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let run_id = run_id_from_stderr(&stderr);

    let events_path = dir
        .path()
        .join(".tarn")
        .join("runs")
        .join(&run_id)
        .join("events.jsonl");
    assert!(events_path.is_file(), "{} missing", events_path.display());
    let events = parse_events(&events_path);
    assert!(events.len() >= 2, "stream too short: {events:?}");

    let kinds = events_kinds(&events);
    assert_eq!(kinds.first().unwrap(), "run_started");
    assert_eq!(kinds.last().unwrap(), "run_completed");

    for required in [
        "file_started",
        "file_completed",
        "test_started",
        "test_completed",
        "step_started",
        "step_completed",
    ] {
        assert!(
            kinds.iter().any(|k| k == required),
            "missing '{required}' in {kinds:?}"
        );
    }

    // seq must be monotonic 0..N
    for (i, ev) in events.iter().enumerate() {
        assert_eq!(ev["seq"], i as u64, "seq drift at index {i}");
    }

    // every line must carry the same run_id.
    for ev in &events {
        assert_eq!(
            ev["run_id"], run_id,
            "every event must stamp the shared run_id"
        );
        assert_eq!(ev["schema_version"], 1);
    }
}

/// The `.tarn/events.jsonl` pointer must be a byte-for-byte copy of the
/// per-run archive — same invariant `.tarn/last-run.json` holds for
/// `report.json` in NAZ-400.
#[test]
fn events_jsonl_pointer_mirrors_run_directory_bytes() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let (a, _b) = write_events_suite(&dir, &server.base_url());

    let output = tarn()
        .args(["run", &a])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let run_id = run_id_from_stderr(&stderr);

    let archive = dir
        .path()
        .join(".tarn")
        .join("runs")
        .join(&run_id)
        .join("events.jsonl");
    let pointer = dir.path().join(".tarn").join("events.jsonl");

    assert!(archive.is_file());
    assert!(pointer.is_file());
    let a_bytes = fs::read(&archive).unwrap();
    let p_bytes = fs::read(&pointer).unwrap();
    assert_eq!(
        a_bytes, p_bytes,
        "events.jsonl pointer must mirror the archive byte for byte"
    );
}

/// `--no-last-run-json` must suppress both the per-run `events.jsonl`
/// and the workspace pointer: the user asked for a transient run.
#[test]
fn no_last_run_json_suppresses_events_jsonl_everywhere() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_passing_fixture(&dir, "events-transient.tarn.yaml", &server.base_url());

    let output = tarn()
        .args(["run", &test_file, "--no-last-run-json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success());

    assert!(
        !dir.path().join(".tarn").join("events.jsonl").exists(),
        "pointer must stay suppressed under --no-last-run-json"
    );
    let runs_root = dir.path().join(".tarn").join("runs");
    if runs_root.exists() {
        let entries: Vec<_> = fs::read_dir(&runs_root).unwrap().collect();
        assert!(
            entries.is_empty(),
            "runs dir must stay empty under --no-last-run-json"
        );
    }
}

/// A step whose declared capture cannot be extracted must produce a
/// `capture_failure` event, and it must be written *before* the
/// `step_completed` for that step so a reader reacting line-by-line
/// sees the diagnostic prior to the terminal status line. This is
/// exactly the "react to failures early" behavior the ticket scopes.
#[test]
fn capture_failure_event_precedes_step_completed_for_same_step() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "events-capture.tarn.yaml",
        &format!(
            r#"
name: Events capture
tests:
  grab:
    steps:
      - name: missing capture
        request:
          method: GET
          url: "{base}/health"
        capture:
          wont_exist: "$.nope.nothing.here"
"#,
            base = server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let run_id = run_id_from_stderr(&stderr);

    let events_path = dir
        .path()
        .join(".tarn")
        .join("runs")
        .join(&run_id)
        .join("events.jsonl");
    let events = parse_events(&events_path);

    let capture_pos = events
        .iter()
        .position(|e| e["event"] == "capture_failure")
        .expect("expected a capture_failure event");
    let step_completed_pos = events
        .iter()
        .position(|e| e["event"] == "step_completed" && e["step"] == "missing capture")
        .expect("expected a step_completed for the capturing step");

    assert!(
        capture_pos < step_completed_pos,
        "capture_failure must precede step_completed for the same step"
    );

    // Correlation: both events carry the same file_id and test_id.
    assert_eq!(
        events[capture_pos]["file_id"],
        events[step_completed_pos]["file_id"]
    );
    assert_eq!(
        events[capture_pos]["test_id"],
        events[step_completed_pos]["test_id"]
    );
    let missing = events[capture_pos]["missing"]
        .as_array()
        .expect("missing is an array");
    assert!(
        missing.iter().any(|v| v == "wont_exist"),
        "capture_failure.missing must list the unresolved name: {missing:?}"
    );
}

// ---------------------------------------------------------------------------
// NAZ-412: `tarn run --agent` compact root-cause payload
// ---------------------------------------------------------------------------

/// A failing multi-test suite under `--agent` must emit exactly one
/// JSON object on stdout, and it must parse as `AgentReport` with the
/// documented schema_version and the NAZ-400 stderr announcements
/// still in place.
#[test]
fn agent_mode_prints_single_agent_report_json_to_stdout_on_failing_suite() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let (_a, b) = write_events_suite(&dir, &server.base_url());
    // `events-b.tarn.yaml` expects status 500; `/health` returns 200,
    // so it fails deterministically.
    let _ = b;
    let suite_dir = dir.path().display().to_string();
    let output = tarn()
        .args(["run", &suite_dir, "--agent"])
        .current_dir(dir.path())
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();

    // stdout is exactly one AgentReport object.
    let trimmed = stdout.trim();
    let report: serde_json::Value = serde_json::from_str(trimmed).unwrap_or_else(|e| {
        panic!("agent stdout must be a single JSON object: {e}\n---\n{stdout}")
    });
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["status"], "failed");
    assert!(!report["root_causes"].as_array().unwrap().is_empty());

    // stderr still carries the NAZ-400 announcements so humans
    // watching the run see progress.
    assert!(
        stderr.contains("run id:"),
        "expected NAZ-400 `run id:` on stderr, got: {stderr}"
    );
    assert!(
        stderr.contains("run artifacts:"),
        "expected NAZ-400 `run artifacts:` on stderr, got: {stderr}"
    );
}

/// Passing suite must yield `status: "passed"` and zero root causes.
#[test]
fn agent_mode_on_passing_suite_reports_passed_and_no_root_causes() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_passing_fixture(&dir, "agent-pass.tarn.yaml", &server.base_url());

    let output = tarn()
        .args(["run", &test_file, "--agent"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let report: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(report["status"], "passed");
    assert_eq!(report["exit_code"], 0);
    assert!(report["root_causes"].as_array().unwrap().is_empty());
    // Artifact paths must be populated and point at real files.
    let artifacts = &report["artifacts"];
    let report_path = artifacts["report"].as_str().unwrap();
    assert!(
        std::path::Path::new(report_path).is_file(),
        "artifacts.report must point at a real file: {report_path}"
    );
}

/// `--agent` + `--ndjson` must be refused with exit 2 so the user
/// cannot accidentally interleave two stdout contracts.
#[test]
fn agent_mode_conflicts_with_ndjson() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_passing_fixture(&dir, "agent-ndjson.tarn.yaml", &server.base_url());

    let output = tarn()
        .args(["run", &test_file, "--agent", "--ndjson"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        stderr.contains("--agent") && stderr.contains("--ndjson"),
        "error must name both flags, got: {stderr}"
    );
}

/// File-bound `--format` targets (e.g. `junit=out.xml`) are compatible
/// with `--agent`: the xml still lands on disk and stdout still gets
/// just the AgentReport.
#[test]
fn agent_mode_composes_with_file_bound_format_targets() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_passing_fixture(&dir, "agent-compose.tarn.yaml", &server.base_url());
    let junit_out = dir.path().join("out.xml");
    let junit_arg = format!("junit={}", junit_out.display());

    let output = tarn()
        .args(["run", &test_file, "--agent", "--format", &junit_arg])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));

    // stdout stays a single AgentReport JSON object.
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let report: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(report["schema_version"], 1);

    // The junit target still wrote its file.
    assert!(
        junit_out.is_file(),
        "junit file must be written alongside the agent payload"
    );
}

/// A shape-drift failure surfaces `replace_jsonpath` as the first
/// next action, carrying the high-confidence candidate path verbatim
/// so an agent can dispatch the fix without parsing the message.
#[test]
fn agent_mode_surfaces_replace_jsonpath_action_for_shape_drift() {
    let server =
        FixedBodyServer::start(r#"{"request": {"uuid": "abc-123"}, "stageStatus": "pending"}"#);
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "agent-drift.tarn.yaml",
        &format!(
            r#"
name: Agent drift
tests:
  create:
    steps:
      - name: create_stage
        request:
          method: POST
          url: "{base}/stages"
        capture:
          stage_id: "$.uuid"
"#,
            base = server.base_url()
        ),
    );

    let output = tarn()
        .args(["run", &test_file, "--agent"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let report: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let rcs = report["root_causes"].as_array().unwrap();
    assert_eq!(rcs.len(), 1);
    let rc = &rcs[0];
    assert_eq!(rc["category"], "response_shape_mismatch");
    let first_action = &rc["next_actions"][0];
    assert_eq!(first_action["kind"], "replace_jsonpath");
    assert_eq!(first_action["suggestion"], "$.request.uuid");
    assert_eq!(first_action["confidence"], "high");
}

// ============================================================================
// NAZ-414: tarn pack-context — minimum remediation bundle for agents
// ============================================================================

/// A file where one test fails with shape drift that also cascades
/// into a downstream capture consumer. `tarn pack-context --failed`
/// must surface both the drift diagnosis and the cascade fallout on
/// the drift entry so an agent can make the next edit directly.
#[test]
fn pack_context_bundles_drift_failure_with_cascade_fallout() {
    let server = FixedBodyServer::start(r#"{"request": {"uuid": "abc-123"}}"#);
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "pack-drift.tarn.yaml",
        &format!(
            r#"
name: Pack drift
tests:
  create_then_fetch:
    steps:
      - name: create_stage
        request:
          method: POST
          url: "{base}/stages"
        capture:
          stage_id: "$.uuid"
      - name: fetch_stage
        request:
          method: GET
          url: "{base}/stages/{{{{ capture.stage_id }}}}"
"#,
            base = server.base_url()
        ),
    );

    let run = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(run.status.code().unwrap() != 0);

    let output = tarn()
        .args(["pack-context", "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let pack: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();

    assert_eq!(pack["schema_version"], 1);
    let entries = pack["entries"].as_array().unwrap();
    // The primary drift entry must exist; the cascade fallout is
    // folded into `related_steps` on that entry, not as a separate
    // top-level entry.
    let drift_entry = entries
        .iter()
        .find(|e| e["step"] == "create_stage")
        .expect("drift entry present");
    assert_eq!(drift_entry["test"], "create_then_fetch");
    // Shape diagnosis attached.
    let shape = &drift_entry["failure"]["response_shape_mismatch"];
    assert_eq!(shape["expected_path"], "$.uuid");
    assert!(
        shape["candidate_fixes"][0]["path"]
            .as_str()
            .unwrap()
            .contains("$.request.uuid"),
        "high-confidence candidate surfaced on the drift entry"
    );
    // Blocked captures list the missing path derived from the
    // diagnosis so an agent knows which capture stopped producing.
    let blocked = drift_entry["captures"]["blocked"].as_array().unwrap();
    assert!(!blocked.is_empty(), "blocked captures populated for drift");
    assert_eq!(blocked[0]["missing_path"], "$.uuid");
    // Related steps surface the downstream cascade.
    let related = drift_entry["related_steps"].as_array().unwrap();
    assert!(
        related.iter().any(|r| r["step"] == "fetch_stage"),
        "downstream cascade step listed as related: {:?}",
        related
    );
}

/// `tarn pack-context --run last` and `tarn pack-context --run <id>`
/// must read the same archive and produce the same bundle (barring the
/// `generated_at` timestamp, which we strip before comparing).
#[test]
fn pack_context_last_and_explicit_run_id_produce_same_bundle() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "pack-ident.tarn.yaml",
        &format!(
            r#"
name: Pack ident
steps:
  - name: bad
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 599
"#,
            base = server.base_url()
        ),
    );
    let run = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&run.stderr).to_string();
    let run_id = run_id_from_stderr(&stderr);

    let last = tarn()
        .args(["pack-context", "--run", "last", "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let explicit = tarn()
        .args(["pack-context", "--run", &run_id, "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(last.status.code(), Some(0));
    assert_eq!(explicit.status.code(), Some(0));

    let mut a: serde_json::Value = serde_json::from_slice(&last.stdout).unwrap();
    let mut b: serde_json::Value = serde_json::from_slice(&explicit.stdout).unwrap();
    // `generated_at` is an RFC3339 timestamp stamped at render time —
    // two back-to-back invocations will differ by milliseconds. The
    // rest of the envelope must be byte-identical.
    a.as_object_mut().unwrap().remove("generated_at");
    b.as_object_mut().unwrap().remove("generated_at");
    assert_eq!(
        a, b,
        "pack-context must be deterministic across --run last / --run <id>"
    );
    assert_eq!(a["run_id"].as_str(), Some(run_id.as_str()));
}

/// `--test NAME` narrows the bundle to a single test. A run with two
/// failing tests must emit only the requested one.
#[test]
fn pack_context_test_filter_narrows_to_single_failure() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "pack-narrow.tarn.yaml",
        &format!(
            r#"
name: Pack narrow
tests:
  alpha:
    steps:
      - name: bad_a
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 599
  beta:
    steps:
      - name: bad_b
        request:
          method: GET
          url: "{base}/health"
        assert:
          status: 599
"#,
            base = server.base_url()
        ),
    );
    let run = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(1));

    let output = tarn()
        .args(["pack-context", "--test", "alpha", "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let pack: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let entries = pack["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "filter must narrow to one entry");
    assert_eq!(entries[0]["test"], "alpha");
}

/// When the source file is edited after the run, the snippet extractor
/// must warn and omit the snippet rather than blowing up, so the rest
/// of the entry is still useful.
#[test]
fn pack_context_warns_when_source_changed_since_run() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "pack-edited.tarn.yaml",
        &format!(
            r#"
name: Pack edited
steps:
  - name: failing
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 599
"#,
            base = server.base_url()
        ),
    );
    let run = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(1));

    // Rewrite the source so the failing step name no longer exists.
    fs::write(
        &test_file,
        format!(
            r#"
name: Pack edited
steps:
  - name: different_name
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    )
    .unwrap();

    let output = tarn()
        .args(["pack-context", "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let pack: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let entry = &pack["entries"][0];
    assert!(
        entry["yaml_snippet"].is_null() || !entry["yaml_snippet"].is_string(),
        "snippet must be omitted when the step is gone from source"
    );
    assert_eq!(
        entry["yaml_snippet_warning"].as_str(),
        Some("source changed since run"),
        "warning must be present: {:?}",
        entry
    );
    // Rest of the entry must still be useful.
    assert_eq!(entry["failure"]["response"]["status"], 200);
    assert!(entry["rerun"]["command"].is_string());
}

/// Markdown mode must exit 0 on a clean run and emit a minimal
/// "no failures" section.
#[test]
fn pack_context_markdown_on_clean_run_emits_no_failures_section() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "pack-clean.tarn.yaml",
        &format!(
            r#"
name: Pack clean
steps:
  - name: ok
    request:
      method: GET
      url: "{base}/health"
    assert:
      status: 200
"#,
            base = server.base_url()
        ),
    );
    let run = tarn()
        .args(["run", &test_file])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(0));

    let output = tarn()
        .args(["pack-context", "--format", "markdown"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("# tarn pack-context"),
        "markdown heading present: {stdout}"
    );
    assert!(
        stdout.contains("No failing entries"),
        "minimal no-failures section emitted: {stdout}"
    );
}

// --- NAZ-410: tarn impact ---

/// Build a tiny fixture suite under `dir` that `tarn impact` can match.
fn write_impact_fixture(dir: &std::path::Path) {
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(
        dir.join("tests").join("users.tarn.yaml"),
        r#"
name: Users
tags: [users]
openapi_operation_ids:
  - getUserById
tests:
  get_user:
    steps:
      - name: GET /users/:id
        request:
          method: GET
          url: "{{ env.base_url }}/users/1"
"#,
    )
    .unwrap();
    std::fs::write(
        dir.join("tests").join("health.tarn.yaml"),
        r#"
name: Health
steps:
  - name: GET /health
    request:
      method: GET
      url: "{{ env.base_url }}/health"
"#,
    )
    .unwrap();
}

#[test]
fn tarn_impact_endpoint_match_json_output_picks_correct_test() {
    let dir = TempDir::new().unwrap();
    write_impact_fixture(dir.path());

    let output = tarn()
        .args([
            "impact",
            "--endpoints",
            "GET:/users/:id",
            "--format",
            "json",
            "--path",
            "tests",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(json["schema_version"], 1);
    let matches = json["matches"].as_array().unwrap();
    assert!(!matches.is_empty());
    let top = &matches[0];
    assert_eq!(top["confidence"], "high");
    assert!(top["file"].as_str().unwrap().ends_with("users.tarn.yaml"));
    assert_eq!(top["test"], "get_user");
    let reasons = top["reasons"].as_array().unwrap();
    assert!(reasons
        .iter()
        .any(|r| r.as_str().unwrap().contains("GET /users/:id matches")));
}

#[test]
fn tarn_impact_direct_file_edit_matches_high() {
    let dir = TempDir::new().unwrap();
    write_impact_fixture(dir.path());

    let output = tarn()
        .args([
            "impact",
            "--files",
            "tests/users.tarn.yaml",
            "--format",
            "json",
            "--path",
            "tests",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let matches = json["matches"].as_array().unwrap();
    let direct = matches
        .iter()
        .find(|m| m["file"].as_str().unwrap().ends_with("users.tarn.yaml"))
        .unwrap();
    assert_eq!(direct["confidence"], "high");
    assert!(direct["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r.as_str().unwrap().contains("direct edit")));
}

#[test]
fn tarn_impact_diff_reads_git_changes() {
    let dir = TempDir::new().unwrap();
    write_impact_fixture(dir.path());

    // Initialize a real git repo so `--diff` has something to read.
    let git = |args: &[&str]| {
        StdCommand::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap()
    };
    let init = git(&["init", "-q", "-b", "main"]);
    assert!(init.status.success(), "git init: {:?}", init);
    // Set an author to satisfy `git commit` even on fresh machines.
    git(&["config", "user.email", "ci@example.com"]);
    git(&["config", "user.name", "ci"]);
    git(&["add", "."]);
    let commit = git(&["commit", "-q", "-m", "initial"]);
    assert!(commit.status.success(), "git commit: {:?}", commit);

    // Mutate an existing test file so `git diff HEAD` reports a change.
    std::fs::write(
        dir.path().join("tests").join("users.tarn.yaml"),
        r#"
name: Users (edited)
openapi_operation_ids:
  - getUserById
tests:
  get_user:
    steps:
      - name: GET /users/:id
        request:
          method: GET
          url: "{{ env.base_url }}/users/1"
"#,
    )
    .unwrap();

    let output = tarn()
        .args(["impact", "--diff", "--format", "json", "--path", "tests"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let diff_files = json["inputs"]["diff_files"].as_array().unwrap();
    assert!(
        diff_files
            .iter()
            .any(|f| f.as_str().unwrap().ends_with("users.tarn.yaml")),
        "diff captured: {:?}",
        diff_files
    );
    let matches = json["matches"].as_array().unwrap();
    assert!(matches
        .iter()
        .any(|m| m["file"].as_str().unwrap().ends_with("users.tarn.yaml")
            && m["confidence"] == "high"));
}

#[test]
fn tarn_impact_no_inputs_errors_exit_two() {
    let dir = TempDir::new().unwrap();
    write_impact_fixture(dir.path());

    let output = tarn()
        .args(["impact", "--path", "tests"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("at least one of --diff"),
        "error cites required inputs: {stderr}"
    );
}

#[test]
fn tarn_impact_no_matches_sets_low_confidence_only_false_and_emits_advice() {
    let dir = TempDir::new().unwrap();
    write_impact_fixture(dir.path());

    let output = tarn()
        .args([
            "impact",
            "--endpoints",
            "POST:/totally/unrelated/path",
            "--format",
            "json",
            "--path",
            "tests",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let matches = json["matches"].as_array().unwrap();
    assert!(matches.is_empty(), "no matches expected: {:?}", matches);
    assert_eq!(json["low_confidence_only"], false);
    let advice = json["advice"].as_array().unwrap();
    assert!(!advice.is_empty(), "advice populated on empty matches");
}

#[test]
fn tarn_impact_min_confidence_filters_low() {
    let dir = TempDir::new().unwrap();
    write_impact_fixture(dir.path());

    // A file path with only a weak name-token overlap should register as
    // low. Filtering at `--min-confidence high` must drop it.
    let output = tarn()
        .args([
            "impact",
            "--files",
            "app/background/notifier.ts",
            "--format",
            "json",
            "--min-confidence",
            "high",
            "--path",
            "tests",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let matches = json["matches"].as_array().unwrap();
    assert!(
        matches.is_empty(),
        "high-only filter should drop substring matches: {:?}",
        matches
    );
}

// ---------------------------------------------------------------------------
// NAZ-411: `tarn scaffold`
// ---------------------------------------------------------------------------
//
// These tests exercise the scaffold subcommand through the built binary —
// they verify the user-visible surface (exit codes, stdout vs --out,
// overwrite protection, json metadata) rather than the internal IR the
// unit tests in `scaffold::*` cover. Every happy-path test also parses
// the generated YAML via `tarn::parser::parse_file` so the scaffold's
// claim ("output is valid Tarn syntax") stays locked in.

#[test]
fn scaffold_explicit_mode_writes_parseable_yaml_to_out() {
    let dir = TempDir::new().unwrap();
    let out_path = dir.path().join("smoke.tarn.yaml");
    tarn()
        .args([
            "scaffold",
            "--method",
            "POST",
            "--url",
            "http://example.com/users",
            "--out",
            out_path.to_str().unwrap(),
        ])
        .assert()
        .success();

    assert!(out_path.exists(), "scaffold should have written the file");
    // Round-trip through the parser — the ticket's acceptance criterion.
    let parsed = tarn::parser::parse_file(&out_path).expect("scaffold output must parse");
    assert_eq!(parsed.steps.len(), 1);
    assert_eq!(parsed.steps[0].request().method, "POST");

    let contents = fs::read_to_string(&out_path).unwrap();
    assert!(contents.contains("# TODO:"), "scaffold must emit TODOs");
}

#[test]
fn scaffold_explicit_mode_emits_yaml_to_stdout_by_default() {
    let output = tarn()
        .args([
            "scaffold",
            "--method",
            "GET",
            "--url",
            "http://example.com/health",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("method: GET"));
    assert!(stdout.contains("url: "));
    assert!(stdout.contains("# TODO:"));
}

#[test]
fn scaffold_from_curl_happy_path() {
    let dir = TempDir::new().unwrap();
    let curl_file = dir.path().join("req.curl");
    fs::write(
        &curl_file,
        r#"curl -X POST http://api/users \
  -H "Content-Type: application/json" \
  -d '{"name":"Jane"}'
"#,
    )
    .unwrap();

    let out_path = dir.path().join("users.tarn.yaml");
    tarn()
        .args([
            "scaffold",
            "--from-curl",
            curl_file.to_str().unwrap(),
            "--out",
            out_path.to_str().unwrap(),
        ])
        .assert()
        .success();

    let parsed = tarn::parser::parse_file(&out_path).expect("curl scaffold must parse");
    assert_eq!(parsed.steps[0].request().method, "POST");
    assert_eq!(parsed.steps[0].request().url, "http://api/users");
}

#[test]
fn scaffold_requires_exactly_one_input_mode() {
    // No input → exit 2.
    tarn().arg("scaffold").assert().failure().code(2);

    // Two inputs → exit 2.
    tarn()
        .args([
            "scaffold",
            "--method",
            "GET",
            "--url",
            "http://x/y",
            "--from-curl",
            "does-not-matter",
        ])
        .assert()
        .failure()
        .code(2);
}

#[test]
fn scaffold_refuses_to_overwrite_without_force() {
    let dir = TempDir::new().unwrap();
    let out_path = dir.path().join("existing.tarn.yaml");
    fs::write(&out_path, "placeholder\n").unwrap();

    tarn()
        .args([
            "scaffold",
            "--method",
            "GET",
            "--url",
            "http://x/y",
            "--out",
            out_path.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .code(2);

    // With --force, the same invocation succeeds and replaces the file.
    tarn()
        .args([
            "scaffold",
            "--method",
            "GET",
            "--url",
            "http://x/y",
            "--out",
            out_path.to_str().unwrap(),
            "--force",
        ])
        .assert()
        .success();
    let after = fs::read_to_string(&out_path).unwrap();
    assert!(after.contains("method: GET"));
}

#[test]
fn scaffold_json_format_emits_todos_and_validation() {
    let output = tarn()
        .args([
            "scaffold",
            "--method",
            "POST",
            "--url",
            "http://example.com/widgets",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(v["schema_version"], 1);
    assert_eq!(v["source_mode"], "explicit");
    let todos = v["todos"].as_array().expect("todos array present");
    assert!(!todos.is_empty(), "minimal scaffold must carry ≥1 TODO");
    for t in todos {
        assert!(t["line"].is_u64(), "each TODO must carry a line number");
        assert!(t["category"].is_string());
        assert!(t["message"].is_string());
    }
    assert_eq!(v["validation"]["parsed_ok"], true);
    assert_eq!(v["validation"]["schema_ok"], true);
    assert!(v["yaml"].as_str().unwrap().contains("method: POST"));
}

#[test]
fn scaffold_is_deterministic_across_runs() {
    // Acceptance criterion: byte-identical output on identical inputs.
    let run_once = || {
        tarn()
            .args([
                "scaffold",
                "--method",
                "PUT",
                "--url",
                "http://example.com/users/1",
            ])
            .output()
            .unwrap()
            .stdout
    };
    assert_eq!(run_once(), run_once());
}

// ---- tarn bench ----

fn bench_json(args: &[&str]) -> (i32, serde_json::Value) {
    let output = tarn().arg("bench").args(args).output().unwrap();
    let code = output.status.code().unwrap_or(-1);
    let json = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "bench did not print JSON ({e}); stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (code, json)
}

// Issue #9: bench ignored `status: { in: [...] }` (and every non-exact
// matcher) and reported 0 failures for responses outside the set.
#[test]
fn bench_counts_non_exact_status_mismatches_as_failures() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "bench-status.tarn.yaml",
        &format!(
            r#"
name: bench status forms
steps:
  - name: in-set
    request: {{ method: GET, url: "{base}/health" }}
    assert: {{ status: {{ in: [201, 202] }} }}
  - name: range
    request: {{ method: GET, url: "{base}/health" }}
    assert: {{ status: {{ gte: 300, lt: 400 }} }}
  - name: shorthand
    request: {{ method: GET, url: "{base}/health" }}
    assert: {{ status: "4xx" }}
  - name: body
    request: {{ method: GET, url: "{base}/health" }}
    assert:
      status: 200
      body: {{ "$.status": "down" }}
"#,
            base = server.base_url()
        ),
    );

    for step in ["0", "1", "2", "3"] {
        let (code, json) = bench_json(&[
            &file, "--step", step, "-n", "4", "-c", "2", "--format", "json",
        ]);
        assert_eq!(code, 1, "step {step} must fail the bench");
        assert_eq!(json["failed"], 4, "step {step}: {json}");
        assert_eq!(json["successful"], 0, "step {step}: {json}");
        assert_eq!(json["error_rate"], 100.0, "step {step}: {json}");
    }
}

#[test]
fn bench_error_rate_gate_trips_on_status_set_mismatch() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "bench-gate.tarn.yaml",
        &format!(
            r#"
name: gate
steps:
  - name: in-set
    request: {{ method: GET, url: "{}/health" }}
    assert: {{ status: {{ in: [201] }} }}
"#,
            server.base_url()
        ),
    );
    let (code, json) = bench_json(&[
        &file,
        "-n",
        "3",
        "-c",
        "1",
        "--format",
        "json",
        "--fail-above-error-rate",
        "10",
    ]);
    assert_eq!(code, 1);
    assert_eq!(json["passed_gates"], false, "{json}");
}

#[test]
fn bench_runs_setup_and_uses_its_captures_then_teardown() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "bench-setup.tarn.yaml",
        &format!(
            r#"
name: bench with setup
setup:
  - name: login
    request:
      method: POST
      url: "{base}/auth/login"
      body: {{ email: "admin@example.com", password: "password123" }}
    capture:
      token: "$.token"
teardown:
  - name: cleanup
    request: {{ method: POST, url: "{base}/test/cleanup" }}
    assert: {{ status: 200 }}
tests:
  users:
    steps:
      - name: health
        request: {{ method: GET, url: "{base}/health" }}
      - name: list users
        request:
          method: GET
          url: "{base}/users"
          headers: {{ Authorization: "Bearer {{{{ capture.token }}}}" }}
        assert:
          status: 200
          body: {{ "$.meta.page": 1 }}
"#,
            base = server.base_url()
        ),
    );
    let (code, json) = bench_json(&[
        &file,
        "--test",
        "users",
        "--step",
        "list users",
        "-n",
        "6",
        "-c",
        "3",
        "--format",
        "json",
    ]);
    assert_eq!(code, 0, "{json}");
    assert_eq!(json["successful"], 6, "{json}");
    assert_eq!(json["step_name"], "list users");
    assert!(json.get("teardown_errors").is_none(), "{json}");
}

#[test]
fn bench_refuses_unresolvable_capture_instead_of_sending_it() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "bench-unresolved.tarn.yaml",
        &format!(
            r#"
name: unresolved
steps:
  - name: needs a capture from an earlier step
    request:
      method: GET
      url: "{}/users/{{{{ capture.user_id }}}}"
"#,
            server.base_url()
        ),
    );
    let output = tarn().args(["bench", &file, "-n", "2"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("capture.user_id"), "{stderr}");
    assert!(stderr.contains("setup"), "{stderr}");
}

#[test]
fn bench_rejects_zero_concurrency_and_bad_ramp_up() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "bench-args.tarn.yaml",
        "name: x\nsteps:\n  - name: s\n    request: { method: GET, url: \"http://127.0.0.1:9/\" }\n",
    );
    for args in [
        vec!["-c", "0"],
        vec!["-n", "0"],
        vec!["--ramp-up", "1h"],
        vec!["--format", "xml"],
    ] {
        let output = tarn().arg("bench").arg(&file).args(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn rerun_failed_reuses_env_and_vars_of_the_source_run() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    // Default env points at a closed port; only `--env staging` reaches
    // the server. `marker` exists only as a --var.
    std::fs::write(
        dir.path().join("tarn.env.yaml"),
        "base_url: http://127.0.0.1:9\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("tarn.env.staging.yaml"),
        format!("base_url: {}\n", server.base_url()),
    )
    .unwrap();
    write_test_file(
        &dir,
        "t.tarn.yaml",
        r#"name: t
tests:
  wrong_status:
    steps:
      - name: health
        request:
          method: GET
          url: "{{ env.base_url }}/health?m={{ env.marker }}"
        assert:
          status: 201
"#,
    );

    let first = tarn()
        .current_dir(dir.path())
        .args([
            "run",
            "t.tarn.yaml",
            "--env",
            "staging",
            "--var",
            "marker=abc",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(1), "assertion failure expected");

    let rerun = tarn()
        .current_dir(dir.path())
        .args(["rerun", "--failed", "--format", "json"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&rerun.stderr);
    // Exit 1 (same assertion failure), not 3 (closed default port) or
    // 2 (unresolved `env.marker`).
    assert_eq!(rerun.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("rerun: using --env staging and --var marker from the source run"),
        "{stderr}"
    );
    let json: serde_json::Value = serde_json::from_slice(&rerun.stdout).unwrap();
    let url = json["files"][0]["tests"][0]["steps"][0]["request"]["url"]
        .as_str()
        .unwrap();
    assert_eq!(url, format!("{}/health?m=abc", server.base_url()));

    // An explicit --var on the rerun wins over the inherited one.
    let rerun = tarn()
        .current_dir(dir.path())
        .args([
            "rerun",
            "--failed",
            "--var",
            "marker=xyz",
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&rerun.stdout).unwrap();
    let url = json["files"][0]["tests"][0]["steps"][0]["request"]["url"]
        .as_str()
        .unwrap();
    assert!(url.ends_with("m=xyz"), "{url}");
}

// B6: one broken file or failing script must not abort the whole run.
#[test]
fn script_error_and_broken_file_do_not_abort_the_run() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let base = server.base_url();
    write_test_file(
        &dir,
        "a.tarn.yaml",
        &format!("name: a\nsteps:\n  - name: ok a\n    request: {{ method: GET, url: \"{base}/health\" }}\n"),
    );
    write_test_file(
        &dir,
        "b.tarn.yaml",
        &format!(
            r#"name: b
teardown:
  - name: cleanup b
    request: {{ method: GET, url: "{base}/health" }}
steps:
  - name: lua boom
    request: {{ method: GET, url: "{base}/health" }}
    script: |
      error("boom")
  - name: after lua
    request: {{ method: GET, url: "{base}/health" }}
"#
        ),
    );
    write_test_file(
        &dir,
        "c.tarn.yaml",
        &format!("name: c\nsteps:\n  - name: ok c\n    request: {{ method: GET, url: \"{base}/health\" }}\n"),
    );
    write_test_file(
        &dir,
        "d.tarn.yaml",
        "name: broken\nsteps:\n  - name: x\n    request: { method: GET\n",
    );

    for parallel in [false, true] {
        let mut args = vec![
            "run".to_string(),
            dir.path().display().to_string(),
            "--format".into(),
            "json".into(),
            "--no-last-run-json".into(),
        ];
        if parallel {
            args.extend(["--parallel".into(), "--no-parallel-warning".into()]);
        }
        let output = tarn().args(&args).output().unwrap();
        // Parse error outranks assertion failures in the exit code.
        assert_eq!(output.status.code(), Some(2), "parallel={parallel}");
        let json: serde_json::Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("report must still be written ({e})"));
        let files = json["files"].as_array().unwrap();
        assert_eq!(files.len(), 4, "parallel={parallel}: {json}");
        let by_name = |suffix: &str| {
            files
                .iter()
                .find(|f| f["file"].as_str().unwrap().ends_with(suffix))
                .unwrap_or_else(|| panic!("{suffix} missing"))
        };
        assert_eq!(by_name("a.tarn.yaml")["status"], "PASSED");
        assert_eq!(by_name("c.tarn.yaml")["status"], "PASSED");

        let b = by_name("b.tarn.yaml");
        assert_eq!(b["status"], "FAILED");
        let steps = b["tests"][0]["steps"].as_array().unwrap();
        assert_eq!(steps[0]["status"], "FAILED");
        let failure = steps[0]["assertions"]["failures"][0]["message"]
            .as_str()
            .unwrap();
        assert!(failure.contains("script of step 'lua boom'"), "{failure}");
        assert_eq!(steps[1]["status"], "PASSED", "later steps still run");
        assert_eq!(b["teardown"][0]["status"], "PASSED", "teardown runs");

        let d = by_name("d.tarn.yaml");
        assert_eq!(d["status"], "FAILED");
        assert_eq!(d["setup"][0]["name"], "load file");
        assert_eq!(d["setup"][0]["failure_category"], "parse_error");
    }
}

// B7: `tarn fmt` used to strip every comment (including the `# TODO`
// notes `tarn scaffold` writes). Commented files are now left alone.
#[test]
fn fmt_does_not_rewrite_files_with_comments() {
    let dir = TempDir::new().unwrap();
    let commented = "steps:\n  - name: ping\n    request:\n      method: GET\n      url: http://localhost/x # TODO real host\nname: Commented\n";
    let plain = "steps:\n  - name: ping\n    request:\n      method: GET\n      url: http://localhost/x\nname: Plain\n";
    let commented_path = write_test_file(&dir, "a.tarn.yaml", commented);
    let plain_path = write_test_file(&dir, "b.tarn.yaml", plain);

    let output = tarn()
        .args(["fmt", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("a.tarn.yaml: line 5 has a comment"),
        "{stderr}"
    );
    assert_eq!(std::fs::read_to_string(&commented_path).unwrap(), commented);
    let formatted = std::fs::read_to_string(&plain_path).unwrap();
    assert!(formatted.starts_with("name: Plain\n"), "{formatted}");

    // --check does not report the commented file as needing formatting.
    let output = tarn()
        .args(["fmt", "--check", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
}

// Git for Windows checks files out with CRLF line endings; `tarn fmt`
// writes them back as it found them instead of flagging every such file.
#[test]
fn fmt_keeps_a_files_crlf_line_endings() {
    let dir = TempDir::new().unwrap();
    let canonical = "name: Plain\r\n\r\nsteps:\r\n  - name: ping\r\n    request:\r\n      method: GET\r\n      url: http://localhost/x\r\n";
    let unordered = "steps:\r\n  - name: ping\r\n    request:\r\n      method: GET\r\n      url: http://localhost/x\r\nname: Plain\r\n";
    let canonical_path = write_test_file(&dir, "a.tarn.yaml", canonical);
    let output = tarn()
        .args(["fmt", "--check", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );

    let unordered_path = write_test_file(&dir, "b.tarn.yaml", unordered);
    let output = tarn()
        .args(["fmt", dir.path().to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(&canonical_path).unwrap(), canonical);
    assert_eq!(std::fs::read_to_string(&unordered_path).unwrap(), canonical);
}

// B9: a login that answers `302` + `Set-Cookie` must leave the session
// in the jar; reqwest used to follow the redirect internally and the
// intermediate Set-Cookie was lost.
#[test]
fn cookie_set_on_redirect_response_reaches_the_jar() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "redirect-cookie.tarn.yaml",
        &format!(
            r#"name: login redirect
steps:
  - name: login
    request:
      method: POST
      url: "{base}/cookies/login-redirect"
      body: {{ user: "a" }}
    assert:
      status: 200
      redirect:
        count: 1
      body:
        "$.session": "from-redirect"
  - name: later request uses the session
    request:
      method: GET
      url: "{base}/cookies/check"
    assert:
      body:
        "$.session": "from-redirect"
"#,
            base = server.base_url()
        ),
    );
    let output = tarn()
        .args(["run", &file, "--format", "json", "--no-last-run-json"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

// B12: a file lint cannot parse must not end in "No lint findings."
#[test]
fn lint_reports_unparsable_files_instead_of_no_findings() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "broken.tarn.yaml",
        "name: x\nsteps:\n  - name: a\n    request: [\n",
    );

    let output = tarn().args(["lint", &file]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("No lint findings"), "{stdout}");
    assert!(
        stdout.contains("1 file scanned (1 could not be parsed and was not linted)"),
        "{stdout}"
    );

    let output = tarn()
        .args(["lint", &file, "--format", "json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["errors"][0]["file"], file.as_str());
    assert!(parsed["errors"][0]["message"]
        .as_str()
        .unwrap()
        .contains("broken.tarn.yaml:5:1"));
}

// B12: validate names the file once, and a misspelled built-in is a
// validation error with a suggestion rather than a run-time failure.
#[test]
fn validate_names_the_file_once_and_suggests_builtin_names() {
    let dir = TempDir::new().unwrap();
    let missing_url = write_test_file(
        &dir,
        "missing-url.tarn.yaml",
        "name: x\nsteps:\n  - name: a\n    request:\n      method: GET\n",
    );
    let output = tarn().args(["validate", &missing_url]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.matches("missing-url.tarn.yaml").count(),
        1,
        "{stdout}"
    );
    assert!(stdout.contains("missing field `url`"), "{stdout}");

    let typo = write_test_file(
        &dir,
        "typo.tarn.yaml",
        r#"name: x
steps:
  - name: a
    request:
      method: GET
      url: "http://127.0.0.1:1/{{ $uuidd }}"
"#,
    );
    let output = tarn().args(["validate", &typo]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "unknown built-in function `$uuidd`; did you mean `$uuid`? at root.steps[0].request.url"
        ),
        "{stdout}"
    );

    // `tarn run` rejects the file before sending anything.
    let output = tarn()
        .args(["run", &typo, "--format", "json", "--no-last-run-json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stdout).contains("did you mean `$uuid`?"));
}

/// `schemas/v1/report.json` with every object closed: the published
/// schema stays open for older copies, but each field Tarn writes must
/// be documented.
fn strict_report_schema() -> jsonschema::Validator {
    fn close_objects(node: &mut serde_json::Value) {
        match node {
            serde_json::Value::Object(map) => {
                if map.contains_key("properties") && !map.contains_key("additionalProperties") {
                    map.insert(
                        "additionalProperties".into(),
                        serde_json::Value::Bool(false),
                    );
                }
                map.values_mut().for_each(close_objects);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(close_objects),
            _ => {}
        }
    }
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../schemas/v1/report.json");
    let mut schema: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    close_objects(&mut schema);
    jsonschema::validator_for(&schema).unwrap()
}

fn assert_report_matches_schema(validator: &jsonschema::Validator, label: &str, report: &str) {
    let value: serde_json::Value = serde_json::from_str(report)
        .unwrap_or_else(|e| panic!("{label} is not JSON: {e}\n{report}"));
    let errors: Vec<String> = validator
        .iter_errors(&value)
        .map(|e| format!("{e} at {}", e.instance_path()))
        .collect();
    assert!(errors.is_empty(), "{label}:\n{}", errors.join("\n"));
}

// B13: every report Tarn writes — stdout, rerun, the archived run and
// last-run.json — uses only fields documented in schemas/v1/report.json.
#[test]
fn every_written_report_is_documented_by_the_report_schema() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("upload.txt"), "hello").unwrap();
    let file = write_test_file(
        &dir,
        "rich.tarn.yaml",
        &format!(
            r#"name: rich
tests:
  main:
    steps:
      - name: upload
        request:
          method: POST
          url: "{base}/form-echo"
          multipart:
            fields:
              - {{ name: kind, value: avatar }}
            files:
              - {{ name: file, path: ./upload.txt, content_type: text/plain, filename: a.txt }}
        assert:
          status: 299
      - name: poll
        request: {{ method: GET, url: "{base}/users/99999" }}
        poll:
          until: {{ status: 200 }}
          interval: 10ms
          max_attempts: 2
    teardown:
      - name: clean up
        request: {{ method: GET, url: "{base}/health" }}
        assert:
          status: 500
"#,
            base = server.base_url()
        ),
    );
    let validator = strict_report_schema();

    let run = tarn()
        .args(["run", &file, "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(1));
    let stdout = String::from_utf8(run.stdout).unwrap();
    assert_report_matches_schema(&validator, "stdout report", &stdout);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    // A failed test teardown step carries its request and response too.
    let clean_up = &report["files"][0]["tests"][0]["teardown"][0];
    assert_eq!(clean_up["status"], "FAILED");
    assert_eq!(clean_up["response"]["status"], 200);
    let multipart = &report["files"][0]["tests"][0]["steps"][0]["request"]["multipart"];
    assert_eq!(
        multipart["fields"],
        serde_json::json!([{ "name": "kind", "value": "avatar" }])
    );
    let upload = &multipart["files"][0];
    assert_eq!(upload["name"], "file");
    assert_eq!(upload["content_type"], "text/plain");
    assert_eq!(upload["filename"], "a.txt");
    let path = upload["path"].as_str().unwrap();
    assert!(
        std::path::Path::new(path).starts_with(dir.path()) && path.ends_with("upload.txt"),
        "{path}"
    );

    let last_run = fs::read_to_string(dir.path().join(".tarn/last-run.json")).unwrap();
    assert_report_matches_schema(&validator, "last-run.json", &last_run);
    let run_id = serde_json::from_str::<serde_json::Value>(&last_run).unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let archived = fs::read_to_string(
        dir.path()
            .join(".tarn/runs")
            .join(&run_id)
            .join("report.json"),
    )
    .unwrap();
    assert_report_matches_schema(&validator, "archived report.json", &archived);

    let rerun = tarn()
        .args(["rerun", "--failed", "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let rerun_stdout = String::from_utf8(rerun.stdout).unwrap();
    assert_report_matches_schema(&validator, "rerun report", &rerun_stdout);
    let rerun_report: serde_json::Value = serde_json::from_str(&rerun_stdout).unwrap();
    assert_eq!(rerun_report["rerun_source"]["run_id"], run_id.as_str());
}

// C1: several paths, quoted globs and `.tarn.yml` files.
#[test]
fn commands_accept_several_paths_and_globs() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let health = |name: &str| {
        format!(
            "name: {name}\nsteps:\n  - name: ping\n    request:\n      method: GET\n      url: \"{}/health\"\n    assert:\n      status: 200\n",
            server.base_url()
        )
    };
    let a = write_test_file(&dir, "a.tarn.yaml", &health("a"));
    let b = write_test_file(&dir, "b.tarn.yml", &health("b"));
    write_test_file(&dir, "c.tarn.yaml", &health("c"));

    let output = tarn()
        .args(["run", &a, &b, "--format", "json", "--no-last-run-json"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let names: Vec<&str> = report["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["a", "b"]);

    // A glob the shell did not expand (quoted, or Windows).
    let pattern = dir.path().join("*.tarn.yaml").display().to_string();
    let output = tarn().args(["validate", &pattern]).output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("a.tarn.yaml") && stdout.contains("c.tarn.yaml"),
        "{stdout}"
    );
    assert!(!stdout.contains("b.tarn.yml"), "{stdout}");

    // A directory finds `.tarn.yml` files too.
    let output = tarn()
        .args([
            "list",
            &dir.path().display().to_string(),
            "--format",
            "json",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let listed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(listed["files"].as_array().unwrap().len(), 3);
}

// C1/C4: `tarn list` exits 2 when a file does not parse, like validate.
#[test]
fn list_exits_two_on_an_unparsable_file() {
    let dir = TempDir::new().unwrap();
    let broken = write_test_file(
        &dir,
        "broken.tarn.yaml",
        "name: x\nsteps:\n  - name: a\n    request: [\n",
    );
    for format in ["human", "json"] {
        let output = tarn()
            .args(["list", &broken, "--format", format])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{format}");
    }
}

// C2: validate reports every problem of a file at once, each at its
// line and column.
#[test]
fn validate_reports_every_problem_with_its_position() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "many.tarn.yaml",
        "name: many\nsteps:\n  - name: a\n    request:\n      methd: GET\n      url: \"http://x/{{ $uuidd }}\"\n    assert:\n      body:\n        \"$.id\": { equals: 1 }\n",
    );

    let output = tarn().args(["validate", &file]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{stdout}");
    assert!(
        lines[0].ends_with(&format!(
            "{file}:5:7: Unknown field 'methd' at root.steps[0].request. Did you mean 'method'?"
        )),
        "{stdout}"
    );
    assert!(
        lines[1].contains(&format!("{file}:6:22: unknown built-in function `$uuidd`")),
        "{stdout}"
    );
    assert!(
        lines[2].contains(&format!("{file}:9:19: Unknown field 'equals'")),
        "{stdout}"
    );
    assert!(lines[2].ends_with("Did you mean 'eq'?"), "{stdout}");

    let output = tarn()
        .args(["validate", &file, "--format", "json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let errors = parsed["files"][0]["errors"].as_array().unwrap();
    let located: Vec<(&str, u64, u64)> = errors
        .iter()
        .map(|e| {
            (
                e["code"].as_str().unwrap(),
                e["line"].as_u64().unwrap(),
                e["column"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        located,
        vec![
            ("tarn_validation", 5, 7),
            ("tarn_validation", 6, 22),
            ("tarn_validation", 9, 19)
        ]
    );
}

// C2: validate warns about `{{ env.* }}` the environment lacks, and
// takes --env / --var like run.
#[test]
fn validate_warns_about_undefined_env_and_accepts_env_and_var() {
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("tarn.config.yaml"),
        "environments:\n  staging:\n    vars:\n      token: s3cret\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("tarn.env.yaml"), "base_url: http://x\n").unwrap();
    let file = write_test_file(
        &dir,
        "env.tarn.yaml",
        "name: env\nsteps:\n  - name: a\n    request:\n      method: GET\n      url: \"{{ env.base_url }}/{{ env.token }}\"\n",
    );

    let output = tarn()
        .args(["validate", &file, "--format", "json"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "a warning does not fail validation"
    );
    let parsed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let warnings = parsed["files"][0]["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0]["code"], "undefined_env");
    assert_eq!(
        (warnings[0]["line"].as_u64(), warnings[0]["column"].as_u64()),
        (Some(6), Some(32))
    );

    for flags in [["--env", "staging"], ["--var", "token=t"]] {
        let output = tarn()
            .args(["validate", &file])
            .args(flags)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(!stdout.contains("warning"), "{flags:?}: {stdout}");
    }

    let output = tarn()
        .args(["validate", &file, "--var", "no-equals"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

// C2: a quoted status code is reported with the fix.
#[test]
fn validate_rejects_a_quoted_status_code() {
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "status.tarn.yaml",
        "name: s\nsteps:\n  - name: a\n    request: { method: GET, url: http://x }\n    assert:\n      status: \"200\"\n",
    );
    let output = tarn().args(["validate", &file]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains(":6:7: step 'a' assert.status: status \"200\" is a string, which never equals a status code; write the number: 200"), "{stdout}");
}

#[test]
fn short_help_is_grouped_brief_and_free_of_ticket_ids() {
    let top = tarn().arg("-h").output().unwrap();
    let top = String::from_utf8(top.stdout).unwrap();
    let commands: Vec<&str> = top
        .lines()
        .skip_while(|l| !l.starts_with("Commands:"))
        .skip(1)
        .take_while(|l| !l.is_empty())
        .filter_map(|l| l.split_whitespace().next())
        .filter(|c| *c != "help")
        .collect();
    assert!(commands.len() > 15, "{top}");

    for command in std::iter::once(None).chain(commands.iter().map(Some)) {
        let mut cmd = tarn();
        if let Some(command) = command {
            cmd.arg(command);
        }
        let out = cmd.arg("-h").output().unwrap();
        let help = String::from_utf8(out.stdout).unwrap();
        assert!(
            !help.contains("NAZ-"),
            "{command:?} -h names a ticket:\n{help}"
        );
        for line in help.lines() {
            assert!(
                line.chars().count() <= 130,
                "{command:?} -h has a {}-character line:\n{line}",
                line.chars().count()
            );
        }
    }

    let run = tarn().args(["run", "-h"]).output().unwrap();
    let run = String::from_utf8(run.stdout).unwrap();
    for heading in [
        "Selection:",
        "Environment:",
        "Output:",
        "Execution:",
        "Transport and TLS:",
        "Artifacts:",
    ] {
        assert!(run.contains(heading), "missing {heading}:\n{run}");
    }
    // The details stay in --help.
    let long = tarn().args(["run", "--help"]).output().unwrap();
    let long = String::from_utf8(long.stdout).unwrap();
    assert!(long.contains("serial_only: true"), "{long}");
    assert!(!run.contains("serial_only: true"), "{run}");
}

fn health_file(base_url: &str) -> String {
    format!(
        "name: health\nsteps:\n  - name: ping\n    request:\n      method: GET\n      url: \"{base_url}/health\"\n    assert:\n      status: 200\n"
    )
}

#[test]
fn dash_c_runs_in_another_directory() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    write_test_file(&dir, "health.tarn.yaml", &health_file(&server.base_url()));

    let out = tarn()
        .arg("-C")
        .arg(dir.path())
        .args(["run", "--format", "json", "--no-last-run-json"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let file = report["files"][0]["file"].as_str().unwrap();
    assert!(
        file.ends_with("health.tarn.yaml") && !file.contains("/./"),
        "{file}"
    );

    let missing = tarn()
        .args(["-C", "/definitely/not/here", "list"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("cannot change to directory"));
}

#[test]
fn env_accepts_format_json_like_other_commands() {
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("tarn.config.yaml"),
        "environments:\n  staging: {}\n",
    )
    .unwrap();
    for args in [&["env", "--format", "json"][..], &["env", "--json"][..]] {
        let out = tarn().args(args).current_dir(dir.path()).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(doc["environments"].to_string().contains("staging"), "{doc}");
    }
    let bad = tarn().args(["env", "--format", "xml"]).output().unwrap();
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn import_hurl_refuses_to_overwrite_without_force() {
    let dir = TempDir::new().unwrap();
    let hurl = dir.path().join("api.hurl");
    std::fs::write(&hurl, "GET http://localhost:3000/health\nHTTP 200\n").unwrap();
    let target = dir.path().join("api.tarn.yaml");
    std::fs::write(&target, "# hand-written, keep me\n").unwrap();

    let refused = tarn().arg("import-hurl").arg(&hurl).output().unwrap();
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--force"));
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "# hand-written, keep me\n"
    );

    let forced = tarn()
        .arg("import-hurl")
        .arg(&hurl)
        .arg("--force")
        .output()
        .unwrap();
    assert_eq!(forced.status.code(), Some(0));
    assert!(std::fs::read_to_string(&target)
        .unwrap()
        .contains("/health"));
}

#[test]
fn jobs_implies_parallel_and_must_be_positive() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    write_test_file(&dir, "health.tarn.yaml", &health_file(&server.base_url()));

    let out = tarn()
        .args(["run", "-j", "2", "--format", "json", "--no-last-run-json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    // The parallel-isolation warning shows that -j switched parallel on.
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--parallel enabled"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let zero = tarn().args(["run", "-j", "0"]).output().unwrap();
    assert_eq!(zero.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&zero.stderr).contains("must be at least 1"));
}

#[test]
fn contradictory_run_flags_are_rejected() {
    for args in [
        &["run", "--select", "a.tarn.yaml", "--test-filter", "t"][..],
        &["run", "--select", "a.tarn.yaml", "--step-filter", "0"][..],
        &["run", "--report-json", "out.json", "--no-last-run-json"][..],
    ] {
        let out = tarn().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("cannot be used with"),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn html_without_a_path_goes_to_a_pipe() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    write_test_file(&dir, "health.tarn.yaml", &health_file(&server.base_url()));

    let out = tarn()
        .args(["run", "--format", "html", "--no-last-run-json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("<!DOCTYPE html>"));
    assert!(!String::from_utf8_lossy(&out.stderr).contains("HTML report saved"));
}

#[test]
fn inspect_takes_run_like_the_other_commands_and_finds_files_by_path() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    write_test_file(&dir, "health.tarn.yaml", &health_file(&server.base_url()));
    // No paths: the report names the file by its absolute path.
    let run = tarn()
        .args(["run", "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(0));

    let inspect = |args: &[&str]| tarn().args(args).current_dir(dir.path()).output().unwrap();
    for args in [
        &[
            "inspect",
            "--run",
            "last",
            "health.tarn.yaml::health",
            "--format",
            "json",
        ][..],
        &[
            "inspect",
            "last",
            "./health.tarn.yaml::health",
            "--format",
            "json",
        ][..],
    ] {
        let out = inspect(args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let view: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(view["target"], "test", "{view}");
    }
    // No run at all means the latest one.
    assert_eq!(inspect(&["inspect"]).status.code(), Some(0));
    let both = inspect(&["inspect", "--run", "last", "a", "b"]);
    assert_eq!(both.status.code(), Some(2));
}

#[test]
fn old_runs_are_pruned_to_runs_retention() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("tarn.config.yaml"), "runs_retention: 2\n").unwrap();
    write_test_file(&dir, "health.tarn.yaml", &health_file(&server.base_url()));

    let mut run_ids = Vec::new();
    for _ in 0..3 {
        let out = tarn()
            .args(["run", "--format", "json"])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
        run_ids.push(run_id_from_stderr(&String::from_utf8_lossy(&out.stderr)));
    }

    let mut kept: Vec<String> = std::fs::read_dir(dir.path().join(".tarn/runs"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    kept.sort();
    assert_eq!(kept, run_ids[1..], "the oldest run goes");
    // The aliases still resolve over what is left.
    let prev = tarn()
        .args(["inspect", "prev", "--format", "json"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(prev.status.code(), Some(0));
}

fn run_json(dir: &TempDir, args: &[&str]) -> (Option<i32>, serde_json::Value, String) {
    let out = tarn()
        .args(["run", "--format", "json", "--no-last-run-json"])
        .args(args)
        .current_dir(dir.path())
        .output()
        .unwrap();
    let report = serde_json::from_slice(&out.stdout).unwrap_or(serde_json::Value::Null);
    (
        out.status.code(),
        report,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn report_file_names(report: &serde_json::Value) -> Vec<String> {
    let mut names: Vec<String> = report["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            std::path::Path::new(f["file"].as_str().unwrap())
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn exclude_tag_and_bang_tags_skip_tagged_files() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let ping = |tags: &str| {
        format!(
            "name: f\ntags: [{tags}]\nsteps:\n  - name: ping\n    request: {{ method: GET, url: \"{}/health\" }}\n    assert: {{ status: 200 }}\n",
            server.base_url()
        )
    };
    write_test_file(&dir, "fast.tarn.yaml", &ping("smoke"));
    write_test_file(&dir, "slow.tarn.yaml", &ping("smoke, slow"));
    write_test_file(&dir, "other.tarn.yaml", &ping("nightly"));

    for args in [
        &["--tag", "smoke", "--exclude-tag", "slow"][..],
        &["--tag", "smoke,!slow"][..],
    ] {
        let (code, report, stderr) = run_json(&dir, args);
        assert_eq!(code, Some(0), "{args:?}: {stderr}");
        assert_eq!(report_file_names(&report), ["fast.tarn.yaml"], "{args:?}");
    }

    let (_, report, _) = run_json(&dir, &["--exclude-tag", "slow,nightly"]);
    assert_eq!(report_file_names(&report), ["fast.tarn.yaml"]);
}

#[test]
fn timeout_flag_overrides_file_defaults_but_not_the_step() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let url = format!("{}/slow?ms=400", server.base_url());
    write_test_file(
        &dir,
        "slow.tarn.yaml",
        &format!(
            "name: slow\ndefaults:\n  timeout: 5000\nsteps:\n  - name: default budget\n    request: {{ method: GET, url: \"{url}\" }}\n    assert: {{ status: 200 }}\n  - name: own budget\n    timeout: 5000\n    request: {{ method: GET, url: \"{url}\" }}\n    assert: {{ status: 200 }}\n"
        ),
    );

    let (code, report, _) = run_json(&dir, &[]);
    assert_eq!(code, Some(0), "5s defaults are enough: {report}");

    let (code, report, _) = run_json(&dir, &["--timeout", "100ms"]);
    assert_eq!(code, Some(3), "{report}");
    let steps = &report["files"][0]["tests"][0]["steps"];
    assert_eq!(steps[0]["status"], "FAILED");
    assert_eq!(steps[0]["failure_category"], "timeout");
    assert_eq!(steps[1]["status"], "PASSED", "a step's own timeout wins");

    for bad in ["0", "soon"] {
        let out = tarn()
            .args(["run", "--timeout", bad])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "--timeout {bad}");
    }
}

#[test]
fn header_flag_is_sent_and_overrides_defaults_but_not_the_step() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    // Status 599 never comes, so each step fails and its request lands
    // in the report.
    write_test_file(
        &dir,
        "h.tarn.yaml",
        &format!(
            "name: h\ndefaults:\n  headers:\n    x-trace: from-defaults\nsteps:\n  - name: inherits\n    request: {{ method: GET, url: \"{0}/health\" }}\n    assert: {{ status: 599 }}\n  - name: own\n    request:\n      method: GET\n      url: \"{0}/health\"\n      headers: {{ X-Trace: from-step }}\n    assert: {{ status: 599 }}\n",
            server.base_url()
        ),
    );

    let (code, report, stderr) = run_json(
        &dir,
        &[
            "-H",
            "X-Trace: from-cli",
            "--header",
            "X-Extra:  two words ",
        ],
    );
    assert_eq!(code, Some(1), "{stderr}");
    let steps = &report["files"][0]["tests"][0]["steps"];
    let headers = |i: usize| steps[i]["request"]["headers"].as_object().unwrap().clone();
    let first = headers(0);
    assert_eq!(first["X-Trace"], "from-cli", "{first:?}");
    assert!(
        !first.contains_key("x-trace"),
        "the defaults' spelling is replaced: {first:?}"
    );
    assert_eq!(first["X-Extra"], "two words");
    assert_eq!(headers(1)["X-Trace"], "from-step");

    for bad in ["no-colon", ": empty-name", "Two Words: x"] {
        let out = tarn()
            .args(["run", "-H", bad])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "-H {bad:?}");
    }
}

#[test]
fn fail_fast_within_test_flag_skips_the_rest_of_the_test() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    write_test_file(
        &dir,
        "ff.tarn.yaml",
        &format!(
            "name: ff\nsteps:\n  - name: breaks\n    request: {{ method: GET, url: \"{0}/health\" }}\n    assert: {{ status: 599 }}\n  - name: after\n    request: {{ method: GET, url: \"{0}/health\" }}\n    assert: {{ status: 200 }}\n",
            server.base_url()
        ),
    );

    let (_, report, _) = run_json(&dir, &[]);
    assert_eq!(
        report["files"][0]["tests"][0]["steps"][1]["status"],
        "PASSED"
    );

    let (code, report, _) = run_json(&dir, &["--fail-fast-within-test"]);
    assert_eq!(code, Some(1));
    let after = &report["files"][0]["tests"][0]["steps"][1];
    assert_eq!(
        after["failure_category"], "skipped_due_to_fail_fast",
        "{after}"
    );
}

#[test]
fn bail_stops_after_the_first_failed_file() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = |status: u16| {
        format!(
            "name: f\nsteps:\n  - name: ping\n    request: {{ method: GET, url: \"{}/health\" }}\n    assert: {{ status: {status} }}\n",
            server.base_url()
        )
    };
    write_test_file(&dir, "a_ok.tarn.yaml", &file(200));
    write_test_file(&dir, "b_broken.tarn.yaml", &file(599));
    write_test_file(&dir, "c_never.tarn.yaml", &file(599));

    let (_, report, _) = run_json(&dir, &[]);
    assert_eq!(report_file_names(&report).len(), 3);

    // Sequential, and parallel with one worker so the order is fixed.
    for extra in [&[][..], &["-j", "1"][..]] {
        let mut args = vec!["--bail"];
        args.extend_from_slice(extra);
        let (code, report, stderr) = run_json(&dir, &args);
        assert_eq!(code, Some(1), "{args:?}");
        assert_eq!(
            report_file_names(&report),
            ["a_ok.tarn.yaml", "b_broken.tarn.yaml"],
            "{args:?}"
        );
        assert!(
            stderr.contains("(--bail): 1 of 3 files not run"),
            "{args:?}: {stderr}"
        );
    }

    // Nothing to report when every file passes.
    std::fs::remove_file(dir.path().join("b_broken.tarn.yaml")).unwrap();
    std::fs::remove_file(dir.path().join("c_never.tarn.yaml")).unwrap();
    let (code, _, stderr) = run_json(&dir, &["--bail"]);
    assert_eq!(code, Some(0));
    assert!(!stderr.contains("--bail"), "{stderr}");
}

#[test]
fn quiet_prints_only_failures_and_the_summary() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    write_test_file(
        &dir,
        "q.tarn.yaml",
        &format!(
            "name: q\nsteps:\n  - name: passing step\n    request: {{ method: GET, url: \"{0}/health\" }}\n    assert: {{ status: 200 }}\n  - name: failing step\n    request: {{ method: GET, url: \"{0}/health\" }}\n    assert: {{ status: 599 }}\n",
            server.base_url()
        ),
    );

    let out = tarn()
        .args(["run", "-q", "--format", "human"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stdout.contains("failing step"), "{stdout}");
    assert!(!stdout.contains("passing step"), "{stdout}");
    assert!(stdout.contains("1 passed, 1 failed"), "{stdout}");
    assert!(!stderr.contains("run id:"), "{stderr}");
    // The compact default format is quiet too.
    let out = tarn()
        .args(["run", "--quiet"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("failing step"), "{stdout}");
    assert!(!stdout.contains("passing step"), "{stdout}");
    // The run is still recorded.
    assert!(dir.path().join(".tarn/last-run.json").is_file());
}

fn init_in(dir: &TempDir, args: &[&str]) -> std::process::Output {
    tarn()
        .arg("init")
        .args(args)
        .current_dir(dir.path())
        .output()
        .unwrap()
}

#[test]
fn init_with_a_base_url_passes_its_first_run() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    // The trailing slash is dropped so `{{ env.base_url }}/health` works.
    let url = format!("{}/", server.base_url());

    let out = init_in(&dir, &["--base-url", &url]);
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!(
            "expects GET {}/health to answer 200",
            server.base_url()
        )),
        "{stdout}"
    );
    for path in [
        "tests/health.tarn.yaml",
        "examples/auth-flow.tarn.yaml",
        "examples/polling-job.tarn.yaml",
        "examples/multipart-upload.tarn.yaml",
        "examples/multi-user-session.tarn.yaml",
        "fixtures/upload-demo.txt",
        "tarn.config.yaml",
    ] {
        assert!(dir.path().join(path).is_file(), "{path}");
    }
    let env = std::fs::read_to_string(dir.path().join("tarn.env.yaml")).unwrap();
    assert!(
        env.starts_with(&format!("base_url: {}\n", server.base_url())),
        "{env}"
    );

    let run = tarn()
        .args(["run"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        run.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&run.stdout)
    );
}

#[test]
fn init_defaults_to_localhost_and_keeps_existing_files() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("tarn.env.yaml"), "base_url: mine\n").unwrap();

    let out = init_in(&dir, &[]);
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("skip tarn.env.yaml (already exists)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("expects GET http://localhost:3000/health"),
        "{stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("tarn.env.yaml")).unwrap(),
        "base_url: mine\n"
    );

    let fresh = TempDir::new().unwrap();
    init_in(&fresh, &[]);
    let env = std::fs::read_to_string(fresh.path().join("tarn.env.yaml")).unwrap();
    assert!(
        env.starts_with("base_url: http://localhost:3000\n"),
        "{env}"
    );
}

#[test]
fn init_demo_writes_a_valid_test_of_the_public_demo_api() {
    let dir = TempDir::new().unwrap();
    let out = init_in(&dir, &["--demo"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(dir.path().join("tests/demo.tarn.yaml").is_file());
    assert!(!dir.path().join("tests/health.tarn.yaml").exists());
    let env = std::fs::read_to_string(dir.path().join("tarn.env.yaml")).unwrap();
    assert!(
        env.starts_with("base_url: https://jsonplaceholder.typicode.com\n"),
        "{env}"
    );

    let validate = tarn()
        .args(["validate"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(
        validate.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&validate.stdout)
    );
}

#[test]
fn init_rejects_a_bad_base_url_and_demo_with_a_base_url() {
    for args in [
        &["--base-url", "ftp://example.com"][..],
        &["--base-url", "localhost:3000"][..],
        &["--base-url", "not a url"][..],
        &["--demo", "--base-url", "http://x"][..],
    ] {
        let dir = TempDir::new().unwrap();
        let out = init_in(&dir, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(
            std::fs::read_dir(dir.path()).unwrap().next().is_none(),
            "{args:?} wrote files"
        );
    }
}

#[test]
fn ndjson_and_events_report_each_step_as_it_starts_and_ends() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    write_test_file(
        &dir,
        "live.tarn.yaml",
        &format!(
            "name: live\nsetup:\n  - name: warm up\n    request: {{ method: GET, url: \"{0}/health\" }}\ntests:\n  t:\n    steps:\n      - name: first\n        request: {{ method: GET, url: \"{0}/health\" }}\n      - name: slow second\n        request: {{ method: GET, url: \"{0}/slow?ms=300\" }}\n",
            server.base_url()
        ),
    );

    let out = tarn()
        .args(["run", "--ndjson"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let events: Vec<serde_json::Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let trail: Vec<String> = events
        .iter()
        .map(|e| {
            format!(
                "{} {}",
                e["event"].as_str().unwrap(),
                e["step"].as_str().unwrap_or("")
            )
        })
        .collect();
    assert_eq!(
        trail,
        [
            "file_started ",
            "step_started warm up",
            "step_finished warm up",
            "step_started first",
            "step_finished first",
            "step_started slow second",
            "step_finished slow second",
            "test_finished ",
            "file_finished ",
            "done ",
        ]
    );
    assert_eq!(events[1]["phase"], "setup");
    assert_eq!(events[3]["progress"]["index"], 1);
    assert_eq!(events[5]["progress"]["index"], 2);
    assert_eq!(events[5]["progress"]["total"], 2);

    // events.jsonl: the test starts before its steps, each step starts
    // before it ends, with the URL as written.
    let run_dir = dir
        .path()
        .join(".tarn/runs")
        .join(run_id_from_stderr(&String::from_utf8_lossy(&out.stderr)));
    let log: Vec<serde_json::Value> = std::fs::read_to_string(run_dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let kinds: Vec<&str> = log
        .iter()
        .map(|e| e["event"].as_str().or(e["kind"].as_str()).unwrap_or("?"))
        .collect();
    let position = |kind: &str, step: &str| {
        log.iter()
            .position(|e| {
                (e["event"] == kind || e["kind"] == kind)
                    && (step.is_empty() || e.to_string().contains(&format!("\"step\":\"{step}\"")))
            })
            .unwrap_or_else(|| panic!("no {kind} {step}: {kinds:?}"))
    };
    assert!(position("test_started", "") < position("step_started", "first"));
    assert!(position("step_started", "first") < position("step_completed", "first"));
    assert!(position("step_completed", "first") < position("step_started", "slow second"));
    let started = &log[position("step_started", "slow second")];
    assert!(
        started
            .to_string()
            .contains(&format!("{}/slow?ms=300", server.base_url())),
        "{started}"
    );
}

/// Output of a running `tarn run --watch`, collected as it arrives.
struct Watching {
    child: std::process::Child,
    stdout: std::sync::Arc<std::sync::Mutex<String>>,
    stderr: std::sync::Arc<std::sync::Mutex<String>>,
}

impl Watching {
    fn start(dir: &TempDir) -> Self {
        let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin("tarn"))
            .args(["run", "--watch", "--format", "human", "--no-last-run-json"])
            .current_dir(dir.path())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let collect = |stream: Box<dyn std::io::Read + Send>| {
            let buffer = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
            let sink = buffer.clone();
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut chunk = [0u8; 4096];
                while let Ok(n) = stream.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    sink.lock()
                        .unwrap()
                        .push_str(&String::from_utf8_lossy(&chunk[..n]));
                }
            });
            buffer
        };
        let stdout = collect(Box::new(child.stdout.take().unwrap()));
        let stderr = collect(Box::new(child.stderr.take().unwrap()));
        Self {
            child,
            stdout,
            stderr,
        }
    }

    /// Wait until `ready` holds for (stdout, stderr), up to 30 s.
    fn wait_for(&self, what: &str, ready: impl Fn(&str, &str) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let (out, err) = (
                self.stdout.lock().unwrap().clone(),
                self.stderr.lock().unwrap().clone(),
            );
            if ready(&out, &err) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}\nstdout:\n{out}\nstderr:\n{err}"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn watch_runs_new_test_files_and_reruns_on_body_file_changes() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    std::fs::create_dir(dir.path().join("tests")).unwrap();
    write_test_file(&dir, "tests/body.json", "{\"n\": 1}");
    let file = |name: &str, extra: &str| {
        format!(
            "name: {name}\nsteps:\n  - name: ping\n    request:\n      method: POST\n      url: \"{}/form-echo\"\n{extra}",
            server.base_url()
        )
    };
    write_test_file(
        &dir,
        "tests/reader.tarn.yaml",
        &file("reader", "      body_file: body.json\n"),
    );

    let watching = Watching::start(&dir);
    let runs_of = |out: &str, name: &str| out.matches(&format!("{name}.tarn.yaml")).count();
    watching.wait_for("the first run", |out, err| {
        runs_of(out, "reader") == 1 && err.contains("Watching for changes")
    });

    // A file created while watching is found and run on its own.
    write_test_file(&dir, "tests/newcomer.tarn.yaml", &file("newcomer", ""));
    watching.wait_for("the new file to run", |out, _| {
        runs_of(out, "newcomer") == 1
    });
    assert_eq!(runs_of(&watching.stdout.lock().unwrap(), "reader"), 1);

    // Editing the body file reruns the file that reads it, and only it.
    write_test_file(&dir, "tests/body.json", "{\"n\": 2}");
    watching.wait_for("the reader to rerun", |out, _| runs_of(out, "reader") == 2);
    assert_eq!(runs_of(&watching.stdout.lock().unwrap(), "newcomer"), 1);
}

/// A file whose tests create users on the demo server and delete them
/// in their own `teardown:`. The file's teardown checks none is left.
fn cleanup_file(base: &str) -> String {
    format!(
        r#"name: cleanup
defaults:
  headers:
    Content-Type: application/json
setup:
  - name: login
    request:
      method: POST
      url: "{base}/auth/login"
      body: {{ email: admin@example.com, password: password123 }}
    capture:
      token: $.token
tests:
  passes:
    steps:
      - name: create
        request:
          method: POST
          url: "{base}/users"
          headers: AUTH
          body: {{ name: Pat, email: pat@example.com }}
        capture:
          user_id: $.id
        assert:
          status: 201
    teardown:
      - name: delete
        request:
          method: DELETE
          url: "{base}/users/{{{{ capture.user_id }}}}"
          headers: AUTH
        assert:
          status: 204
  fails:
    steps:
      - name: create
        request:
          method: POST
          url: "{base}/users"
          headers: AUTH
          body: {{ name: Sam, email: sam@example.com }}
        capture:
          user_id: $.id
        assert:
          status: 201
      - name: wrong expectation
        request:
          method: GET
          url: "{base}/users/{{{{ capture.user_id }}}}"
          headers: AUTH
        assert:
          status: 500
      - name: after the failure
        request:
          method: GET
          url: "{base}/health"
    teardown:
      - name: delete
        request:
          method: DELETE
          url: "{base}/users/{{{{ capture.user_id }}}}"
          headers: AUTH
        assert:
          status: 204
      - name: gone
        request:
          method: GET
          url: "{base}/users/{{{{ capture.user_id }}}}"
          headers: AUTH
        assert:
          status: 404
  never_created:
    steps:
      - name: create with a bad email
        request:
          method: POST
          url: "{base}/users"
          headers: AUTH
          body: {{ name: Bad, email: nope }}
        capture:
          user_id:
            jsonpath: $.id
            optional: true
        assert:
          status: 201
    teardown:
      - name: delete
        if: "{{{{ capture.user_id }}}}"
        request:
          method: DELETE
          url: "{base}/users/{{{{ capture.user_id }}}}"
          headers: AUTH
teardown:
  - name: none left
    request:
      method: GET
      url: "{base}/users"
      headers: AUTH
    assert:
      body:
        "$.meta.totalCount": 0
"#
    )
    .replace("AUTH", r#"{ Authorization: "Bearer {{ capture.token }}" }"#)
}

fn test_named<'a>(report: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    report["files"][0]["tests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == name)
        .unwrap_or_else(|| panic!("no test {name} in {report}"))
}

fn step_names_and_status(steps: &serde_json::Value) -> Vec<(String, String)> {
    steps
        .as_array()
        .unwrap_or_else(|| panic!("not a step list: {steps}"))
        .iter()
        .map(|s| {
            (
                s["name"].as_str().unwrap().to_string(),
                s["status"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn a_test_teardown_cleans_up_after_a_pass_a_failure_and_a_fail_fast_stop() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    write_test_file(&dir, "cleanup.tarn.yaml", &cleanup_file(&server.base_url()));

    let (code, report, stderr) = run_json(&dir, &["--fail-fast-within-test"]);
    assert_eq!(code, Some(1), "{stderr}");

    let passes = test_named(&report, "passes");
    assert_eq!(passes["status"], "PASSED");
    assert_eq!(
        step_names_and_status(&passes["teardown"]),
        [("delete".into(), "PASSED".into())]
    );

    // The failure stops the test's steps, not its teardown, which sees
    // the id the test captured.
    let fails = test_named(&report, "fails");
    assert_eq!(fails["status"], "FAILED");
    let skipped = &fails["steps"][2];
    assert_eq!(skipped["failure_category"], "skipped_due_to_fail_fast");
    assert_eq!(
        step_names_and_status(&fails["teardown"]),
        [
            ("delete".into(), "PASSED".into()),
            ("gone".into(), "PASSED".into())
        ]
    );

    // No id was captured: `if:` skips the delete cleanly.
    let never = test_named(&report, "never_created");
    assert_eq!(never["status"], "FAILED");
    assert_eq!(never["teardown"][0]["status"], "PASSED");
    assert_eq!(
        never["teardown"][0]["failure_category"],
        "skipped_by_condition"
    );

    // Every record is gone by the time the file's teardown runs.
    assert_eq!(
        step_names_and_status(&report["files"][0]["teardown"]),
        [("none left".into(), "PASSED".into())],
        "{report}"
    );
    // Teardown steps count: 1 setup, 5 test steps, 4 test teardown
    // steps, 1 file teardown.
    assert_eq!(report["summary"]["steps"]["total"], 11);
}

#[test]
fn a_failed_test_teardown_step_fails_the_test_and_the_rest_still_run() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    write_test_file(
        &dir,
        "td.tarn.yaml",
        &format!(
            "name: td\ntests:\n  t:\n    steps:\n      - name: ok\n        request: {{ method: GET, url: \"{0}/health\" }}\n    teardown:\n      - name: broken\n        request: {{ method: GET, url: \"{0}/health\" }}\n        assert: {{ status: 500 }}\n      - name: still runs\n        request: {{ method: GET, url: \"{0}/health\" }}\nteardown:\n  - name: file broken\n    request: {{ method: GET, url: \"{0}/health\" }}\n    assert: {{ status: 500 }}\n  - name: file still runs\n    request: {{ method: GET, url: \"{0}/health\" }}\n",
            server.base_url()
        ),
    );

    // Clean-up never stops at a failure, fail-fast or not.
    let (code, report, stderr) = run_json(&dir, &["--fail-fast-within-test"]);
    assert_eq!(code, Some(1), "{stderr}");
    let t = test_named(&report, "t");
    assert_eq!(t["status"], "FAILED");
    assert_eq!(t["steps"][0]["status"], "PASSED");
    assert_eq!(
        step_names_and_status(&t["teardown"]),
        [
            ("broken".into(), "FAILED".into()),
            ("still runs".into(), "PASSED".into())
        ]
    );
    assert_eq!(
        step_names_and_status(&report["files"][0]["teardown"]),
        [
            ("file broken".into(), "FAILED".into()),
            ("file still runs".into(), "PASSED".into())
        ]
    );

    // Each format names the phase.
    let llm = tarn()
        .args([
            "run",
            "--format",
            "llm",
            "--no-last-run-json",
            "td.tarn.yaml",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let llm = String::from_utf8_lossy(&llm.stdout);
    assert!(
        llm.contains("FAIL td.tarn.yaml::t::<teardown>::broken\n"),
        "{llm}"
    );

    let human = tarn()
        .args([
            "run",
            "--format",
            "human",
            "--no-last-run-json",
            "td.tarn.yaml",
        ])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let human = String::from_utf8_lossy(&human.stdout);
    let at = |needle: &str| {
        human
            .find(needle)
            .unwrap_or_else(|| panic!("no {needle:?} in {human}"))
    };
    assert!(
        at("ok") < at("t teardown") && at("t teardown") < at("broken"),
        "{human}"
    );

    let ndjson = tarn()
        .args(["run", "--ndjson", "td.tarn.yaml"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    let events: Vec<serde_json::Value> = String::from_utf8_lossy(&ndjson.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let broken: Vec<&serde_json::Value> = events.iter().filter(|e| e["step"] == "broken").collect();
    assert_eq!(broken.len(), 2, "started and finished: {events:?}");
    for event in &broken {
        assert_eq!(event["phase"], "test_teardown");
        assert_eq!(event["test"], "t");
        assert_eq!(event["step_index"], 0);
    }
    let finished = events
        .iter()
        .find(|e| e["event"] == "test_finished")
        .unwrap();
    assert_eq!(finished["steps"]["total"], 3);
    assert_eq!(finished["steps"]["failed"], 1);

    let run_dir = dir
        .path()
        .join(".tarn/runs")
        .join(run_id_from_stderr(&String::from_utf8_lossy(&ndjson.stderr)));
    let log = std::fs::read_to_string(run_dir.join("events.jsonl")).unwrap();
    let completed: Vec<serde_json::Value> = log
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|e| e["event"] == "step_completed" || e["kind"] == "step_completed")
        .collect();
    let phases: Vec<(&str, &str)> = completed
        .iter()
        .map(|e| (e["phase"].as_str().unwrap(), e["step"].as_str().unwrap()))
        .collect();
    assert_eq!(
        phases,
        [
            ("test", "ok"),
            ("test_teardown", "broken"),
            ("test_teardown", "still runs"),
            ("teardown", "file broken"),
            ("teardown", "file still runs"),
        ]
    );
}

#[test]
fn selecting_one_step_still_runs_its_test_teardown() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    write_test_file(
        &dir,
        "sel.tarn.yaml",
        &format!(
            "name: sel\ntests:\n  t:\n    steps:\n      - name: first\n        request: {{ method: GET, url: \"{0}/health\" }}\n      - name: second\n        request: {{ method: GET, url: \"{0}/health\" }}\n    teardown:\n      - name: clean\n        request: {{ method: GET, url: \"{0}/health\" }}\n",
            server.base_url()
        ),
    );
    let (code, report, stderr) = run_json(&dir, &["--select", "sel.tarn.yaml::t::second"]);
    assert_eq!(code, Some(0), "{stderr}");
    let t = test_named(&report, "t");
    assert_eq!(
        step_names_and_status(&t["steps"]),
        [("second".into(), "PASSED".into())]
    );
    assert_eq!(
        step_names_and_status(&t["teardown"]),
        [("clean".into(), "PASSED".into())]
    );
}

// ---------------------------------------------------------------------------
// Bodies sent as they are (non-JSON Content-Type)
// ---------------------------------------------------------------------------

/// In-process server that answers every request with what it received:
/// the path and query as sent (still encoded), the Content-Type, and the
/// body as hex and as (lossy) text.
struct EchoServer {
    port: u16,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl EchoServer {
    fn start() -> Self {
        let (listener, port) = bind_ephemeral_listener();
        listener.set_nonblocking(true).unwrap();
        let (shutdown, stopped) = tokio::sync::oneshot::channel::<()>();
        let thread = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                let app = Router::new().fallback(echo);
                axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        let _ = stopped.await;
                    })
                    .await
                    .unwrap();
            });
        });
        Self {
            port,
            shutdown: Some(shutdown),
            thread: Some(thread),
        }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/echo", self.port)
    }
}

impl Drop for EchoServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

async fn echo(
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Json<serde_json::Value> {
    let hex: String = body.iter().map(|b| format!("{b:02x}")).collect();
    Json(json!({
        "path": uri.path(),
        "query": uri.query(),
        "content_type": headers.get("content-type").and_then(|v| v.to_str().ok()),
        "hex": hex,
        "text": String::from_utf8_lossy(&body),
    }))
}

/// Bytes that are not UTF-8 and hold a `{{ }}` a template engine would
/// trip on: a verbatim `body_file` must arrive exactly like this.
const BLOB: &[u8] = &[0x00, 0xff, b'{', b'{', b' ', b'x', b' ', b'}', b'}', 0x89];

fn verbatim_bodies_file(dir: &TempDir, url: &str) -> String {
    fs::write(dir.path().join("blob.bin"), BLOB).unwrap();
    fs::write(dir.path().join("payload.json"), r#"{"id": "{{ env.id }}"}"#).unwrap();
    let path = dir.path().join("bodies.tarn.yaml");
    fs::write(
        &path,
        format!(
            r#"name: bodies
env:
  id: "42"
steps:
  - name: xml text
    request:
      method: POST
      url: "{url}"
      headers:
        Content-Type: "application/xml; charset=utf-8"
      body: "<user><id>{{{{ env.id }}}}</id></user>"
    assert:
      body:
        "$.content_type": "application/xml; charset=utf-8"
        "$.text": "<user><id>42</id></user>"
  - name: binary file
    request:
      method: PUT
      url: "{url}"
      headers:
        Content-Type: application/octet-stream
      body_file: blob.bin
    assert:
      body:
        "$.content_type": application/octet-stream
        "$.hex": "00ff7b7b2078207d7d89"
  - name: json string
    request:
      method: POST
      url: "{url}"
      body: "hello"
    assert:
      body:
        "$.content_type": application/json
        "$.text": '"hello"'
  - name: json string under a json type
    request:
      method: POST
      url: "{url}"
      headers:
        Content-Type: application/vnd.api+json
      body: "hello"
    assert:
      body:
        "$.text": '"hello"'
  - name: json file
    request:
      method: POST
      url: "{url}"
      body_file: payload.json
    assert:
      body:
        "$.content_type": application/json
        "$.text": '{{"id":"42"}}'
"#
        ),
    )
    .unwrap();
    path.display().to_string()
}

#[test]
fn text_and_file_bodies_under_a_non_json_type_are_sent_as_they_are() {
    let server = EchoServer::start();
    let dir = TempDir::new().unwrap();
    let file = verbatim_bodies_file(&dir, &server.url());

    let output = tarn()
        .args(["run", &file, "--format", "json", "--no-last-run-json"])
        .args(["--verbose-responses"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");

    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let steps = &report["files"][0]["tests"][0]["steps"];
    assert_eq!(
        steps[0]["request"]["body"],
        json!("<user><id>42</id></user>")
    );
    // The file is named, not inlined.
    assert_eq!(steps[1]["request"]["body"], json!(null));
    assert_eq!(
        steps[1]["request"]["body_file"],
        json!({
            "path": dir.path().join("blob.bin").display().to_string(),
            "bytes": BLOB.len(),
        })
    );
    assert_eq!(steps[2]["request"].get("body_file"), None);
}

#[test]
fn curl_export_replays_text_file_and_json_bodies_as_sent() {
    let server = EchoServer::start();
    let dir = TempDir::new().unwrap();
    let file = verbatim_bodies_file(&dir, &server.url());

    let output = tarn()
        .args(["run", &file, "--format", "curl-all", "--no-last-run-json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let commands: Vec<&str> = stdout.split("\n# File: ").skip(1).collect();
    assert_eq!(commands.len(), 5, "{stdout}");
    assert!(
        commands[0].contains("--data-raw '<user><id>42</id></user>'"),
        "{}",
        commands[0]
    );
    let blob = format!("--data-binary '@{}'", dir.path().join("blob.bin").display());
    assert!(commands[1].contains(&blob), "{}", commands[1]);
    assert!(
        commands[2].contains("-H 'Content-Type: application/json'")
            && commands[2].contains("--data-raw '\"hello\"'"),
        "{}",
        commands[2]
    );
}

#[test]
fn a_non_json_body_file_without_a_content_type_says_how_to_send_it() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("user.xml"), "<user/>").unwrap();
    let path = dir.path().join("xml.tarn.yaml");
    fs::write(
        &path,
        "name: xml\nsteps:\n  - name: post\n    request:\n      method: POST\n      url: http://127.0.0.1:9/x\n      body_file: user.xml\n",
    )
    .unwrap();
    let output = tarn()
        .args([
            "run",
            path.to_str().unwrap(),
            "--format",
            "json",
            "--no-last-run-json",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    // A body file that cannot be loaded is a configuration error.
    assert_eq!(output.status.code(), Some(2), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let step = &report["files"][0]["tests"][0]["steps"][0];
    assert_eq!(step["failure_category"], json!("parse_error"));
    let message = step["assertions"]["failures"][0]["message"]
        .as_str()
        .unwrap();
    assert!(message.contains("user.xml' is not valid JSON"), "{message}");
    assert!(
        message.contains("to send it as it is, set its Content-Type"),
        "{message}"
    );
}

#[test]
fn bench_sends_text_and_file_bodies_as_they_are() {
    let server = EchoServer::start();
    let dir = TempDir::new().unwrap();
    let file = verbatim_bodies_file(&dir, &server.url());
    // Steps 0 and 1 are the XML text and the binary file; their
    // assertions check the exact bytes the server got.
    for step in ["0", "1"] {
        let (code, json) = bench_json(&[
            &file, "--step", step, "-n", "3", "-c", "2", "--format", "json",
        ]);
        assert_eq!(code, 0, "step {step}: {json}");
        assert_eq!(json["successful"], 3, "step {step}: {json}");
        assert_eq!(json["failed"], 0, "step {step}: {json}");
    }
}

#[test]
fn query_params_and_urlencoded_captures_reach_the_server_encoded() {
    let server = EchoServer::start();
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("query.tarn.yaml");
    fs::write(
        &path,
        format!(
            r#"name: query
env:
  term: "rock & roll"
steps:
  - name: learn a name with reserved characters
    request:
      method: POST
      url: "{base}/names"
      headers:
        Content-Type: text/plain
      body: "a/b c?d"
    capture:
      name: "$.text"
  - name: search
    request:
      method: GET
      url: "{base}/items/{{{{ capture.name | urlencode }}}}?sort=asc"
      query:
        q: "{{{{ env.term }}}}"
        page: 2
        tag: [new, "ü"]
    assert:
      body:
        "$.path": "/items/a%2Fb%20c%3Fd"
        "$.query": "sort=asc&q=rock%20%26%20roll&page=2&tag=new&tag=%C3%BC"
"#,
            base = format!("http://127.0.0.1:{}", server.port)
        ),
    )
    .unwrap();
    let output = tarn()
        .args([
            "run",
            path.to_str().unwrap(),
            "--format",
            "llm",
            "--no-last-run-json",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
}

#[test]
fn an_unresolved_query_param_fails_the_step_before_it_is_sent() {
    let server = EchoServer::start();
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("query.tarn.yaml");
    fs::write(
        &path,
        format!(
            "name: q\nsteps:\n  - name: search\n    request:\n      method: GET\n      url: \"{}\"\n      query:\n        q: \"{{{{ env.nope }}}}\"\n",
            server.url()
        ),
    )
    .unwrap();
    let output = tarn()
        .args([
            "run",
            path.to_str().unwrap(),
            "--format",
            "json",
            "--no-last-run-json",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let step = &report["files"][0]["tests"][0]["steps"][0];
    assert_eq!(
        step["failure_category"],
        json!("unresolved_template"),
        "{stdout}"
    );
    // Nothing was sent, so there is no response.
    assert_eq!(step.get("response"), None, "{stdout}");
}

fn marks_file(dir: &TempDir, url: &str, focus: bool) -> String {
    let path = dir.path().join("marks.tarn.yaml");
    let only = if focus { "    only: true\n" } else { "" };
    fs::write(
        &path,
        format!(
            r#"name: marks
tests:
  runs:
{only}    steps:
      - name: reachable
        request: {{ method: GET, url: "{url}" }}
        assert: {{ status: 200 }}
  marked:
    skip: "upstream is down, see #42"
    steps:
      - name: unreachable
        request: {{ method: GET, url: "http://127.0.0.1:1/x" }}
    teardown:
      - name: never runs
        request: {{ method: DELETE, url: "http://127.0.0.1:1/x" }}
  other:
    steps:
      - name: also unreachable
        request: {{ method: GET, url: "http://127.0.0.1:1/y" }}
"#
        ),
    )
    .unwrap();
    path.display().to_string()
}

#[test]
fn a_skipped_test_is_reported_skipped_and_never_sent() {
    let server = EchoServer::start();
    let dir = TempDir::new().unwrap();
    let file = marks_file(&dir, &server.url(), false);
    let output = tarn()
        .args(["run", &file, "--format", "json", "--no-last-run-json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    // `other` fails to connect: only the marked test is skipped.
    assert_eq!(output.status.code(), Some(3), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let marked = &report["files"][0]["tests"][1];
    assert_eq!(marked["name"], json!("marked"));
    assert_eq!(marked["status"], json!("PASSED"));
    assert_eq!(
        marked.get("teardown"),
        None,
        "teardown must not run: {marked}"
    );
    let step = &marked["steps"][0];
    assert_eq!(step["status"], json!("PASSED"));
    assert_eq!(step["failure_category"], json!("skipped_by_mark"));
    assert_eq!(step.get("response"), None);
}

#[test]
fn only_runs_the_focused_tests_and_reports_the_rest_skipped() {
    let server = EchoServer::start();
    let dir = TempDir::new().unwrap();
    let file = marks_file(&dir, &server.url(), true);

    let output = tarn()
        .args([
            "run",
            &file,
            "--format",
            "human",
            "--no-last-run-json",
            "--ndjson",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let skipped: Vec<serde_json::Value> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|event| event["event"] == "step_finished")
        .map(|event| json!([event["test"], event["status"], event["failure_category"]]))
        .collect();
    assert_eq!(
        skipped,
        vec![
            json!(["runs", "PASSED", null]),
            json!(["marked", "PASSED", "skipped_by_mark"]),
            json!(["other", "PASSED", "skipped_by_mark"]),
        ]
    );

    let output = tarn()
        .args(["run", &file, "--format", "human", "--no-last-run-json"])
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("⊘ [3/3] also unreachable (skipped)\n"),
        "{stdout}"
    );
    assert!(
        stdout.contains("└─ another test in this file is marked `only`\n"),
        "{stdout}"
    );
    assert!(stdout.contains("Results: 1 passed, 2 skipped"), "{stdout}");

    let output = tarn()
        .args(["run", &file, "--forbid-only", "--no-last-run-json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("test 'runs' is marked `only: true` and --forbid-only is set"),
        "{stderr}"
    );
}

#[test]
fn each_case_of_a_parameterized_test_runs_as_a_test_of_its_own() {
    let server = EchoServer::start();
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("cases.tarn.yaml");
    fs::write(
        &path,
        format!(
            r#"name: cases
tests:
  lookup:
    matrix:
      kind: [user, team]
      id: [1, 2]
    steps:
      - name: "GET {{{{ params.kind }}}}"
        request:
          method: GET
          url: "{url}/{{{{ params.kind }}}}s/{{{{ params.id }}}}"
        assert:
          status: 200
          body:
            "$.path": {{ ends_with: "/{{{{ params.kind }}}}s/{{{{ params.id }}}}" }}
  plain:
    steps:
      - name: other
        request: {{ method: GET, url: "{url}/plain" }}
"#,
            url = server.url()
        ),
    )
    .unwrap();
    let file = path.display().to_string();

    let output = tarn()
        .args(["run", &file, "--format", "json", "--no-last-run-json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let tests: Vec<serde_json::Value> = report["files"][0]["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| json!([t["name"], t["case_of"], t["status"]]))
        .collect();
    assert_eq!(
        tests,
        vec![
            json!(["lookup [kind=user, id=1]", "lookup", "PASSED"]),
            json!(["lookup [kind=user, id=2]", "lookup", "PASSED"]),
            json!(["lookup [kind=team, id=1]", "lookup", "PASSED"]),
            json!(["lookup [kind=team, id=2]", "lookup", "PASSED"]),
            json!(["plain", null, "PASSED"]),
        ]
    );

    // The written name selects every case; a case's name selects it alone.
    let selected = |select: &str| -> Vec<String> {
        let output = tarn()
            .args([
                "run",
                &file,
                "--select",
                select,
                "--format",
                "json",
                "--no-last-run-json",
            ])
            .output()
            .unwrap();
        let report: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("json report");
        report["files"][0]["tests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        selected(&format!("{file}::lookup")),
        [
            "lookup [kind=user, id=1]",
            "lookup [kind=user, id=2]",
            "lookup [kind=team, id=1]",
            "lookup [kind=team, id=2]"
        ]
    );
    assert_eq!(
        selected(&format!("{file}::lookup [kind=team, id=1]")),
        ["lookup [kind=team, id=1]"]
    );

    let output = tarn()
        .args(["list", &file, "--format", "json"])
        .output()
        .unwrap();
    let listed: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let listed: Vec<serde_json::Value> = listed["files"][0]["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| json!([t["name"], t["case_of"]]))
        .collect();
    assert_eq!(listed[0], json!(["lookup [kind=user, id=1]", "lookup"]));
    assert_eq!(listed[4], json!(["plain", null]));
}

#[test]
fn schema_assertions_validate_the_response_and_a_missing_schema_file_stops_the_step() {
    let server = EchoServer::start();
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("echo.schema.yaml"),
        "type: object\nrequired: [path, query]\nproperties:\n  path: { type: string, pattern: \"^/\" }\n",
    )
    .unwrap();
    let path = dir.path().join("schema.tarn.yaml");
    let write = |schema_file: &str| {
        fs::write(
            &path,
            format!(
                r#"name: schema
steps:
  - name: matches
    request: {{ method: GET, url: "{url}/a" }}
    assert:
      body:
        "$": {{ schema_file: {schema_file} }}
  - name: does not match
    request: {{ method: GET, url: "{url}/b" }}
    assert:
      body:
        "$":
          schema:
            type: object
            required: [missing]
            properties:
              path: {{ type: integer }}
"#,
                url = server.url()
            ),
        )
        .unwrap();
    };
    write("./echo.schema.yaml");
    let file = path.display().to_string();

    let output = tarn()
        .args(["run", &file, "--format", "json", "--no-last-run-json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let steps = &report["files"][0]["tests"][0]["steps"];
    assert_eq!(steps[0]["status"], json!("PASSED"), "{stdout}");
    assert_eq!(steps[1]["status"], json!("FAILED"));
    assert_eq!(steps[1]["failure_category"], json!("assertion_failed"));
    let message = steps[1]["assertions"]["failures"][0]["message"]
        .as_str()
        .unwrap();
    assert!(
        message.starts_with("JSONPath $ does not match the schema: "),
        "{message}"
    );
    assert!(
        message.contains("\"missing\" is a required property"),
        "{message}"
    );
    assert!(
        message.contains("/path: \"/echo/b\" is not of type \"integer\""),
        "{message}"
    );

    write("./nowhere.schema.yaml");
    let output = tarn()
        .args(["run", &file, "--format", "json", "--no-last-run-json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(2), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let step = &report["files"][0]["tests"][0]["steps"][0];
    assert_eq!(step["failure_category"], json!("parse_error"));
    assert!(
        step.get("response").is_none(),
        "no request may be sent: {step}"
    );
    assert!(
        step["assertions"]["failures"][0]["message"]
            .as_str()
            .unwrap()
            .contains("Failed to read schema_file"),
        "{step}"
    );
}

#[test]
fn a_poll_with_only_a_timeout_stops_when_the_next_attempt_would_pass_it() {
    let server = EchoServer::start();
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("poll.tarn.yaml");
    fs::write(
        &path,
        format!(
            r#"name: poll
steps:
  - name: never ready
    request: {{ method: GET, url: "{url}/job" }}
    poll:
      until:
        body:
          "$.path": "/never"
      interval: 40ms
      timeout: 200ms
"#,
            url = server.url()
        ),
    )
    .unwrap();
    let started = std::time::Instant::now();
    let output = tarn()
        .args([
            "run",
            &path.display().to_string(),
            "--format",
            "json",
            "--no-last-run-json",
        ])
        .output()
        .unwrap();
    let elapsed = started.elapsed();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let step = &report["files"][0]["tests"][0]["steps"][0];
    assert_eq!(step["failure_category"], json!("timeout"));
    let failure = &step["assertions"]["failures"][0];
    let message = failure["message"].as_str().unwrap();
    assert!(
        message.contains("(interval: 40ms, timeout: 200ms). Last response: HTTP 200 OK: "),
        "{message}"
    );
    // 200ms of 40ms waits leaves room for at most six attempts.
    let attempts: u32 = failure["actual"]
        .as_str()
        .unwrap()
        .trim_start_matches("not met after ")
        .trim_end_matches(" attempts")
        .parse()
        .unwrap();
    assert!(
        (2..=6).contains(&attempts),
        "{attempts} attempts: {message}"
    );
    assert!(elapsed < std::time::Duration::from_secs(10), "{elapsed:?}");
}

#[test]
fn escaped_braces_and_template_like_values_reach_the_server_as_written() {
    let server = EchoServer::start();
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("braces.tarn.yaml");
    fs::write(
        &path,
        format!(
            r#"name: braces
steps:
  - name: send a template
    request:
      method: POST
      url: "{url}/templates"
      body:
        greeting: "Hello {{{{ '{{{{' }}}} user.name }}}}!"
    capture:
      sent: "$.text"
    assert:
      status: 200
      body:
        "$.text": "{{\"greeting\":\"Hello {{{{ '{{{{' }}}} user.name }}}}!\"}}"
  - name: send the captured text back
    request:
      method: POST
      url: "{url}/again"
      headers:
        Content-Type: text/plain
      body: "{{{{ capture.sent }}}}"
    assert:
      status: 200
      body:
        "$.text": "{{\"greeting\":\"Hello {{{{ '{{{{' }}}} user.name }}}}!\"}}"
"#,
            url = server.url()
        ),
    )
    .unwrap();
    let output = tarn()
        .args([
            "run",
            &path.display().to_string(),
            "--format",
            "json",
            "--no-last-run-json",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let steps = &report["files"][0]["tests"][0]["steps"];
    assert_eq!(steps[0]["status"], json!("PASSED"), "{stdout}");
    assert_eq!(steps[1]["status"], json!("PASSED"), "{stdout}");
}

#[test]
fn env_values_and_builtins_with_a_type_transform_go_out_typed() {
    let server = EchoServer::start();
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("typed.tarn.yaml");
    fs::write(
        &path,
        format!(
            r#"name: typed
steps:
  - name: send typed values
    request:
      method: POST
      url: "{url}/typed"
      body:
        limit: "{{{{ env.limit | to_int }}}}"
        debug: "{{{{ env.debug | to_bool }}}}"
        ratio: "{{{{ env.ratio | to_float }}}}"
        seed: "{{{{ $random_int(4, 4) | to_int }}}}"
        label: "{{{{ env.limit }}}}"
    assert:
      status: 200
      body:
        "$.text": '{{"debug":true,"label":"10","limit":10,"ratio":0.25,"seed":4}}'
"#,
            url = server.url()
        ),
    )
    .unwrap();
    let output = tarn()
        .args([
            "run",
            &path.display().to_string(),
            "--var",
            "limit=10",
            "--var",
            "debug=true",
            "--var",
            "ratio=0.25",
            "--no-last-run-json",
        ])
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(0), "{stdout}");
}

#[test]
fn an_api_key_reaches_the_server_and_is_masked_in_the_report() {
    let server = EchoServer::start();
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("key.tarn.yaml");
    fs::write(
        &path,
        format!(
            r#"name: api key
steps:
  - name: key in the query
    request:
      method: GET
      url: "{url}/q"
      auth:
        api_key: {{ query: api_key, value: "{{{{ env.key }}}}" }}
    assert:
      status: 200
      body:
        "$.query": "api_key={{{{ env.key | urlencode }}}}"
        "$.path": "/never"
  - name: key in a header
    request:
      method: GET
      url: "{url}/h"
      auth:
        api_key: {{ header: Partner-Key, value: "{{{{ env.key }}}}" }}
    assert:
      status: 500
"#,
            url = server.url()
        ),
    )
    .unwrap();
    let output = tarn()
        .args([
            "run",
            &path.display().to_string(),
            "--var",
            "key=s3cr3t/key",
            "--format",
            "json",
            "--no-last-run-json",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(1), "{stdout}");
    assert!(!stdout.contains("s3cr3t"), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let steps = &report["files"][0]["tests"][0]["steps"];
    assert!(
        steps[0]["request"]["url"]
            .as_str()
            .unwrap()
            .ends_with("/echo/q?api_key=***"),
        "{stdout}"
    );
    assert_eq!(steps[1]["request"]["headers"]["Partner-Key"], json!("***"));
    // Only the path check failed: the server got the key in the query.
    let failures = steps[0]["assertions"]["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1, "{stdout}");
    assert_eq!(failures[0]["assertion"], json!("body $.path"), "{stdout}");

    // `-v` prints each request's URL, masked the same way.
    let verbose = tarn()
        .args([
            "run",
            &path.display().to_string(),
            "--var",
            "key=s3cr3t/key",
            "-v",
            "--no-last-run-json",
        ])
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&verbose.stderr);
    assert!(stderr.contains("/echo/q?api_key=***"), "{stderr}");
    assert!(!stderr.contains("s3cr3t"), "{stderr}");
}

#[test]
fn scaffold_from_openapi_without_an_op_id_writes_a_file_per_operation() {
    let dir = TempDir::new().unwrap();
    let spec = dir.path().join("spec.yaml");
    fs::write(
        &spec,
        r#"openapi: 3.0.3
info: { title: Demo, version: "1" }
paths:
  /users:
    get:
      operationId: listUsers
      responses: { "200": { description: ok } }
    post:
      operationId: createUser
      requestBody:
        content:
          application/json:
            schema: { type: object, required: [name], properties: { name: { type: string } } }
      responses: { "201": { description: created } }
  /users/{id}:
    delete:
      responses: { "204": { description: gone } }
"#,
    )
    .unwrap();
    let out = dir.path().join("tests");
    let scaffold = |extra: &[&str]| {
        let mut args = vec![
            "scaffold".to_string(),
            "--from-openapi".to_string(),
            spec.display().to_string(),
        ];
        args.extend(extra.iter().map(|a| a.to_string()));
        tarn().args(&args).output().unwrap()
    };

    let missing_out = scaffold(&[]);
    assert_eq!(missing_out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing_out.stderr).contains("pass --out DIR"));
    let named = scaffold(&["--out", &out.display().to_string(), "--name", "x"]);
    assert_eq!(named.status.code(), Some(2));
    assert!(!out.exists(), "nothing is written on a usage error");

    let written = scaffold(&["--out", &out.display().to_string()]);
    assert_eq!(written.status.code(), Some(0), "{written:?}");
    let names = ["listUsers", "createUser", "delete_users_id"];
    let listed: Vec<String> = String::from_utf8_lossy(&written.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        listed,
        names
            .iter()
            .map(|n| out.join(format!("{n}.tarn.yaml")).display().to_string())
            .collect::<Vec<_>>()
    );
    let create = fs::read_to_string(out.join("createUser.tarn.yaml")).unwrap();
    assert!(create.contains("method: POST"), "{create}");
    tarn()
        .args(["validate", &out.display().to_string()])
        .assert()
        .success();

    // A second run would overwrite: refused, every file kept, until --force.
    fs::write(out.join("listUsers.tarn.yaml"), "edited").unwrap();
    let again = scaffold(&["--out", &out.display().to_string()]);
    assert_eq!(again.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&again.stderr).contains("pass --force to overwrite"));
    assert_eq!(
        fs::read_to_string(out.join("listUsers.tarn.yaml")).unwrap(),
        "edited"
    );
    let forced = scaffold(&[
        "--out",
        &out.display().to_string(),
        "--force",
        "--format",
        "json",
    ]);
    assert_eq!(forced.status.code(), Some(0));
    let report: serde_json::Value = serde_json::from_slice(&forced.stdout).unwrap();
    let files = report["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(report["source_mode"], json!("openapi"));
    assert!(files[0]["path"]
        .as_str()
        .unwrap()
        .ends_with("listUsers.tarn.yaml"));
    assert_ne!(
        fs::read_to_string(out.join("listUsers.tarn.yaml")).unwrap(),
        "edited"
    );

    // A path parameter is an env value, set the way the TODO says.
    let dry = tarn()
        .args([
            "run",
            &out.join("delete_users_id.tarn.yaml").display().to_string(),
            "--dry-run",
            "--var",
            "base_url=http://api.test",
            "--var",
            "id=7",
            "--no-last-run-json",
        ])
        .output()
        .unwrap();
    assert_eq!(dry.status.code(), Some(0), "{dry:?}");
    assert!(
        String::from_utf8_lossy(&dry.stderr).contains("DELETE http://api.test/users/7"),
        "{dry:?}"
    );

    let op_id_alone = tarn()
        .args([
            "scaffold", "--op-id", "x", "--method", "GET", "--url", "http://x",
        ])
        .output()
        .unwrap();
    assert_eq!(op_id_alone.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&op_id_alone.stderr).contains("--op-id needs --from-openapi"));
}

/// `redaction.captures` masks a captured secret in the test's `captures`
/// map of the JSON report, not only in requests and responses.
#[test]
fn redacted_captures_are_masked_in_the_reports_captures() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let test_file = write_test_file(
        &dir,
        "login.tarn.yaml",
        &format!(
            r#"
name: Login
redaction:
  captures: [token]
  replacement: "[hidden]"
steps:
  - name: Log in
    request:
      method: POST
      url: "{base}/auth/login"
      body: {{ email: "a@example.com", password: "x" }}
    capture:
      token: "$.token"
      kept: "$.token"
"#,
            base = server.base_url()
        ),
    );
    let output = tarn()
        .args(["run", &test_file, "--format", "json", "--no-last-run-json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let captures = &report["files"][0]["tests"][0]["captures"];
    assert_eq!(captures["token"], "[hidden]", "{captures}");
    // The same secret under another capture name is masked too.
    assert_eq!(captures["kept"], "[hidden]", "{captures}");
}

fn repo_root() -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

/// Every step of a JSON report as (file, step name, status, failure
/// category), setup and teardown included.
fn report_steps(report: &serde_json::Value) -> Vec<(String, String, String, Option<String>)> {
    let mut steps = Vec::new();
    for file in report["files"].as_array().unwrap() {
        let file_name = std::path::Path::new(file["file"].as_str().unwrap())
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        let mut groups: Vec<&serde_json::Value> = vec![&file["setup"], &file["teardown"]];
        for test in file["tests"].as_array().unwrap() {
            groups.push(&test["steps"]);
            groups.push(&test["teardown"]);
        }
        for step in groups.into_iter().filter_map(|g| g.as_array()).flatten() {
            steps.push((
                file_name.clone(),
                step["name"].as_str().unwrap().to_string(),
                step["status"].as_str().unwrap().to_string(),
                step["failure_category"].as_str().map(str::to_string),
            ));
        }
    }
    steps
}

/// The examples written for the demo server pass against it, the way CI
/// runs them, so the features shown only there (GraphQL, Lua, includes,
/// conditions, retries, auth helpers, redaction, shell steps) run end to
/// end in `cargo test` too.
#[test]
fn every_demo_server_example_passes() {
    let server = DemoServer::start();
    let root = repo_root();
    let work = TempDir::new().unwrap();
    let mut targets = vec![root.join("examples/demo-server").display().to_string()];
    let mut top_level: Vec<String> = fs::read_dir(root.join("examples"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().ends_with(".tarn.yaml"))
        .map(|path| path.display().to_string())
        .collect();
    top_level.sort();
    targets.extend(top_level);

    let output = tarn()
        .current_dir(work.path())
        .arg("run")
        .args(&targets)
        .args(["--allow-exec", "--no-last-run-json", "--no-fixtures"])
        .args(["--format", "json"])
        .args(["--var", &format!("base_url={}", server.base_url())])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let steps = report_steps(&report);

    for feature in [
        "includes-and-conditions.tarn.yaml",
        "retries.tarn.yaml",
        "graphql.tarn.yaml",
        "lua-script.tarn.yaml",
        "auth-and-redaction.tarn.yaml",
        "command-steps.tarn.yaml",
        "minimal.tarn.yaml",
        "assertions.tarn.yaml",
    ] {
        assert!(
            steps.iter().any(|(file, ..)| file == feature),
            "{feature} did not run: {steps:?}"
        );
    }
    let step = |name: &str| {
        steps
            .iter()
            .find(|(_, step, ..)| step == name)
            .unwrap_or_else(|| panic!("no step {name:?} in {steps:?}"))
    };
    // `if:` on a capture the lookup left unset skips the step...
    assert_eq!(
        step("Skipped, since nothing was found").3.as_deref(),
        Some("skipped_by_condition")
    );
    // ...and `unless:` on it runs the other one.
    assert_eq!(
        step("Create the user only when the lookup found none").3,
        None
    );
    // `--allow-exec` runs the shell step instead of skipping it by policy.
    assert_eq!(step("Make a slug in the shell").3, None);
    // The redacted token never reaches the report.
    let token_capture = report["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| {
            file["file"]
                .as_str()
                .unwrap()
                .ends_with("auth-and-redaction.tarn.yaml")
        })
        .map(|file| file["tests"][0]["captures"]["token"].clone())
        .unwrap();
    assert_eq!(token_capture, "[redacted]");
}

/// `retries: 2` makes exactly three attempts: a second test asking the
/// same `/flaky` key afterwards is its fourth call.
#[test]
fn retries_make_one_attempt_plus_the_retries() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let file = write_test_file(
        &dir,
        "retries.tarn.yaml",
        &format!(
            r#"
name: Retry count
setup:
  - name: Get a key no other test shares
    request:
      method: POST
      url: "{base}/auth/login"
      body: {{ email: "a@example.com", password: "x" }}
    capture:
      key: "$.token"
tests:
  exhausted:
    steps:
      - name: Fails after its retries
        request:
          method: GET
          url: "{base}/flaky?key={{{{ capture.key }}}}&fail=5"
        retries: 2
        retry_delay: 10ms
        assert:
          status: 200
  counted:
    steps:
      - name: Fourth call
        request:
          method: GET
          url: "{base}/flaky?key={{{{ capture.key }}}}&fail=5"
        assert:
          status: 503
          body:
            "$.call": 4
"#,
            base = server.base_url()
        ),
    );
    let output = tarn()
        .args(["run", &file, "--format", "json", "--no-last-run-json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let tests = &report["files"][0]["tests"];
    assert_eq!(tests[0]["name"], "exhausted");
    assert_eq!(tests[0]["status"], "FAILED");
    assert_eq!(tests[1]["name"], "counted");
    assert_eq!(tests[1]["status"], "PASSED", "{}", tests[1]);
}

/// `--cookie-jar` saves the cookies one run received and sends them in
/// the next; without it the second run has none.
#[test]
fn cookie_jar_file_carries_cookies_between_runs() {
    let server = DemoServer::start();
    let dir = TempDir::new().unwrap();
    let set = write_test_file(
        &dir,
        "set.tarn.yaml",
        &format!(
            "name: Set\nsteps:\n  - name: Issue cookies\n    request:\n      method: GET\n      url: \"{}/cookies/set\"\n    assert:\n      status: 200\n",
            server.base_url()
        ),
    );
    let check = write_test_file(
        &dir,
        "check.tarn.yaml",
        &format!(
            "name: Check\nsteps:\n  - name: Session cookie sent\n    request:\n      method: GET\n      url: \"{}/cookies/check\"\n    assert:\n      body:\n        \"$.session\": abc123\n",
            server.base_url()
        ),
    );
    let jar = dir.path().join("jar.json");
    let jar = jar.to_str().unwrap();

    tarn()
        .args(["run", &set, "--cookie-jar", jar, "--no-last-run-json"])
        .assert()
        .success();
    let saved = fs::read_to_string(jar).unwrap();
    assert!(saved.contains("abc123"), "{saved}");

    tarn()
        .args(["run", &check, "--cookie-jar", jar, "--no-last-run-json"])
        .assert()
        .success();
    tarn()
        .args(["run", &check, "--no-last-run-json"])
        .assert()
        .code(1);
}

/// A project `tarn init` writes already passes `tarn fmt --check`, so a
/// formatting check added to its CI does not fail on Tarn's own files.
#[test]
fn init_writes_files_tarn_fmt_leaves_unchanged() {
    for args in [&[][..], &["--demo"][..]] {
        let dir = TempDir::new().unwrap();
        assert_eq!(init_in(&dir, args).status.code(), Some(0));
        let out = tarn()
            .args(["fmt", "--check", "."])
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "init {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
