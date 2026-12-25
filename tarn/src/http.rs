use crate::error::TarnError;
use crate::model::{HttpTransportConfig, HttpVersionPreference, MultipartBody};
use indexmap::IndexMap;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Response from an HTTP request.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    /// Method of the request this responds to: the request's own, or
    /// `GET` when a redirect turned it into one.
    pub method: String,
    /// The certificate the server presented (DER); `None` over plain HTTP.
    pub certificate: Option<Vec<u8>>,
    pub url: String,
    pub redirect_count: u32,
    pub headers: HashMap<String, String>,
    /// Raw headers preserving duplicates (e.g., multiple Set-Cookie)
    pub raw_headers: Vec<(String, String)>,
    /// Raw response body bytes before any text/JSON normalization
    /// (decompressed, when the request asked for compression).
    pub body_bytes: Vec<u8>,
    /// Size of the body as received, before decompression.
    pub wire_bytes: u64,
    pub body: serde_json::Value,
    pub duration_ms: u64,
    pub timings: ResponseTimings,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResponseTimings {
    /// From the send to the response headers, redirects included.
    pub ttfb: Duration,
    pub body_read: Duration,
}

impl ResponseTimings {
    /// From the send to the end of the response.
    pub fn total(&self) -> Duration {
        self.ttfb + self.body_read
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestTransportOptions {
    pub timeout_ms: Option<u64>,
    pub connect_timeout_ms: Option<u64>,
    pub follow_redirects: Option<bool>,
    pub max_redirs: Option<u32>,
    /// Decode a `gzip` or `br` response body.
    pub decompress: bool,
}

#[derive(Debug, Clone)]
pub struct HttpClient {
    config: HttpTransportConfig,
    inner: reqwest::blocking::Client,
}

impl HttpClient {
    pub fn new(config: &HttpTransportConfig) -> Result<Self, TarnError> {
        if !config.has_custom_transport() {
            return Ok(Self {
                config: config.clone(),
                inner: shared_client()?.clone(),
            });
        }

        Ok(Self {
            config: config.clone(),
            inner: build_blocking_client(config, None)?,
        })
    }

    /// Client for one request. Redirects are followed by [`send`] and
    /// the total timeout is set per request, so the shared client serves
    /// every request except one with its own `connect_timeout`, which
    /// reqwest only supports per client.
    fn client_for(
        &self,
        options: RequestTransportOptions,
    ) -> Result<reqwest::blocking::Client, TarnError> {
        match options.connect_timeout_ms {
            None => Ok(self.inner.clone()),
            Some(ms) => build_blocking_client(&self.config, Some(ms)),
        }
    }
}

fn shared_client() -> Result<&'static reqwest::blocking::Client, TarnError> {
    static CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            build_blocking_client(&HttpTransportConfig::default(), None).map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|e| TarnError::Http(e.clone()))
}

fn parse_http_method(method: &str) -> Result<reqwest::Method, TarnError> {
    reqwest::Method::from_bytes(method.trim().as_bytes())
        .map_err(|e| TarnError::Http(format!("Invalid HTTP method '{}': {}", method, e)))
}

/// Blocking client with redirects disabled: [`send`] follows them itself
/// so every hop's cookies reach the jar.
fn build_blocking_client(
    config: &HttpTransportConfig,
    connect_timeout_ms: Option<u64>,
) -> Result<reqwest::blocking::Client, TarnError> {
    apply_transport_config(
        reqwest::blocking::Client::builder(),
        config,
        connect_timeout_ms,
    )?
    .build()
    .map_err(|e| TarnError::Http(format!("Failed to build HTTP client: {}", e)))
}

/// Async client for [`send_async`], which follows redirects itself like
/// [`send`]. Of a step's options only the connect timeout belongs to the
/// client; the others are applied to each request.
pub fn build_async_client(
    config: &HttpTransportConfig,
    connect_timeout_ms: Option<u64>,
) -> Result<reqwest::Client, TarnError> {
    apply_transport_config(reqwest::Client::builder(), config, connect_timeout_ms)?
        .build()
        .map_err(|e| TarnError::Http(format!("Failed to build HTTP client: {}", e)))
}

