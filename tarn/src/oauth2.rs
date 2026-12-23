//! `auth: { oauth2: ... }`: access tokens from a token endpoint.
//!
//! [`TokenRequest`] is the request with its templates resolved. The
//! [`Tokens`] of a run, shared by all its files, ask for a token once and
//! hand it to every request with the same settings until it is about to
//! expire.

use crate::error::TarnError;
use crate::http::{self, HttpClient, RequestBody, RequestTransportOptions};
use crate::model::{OAuth2ClientAuth, OAuth2Config};
use base64::Engine as _;
use indexmap::IndexMap;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// A token is renewed this long before it expires, so that it does not
/// run out on its way to the API; a token that lives shorter than twice
/// this is used for half its life.
const RENEW_BEFORE: Duration = Duration::from_secs(30);

/// How much of a token endpoint's answer an error quotes.
const MAX_QUOTED_ANSWER: usize = 300;

/// A request for an access token, its templates resolved.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct TokenRequest {
    token_url: String,
    /// The form fields, `client_id` among them unless it is in `basic`.
    form: Vec<(String, String)>,
    /// The client's credentials for an `Authorization: Basic` header.
    basic: Option<(String, String)>,
    /// Values reports must not show.
    secrets: Vec<String>,
}

/// The URL only: the rest is credentials.
impl std::fmt::Debug for TokenRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenRequest")
            .field("token_url", &self.token_url)
            .finish_non_exhaustive()
    }
}

impl TokenRequest {
    /// The request `config` describes; `resolve` fills in templates.
    pub fn new(config: &OAuth2Config, resolve: impl Fn(&str) -> String) -> Self {
        let field = |value: &Option<String>| value.as_deref().map(&resolve);
        let client_id = resolve(&config.client_id);
        let client_secret = field(&config.client_secret);
        let password = field(&config.password);
        let refresh_token = field(&config.refresh_token);
        let secrets = [&client_secret, &password, &refresh_token]
            .into_iter()
            .flatten()
            .cloned()
            .collect();

        let mut form = vec![("grant_type".to_string(), resolve(&config.grant_type))];
        // A client without a secret has nothing to authenticate with; it
        // only says who it is, which is a form field.
        let basic = match (config.client_auth, client_secret) {
            (OAuth2ClientAuth::Basic, Some(secret)) => Some((client_id, secret)),
            (_, secret) => {
                form.push(("client_id".into(), client_id));
                form.extend(secret.map(|secret| ("client_secret".into(), secret)));
                None
            }
        };
        for (name, value) in [
            ("username", field(&config.username)),
            ("password", password),
            ("refresh_token", refresh_token),
            ("scope", field(&config.scope)),
            ("audience", field(&config.audience)),
        ] {
            form.extend(value.map(|value| (name.to_string(), value)));
        }
        form.extend(
            config
                .params
                .iter()
                .map(|(name, value)| (name.clone(), resolve(value))),
        );
        Self {
            token_url: resolve(&config.token_url),
            form,
            basic,
            secrets,
        }
    }

    pub fn token_url(&self) -> &str {
        &self.token_url
    }

    /// The credentials it carries, to be masked in every report.
    pub fn secrets(&self) -> &[String] {
        &self.secrets
    }

