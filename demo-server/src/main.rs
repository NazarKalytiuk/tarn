use axum::{
    extract::{Form, Json, Path, Query, State},
    http::{header::SET_COOKIE, HeaderMap, HeaderValue, StatusCode},
    response::{Html, IntoResponse, Redirect},
    routing::{delete, get, patch, post},
    Router,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

// --- State ---

#[derive(Clone)]
struct AppState {
    users: Arc<Mutex<HashMap<String, User>>>,
    tokens: Arc<Mutex<HashMap<String, String>>>, // token -> email
    /// `/flaky` calls seen so far, by `key`.
    flaky_calls: Arc<Mutex<HashMap<String, u32>>>,
}

impl AppState {
    fn new() -> Self {
        Self {
            users: Arc::new(Mutex::new(HashMap::new())),
            tokens: Arc::new(Mutex::new(HashMap::new())),
            flaky_calls: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

// --- Models ---

#[derive(Debug, Clone, Serialize, Deserialize)]
struct User {
    id: String,
    name: String,
    email: String,
    role: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(rename = "createdAt")]
    created_at: String,
    #[serde(rename = "deletedAt")]
    deleted_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CreateUserRequest {
    name: Option<String>,
    email: Option<String>,
    role: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct UpdateUserRequest {
    name: Option<String>,
    email: Option<String>,
    role: Option<String>,
    tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct LoginRequest {
    email: Option<String>,
    password: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PaginationParams {
    page: Option<u32>,
    limit: Option<u32>,
    sort: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RedirectChainParams {
    hops: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct SlowParams {
    ms: Option<u64>,
}

#[derive(Debug, Serialize)]
struct PaginationMeta {
    page: u32,
    limit: u32,
    #[serde(rename = "totalCount")]
    total_count: usize,
}

#[derive(Debug, Serialize)]
struct ErrorResponse {
    error: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<Vec<ValidationDetail>>,
}

#[derive(Debug, Serialize)]
struct ValidationDetail {
    field: String,
    message: String,
}

// --- Handlers ---

async fn health() -> impl IntoResponse {
    let request_id = Uuid::new_v4().to_string();
    let mut headers = HeaderMap::new();
    headers.insert("x-request-id", request_id.parse().unwrap());
    (
        StatusCode::OK,
        headers,
        Json(serde_json::json!({"status": "ok"})),
    )
}

async fn plain_text() -> impl IntoResponse {
    (
        StatusCode::OK,
        [("content-type", "text/plain; charset=utf-8")],
        "plain text response",
    )
}

async fn empty_response() -> impl IntoResponse {
    StatusCode::NO_CONTENT
}

async fn unicode_json() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "message": "Привіт, Tarn 👋",
            "emoji": "🌍"
        })),
    )
}

async fn redirect_to_health() -> impl IntoResponse {
    Redirect::temporary("/health")
}

async fn redirect_chain(Query(params): Query<RedirectChainParams>) -> impl IntoResponse {
    let hops = params.hops.unwrap_or(0);
    if hops == 0 {
        Redirect::temporary("/health")
    } else {
        Redirect::temporary(&format!("/redirect-chain?hops={}", hops - 1))
    }
}

async fn large_response() -> impl IntoResponse {
    let blob = "x".repeat(1024 * 1024);
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "blob": blob,
            "size": 1024 * 1024
        })),
    )
}

async fn slow_response(Query(params): Query<SlowParams>) -> impl IntoResponse {
    let delay_ms = params.ms.unwrap_or(250);
    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "slept_ms": delay_ms,
            "status": "ok"
        })),
    )
}

async fn issue_cookies() -> impl IntoResponse {
    let mut headers = HeaderMap::new();
    headers.append(
        SET_COOKIE,
        HeaderValue::from_static("session=abc123; Path=/; HttpOnly"),
    );
    headers.append(
        SET_COOKIE,
        HeaderValue::from_static("area=dashboard; Path=/cookies/area"),
    );

    (
        StatusCode::OK,
        headers,
        Json(serde_json::json!({
            "issued": true
        })),
    )
}

/// Login-style redirect: sets the session cookie on a `302` and sends
/// the client to `/cookies/check`, like a form login that redirects to
/// a dashboard.
async fn login_redirect() -> impl IntoResponse {
    let mut headers = HeaderMap::new();
    headers.append(
        SET_COOKIE,
        HeaderValue::from_static("session=from-redirect; Path=/; HttpOnly"),
    );
    headers.insert(
        axum::http::header::LOCATION,
        HeaderValue::from_static("/cookies/check"),
    );
    (StatusCode::FOUND, headers)
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookie_header = headers.get("cookie")?.to_str().ok()?;
    cookie_header.split(';').map(str::trim).find_map(|part| {
        let (cookie_name, value) = part.split_once('=')?;
        if cookie_name == name {
            Some(value.to_string())
        } else {
            None
        }
    })
}