/// A multipart file part read into memory once, so a benchmark can attach
/// it to every request without re-reading the file.
#[derive(Debug, Clone)]
pub struct LoadedFilePart {
    pub field: String,
    pub file_name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// Read the files of a multipart body, resolving paths against
/// `base_dir` and filling in file name and MIME type the same way the
/// blocking path does (explicit values win, otherwise derived from the
/// path).
pub fn load_multipart_files(
    multipart: &MultipartBody,
    base_dir: &Path,
) -> Result<Vec<LoadedFilePart>, TarnError> {
    multipart
        .files
        .iter()
        .map(|file| {
            let path = base_dir.join(&file.path);
            let bytes = fs::read(&path).map_err(|e| {
                TarnError::Http(format!("Failed to read file '{}': {}", path.display(), e))
            })?;
            let file_name = file.filename.clone().unwrap_or_else(|| {
                path.file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
            let mime = file.content_type.clone().unwrap_or_else(|| {
                mime_guess::from_path(&path)
                    .first_or_octet_stream()
                    .essence_str()
                    .to_string()
            });
            Ok(LoadedFilePart {
                field: file.name.clone(),
                file_name,
                mime,
                bytes,
            })
        })
        .collect()
}

/// Build an async multipart form from text fields and preloaded files.
pub fn async_multipart_form(
    multipart: &MultipartBody,
    files: &[LoadedFilePart],
) -> Result<reqwest::multipart::Form, TarnError> {
    let mut form = reqwest::multipart::Form::new();
    for field in &multipart.fields {
        form = form.text(field.name.clone(), field.value.clone());
    }
    for file in files {
        let part = reqwest::multipart::Part::bytes(file.bytes.clone())
            .file_name(file.file_name.clone())
            .mime_str(&file.mime)
            .map_err(|e| TarnError::Http(format!("Invalid content type '{}': {}", file.mime, e)))?;
        form = form.part(file.field.clone(), part);
    }
    Ok(form)
}

fn apply_proxy_to_builder<B>(builder: B, config: &HttpTransportConfig) -> Result<B, TarnError>
where
    B: TransportConfigurable,
{
    if let Some(proxy_url) = config.proxy.as_deref() {
        let mut proxy = reqwest::Proxy::all(proxy_url)
            .map_err(|e| TarnError::Config(format!("Invalid proxy URL '{}': {}", proxy_url, e)))?;
        if let Some(no_proxy) = config.no_proxy.as_deref() {
            proxy = proxy.no_proxy(reqwest::NoProxy::from_string(no_proxy));
        }
        Ok(builder.proxy(proxy))
    } else if config.no_proxy.is_some() {
        Ok(builder.no_proxy())
    } else {
        Ok(builder)
    }
}

/// Proxy, TLS and connect timeout; redirects are never followed by the
/// client, see [`send`].
fn apply_transport_config<B>(
    builder: B,
    config: &HttpTransportConfig,
    connect_timeout_ms: Option<u64>,
) -> Result<B, TarnError>
where
    B: TransportConfigurable,
{
    let builder = builder
        .redirect(reqwest::redirect::Policy::none())
        // Makes the server's certificate available to `assert.certificate`.
        .tls_info(true);
    let builder = apply_proxy_to_builder(builder, config)?;
    let builder = if let Some(connect_timeout) = connect_timeout_ms {
        builder.connect_timeout(Duration::from_millis(connect_timeout))
    } else {
        builder
    };
    apply_tls_to_builder(builder, config)
}

fn apply_http_version(
    builder: reqwest::blocking::RequestBuilder,
    version: Option<HttpVersionPreference>,
) -> reqwest::blocking::RequestBuilder {
    match version {
        Some(HttpVersionPreference::Http1_1) => builder.version(reqwest::Version::HTTP_11),
        Some(HttpVersionPreference::Http2) => builder.version(reqwest::Version::HTTP_2),
        None => builder,
    }
}

fn apply_tls_to_builder<B>(mut builder: B, config: &HttpTransportConfig) -> Result<B, TarnError>
where
    B: TransportConfigurable,
{
    if let Some(cacert_path) = config.cacert.as_deref() {
        let pem = read_transport_file(cacert_path, "cacert")?;
        let certs = reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| {
            TarnError::Config(format!(
                "Invalid CA certificate bundle '{}': {}",
                cacert_path, e
            ))
        })?;
        if certs.is_empty() {
            return Err(TarnError::Config(format!(
                "Invalid CA certificate bundle '{}': no PEM certificates found",
                cacert_path
            )));
        }

        for cert in certs {
            builder = builder.add_root_certificate(cert);
        }
    }

    match (config.cert.as_deref(), config.key.as_deref()) {
        (Some(cert_path), Some(key_path)) => {
            let cert_pem = read_transport_file(cert_path, "cert")?;
            let key_pem = read_transport_file(key_path, "key")?;
            let identity = identity_from_cert_and_key(&cert_pem, &key_pem, cert_path, key_path)?;
            builder = builder.identity(identity);
        }
        (Some(cert_path), None) => {
            let cert_pem = read_transport_file(cert_path, "cert")?;
            let identity = reqwest::Identity::from_pem(&cert_pem).map_err(|e| {
                TarnError::Config(format!(
                    "Invalid client identity PEM '{}': {}",
                    cert_path, e
                ))
            })?;
            builder = builder.identity(identity);
        }
        (None, Some(_)) => {
            return Err(TarnError::Config(
                "TLS key requires a matching client certificate (`cert`)".into(),
            ));
        }
        (None, None) => {}
    }

    if config.insecure {
        builder = builder
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true);
    }

    Ok(builder)
}

fn identity_from_cert_and_key(
    cert_pem: &[u8],
    key_pem: &[u8],
    cert_path: &str,
    key_path: &str,
) -> Result<reqwest::Identity, TarnError> {
    let mut combined = Vec::with_capacity(cert_pem.len() + key_pem.len() + 1);
    combined.extend_from_slice(cert_pem);
    if !combined.ends_with(b"\n") {
        combined.push(b'\n');
    }
    combined.extend_from_slice(key_pem);

    reqwest::Identity::from_pem(&combined).map_err(|e| {
        TarnError::Config(format!(
            "Invalid client certificate/key pair ('{}', '{}'): {}",
            cert_path, key_path, e
        ))
    })
}

fn read_transport_file(path: &str, kind: &str) -> Result<Vec<u8>, TarnError> {
    fs::read(path)
        .map_err(|e| TarnError::Config(format!("Failed to read {} file '{}': {}", kind, path, e)))
}

trait TransportConfigurable: Sized {
    fn proxy(self, proxy: reqwest::Proxy) -> Self;
    fn no_proxy(self) -> Self;
    fn redirect(self, policy: reqwest::redirect::Policy) -> Self;
    fn tls_info(self, tls_info: bool) -> Self;
    fn connect_timeout(self, timeout: Duration) -> Self;
    fn add_root_certificate(self, cert: reqwest::Certificate) -> Self;
    fn identity(self, identity: reqwest::Identity) -> Self;
    fn danger_accept_invalid_certs(self, accept_invalid_certs: bool) -> Self;
    fn danger_accept_invalid_hostnames(self, accept_invalid_hostnames: bool) -> Self;
}

impl TransportConfigurable for reqwest::blocking::ClientBuilder {
    fn proxy(self, proxy: reqwest::Proxy) -> Self {
        self.proxy(proxy)
    }

    fn no_proxy(self) -> Self {
        self.no_proxy()
    }

    fn redirect(self, policy: reqwest::redirect::Policy) -> Self {
        self.redirect(policy)
    }

    fn tls_info(self, tls_info: bool) -> Self {
        self.tls_info(tls_info)
    }

    fn connect_timeout(self, timeout: Duration) -> Self {
        self.connect_timeout(timeout)
    }

    fn add_root_certificate(self, cert: reqwest::Certificate) -> Self {
        self.add_root_certificate(cert)
    }

    fn identity(self, identity: reqwest::Identity) -> Self {
        self.identity(identity)
    }

    fn danger_accept_invalid_certs(self, accept_invalid_certs: bool) -> Self {
        self.danger_accept_invalid_certs(accept_invalid_certs)
    }

    fn danger_accept_invalid_hostnames(self, accept_invalid_hostnames: bool) -> Self {
        self.danger_accept_invalid_hostnames(accept_invalid_hostnames)
    }
}

impl TransportConfigurable for reqwest::ClientBuilder {
    fn proxy(self, proxy: reqwest::Proxy) -> Self {
        self.proxy(proxy)
    }

    fn no_proxy(self) -> Self {
        self.no_proxy()
    }

    fn redirect(self, policy: reqwest::redirect::Policy) -> Self {
        self.redirect(policy)
    }

    fn tls_info(self, tls_info: bool) -> Self {
        self.tls_info(tls_info)
    }

    fn connect_timeout(self, timeout: Duration) -> Self {
        self.connect_timeout(timeout)
    }

