//! An API that keeps a log of its requests, and helpers to run `tarn`
//! against it.

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// `{"status":"compressed","pad":"xxx…"}`, 2032 bytes.
pub const COMPRESSED_LEN: u64 = 2032;

/// That body compressed with brotli.
const BROTLI_HEX: &str = "1bef07f81d09760ce1c6456002dd6a91b0b2bd490687972c3a7d309113f096496417a5b70315889011cf9543cfa0f4c40703";

#[derive(Clone)]
pub struct Logged {
    pub at: Instant,
    /// `GET /path?query`
    pub line: String,
    pub authorization: String,
}

#[derive(Default)]
struct Api {
    log: Mutex<Vec<Logged>>,
    users: AtomicU64,
    orders: AtomicU64,
    flaky: AtomicU64,
    tokens: AtomicU64,
    jobs: AtomicU64,
}

/// The API and a directory for test files.
pub struct Bed {
    pub dir: TempDir,
    base: String,
    api: Arc<Api>,
    _runtime: tokio::runtime::Runtime,
}

impl Bed {
    pub fn new() -> Self {
        Self::serve(None)
    }

    /// The API over HTTPS, with a self-signed certificate for `localhost`
    /// that is valid for `days` more days and is in the file `ca.pem`.
    pub fn https(days: i64) -> Self {
        Self::serve(Some(days))
    }

    fn serve(certificate_days: Option<i64>) -> Self {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let api = Arc::new(Api::default());
        let app = Router::new().fallback(answer).with_state(api.clone());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = TempDir::new().unwrap();
        let base = match certificate_days {
            None => {
                runtime.spawn(async move {
                    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                    axum::serve(listener, app).await
                });
                format!("http://127.0.0.1:{port}")
            }
            Some(days) => {
                let (certificate, key) = self_signed(days);
                std::fs::write(dir.path().join("ca.pem"), &certificate).unwrap();
                runtime.spawn(async move {
                    let config = axum_server::tls_rustls::RustlsConfig::from_pem(
                        certificate.into_bytes(),
                        key.into_bytes(),
                    )
                    .await
                    .unwrap();
                    axum_server::from_tcp_rustls(listener, config)
                        .unwrap()
                        .serve(app.into_make_service())
                        .await
                });
                format!("https://localhost:{port}")
            }
        };
        Self {
            dir,
            base,
            api,
            _runtime: runtime,
        }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Write a file; `BASE` in it becomes the address of the API.
    pub fn file(&self, name: &str, content: &str) -> String {
        let path = self.path(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content.replace("BASE", &self.base)).unwrap();
        path.display().to_string()
    }

    /// `tarn` with these arguments, in the directory of the files.
    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_tarn"));
        command
            .args(args)
            .current_dir(self.dir.path())
            .env_remove("TARN_FAKER_SEED");
        command
    }

    /// Run `tarn` and return its exit code, stdout and stderr.
    pub fn tarn(&self, args: &[&str]) -> (i32, String, String) {
        read(self.command(args).output().unwrap())
    }

    /// Run `tarn ... --format json` and return its exit code and report.
    pub fn json(&self, args: &[&str]) -> (i32, Value) {
        let args = [args, &["--format", "json"]].concat();
        let (code, stdout, stderr) = self.tarn(&args);
        let report = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("no JSON ({e}): {stdout}\n{stderr}"));
        (code, report)
    }

    pub fn log(&self) -> Vec<Logged> {
        self.api.log.lock().unwrap().clone()
    }

    /// The requests seen, and forget them.
    pub fn take_lines(&self) -> Vec<String> {
        let mut log = self.api.log.lock().unwrap();
        log.drain(..).map(|logged| logged.line).collect()
    }
}

/// A certificate for `localhost` and its key, in PEM.
fn self_signed(days: i64) -> (String, String) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let mut params = rcgen::CertificateParams::new(vec!["localhost".to_string()]).unwrap();
    let mut name = rcgen::DistinguishedName::new();
    name.push(rcgen::DnType::CommonName, "tarn test");
    params.distinguished_name = name;
    // Half an hour more, so that the whole days do not run out meanwhile.
    let left = Duration::from_secs(days as u64 * 86_400 + 1_800);
    params.not_after = (std::time::SystemTime::now() + left).into();
    let key = rcgen::KeyPair::generate().unwrap();
    (params.self_signed(&key).unwrap().pem(), key.serialize_pem())
}