    /// Ask for a token. `renewed` is a refresh token the endpoint gave
    /// with the previous one, which takes the place of the configured one.
    fn send(
        &self,
        renewed: Option<&str>,
        client: &HttpClient,
        transport: RequestTransportOptions,
    ) -> Result<Token, TarnError> {
        let mut form: IndexMap<String, String> = self.form.iter().cloned().collect();
        if let (Some(renewed), Some(token)) = (renewed, form.get_mut("refresh_token")) {
            *token = renewed.to_string();
        }
        let mut headers = HashMap::from([("Accept".to_string(), "application/json".to_string())]);
        if let Some((id, secret)) = &self.basic {
            headers.insert("Authorization".into(), basic_credentials(id, secret));
        }
        let requested = Instant::now();
        let response = http::send(
            client,
            "POST",
            &self.token_url,
            &headers,
            RequestBody::Form(&form),
            RequestTransportOptions {
                timeout_ms: transport.timeout_ms,
                connect_timeout_ms: transport.connect_timeout_ms,
                ..RequestTransportOptions::default()
            },
            None,
        )
        .map_err(|error| match error {
            TarnError::Http(message) => TarnError::Http(format!(
                "no OAuth2 token from {}: {message}",
                self.token_url
            )),
            other => other,
        })?;
        let refuse = |why: String| {
            TarnError::Auth(format!(
                "no OAuth2 token from {}: {}",
                self.token_url,
                self.masked(&why)
            ))
        };
        if !(200..300).contains(&response.status) {
            let answer = describe_error(&response.body);
            return Err(refuse(format!("HTTP {}{answer}", response.status)));
        }
        let Some(access) = text_field(&response.body, "access_token") else {
            return Err(refuse("the answer has no `access_token`".into()));
        };
        if let Some(kind) = text_field(&response.body, "token_type") {
            if !kind.eq_ignore_ascii_case("bearer") {
                return Err(refuse(format!(
                    "the token is of type '{kind}'; only bearer tokens are supported"
                )));
            }
        }
        Ok(Token {
            access,
            refresh: text_field(&response.body, "refresh_token"),
            renew_at: lifetime(&response.body).map(|lifetime| {
                requested + lifetime.saturating_sub(RENEW_BEFORE.min(lifetime / 2))
            }),
        })
    }

    /// `text` without the credentials, which an endpoint may echo.
    fn masked(&self, text: &str) -> String {
        crate::report::redaction::sanitize_string(text, "***", &self.secrets)
    }
}

/// RFC 6749, section 2.3.1: both parts are form-encoded before they are
/// joined, so that a `:` in them is not taken for the separator.
fn basic_credentials(id: &str, secret: &str) -> String {
    let encode = |text: &str| -> String {
        // The serializer of forms writes a space as `+`.
        serde_urlencoded::to_string([("", text)])
            .map(|pair| pair.trim_start_matches('=').to_string())
            .unwrap_or_default()
    };
    let joined = format!("{}:{}", encode(id), encode(secret));
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(joined)
    )
}

fn text_field(body: &Value, name: &str) -> Option<String> {
    body.get(name)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// `expires_in` in seconds; some servers send it as a string.
fn lifetime(body: &Value) -> Option<Duration> {
    let expires_in = body.get("expires_in")?;
    let seconds = expires_in
        .as_u64()
        .or_else(|| expires_in.as_str()?.trim().parse().ok())?;
    Some(Duration::from_secs(seconds))
}

/// The error of a token endpoint: `: invalid_client (Unknown client)` for
/// the fields of RFC 6749, else the start of the body.
fn describe_error(body: &Value) -> String {
    if let Some(code) = text_field(body, "error") {
        return match text_field(body, "error_description") {
            Some(description) => format!(": {code} ({description})"),
            None => format!(": {code}"),
        };
    }
    let text = match body {
        Value::Null => return String::new(),
        Value::String(text) => text.trim().to_string(),
        other => other.to_string(),
    };
    let quoted: String = text.chars().take(MAX_QUOTED_ANSWER).collect();
    let more = if quoted.len() < text.len() { "…" } else { "" };
    format!(": {quoted}{more}")
}

struct Token {
    access: String,
    refresh: Option<String>,
    /// `None` when the endpoint does not say how long it lives.
    renew_at: Option<Instant>,
}

impl Token {
    fn is_fresh(&self) -> bool {
        self.renew_at.is_none_or(|at| Instant::now() < at)
    }
}

type Slot = Arc<Mutex<Option<Token>>>;

/// The access tokens of a run, shared by every clone. Files that run in
/// parallel and need the same token wait for one request for it.
#[derive(Clone, Default)]
pub struct Tokens(Arc<Mutex<HashMap<TokenRequest, Slot>>>);

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Tokens({})", lock(&self.0).len())
    }
}