    fn add_root_certificate(self, cert: reqwest::Certificate) -> Self {
        self.add_root_certificate(cert)
    }

    fn identity(self, identity: reqwest::Identity) -> Self {
        self.identity(identity)
    }

    fn danger_accept_invalid_certs(self, accept_invalid_certs: bool) -> Self {
        self.danger_accept_invalid_certs(accept_invalid_certs)
    }

    fn danger_accept_invalid_hostnames(self, accept_invalid_hostnames: bool) -> Self {
        self.danger_accept_invalid_hostnames(accept_invalid_hostnames)
    }
}

/// Percent-encode every byte of `text` outside RFC 3986's unreserved set
/// (`A-Z a-z 0-9 - . _ ~`), for a URL path segment or a query key or value.
pub fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Append `params` to `url` as a percent-encoded query string: after an
/// existing query (`&`), or as a new one (`?`), and before any `#fragment`.
pub fn append_query(url: &str, params: &[(String, String)]) -> String {
    if params.is_empty() {
        return url.to_string();
    }
    let query = params
        .iter()
        .map(|(key, value)| format!("{}={}", percent_encode(key), percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&");
    let (base, fragment) = match url.find('#') {
        Some(at) => url.split_at(at),
        None => (url, ""),
    };
    let separator = match base.find('?') {
        None => "?",
        Some(_) if base.ends_with('?') || base.ends_with('&') => "",
        Some(_) => "&",
    };
    format!("{base}{separator}{query}{fragment}")
}

/// Whether a request with this `Content-Type` sends a text `body` or a
/// `body_file` as it is, instead of encoding it as JSON: a Content-Type is
/// set and its media type is not JSON (`application/json`, `text/json`,
/// `application/*+json`). Without a Content-Type the body is JSON.
pub fn sends_body_verbatim(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|value| !is_json_media_type(value))
}

/// Whether a `Content-Type` value names a JSON media type, ignoring
/// parameters (`; charset=utf-8`) and case.
pub fn is_json_media_type(content_type: &str) -> bool {
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    media_type.ends_with("/json") || media_type.ends_with("+json")
}

/// The value of the `Content-Type` header among `headers`, matched
/// case-insensitively.
pub fn content_type_header<'a, K, V, I>(headers: I) -> Option<&'a str>
where
    K: AsRef<str> + 'a,
    V: AsRef<str> + 'a,
    I: IntoIterator<Item = (&'a K, &'a V)>,
{
    headers
        .into_iter()
        .find(|(name, _)| name.as_ref().eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.as_ref())
}

/// Body of an outgoing request.
#[derive(Debug, Clone, Copy)]
pub enum RequestBody<'a> {
    Empty,
    Json(&'a serde_json::Value),
    /// Bytes sent as they are, under the request's own `Content-Type`.
    Raw(&'a [u8]),
    /// `application/x-www-form-urlencoded` fields.
    Form(&'a IndexMap<String, String>),
    /// `multipart/form-data`; file paths resolve against `base_dir`.
    Multipart {
        body: &'a MultipartBody,
        base_dir: &'a Path,
    },
}

/// Cookie jar the redirect loop keeps in step with every hop.
pub struct CookieSession<'a> {
    pub jar: &'a mut crate::cookie::CookieJar,
    /// The request's `Cookie` header came from this jar (the user did
    /// not set one), so it is recomputed for each redirect target.
    pub manages_cookie_header: bool,
}

/// A request on its way through redirects: what the next hop sends.
struct Hop<'r> {
    /// The URL the caller asked for, named in errors.
    requested: &'r str,
    method: reqwest::Method,
    url: reqwest::Url,
    headers: HashMap<String, String>,
    /// A redirect turned the request into a `GET` without a body.
    body_dropped: bool,
    redirects: u32,
}

impl<'r> Hop<'r> {
    fn first(
        method: &str,
        url: &'r str,
        headers: &HashMap<String, String>,
    ) -> Result<Self, TarnError> {
        Ok(Self {
            requested: url,
            method: parse_http_method(method)?,
            url: reqwest::Url::parse(url)
                .map_err(|e| TarnError::Http(format!("Invalid URL '{}': {}", url, e)))?,
            headers: headers.clone(),
            body_dropped: false,
            redirects: 0,
        })
    }

    /// Turn a redirect response into the next hop; `false` when the
    /// response is the final one.
    fn follow(
        &mut self,
        status: reqwest::StatusCode,
        response_headers: &reqwest::header::HeaderMap,
        options: RequestTransportOptions,
        cookies: &mut Option<CookieSession<'_>>,
    ) -> Result<bool, TarnError> {
        let location = response_headers
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok());
        let follow = options.follow_redirects != Some(false) && status.is_redirection();
        let Some(location) = location.filter(|_| follow) else {
            return Ok(false);
        };
        let next = self.url.join(location).map_err(|e| {
            TarnError::Http(format!(
                "Invalid redirect Location '{}' from {}: {}",
                location, self.url, e
            ))
        })?;

        let max_redirs = options.max_redirs.unwrap_or(DEFAULT_MAX_REDIRS);
        if self.redirects >= max_redirs {
            return Err(TarnError::Http(format!(
                "Too many redirects for {} (more than {}). Check the URL or server configuration.",
                self.requested, max_redirs
            )));
        }
        self.redirects += 1;

        if let Some(session) = cookies.as_mut() {
            let (_, raw_headers) = collect_headers(response_headers);
            session
                .jar
                .capture_from_response(self.url.as_str(), &raw_headers);
        }

        let drops_body = match status.as_u16() {
            301 | 302 => self.method == reqwest::Method::POST,
            303 => self.method != reqwest::Method::HEAD,
            _ => false,
        };
        if drops_body {
            if self.method != reqwest::Method::HEAD {
                self.method = reqwest::Method::GET;
            }
            self.body_dropped = true;
            self.headers.retain(|name, _| {
                !name.eq_ignore_ascii_case("content-type")
                    && !name.eq_ignore_ascii_case("content-length")
            });
        }

        if next.origin() != self.url.origin() {
            self.headers.retain(|name, _| {
                !name.eq_ignore_ascii_case("authorization")
                    && !name.eq_ignore_ascii_case("proxy-authorization")
                    && !name.eq_ignore_ascii_case("cookie")
            });
        }
        if let Some(session) = cookies.as_ref().filter(|s| s.manages_cookie_header) {
            self.headers
                .retain(|name, _| !name.eq_ignore_ascii_case("cookie"));
            if let Some(cookie) = session.jar.cookie_header(next.as_str()) {
                self.headers.insert("Cookie".to_string(), cookie);
            }
        }
        self.url = next;
        Ok(true)
    }
}

/// Send a request, following redirects the way browsers do.
///
/// Redirects are followed here rather than inside reqwest so that each
/// intermediate response is visible: its `Set-Cookie` headers go into
/// `cookies` (a login that answers `302` + `Set-Cookie` keeps its
/// session), and the next hop is sent with the jar's cookies for its
/// URL. `301`/`302` turn a `POST` into a `GET` and `303` turns anything
/// but `HEAD` into a `GET` (dropping the body); `307`/`308` resend the
/// same method and body. Credentials (`Authorization`, user-set
/// `Cookie`) are not forwarded to a different origin. More than
/// `max_redirs` (default 10) redirects is an error.
pub fn send(
    client: &HttpClient,
    method: &str,
    url: &str,
    headers: &HashMap<String, String>,
    body: RequestBody<'_>,
    options: RequestTransportOptions,
    mut cookies: Option<CookieSession<'_>>,
) -> Result<HttpResponse, TarnError> {
    let request_client = client.client_for(options)?;
    let mut hop = Hop::first(method, url, headers)?;
    let start = Instant::now();

    loop {
        let mut builder = request_client.request(hop.method.clone(), hop.url.clone());
        builder = apply_http_version(builder, client.config.http_version);
        if let Some(ms) = options.timeout_ms {
            builder = builder.timeout(Duration::from_millis(ms));
        }
        let body = if hop.body_dropped {
            RequestBody::Empty
        } else {
            body
        };
        builder = apply_body(builder, &hop.headers, body)?;

        let response = builder.send().map_err(|e| enhance_http_error(url, &e))?;
        if !hop.follow(response.status(), response.headers(), options, &mut cookies)? {
            let ttfb = start.elapsed();
            return parse_response(response, &hop, ttfb, options.decompress);
        }
        // Drain the redirect body so the connection can be reused.
        let _ = response.bytes();
    }
}

/// Body of a request sent with [`send_async`], owned so the request can
/// move to another task.
#[derive(Debug, Clone)]
pub enum OwnedBody {
    Empty,
    Json(serde_json::Value),
    /// Bytes sent as they are, under the request's own `Content-Type`.
    Raw(Vec<u8>),
    Form(IndexMap<String, String>),
    Multipart {
        body: MultipartBody,
        files: Arc<Vec<LoadedFilePart>>,
    },
}

/// [`send`] on the async client, for `tarn bench`.
pub async fn send_async(
    client: &reqwest::Client,
    (method, url): (&str, &str),
    headers: &HashMap<String, String>,
    body: &OwnedBody,
    options: RequestTransportOptions,
    http_version: Option<HttpVersionPreference>,
    mut cookies: Option<CookieSession<'_>>,
) -> Result<HttpResponse, TarnError> {
    let mut hop = Hop::first(method, url, headers)?;
    let start = Instant::now();

    loop {
        let mut builder = client.request(hop.method.clone(), hop.url.clone());
        builder = match http_version {
            Some(HttpVersionPreference::Http1_1) => builder.version(reqwest::Version::HTTP_11),
            Some(HttpVersionPreference::Http2) => builder.version(reqwest::Version::HTTP_2),
            None => builder,
        };
        if let Some(ms) = options.timeout_ms {
            builder = builder.timeout(Duration::from_millis(ms));
        }
        let body = if hop.body_dropped {
            &OwnedBody::Empty
        } else {
            body
        };
        builder = apply_async_body(builder, &hop.headers, body)?;

        let response = builder
            .send()
            .await
            .map_err(|e| enhance_http_error(url, &e))?;
        if hop.follow(response.status(), response.headers(), options, &mut cookies)? {
            // Drain the redirect body so the connection can be reused.
            let _ = response.bytes().await;
            continue;
        }

        let ttfb = start.elapsed();
        let final_url = response.url().to_string();
        let status = response.status().as_u16();
        let (headers, raw_headers) = collect_headers(response.headers());
        let certificate = server_certificate(response.extensions().get());
        let body_start = Instant::now();
        let body_bytes = response
            .bytes()
            .await
            .map_err(|e| TarnError::Http(format!("Failed to read response body: {}", e)))?
            .to_vec();
        let body_read = body_start.elapsed();
        return build_response(
            ResponseParts {
                status,
                method: hop.method.to_string(),
                certificate,
                url: final_url,
                redirect_count: hop.redirects,
                headers,
                raw_headers,
                body_bytes,
            },
            ResponseTimings { ttfb, body_read },
            options.decompress,
        );
    }
}

fn apply_async_body(
    mut builder: reqwest::RequestBuilder,
    headers: &HashMap<String, String>,
    body: &OwnedBody,
) -> Result<reqwest::RequestBuilder, TarnError> {
    let is_multipart = matches!(body, OwnedBody::Multipart { .. });
    for (key, value) in headers {
        // reqwest sets the multipart Content-Type with its boundary.
        if is_multipart && key.eq_ignore_ascii_case("content-type") {
            continue;
        }
        builder = builder.header(key, value);
    }
    Ok(match body {
        OwnedBody::Empty => builder,
        OwnedBody::Json(value) => builder.json(value),
        OwnedBody::Raw(bytes) => builder.body(bytes.clone()),
        OwnedBody::Form(form) => builder.body(encode_form_body(form)?),
        OwnedBody::Multipart { body, files } => {
            builder.multipart(async_multipart_form(body, files)?)
        }
    })
}

/// The compressed encodings a `compressed: true` request asks for.
pub const ACCEPTED_ENCODINGS: &str = "gzip, br";

/// Ask for a compressed response, unless the request sets its own
/// `Accept-Encoding`.
pub fn accept_compressed(headers: &mut HashMap<String, String>) {
    if !headers
        .keys()
        .any(|name| name.eq_ignore_ascii_case("accept-encoding"))
    {
        headers.insert("Accept-Encoding".into(), ACCEPTED_ENCODINGS.into());
    }
}

/// Undo the `Content-Encoding` of a response body, the last encoding
/// applied first. An encoding Tarn does not ask for is left in place.
fn decompress(mut body: Vec<u8>, raw_headers: &[(String, String)]) -> Result<Vec<u8>, TarnError> {
    use std::io::Read;

    if body.is_empty() {
        return Ok(body);
    }
    let encodings: Vec<String> = raw_headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
        .flat_map(|(_, value)| value.split(','))
        .map(|encoding| encoding.trim().to_ascii_lowercase())
        .collect();
    for encoding in encodings.iter().rev() {
        let mut decoded = Vec::new();
        match encoding.as_str() {
            "gzip" | "x-gzip" => {
                flate2::read::MultiGzDecoder::new(body.as_slice()).read_to_end(&mut decoded)
            }
            "br" => brotli_decompressor::Decompressor::new(body.as_slice(), 4096)
                .read_to_end(&mut decoded),
            "identity" => continue,
            _ => return Ok(body),
        }
        .map_err(|e| {
            TarnError::Http(format!(
                "Failed to decode the {encoding} response body: {e}"
            ))
        })?;
        body = decoded;
    }
    Ok(body)
}

const DEFAULT_MAX_REDIRS: u32 = 10;

fn apply_body(
    mut builder: reqwest::blocking::RequestBuilder,
    headers: &HashMap<String, String>,
    body: RequestBody<'_>,
) -> Result<reqwest::blocking::RequestBuilder, TarnError> {
    let is_multipart = matches!(body, RequestBody::Multipart { .. });
    for (key, value) in headers {
        // reqwest sets the multipart Content-Type with its boundary.
        if is_multipart && key.eq_ignore_ascii_case("content-type") {
            continue;
        }
        builder = builder.header(key, value);
    }
    Ok(match body {
        RequestBody::Empty => builder,
        RequestBody::Json(value) => builder.json(value),
        RequestBody::Raw(bytes) => builder.body(bytes.to_vec()),
        RequestBody::Form(form) => {
            if !headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("content-type"))
            {
                builder = builder.header("Content-Type", "application/x-www-form-urlencoded");
            }
            builder.body(encode_form_body(form)?)
        }
        RequestBody::Multipart { body, base_dir } => {
            builder.multipart(blocking_multipart_form(body, base_dir)?)
        }
    })
}