async fn check_cookies(headers: HeaderMap) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "session": cookie_value(&headers, "session"),
            "area": cookie_value(&headers, "area"),
        })),
    )
}

async fn check_area_cookies(headers: HeaderMap) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "session": cookie_value(&headers, "session"),
            "area": cookie_value(&headers, "area"),
        })),
    )
}

async fn echo_form(
    headers: HeaderMap,
    Form(body): Form<HashMap<String, String>>,
) -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "fields": body,
            "content_type": headers
                .get("content-type")
                .and_then(|value| value.to_str().ok()),
        })),
    )
}

async fn html_error_page() -> impl IntoResponse {
    (
        StatusCode::BAD_GATEWAY,
        [("content-type", "text/html; charset=utf-8")],
        Html("<html><body><h1>Upstream failure</h1></body></html>"),
    )
}

async fn login(State(state): State<AppState>, Json(body): Json<LoginRequest>) -> impl IntoResponse {
    let email = match body.email {
        Some(e) => e,
        None => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!(ErrorResponse {
                    error: "validation_error".into(),
                    message: Some("Missing required fields".into()),
                    details: Some(vec![ValidationDetail {
                        field: "email".into(),
                        message: "email is required".into(),
                    }]),
                })),
            )
                .into_response();
        }
    };

    if body.password.is_none() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!(ErrorResponse {
                error: "validation_error".into(),
                message: Some("Missing required fields".into()),
                details: Some(vec![ValidationDetail {
                    field: "password".into(),
                    message: "password is required".into(),
                }]),
            })),
        )
            .into_response();
    }

    let token = Uuid::new_v4().to_string();
    state.tokens.lock().unwrap().insert(token.clone(), email);

    (StatusCode::OK, Json(serde_json::json!({"token": token}))).into_response()
}

#[derive(Debug, Deserialize)]
struct TokenRequest {
    grant_type: String,
    client_id: Option<String>,
}

/// An OAuth2 token endpoint. Any client gets a token, whether it names
/// itself in an `Authorization: Basic` header or in the form.
async fn oauth_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Form(request): Form<TokenRequest>,
) -> impl IntoResponse {
    let refuse = |status: StatusCode, error: &str| {
        (status, Json(serde_json::json!({ "error": error }))).into_response()
    };
    if request.grant_type != "client_credentials" {
        return refuse(StatusCode::BAD_REQUEST, "unsupported_grant_type");
    }
    let has_basic = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("Basic "));
    if !has_basic && request.client_id.is_none() {
        return refuse(StatusCode::UNAUTHORIZED, "invalid_client");
    }
    let client = request.client_id.unwrap_or_else(|| "client".into());
    let token = Uuid::new_v4().to_string();
    state.tokens.lock().unwrap().insert(token.clone(), client);
    Json(serde_json::json!({
        "access_token": token,
        "token_type": "Bearer",
        "expires_in": 3600,
    }))
    .into_response()
}

fn extract_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|s| s.to_string())
}

fn check_auth(
    headers: &HeaderMap,
    state: &AppState,
) -> Result<String, (StatusCode, Json<serde_json::Value>)> {
    let token = extract_token(headers).ok_or_else(|| {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized", "message": "Missing authorization token"})),
        )
    })?;

    let tokens = state.tokens.lock().unwrap();
    let email = tokens.get(&token).cloned().ok_or_else(|| {
        (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized", "message": "Invalid token"})),
        )
    })?;

    Ok(email)
}

async fn create_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateUserRequest>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&headers, &state) {
        return e.into_response();
    }

    let mut errors = Vec::new();
    if body.name.is_none() || body.name.as_ref().map(|s| s.is_empty()).unwrap_or(false) {
        errors.push(ValidationDetail {
            field: "name".into(),
            message: "name is required".into(),
        });
    }
    if body.email.is_none() || body.email.as_ref().map(|s| s.is_empty()).unwrap_or(false) {
        errors.push(ValidationDetail {
            field: "email".into(),
            message: "email is required".into(),
        });
    }

    // Validate email format
    if let Some(ref email) = body.email {
        if !email.is_empty() && !email.contains('@') {
            errors.push(ValidationDetail {
                field: "email".into(),
                message: "email format is invalid".into(),
            });
        }
    }

    if !errors.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!(ErrorResponse {
                error: "validation_error".into(),
                message: Some("Validation failed".into()),
                details: Some(errors),
            })),
        )
            .into_response();
    }

    let id = format!("usr_{}", Uuid::new_v4().simple());
    let now = chrono::Utc::now().to_rfc3339();
    let user = User {
        id: id.clone(),
        name: body.name.unwrap(),
        email: body.email.unwrap(),
        role: body.role.unwrap_or_else(|| "viewer".into()),
        tags: body.tags,
        created_at: now,
        deleted_at: None,
    };

    state.users.lock().unwrap().insert(id, user.clone());

    let request_id = Uuid::new_v4().to_string();
    let mut resp_headers = HeaderMap::new();
    resp_headers.insert("x-request-id", request_id.parse().unwrap());

    (
        StatusCode::CREATED,
        resp_headers,
        Json(serde_json::to_value(&user).unwrap()),
    )
        .into_response()
}