pub fn read(output: Output) -> (i32, String, String) {
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

async fn answer(State(api): State<Arc<Api>>, request: Request) -> Response {
    let target = request.uri().path_and_query().unwrap().to_string();
    api.log.lock().unwrap().push(Logged {
        at: Instant::now(),
        line: format!("{} {}", request.method(), target),
        authorization: header_text(request.headers(), "authorization"),
    });
    let headers = request.headers();
    let parts: Vec<&str> = target.trim_start_matches('/').split(['/', '?']).collect();
    match (request.method(), parts.as_slice()) {
        (_, ["sleep", ms, ..]) => {
            tokio::time::sleep(Duration::from_millis(ms.parse().unwrap())).await;
            Json(json!({"slept": true})).into_response()
        }
        (_, ["status", code, ..]) => StatusCode::from_u16(code.parse().unwrap())
            .unwrap()
            .into_response(),
        // Every n-th request fails.
        (_, ["flaky", n, ..]) => {
            let count = api.flaky.fetch_add(1, Ordering::SeqCst) + 1;
            if count.is_multiple_of(n.parse().unwrap()) {
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            } else {
                Json(json!({"ok": true})).into_response()
            }
        }
        (&Method::POST, ["login"]) => {
            let user = api.users.fetch_add(1, Ordering::SeqCst) + 1;
            let cookie = format!("session={user}; Path=/");
            let body = Json(json!({"token": format!("t{user}")}));
            ([(header::SET_COOKIE, cookie)], body).into_response()
        }
        // Only for the user whose cookie goes with the token.
        (_, ["me", token]) => {
            let cookie = header_text(headers, header::COOKIE.as_str());
            if cookie.replace("session=", "t") == *token {
                Json(json!({"token": token})).into_response()
            } else {
                StatusCode::UNAUTHORIZED.into_response()
            }
        }
        (&Method::POST, ["orders"]) => {
            let id = api.orders.fetch_add(1, Ordering::SeqCst) + 1;
            (StatusCode::CREATED, Json(json!({"id": id}))).into_response()
        }
        // A new token per request, valid for the seconds in the path.
        (&Method::POST, ["token", seconds]) => {
            let token = format!("token-{}", api.tokens.fetch_add(1, Ordering::SeqCst) + 1);
            let seconds: u64 = seconds.parse().unwrap();
            Json(json!({"access_token": token, "token_type": "Bearer", "expires_in": seconds}))
                .into_response()
        }
        (&Method::POST, ["refuse"]) => {
            let body = json!({"error": "invalid_client", "error_description": "not s3cret"});
            (StatusCode::UNAUTHORIZED, Json(body)).into_response()
        }
        // A job in the states of the path, one per request; the last stays.
        (_, ["job", states]) => {
            let states: Vec<&str> = states.split(',').collect();
            let seen = api.jobs.fetch_add(1, Ordering::SeqCst) as usize;
            let state = states[seen.min(states.len() - 1)];
            Json(json!({"state": state, "attempt": seen + 1})).into_response()
        }
        // Only with a token of this endpoint.
        (_, ["secured", ..]) => {
            if header_text(headers, "authorization").starts_with("Bearer token-") {
                Json(json!({"ok": true})).into_response()
            } else {
                StatusCode::UNAUTHORIZED.into_response()
            }
        }
        // How long the server says it took, with `-` for a space.
        (_, ["timed", value]) => {
            let value = value.replace('-', " ").replace("%22", "\"");
            ([("server-timing", value)], Json(json!({"ok": true}))).into_response()
        }
        (_, ["compressed", encoding]) => compressed(encoding, headers),
        _ => Json(json!({"path": target})).into_response(),
    }
}

fn header_text(headers: &HeaderMap, name: &str) -> String {
    let value = headers.get(name).and_then(|value| value.to_str().ok());
    value.unwrap_or_default().to_string()
}

/// The body compressed, for a request that accepts the encoding.
fn compressed(encoding: &str, headers: &HeaderMap) -> Response {
    let plain = json!({"status": "compressed", "pad": "x".repeat(2000)});
    let accepts = header_text(headers, "accept-encoding");
    let body = match encoding {
        _ if accepts.is_empty() => return Json(plain).into_response(),
        "gzip" => {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(plain.to_string().as_bytes()).unwrap();
            encoder.finish().unwrap()
        }
        "br" => (0..BROTLI_HEX.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&BROTLI_HEX[i..i + 2], 16).unwrap())
            .collect(),
        "broken" => b"this is not gzip".to_vec(),
        other => panic!("unknown encoding {other}"),
    };
    let name = if encoding == "br" { "br" } else { "gzip" };
    let headers = [
        (header::CONTENT_TYPE, "application/json"),
        (header::CONTENT_ENCODING, name),
    ];
    (headers, body).into_response()
}