fn blocking_multipart_form(
    multipart: &MultipartBody,
    base_dir: &Path,
) -> Result<reqwest::blocking::multipart::Form, TarnError> {
    let mut form = reqwest::blocking::multipart::Form::new();
    for field in &multipart.fields {
        form = form.text(field.name.clone(), field.value.clone());
    }
    for file in &multipart.files {
        let file_path = base_dir.join(&file.path);
        let mut part = reqwest::blocking::multipart::Part::file(&file_path).map_err(|e| {
            TarnError::Http(format!(
                "Failed to read file '{}': {}",
                file_path.display(),
                e
            ))
        })?;
        if let Some(ref ct) = file.content_type {
            part = part
                .mime_str(ct)
                .map_err(|e| TarnError::Http(format!("Invalid content type '{}': {}", ct, e)))?;
        }
        if let Some(ref filename) = file.filename {
            part = part.file_name(filename.clone());
        }
        form = form.part(file.name.clone(), part);
    }
    Ok(form)
}

/// Execute an HTTP request and return the response.
pub fn execute_request(
    client: &HttpClient,
    method: &str,
    url: &str,
    headers: &HashMap<String, String>,
    body: Option<&serde_json::Value>,
    options: RequestTransportOptions,
) -> Result<HttpResponse, TarnError> {
    let body = body.map_or(RequestBody::Empty, RequestBody::Json);
    send(client, method, url, headers, body, options, None)
}