async fn get_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&headers, &state) {
        return e.into_response();
    }

    let users = state.users.lock().unwrap();
    match users.get(&user_id) {
        Some(user) => (StatusCode::OK, Json(serde_json::to_value(user).unwrap())).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "not_found", "message": "User not found"})),
        )
            .into_response(),
    }
}

async fn update_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
    Json(body): Json<UpdateUserRequest>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&headers, &state) {
        return e.into_response();
    }

    let mut users = state.users.lock().unwrap();
    match users.get_mut(&user_id) {
        Some(user) => {
            if let Some(name) = body.name {
                user.name = name;
            }
            if let Some(email) = body.email {
                user.email = email;
            }
            if let Some(role) = body.role {
                user.role = role;
            }
            if let Some(tags) = body.tags {
                user.tags = tags;
            }
            (StatusCode::OK, Json(serde_json::to_value(user).unwrap())).into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "not_found", "message": "User not found"})),
        )
            .into_response(),
    }
}

async fn delete_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<String>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&headers, &state) {
        return e.into_response();
    }

    let mut users = state.users.lock().unwrap();
    match users.remove(&user_id) {
        Some(_) => StatusCode::NO_CONTENT.into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "not_found", "message": "User not found"})),
        )
            .into_response(),
    }
}

async fn list_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<PaginationParams>,
) -> impl IntoResponse {
    if let Err(e) = check_auth(&headers, &state) {
        return e.into_response();
    }

    let users = state.users.lock().unwrap();
    let page = params.page.unwrap_or(1);
    let limit = params.limit.unwrap_or(10);

    let mut all_users: Vec<&User> = users.values().collect();

    // Sort
    if let Some(ref sort) = params.sort {
        let parts: Vec<&str> = sort.split(':').collect();
        let field = parts.first().copied().unwrap_or("name");
        let order = parts.get(1).copied().unwrap_or("asc");

        all_users.sort_by(|a, b| {
            let cmp = match field {
                "name" => a.name.cmp(&b.name),
                "email" => a.email.cmp(&b.email),
                "role" => a.role.cmp(&b.role),
                _ => a.name.cmp(&b.name),
            };
            if order == "desc" {
                cmp.reverse()
            } else {
                cmp
            }
        });
    }

    let total = all_users.len();
    let start = ((page - 1) * limit) as usize;
    let page_users: Vec<&User> = all_users
        .into_iter()
        .skip(start)
        .take(limit as usize)
        .collect();

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "data": page_users,
            "meta": PaginationMeta {
                page,
                limit,
                total_count: total,
            }
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct FlakyQuery {
    /// Calls with the same key share a counter.
    key: String,
    /// How many calls answer 503 before the first 200.
    fail: u32,
}

/// Answers 503 to the first `fail` calls with a given `key`, then 200:
/// something for `retries:` to retry.
async fn flaky(State(state): State<AppState>, Query(q): Query<FlakyQuery>) -> impl IntoResponse {
    let mut calls = state.flaky_calls.lock().unwrap();
    let call = calls.entry(q.key).or_insert(0);
    *call += 1;
    let status = if *call <= q.fail {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    };
    (status, Json(serde_json::json!({ "call": *call })))
}

#[derive(Deserialize)]
struct GraphqlRequest {
    query: String,
    #[serde(default)]
    variables: serde_json::Value,
    #[serde(rename = "operationName", default)]
    operation_name: Option<String>,
}

/// A GraphQL endpoint with one field, `echo`, that returns the request
/// as the server received it: enough to show what a `graphql:` step
/// sends.
async fn graphql(Json(body): Json<GraphqlRequest>) -> impl IntoResponse {
    Json(serde_json::json!({
        "data": {
            "echo": {
                "query": body.query,
                "variables": body.variables,
                "operationName": body.operation_name,
            }
        }
    }))
}

async fn cleanup(State(state): State<AppState>) -> impl IntoResponse {
    state.users.lock().unwrap().clear();
    state.tokens.lock().unwrap().clear();
    state.flaky_calls.lock().unwrap().clear();
    (StatusCode::OK, Json(serde_json::json!({"cleaned": true})))
}

// --- App ---

pub fn create_app() -> Router {
    let state = AppState::new();

    Router::new()
        .route("/health", get(health))
        .route("/plain-text", get(plain_text))
        .route("/empty", get(empty_response))
        .route("/unicode", get(unicode_json))
        .route("/redirect-health", get(redirect_to_health))
        .route("/redirect-chain", get(redirect_chain))
        .route("/large", get(large_response))
        .route("/slow", get(slow_response))
        .route("/cookies/set", get(issue_cookies))
        .route("/cookies/login-redirect", post(login_redirect))
        .route("/cookies/check", get(check_cookies))
        .route("/cookies/area/check", get(check_area_cookies))
        .route("/form-echo", post(echo_form))
        .route("/html-error", get(html_error_page))
        .route("/auth/login", post(login))
        .route("/oauth/token", post(oauth_token))
        .route("/users", post(create_user))
        .route("/users", get(list_users))
        .route("/users/{id}", get(get_user))
        .route("/users/{id}", patch(update_user))
        .route("/users/{id}", delete(delete_user))
        .route("/flaky", get(flaky))
        .route("/graphql", post(graphql))
        .route("/test/cleanup", post(cleanup))
        .with_state(state)
}

#[tokio::main]
async fn main() {
    let port = std::env::var("PORT").unwrap_or_else(|_| "3000".into());
    let addr = format!("0.0.0.0:{}", port);
    let listener = tokio::net::TcpListener::bind(&addr).await.unwrap();
    // The bound address, not the requested one: with PORT=0 the OS picks
    // the port, and whoever started the server reads it from this line.
    println!(
        "Demo server listening on {}",
        listener.local_addr().unwrap()
    );
    axum::serve(listener, create_app()).await.unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn send(app: &Router, request: Request<Body>) -> (StatusCode, serde_json::Value) {
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    fn get_request(uri: &str) -> Request<Body> {
        Request::get(uri).body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn flaky_fails_the_first_calls_of_a_key_then_succeeds() {
        let app = create_app();
        for call in 1..=2 {
            let (status, body) = send(&app, get_request("/flaky?key=a&fail=2")).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(body["call"], call);
        }
        let (status, body) = send(&app, get_request("/flaky?key=a&fail=2")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["call"], 3);
        // Another key has its own counter.
        let (status, _) = send(&app, get_request("/flaky?key=b&fail=1")).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn oauth_token_opens_the_api_and_is_refused_without_a_client() {
        let app = create_app();
        let ask = |form: &'static str, basic: bool| {
            let mut request = Request::post("/oauth/token")
                .header("content-type", "application/x-www-form-urlencoded");
            if basic {
                request = request.header("authorization", "Basic YTpi");
            }
            request.body(Body::from(form)).unwrap()
        };
        for (form, basic) in [
            ("grant_type=client_credentials", true),
            ("grant_type=client_credentials&client_id=a", false),
        ] {
            let (status, body) = send(&app, ask(form, basic)).await;
            assert_eq!(status, StatusCode::OK);
            let users = Request::get("/users")
                .header(
                    "authorization",
                    format!("Bearer {}", body["access_token"].as_str().unwrap()),
                )
                .body(Body::empty())
                .unwrap();
            assert_eq!(send(&app, users).await.0, StatusCode::OK);
        }
        let (status, body) = send(&app, ask("grant_type=client_credentials", false)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["error"], "invalid_client");
        let (status, body) = send(&app, ask("grant_type=password", true)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "unsupported_grant_type");
    }

    #[tokio::test]
    async fn cleanup_resets_flaky_counters() {
        let app = create_app();
        send(&app, get_request("/flaky?key=a&fail=1")).await;
        send(
            &app,
            Request::post("/test/cleanup").body(Body::empty()).unwrap(),
        )
        .await;
        let (status, _) = send(&app, get_request("/flaky?key=a&fail=1")).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn graphql_echoes_the_request() {
        let app = create_app();
        let request = Request::post("/graphql")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"query":"query Q($id: ID!) { echo }","variables":{"id":"7"},"operationName":"Q"}"#,
            ))
            .unwrap();
        let (status, body) = send(&app, request).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["data"]["echo"],
            serde_json::json!({"query": "query Q($id: ID!) { echo }", "variables": {"id": "7"}, "operationName": "Q"})
        );
        let request = Request::post("/graphql")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"query":"{ echo }"}"#))
            .unwrap();
        let (_, body) = send(&app, request).await;
        assert_eq!(body["data"]["echo"]["variables"], serde_json::Value::Null);
        assert_eq!(
            body["data"]["echo"]["operationName"],
            serde_json::Value::Null
        );
    }
}