/// A panic while a lock is held leaves a token slot as it was, which is
/// still usable.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Tokens {
    fn slot(&self, request: &TokenRequest) -> Slot {
        lock(&self.0).entry(request.clone()).or_default().clone()
    }

    /// The access token for `request`: the one already there, or a new
    /// one from the endpoint. A failure is not kept; the next request
    /// tries again.
    pub fn access_token(
        &self,
        request: &TokenRequest,
        client: &HttpClient,
        transport: RequestTransportOptions,
    ) -> Result<String, TarnError> {
        let slot = self.slot(request);
        let mut token = lock(&slot);
        if let Some(token) = token.as_ref().filter(|token| token.is_fresh()) {
            return Ok(token.access.clone());
        }
        let renewed = token.as_ref().and_then(|token| token.refresh.clone());
        let mut fresh = request.send(renewed.as_deref(), client, transport)?;
        // An endpoint that does not rotate refresh tokens sends none.
        fresh.refresh = fresh.refresh.or(renewed);
        let access = fresh.access.clone();
        *token = Some(fresh);
        Ok(access)
    }

    /// The token already there, without waiting for one on its way.
    pub fn cached(&self, request: &TokenRequest) -> Option<String> {
        let slot = self.slot(request);
        let token = slot.try_lock().ok()?;
        token
            .as_ref()
            .filter(|token| token.is_fresh())
            .map(|token| token.access.clone())
    }

    /// Forget every token: a watch starts each run anew.
    pub fn clear(&self) {
        lock(&self.0).clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::HttpTransportConfig;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::Json;
    use serde_json::json;

    fn config(yaml: &str) -> OAuth2Config {
        serde_yaml::from_str(yaml).unwrap()
    }

    fn request(yaml: &str) -> TokenRequest {
        TokenRequest::new(&config(yaml), str::to_string)
    }

    fn form(request: &TokenRequest) -> Vec<(&str, &str)> {
        request
            .form
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect()
    }

    /// A token endpoint that gives the answers in turn (the last one
    /// again and again) and keeps `Authorization` and body of each
    /// request.
    struct Endpoint {
        url: String,
        seen: Arc<Mutex<Vec<(String, String)>>>,
        _runtime: tokio::runtime::Runtime,
    }

    type Answers = Arc<(Mutex<Vec<(u16, Value)>>, Arc<Mutex<Vec<(String, String)>>>)>;

    async fn answer(
        State(state): State<Answers>,
        headers: HeaderMap,
        body: String,
    ) -> (StatusCode, Json<Value>) {
        let authorization = headers
            .get("authorization")
            .map(|value| value.to_str().unwrap().to_string())
            .unwrap_or_default();
        lock(&state.1).push((authorization, body));
        let mut answers = lock(&state.0);
        let (status, body) = if answers.len() > 1 {
            answers.remove(0)
        } else {
            answers[0].clone()
        };
        (StatusCode::from_u16(status).unwrap(), Json(body))
    }

    impl Endpoint {
        fn new(answers: Vec<(u16, Value)>) -> Self {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            let seen = Arc::default();
            let state: Answers = Arc::new((Mutex::new(answers), Arc::clone(&seen)));
            let app = axum::Router::new().fallback(answer).with_state(state);
            let listener = runtime
                .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
                .unwrap();
            let url = format!("http://{}/token", listener.local_addr().unwrap());
            runtime.spawn(async move { axum::serve(listener, app).await });
            Self {
                url,
                seen,
                _runtime: runtime,
            }
        }

        fn request(&self, more: &str) -> TokenRequest {
            request(&format!(
                "{{ token_url: \"{}\", client_id: app, client_secret: s3cret{more} }}",
                self.url
            ))
        }

        fn seen(&self) -> Vec<(String, String)> {
            lock(&self.seen).clone()
        }
    }

    fn client() -> HttpClient {
        HttpClient::new(&HttpTransportConfig::default()).unwrap()
    }

    fn token(tokens: &Tokens, request: &TokenRequest) -> Result<String, TarnError> {
        tokens.access_token(request, &client(), RequestTransportOptions::default())
    }

    #[test]
    fn client_credentials_go_into_the_header_by_default() {
        let request = request(
            "{ token_url: http://x/t, client_id: app, client_secret: s, scope: a b, audience: api }",
        );
        assert_eq!(request.basic, Some(("app".into(), "s".into())));
        assert_eq!(
            form(&request),
            [
                ("grant_type", "client_credentials"),
                ("scope", "a b"),
                ("audience", "api")
            ]
        );
        assert_eq!(request.secrets(), ["s"]);
    }

    #[test]
    fn client_credentials_go_into_the_body_when_asked_or_without_a_secret() {
        let in_body = request(
            "{ token_url: http://x/t, client_id: app, client_secret: s, client_auth: body }",
        );
        assert_eq!(in_body.basic, None);
        assert_eq!(
            form(&in_body),
            [
                ("grant_type", "client_credentials"),
                ("client_id", "app"),
                ("client_secret", "s")
            ]
        );
        let public = request(
            "{ token_url: http://x/t, client_id: app, grant_type: password, username: ann, password: pw }",
        );
        assert_eq!(public.basic, None);
        assert_eq!(
            form(&public),
            [
                ("grant_type", "password"),
                ("client_id", "app"),
                ("username", "ann"),
                ("password", "pw")
            ]
        );
        assert_eq!(public.secrets(), ["pw"]);
    }

    #[test]
    fn templates_are_resolved_in_every_value() {
        let config = config(
            "{ token_url: $u, client_id: $i, client_secret: $s, grant_type: refresh_token, refresh_token: $r, params: { resource: $p } }",
        );
        let request = TokenRequest::new(&config, |text| text.replace('$', "v-"));
        assert_eq!(request.token_url(), "v-u");
        assert_eq!(request.basic, Some(("v-i".into(), "v-s".into())));
        assert_eq!(
            form(&request),
            [
                ("grant_type", "refresh_token"),
                ("refresh_token", "v-r"),
                ("resource", "v-p")
            ]
        );
        assert_eq!(request.secrets(), ["v-s", "v-r"]);
    }

    #[test]
    fn basic_credentials_encode_both_parts() {
        let header = basic_credentials("a:b", "p w+%");
        let encoded = header.strip_prefix("Basic ").unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        assert_eq!(String::from_utf8(decoded).unwrap(), "a%3Ab:p+w%2B%25");
    }

    #[test]
    fn debug_output_shows_no_credentials() {
        let request = request("{ token_url: http://x/t, client_id: app, client_secret: s3cret }");
        let tokens = Tokens::default();
        tokens.slot(&request);
        let shown = format!("{request:?} {tokens:?}");
        assert!(shown.contains("http://x/t"), "{shown}");
        assert!(!shown.contains("s3cret"), "{shown}");
    }

    #[test]
    fn a_token_is_asked_for_once_and_shared_by_clones_until_cleared() {
        let endpoint = Endpoint::new(vec![
            (
                200,
                json!({"access_token": "t1", "token_type": "Bearer", "expires_in": 3600}),
            ),
            (200, json!({"access_token": "t2"})),
        ]);
        let request = endpoint.request(", scope: read");
        let tokens = Tokens::default();
        assert_eq!(tokens.cached(&request), None);
        assert_eq!(token(&tokens, &request).unwrap(), "t1");
        assert_eq!(token(&tokens.clone(), &request).unwrap(), "t1");
        assert_eq!(tokens.cached(&request).as_deref(), Some("t1"));
        assert_eq!(
            endpoint.seen(),
            [(
                basic_credentials("app", "s3cret"),
                "grant_type=client_credentials&scope=read".to_string()
            )]
        );
        tokens.clear();
        assert_eq!(token(&tokens, &request).unwrap(), "t2");
        // It does not say how long it lives: it is kept.
        assert_eq!(token(&tokens, &request).unwrap(), "t2");
        assert_eq!(endpoint.seen().len(), 2);
    }

    #[test]
    fn other_settings_get_a_token_of_their_own() {
        let endpoint = Endpoint::new(vec![
            (200, json!({"access_token": "t1"})),
            (200, json!({"access_token": "t2"})),
        ]);
        let tokens = Tokens::default();
        assert_eq!(
            token(&tokens, &endpoint.request(", scope: a")).unwrap(),
            "t1"
        );
        assert_eq!(
            token(&tokens, &endpoint.request(", scope: b")).unwrap(),
            "t2"
        );
    }

    #[test]
    fn requests_in_parallel_wait_for_one_token() {
        let endpoint = Endpoint::new(vec![(200, json!({"access_token": "t"}))]);
        let request = endpoint.request("");
        let tokens = Tokens::default();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| assert_eq!(token(&tokens, &request).unwrap(), "t"));
            }
        });
        assert_eq!(endpoint.seen().len(), 1);
    }

    #[test]
    fn an_expired_token_is_renewed_with_the_latest_refresh_token() {
        // `expires_in: 0` is over at once; servers also send it as text.
        let endpoint = Endpoint::new(vec![
            (
                200,
                json!({"access_token": "t1", "expires_in": 0, "refresh_token": "r2"}),
            ),
            (200, json!({"access_token": "t2", "expires_in": "0"})),
            (200, json!({"access_token": "t3", "expires_in": "3600"})),
        ]);
        let request =
            endpoint.request(", client_auth: body, grant_type: refresh_token, refresh_token: r1");
        let tokens = Tokens::default();
        for expected in ["t1", "t2", "t3", "t3"] {
            assert_eq!(token(&tokens, &request).unwrap(), expected);
        }
        let refresh_tokens: Vec<String> = endpoint
            .seen()
            .into_iter()
            .map(|(_, body)| body.rsplit('=').next().unwrap().to_string())
            .collect();
        assert_eq!(refresh_tokens, ["r1", "r2", "r2"]);
    }

    #[test]
    fn a_token_is_renewed_before_it_expires() {
        let left = |seconds: u64| {
            let endpoint = Endpoint::new(vec![(
                200,
                json!({"access_token": "t", "expires_in": seconds}),
            )]);
            let request = endpoint.request("");
            let token = request
                .send(None, &client(), RequestTransportOptions::default())
                .unwrap();
            token.renew_at.unwrap() - Instant::now()
        };
        let hour = left(3600);
        assert!(hour <= Duration::from_secs(3570), "{hour:?}");
        assert!(hour > Duration::from_secs(3500), "{hour:?}");
        let short = left(20);
        assert!(short <= Duration::from_secs(10), "{short:?}");
        assert!(short > Duration::from_secs(5), "{short:?}");
    }

    #[test]
    fn an_endpoint_that_refuses_is_an_auth_error_without_the_secret() {
        for (status, body, expected) in [
            (
                401,
                json!({"error": "invalid_client", "error_description": "bad secret s3cret"}),
                "HTTP 401: invalid_client (bad secret ***)",
            ),
            (
                400,
                json!({"error": "invalid_scope"}),
                "HTTP 400: invalid_scope",
            ),
            (500, json!("Oops"), "HTTP 500: Oops"),
            (503, json!({"reason": 1}), "HTTP 503: {\"reason\":1}"),
            (
                200,
                json!({"token": "x"}),
                "the answer has no `access_token`",
            ),
            (
                200,
                json!({"access_token": "x", "token_type": "mac"}),
                "the token is of type 'mac'; only bearer tokens are supported",
            ),
        ] {
            let endpoint = Endpoint::new(vec![(status, body)]);
            let tokens = Tokens::default();
            let request = endpoint.request("");
            let error = token(&tokens, &request).unwrap_err();
            assert!(matches!(error, TarnError::Auth(_)), "{error}");
            assert_eq!(
                error.to_string(),
                format!(
                    "Auth error: no OAuth2 token from {}: {expected}",
                    endpoint.url
                )
            );
            assert_eq!(tokens.cached(&request), None);
        }
    }

    #[test]
    fn a_long_answer_is_quoted_in_part_and_an_empty_one_not_at_all() {
        let long = describe_error(&json!("é".repeat(MAX_QUOTED_ANSWER + 1)));
        assert_eq!(long, format!(": {}…", "é".repeat(MAX_QUOTED_ANSWER)));
        assert_eq!(describe_error(&Value::Null), "");
    }

    #[test]
    fn an_endpoint_that_does_not_answer_is_a_connection_error() {
        let request = request("{ token_url: \"http://127.0.0.1:1/t\", client_id: a }");
        let error = token(&Tokens::default(), &request).unwrap_err();
        assert!(matches!(error, TarnError::Http(_)), "{error}");
        assert!(error
            .to_string()
            .starts_with("HTTP error: no OAuth2 token from http://127.0.0.1:1/t: "));
    }
}