/// Encode a URL-encoded form body.
pub fn encode_form_body(form: &IndexMap<String, String>) -> Result<String, TarnError> {
    serde_urlencoded::to_string(form)
        .map_err(|e| TarnError::Http(format!("Failed to encode form body: {}", e)))
}

/// Execute an HTTP request with application/x-www-form-urlencoded data.
pub fn execute_form_request(
    client: &HttpClient,
    method: &str,
    url: &str,
    headers: &HashMap<String, String>,
    form: &IndexMap<String, String>,
    options: RequestTransportOptions,
) -> Result<HttpResponse, TarnError> {
    send(
        client,
        method,
        url,
        headers,
        RequestBody::Form(form),
        options,
        None,
    )
}

/// Execute an HTTP request with multipart form data.
pub fn execute_multipart_request(
    client: &HttpClient,
    method: &str,
    url: &str,
    headers: &HashMap<String, String>,
    multipart: &MultipartBody,
    options: RequestTransportOptions,
    base_dir: &Path,
) -> Result<HttpResponse, TarnError> {
    send(
        client,
        method,
        url,
        headers,
        RequestBody::Multipart {
            body: multipart,
            base_dir,
        },
        options,
        None,
    )
}

/// Parse a reqwest response into our HttpResponse.
fn parse_response(
    response: reqwest::blocking::Response,
    hop: &Hop<'_>,
    ttfb: Duration,
    decode: bool,
) -> Result<HttpResponse, TarnError> {
    let final_url = response.url().to_string();
    let status = response.status().as_u16();
    let (headers, raw_headers) = collect_headers(response.headers());
    let certificate = server_certificate(response.extensions().get());

    let body_start = Instant::now();
    let body_bytes = response
        .bytes()
        .map_err(|e| TarnError::Http(format!("Failed to read response body: {}", e)))?
        .to_vec();
    let body_read = body_start.elapsed();
    build_response(
        ResponseParts {
            status,
            method: hop.method.to_string(),
            certificate,
            url: final_url,
            redirect_count: hop.redirects,
            headers,
            raw_headers,
            body_bytes,
        },
        ResponseTimings { ttfb, body_read },
        decode,
    )
}

/// The certificate the server presented, in DER, when the response came
/// over TLS.
fn server_certificate(tls: Option<&reqwest::tls::TlsInfo>) -> Option<Vec<u8>> {
    tls.and_then(|info| info.peer_certificate())
        .map(<[u8]>::to_vec)
}

type HeaderMaps = (HashMap<String, String>, Vec<(String, String)>);

/// Split response headers into a last-value-wins map and the raw list
/// that keeps duplicates (e.g. multiple Set-Cookie).
fn collect_headers(header_map: &reqwest::header::HeaderMap) -> HeaderMaps {
    let mut headers = HashMap::new();
    let mut raw_headers = Vec::new();
    for (name, value) in header_map {
        if let Ok(v) = value.to_str() {
            raw_headers.push((name.as_str().to_string(), v.to_string()));
            headers.insert(name.as_str().to_string(), v.to_string());
        }
    }
    (headers, raw_headers)
}

/// What a transport hands back before the body is decoded.
struct ResponseParts {
    status: u16,
    method: String,
    certificate: Option<Vec<u8>>,
    url: String,
    redirect_count: u32,
    headers: HashMap<String, String>,
    raw_headers: Vec<(String, String)>,
    body_bytes: Vec<u8>,
}

/// Assemble an [`HttpResponse`], decompressing the body when `decode` is
/// set, and reading it as JSON when it parses and as a string otherwise.
fn build_response(
    parts: ResponseParts,
    timings: ResponseTimings,
    decode: bool,
) -> Result<HttpResponse, TarnError> {
    let ResponseParts {
        status,
        method,
        certificate,
        url,
        redirect_count,
        headers,
        raw_headers,
        body_bytes,
    } = parts;
    let wire_bytes = body_bytes.len() as u64;
    let body_bytes = if decode {
        decompress(body_bytes, &raw_headers)?
    } else {
        body_bytes
    };
    let body: serde_json::Value = if body_bytes.is_empty() {
        serde_json::Value::Null
    } else {
        let body_text = String::from_utf8_lossy(&body_bytes).into_owned();
        serde_json::from_str(&body_text).unwrap_or(serde_json::Value::String(body_text))
    };
    Ok(HttpResponse {
        status,
        method,
        certificate,
        url,
        redirect_count,
        headers,
        raw_headers,
        body_bytes,
        wire_bytes,
        body,
        duration_ms: timings.total().as_millis() as u64,
        timings,
    })
}

/// Produce actionable error messages from reqwest errors.
fn enhance_http_error(url: &str, err: &reqwest::Error) -> TarnError {
    let details = error_chain_text(err);
    let lower = details.to_ascii_lowercase();

    if lower.contains("certificate")
        || lower.contains("tls")
        || lower.contains("ssl")
        || lower.contains("unknown issuer")
        || lower.contains("bad certificate")
    {
        TarnError::Http(format!(
            "TLS verification failed for {}. Check the server certificate or trust settings. ({})",
            url, details
        ))
    } else if err.is_connect() {
        TarnError::Http(format!(
            "Connection refused to {} — is the server running? ({})",
            url, details
        ))
    } else if err.is_timeout() {
        TarnError::Http(format!(
            "Request to {} timed out. Consider increasing the step timeout.",
            url
        ))
    } else if err.is_redirect() {
        TarnError::Http(format!(
            "Too many redirects for {}. Check the URL or server configuration.",
            url
        ))
    } else {
        TarnError::Http(format!("Request to {} failed: {}", url, details))
    }
}

fn error_chain_text(err: &reqwest::Error) -> String {
    use std::error::Error as _;

    let mut parts = vec![err.to_string()];
    let mut source = err.source();
    while let Some(next) = source {
        parts.push(next.to_string());
        source = next.source();
    }
    parts.join(": ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn default_client() -> HttpClient {
        HttpClient::new(&HttpTransportConfig::default()).unwrap()
    }

    fn write_temp_file(dir: &TempDir, name: &str, bytes: &[u8]) -> String {
        let path = dir.path().join(name);
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(bytes).unwrap();
        path.display().to_string()
    }

    #[test]
    fn custom_method_is_accepted() {
        let method = parse_http_method("PROPFIND").unwrap();
        assert_eq!(method.as_str(), "PROPFIND");
    }

    #[test]
    fn invalid_method_returns_error() {
        let err = parse_http_method("BAD METHOD").unwrap_err().to_string();
        assert!(err.contains("Invalid HTTP method"));
    }

    /// One parsed request seen by [`RedirectServer`].
    #[derive(Debug, Clone)]
    struct Seen {
        method: String,
        path: String,
        headers: HashMap<String, String>,
        body: String,
        bytes: Vec<u8>,
    }

    /// Minimal HTTP/1.1 server for redirect tests: answers every
    /// connection with `handler(request)` and records what it saw.
    struct RedirectServer {
        base: String,
        seen: std::sync::Arc<std::sync::Mutex<Vec<Seen>>>,
    }

    impl RedirectServer {
        fn start<F>(handler: F) -> Self
        where
            F: Fn(&Seen, &str) -> (u16, Vec<(String, String)>) + Send + 'static,
        {
            use std::io::{BufRead, BufReader, Read};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen_thread = seen.clone();
            let base_thread = base.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { break };
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        continue;
                    }
                    let mut parts = line.split_whitespace();
                    let method = parts.next().unwrap_or_default().to_string();
                    let path = parts.next().unwrap_or_default().to_string();
                    let mut headers = HashMap::new();
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        let header = header.trim_end();
                        if header.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = header.split_once(':') {
                            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                        }
                    }
                    let len: usize = headers
                        .get("content-length")
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    let mut body = vec![0; len];
                    reader.read_exact(&mut body).unwrap();
                    let request = Seen {
                        method,
                        path,
                        headers,
                        body: String::from_utf8_lossy(&body).into_owned(),
                        bytes: body,
                    };
                    let (status, response_headers) = handler(&request, &base_thread);
                    seen_thread.lock().unwrap().push(request);
                    let mut response = format!("HTTP/1.1 {status} X\r\n");
                    for (k, v) in response_headers {
                        response.push_str(&format!("{k}: {v}\r\n"));
                    }
                    response.push_str("Content-Length: 2\r\nConnection: close\r\n\r\n{}");
                    let _ = stream.write_all(response.as_bytes());
                }
            });
            Self { base, seen }
        }

        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }
    }

    fn header(name: &str, value: &str) -> (String, String) {
        (name.to_string(), value.to_string())
    }

    #[test]
    fn append_query_adds_encoded_params_in_the_right_place() {
        let params = vec![
            ("q".to_string(), "a b&c=d/é".to_string()),
            ("tag".to_string(), "x".to_string()),
            ("tag".to_string(), "y".to_string()),
            ("empty".to_string(), String::new()),
        ];
        let query = "q=a%20b%26c%3Dd%2F%C3%A9&tag=x&tag=y&empty=";
        for (url, expected) in [
            ("http://h/p", format!("http://h/p?{query}")),
            ("http://h/p?page=2", format!("http://h/p?page=2&{query}")),
            ("http://h/p?", format!("http://h/p?{query}")),
            ("http://h/p?page=2&", format!("http://h/p?page=2&{query}")),
            ("http://h/p#top", format!("http://h/p?{query}#top")),
            ("http://h/p?x=1#a?b", format!("http://h/p?x=1&{query}#a?b")),
        ] {
            assert_eq!(append_query(url, &params), expected, "{url}");
        }
        assert_eq!(append_query("http://h/p?x=1", &[]), "http://h/p?x=1");
        let key = vec![("a b".to_string(), "1".to_string())];
        assert_eq!(append_query("http://h", &key), "http://h?a%20b=1");
    }

    #[test]
    fn json_media_types_are_recognised_with_parameters_and_suffixes() {
        for json in [
            "application/json",
            "Application/JSON; charset=utf-8",
            "text/json",
            "application/vnd.api+json",
            "application/problem+json ; q=1",
        ] {
            assert!(is_json_media_type(json), "{json}");
            assert!(!sends_body_verbatim(Some(json)), "{json}");
        }
        for other in [
            "application/xml",
            "text/plain; charset=utf-8",
            "application/octet-stream",
            "application/x-www-form-urlencoded",
            "application/jsonl",
            "",
        ] {
            assert!(!is_json_media_type(other), "{other}");
            assert!(sends_body_verbatim(Some(other)), "{other}");
        }
        assert!(!sends_body_verbatim(None));
    }

    #[test]
    fn content_type_header_is_found_in_any_case() {
        let headers = HashMap::from([
            ("accept".to_string(), "text/html".to_string()),
            ("CONTENT-type".to_string(), "text/plain".to_string()),
        ]);
        assert_eq!(content_type_header(&headers), Some("text/plain"));
        assert_eq!(content_type_header(&HashMap::<String, String>::new()), None);
    }

    #[test]
    fn raw_body_is_sent_byte_for_byte_and_resent_on_307() {
        let server = RedirectServer::start(|req, _| match req.path.as_str() {
            "/a" => (307, vec![header("Location", "/b")]),
            _ => (200, vec![]),
        });
        let bytes = [0x89, b'P', b'N', b'G', 0x00, 0xff, b'\n'];
        let headers = HashMap::from([(
            "Content-Type".to_string(),
            "application/octet-stream".to_string(),
        )]);
        let response = send(
            &default_client(),
            "PUT",
            &format!("{}/a", server.base),
            &headers,
            RequestBody::Raw(&bytes),
            RequestTransportOptions::default(),
            None,
        )
        .unwrap();
        assert_eq!(response.status, 200);
        let seen = server.seen();
        assert_eq!(seen.len(), 2);
        for request in &seen {
            assert_eq!(request.method, "PUT");
            assert_eq!(request.bytes, bytes);
            assert_eq!(
                request.headers.get("content-type").map(String::as_str),
                Some("application/octet-stream")
            );
        }
    }

    #[test]
    fn redirect_keeps_set_cookie_from_intermediate_response() {
        let server = RedirectServer::start(|req, _| match req.path.as_str() {
            "/login" => (
                302,
                vec![
                    header("Location", "/home"),
                    header("Set-Cookie", "session=s1; Path=/"),
                ],
            ),
            _ => (200, vec![]),
        });
        let mut jar = crate::cookie::CookieJar::new();
        let response = send(
            &default_client(),
            "POST",
            &format!("{}/login", server.base),
            &HashMap::new(),
            RequestBody::Json(&serde_json::json!({"user": "a"})),
            RequestTransportOptions::default(),
            Some(CookieSession {
                jar: &mut jar,
                manages_cookie_header: true,
            }),
        )
        .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.redirect_count, 1);
        assert_eq!(response.url, format!("{}/home", server.base));
        let seen = server.seen();
        // 302 after POST continues as GET without the body.
        assert_eq!(seen[1].method, "GET");
        assert_eq!(seen[1].body, "");
        assert!(!seen[1].headers.contains_key("content-type"));
        assert_eq!(
            seen[1].headers.get("cookie").map(String::as_str),
            Some("session=s1")
        );
        assert_eq!(
            jar.cookie_header(&format!("{}/other", server.base))
                .as_deref(),
            Some("session=s1")
        );
    }

    #[test]
    fn redirect_307_resends_method_and_body_and_303_switches_to_get() {
        let server = RedirectServer::start(|req, _| match req.path.as_str() {
            "/a" => (307, vec![header("Location", "/b")]),
            "/b" => (303, vec![header("Location", "/c")]),
            _ => (200, vec![]),
        });
        let response = execute_request(
            &default_client(),
            "PUT",
            &format!("{}/a", server.base),
            &HashMap::new(),
            Some(&serde_json::json!({"k": 1})),
            RequestTransportOptions::default(),
        )
        .unwrap();
        assert_eq!(response.redirect_count, 2);
        let seen = server.seen();
        let trail: Vec<(&str, &str, &str)> = seen
            .iter()
            .map(|s| (s.method.as_str(), s.path.as_str(), s.body.as_str()))
            .collect();
        assert_eq!(
            trail,
            vec![
                ("PUT", "/a", r#"{"k":1}"#),
                ("PUT", "/b", r#"{"k":1}"#),
                ("GET", "/c", "")
            ]
        );
    }

    #[test]
    fn redirect_to_other_origin_drops_credentials() {
        let target = RedirectServer::start(|_, _| (200, vec![]));
        let target_url = format!("{}/landing", target.base);
        let origin =
            RedirectServer::start(move |_, _| (302, vec![header("Location", &target_url)]));
        let headers = HashMap::from([
            ("Authorization".to_string(), "Bearer secret".to_string()),
            ("Cookie".to_string(), "user=set".to_string()),
            ("X-Trace".to_string(), "t1".to_string()),
        ]);
        execute_request(
            &default_client(),
            "GET",
            &format!("{}/start", origin.base),
            &headers,
            None,
            RequestTransportOptions::default(),
        )
        .unwrap();
        assert_eq!(origin.seen()[0].headers["authorization"], "Bearer secret");
        let landed = &target.seen()[0];
        assert!(!landed.headers.contains_key("authorization"));
        assert!(!landed.headers.contains_key("cookie"));
        assert_eq!(landed.headers["x-trace"], "t1");
    }

    #[test]
    fn redirects_beyond_max_redirs_fail_and_can_be_disabled() {
        let server = RedirectServer::start(|req, _| {
            let n: u32 = req.path.trim_start_matches("/r").parse().unwrap_or(0);
            (302, vec![header("Location", &format!("/r{}", n + 1))])
        });
        let err = execute_request(
            &default_client(),
            "GET",
            &format!("{}/r0", server.base),
            &HashMap::new(),
            None,
            RequestTransportOptions {
                max_redirs: Some(2),
                ..RequestTransportOptions::default()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Too many redirects"), "{err}");
        assert!(err.contains("more than 2"), "{err}");
        assert_eq!(server.seen().len(), 3);

        let response = execute_request(
            &default_client(),
            "GET",
            &format!("{}/r0", server.base),
            &HashMap::new(),
            None,
            RequestTransportOptions {
                follow_redirects: Some(false),
                ..RequestTransportOptions::default()
            },
        )
        .unwrap();
        assert_eq!(response.status, 302);
        assert_eq!(response.redirect_count, 0);
    }

    #[test]
    fn user_set_cookie_header_is_not_replaced_by_the_jar() {
        let server = RedirectServer::start(|req, _| match req.path.as_str() {
            "/a" => (
                302,
                vec![header("Location", "/b"), header("Set-Cookie", "jar=1")],
            ),
            _ => (200, vec![]),
        });
        let mut jar = crate::cookie::CookieJar::new();
        let headers = HashMap::from([("Cookie".to_string(), "mine=1".to_string())]);
        send(
            &default_client(),
            "GET",
            &format!("{}/a", server.base),
            &headers,
            RequestBody::Empty,
            RequestTransportOptions::default(),
            Some(CookieSession {
                jar: &mut jar,
                manages_cookie_header: false,
            }),
        )
        .unwrap();
        assert_eq!(server.seen()[1].headers["cookie"], "mine=1");
    }

    #[test]
    fn connection_refused_returns_actionable_error() {
        let client = default_client();
        let result = execute_request(
            &client,
            "GET",
            "http://127.0.0.1:1",
            &HashMap::new(),
            None,
            RequestTransportOptions {
                timeout_ms: Some(1000),
                ..RequestTransportOptions::default()
            },
        );
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(matches!(err, TarnError::Http(_)));
        let msg = err.to_string();
        // On Windows, connecting to a closed port may timeout instead of
        // returning connection refused due to OS-level TCP differences.
        assert!(
            msg.contains("Connection refused")
                || msg.contains("is the server running")
                || msg.contains("timed out"),
            "Expected actionable error, got: {}",
            msg
        );
    }

    #[test]
    fn timeout_returns_actionable_error() {
        // Use a very short timeout against a non-routable address
        let client = default_client();
        let result = execute_request(
            &client,
            "GET",
            "http://192.0.2.1:1", // TEST-NET, guaranteed non-routable
            &HashMap::new(),
            None,
            RequestTransportOptions {
                timeout_ms: Some(100),
                ..RequestTransportOptions::default()
            },
        );
        assert!(result.is_err());
        let err = result.unwrap_err();
        let msg = err.to_string();
        // Depending on OS, this might be a timeout or connection error
        assert!(
            msg.contains("timed out") || msg.contains("Connection refused"),
            "Expected timeout or connection error, got: {}",
            msg
        );
    }

    #[test]
    fn multipart_allows_custom_method_tokens() {
        let client = default_client();
        let mp = MultipartBody {
            fields: vec![],
            files: vec![],
        };
        let result = execute_multipart_request(
            &client,
            "PURGE",
            "http://localhost:1",
            &HashMap::new(),
            &mp,
            RequestTransportOptions::default(),
            Path::new("."),
        );
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Connection refused") || err.contains("is the server running"));
    }

    #[test]
    fn form_body_is_urlencoded() {
        let form = IndexMap::from([
            ("email".to_string(), "user@test.com".to_string()),
            ("redirect".to_string(), "/a path".to_string()),
        ]);

        let encoded = encode_form_body(&form).unwrap();

        assert_eq!(encoded, "email=user%40test.com&redirect=%2Fa+path");
    }

    #[test]
    fn invalid_proxy_url_returns_config_error() {
        let result = HttpClient::new(&HttpTransportConfig {
            proxy: Some("http://".into()),
            ..HttpTransportConfig::default()
        });

        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), TarnError::Config(_)));
    }

    #[test]
    fn key_without_cert_returns_config_error() {
        let result = HttpClient::new(&HttpTransportConfig {
            key: Some("client-key.pem".into()),
            ..HttpTransportConfig::default()
        });

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("TLS key requires"));
    }

    #[test]
    fn invalid_cacert_returns_config_error() {
        let dir = TempDir::new().unwrap();
        let cacert = write_temp_file(&dir, "ca.pem", b"not pem");

        let result = HttpClient::new(&HttpTransportConfig {
            cacert: Some(cacert),
            ..HttpTransportConfig::default()
        });

        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("Invalid CA certificate bundle"));
    }

    #[test]
    fn valid_client_cert_and_key_build_identity() {
        let dir = TempDir::new().unwrap();
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
        let cert_path = write_temp_file(&dir, "client.pem", cert.cert.pem().as_bytes());
        let key_path = write_temp_file(
            &dir,
            "client-key.pem",
            cert.signing_key.serialize_pem().as_bytes(),
        );

        let result = HttpClient::new(&HttpTransportConfig {
            cert: Some(cert_path),
            key: Some(key_path),
            ..HttpTransportConfig::default()
        });

        assert!(result.is_ok());
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn encoded_as(value: &str) -> Vec<(String, String)> {
        vec![("Content-Encoding".to_string(), value.to_string())]
    }

    #[test]
    fn decompress_undoes_every_encoding_in_reverse() {
        let once = gzip(b"hello");
        assert_eq!(
            decompress(once.clone(), &encoded_as("GZIP")).unwrap(),
            b"hello"
        );
        let twice = gzip(&once);
        assert_eq!(
            decompress(twice, &encoded_as("gzip, identity, x-gzip")).unwrap(),
            b"hello"
        );
    }

    #[test]
    fn decompress_leaves_what_is_not_compressed() {
        assert_eq!(decompress(b"plain".to_vec(), &[]).unwrap(), b"plain");
        let zstd = decompress(b"opaque".to_vec(), &encoded_as("zstd")).unwrap();
        assert_eq!(zstd, b"opaque", "an encoding Tarn did not ask for");
        // A 304 or a HEAD response names the encoding of a body it lacks.
        assert!(decompress(Vec::new(), &encoded_as("gzip"))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn decompress_reports_a_broken_body() {
        let mut cut = gzip(b"hello, this is cut short");
        cut.truncate(12);
        for (body, encoding) in [(cut, "gzip"), (b"not brotli".to_vec(), "br")] {
            let error = decompress(body, &encoded_as(encoding)).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(&format!("Failed to decode the {encoding}")),
                "{error}"
            );
        }
    }

    #[test]
    fn accept_compressed_keeps_the_header_of_the_request() {
        let mut headers = HashMap::from([("accept-encoding".to_string(), "zstd".to_string())]);
        accept_compressed(&mut headers);
        assert_eq!(headers.len(), 1);
        assert_eq!(headers["accept-encoding"], "zstd");
    }
}
