//! The MCP message loop's logic: one line of stdin in, at most one line
//! of stdout out. `main.rs` only moves lines; everything a client can
//! observe is decided here, so it is tested here.

use serde_json::{json, Value};

use crate::protocol::{self, JsonRpcRequest, JsonRpcResponse};
use crate::tools;

/// MCP protocol revisions this server speaks, newest first. A client
/// asking for one of these gets it; any other request gets the newest,
/// and the client decides whether it can continue (MCP lifecycle,
/// "Version Negotiation").
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i32 = -32700;
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;

/// Handle one line of input: a JSON-RPC message, or a batch of them (an
/// array, which the 2025-03-26 revision requires servers to accept).
/// Returns the line to write back, if any: notifications get no reply,
/// so neither does a batch of only notifications.
pub fn handle_line(line: &str) -> Option<String> {
    let message: Value = match serde_json::from_str(line) {
        Ok(message) => message,
        Err(e) => {
            return Some(to_line(&JsonRpcResponse::error(
                None,
                PARSE_ERROR,
                format!("Parse error: {e}"),
            )))
        }
    };
    match message {
        Value::Array(batch) if batch.is_empty() => Some(to_line(&JsonRpcResponse::error(
            None,
            INVALID_REQUEST,
            "Invalid Request: empty batch",
        ))),
        Value::Array(batch) => {
            let replies: Vec<JsonRpcResponse> =
                batch.into_iter().filter_map(handle_message).collect();
            (!replies.is_empty())
                .then(|| serde_json::to_string(&replies).expect("responses serialize"))
        }
        message => handle_message(message).map(|reply| to_line(&reply)),
    }
}

fn to_line(response: &JsonRpcResponse) -> String {
    serde_json::to_string(response).expect("a response serializes")
}

/// Handle one JSON-RPC message; `None` for a notification.
fn handle_message(message: Value) -> Option<JsonRpcResponse> {
    let id = message.get("id").cloned();
    let request: JsonRpcRequest = match serde_json::from_value(message) {
        Ok(request) => request,
        Err(e) => {
            return Some(JsonRpcResponse::error(
                id,
                INVALID_REQUEST,
                format!("Invalid Request: {e}"),
            ))
        }
    };
    if request.jsonrpc != "2.0" {
        return Some(JsonRpcResponse::error(
            request.id,
            INVALID_REQUEST,
            format!(
                "Invalid Request: jsonrpc must be \"2.0\", got {:?}",
                request.jsonrpc
            ),
        ));
    }
    let response = dispatch(&request);
    request.id.is_some().then_some(response)
}

fn dispatch(req: &JsonRpcRequest) -> JsonRpcResponse {
    match req.method.as_str() {
        "initialize" => {
            protocol::capture_workspace_root(&req.params);
            JsonRpcResponse::success(req.id.clone(), initialize_result(&req.params))
        }
        "ping" => JsonRpcResponse::success(req.id.clone(), json!({})),
        "tools/list" => JsonRpcResponse::success(req.id.clone(), protocol::tools_list()),
        "tools/call" => handle_tool_call(req),
        method if method.starts_with("notifications/") => {
            // Notifications (`initialized`, `cancelled`, ...) need no
            // action from a server that answers each request before
            // reading the next, and get no reply.
            JsonRpcResponse::success(req.id.clone(), Value::Null)
        }
        method => JsonRpcResponse::error(
            req.id.clone(),
            METHOD_NOT_FOUND,
            format!("Method not found: {method}"),
        ),
    }
}

/// The `initialize` result: the server info, speaking the protocol
/// revision the client asked for when it is one this server supports.
fn initialize_result(params: &Value) -> Value {
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    let version = SUPPORTED_PROTOCOL_VERSIONS
        .iter()
        .copied()
        .find(|supported| Some(*supported) == requested)
        .unwrap_or(SUPPORTED_PROTOCOL_VERSIONS[0]);
    let mut info = protocol::server_info();
    info["protocolVersion"] = json!(version);
    info
}

fn handle_tool_call(req: &JsonRpcRequest) -> JsonRpcResponse {
    let Some(tool_name) = req.params.get("name").and_then(Value::as_str) else {
        return JsonRpcResponse::error(
            req.id.clone(),
            protocol::INVALID_PARAMS,
            "tools/call needs `name`, the tool to call",
        );
    };
    let arguments = req
        .params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let content = match tools::call(tool_name, &arguments) {
        Ok(value) => json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string_pretty(&value).expect("a tool result serializes")
            }]
        }),
        Err(err) => {
            // Surface the structured error in two compatible ways:
            //   - `isError: true` content block (MCP `tools/call` convention)
            //   - the same `{code, message, data}` object embedded in the
            //     `text` so agents that parse the block can read it.
            let payload = err.to_tool_call_json();
            json!({
                "content": [{
                    "type": "text",
                    "text": serde_json::to_string_pretty(&payload).expect("an error serializes")
                }],
                "isError": true,
                "error": payload
            })
        }
    };
    JsonRpcResponse::success(req.id.clone(), content)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(line: &str) -> Value {
        serde_json::from_str(&handle_line(line).expect("a reply")).unwrap()
    }

    #[test]
    fn initialize_speaks_the_revision_the_client_asks_for_when_supported() {
        for version in SUPPORTED_PROTOCOL_VERSIONS {
            let out = reply(
                &json!({
                    "jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": { "protocolVersion": version, "capabilities": {} }
                })
                .to_string(),
            );
            assert_eq!(out["id"], json!(1));
            assert_eq!(out["result"]["protocolVersion"], json!(version));
            assert_eq!(out["result"]["serverInfo"]["name"], json!("tarn-mcp"));
            assert_eq!(out["result"]["capabilities"], json!({ "tools": {} }));
        }
        for params in [json!({ "protocolVersion": "1999-01-01" }), json!({})] {
            let out = reply(
                &json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": params })
                    .to_string(),
            );
            assert_eq!(out["result"]["protocolVersion"], json!("2025-06-18"));
        }
    }

    #[test]
    fn ping_answers_with_an_empty_result() {
        assert_eq!(
            reply(r#"{"jsonrpc":"2.0","id":"p","method":"ping"}"#),
            json!({ "jsonrpc": "2.0", "id": "p", "result": {} })
        );
    }

    #[test]
    fn notifications_get_no_reply() {
        for method in [
            "notifications/initialized",
            "notifications/cancelled",
            "ping",
            "tools/list",
        ] {
            let line = json!({ "jsonrpc": "2.0", "method": method }).to_string();
            assert_eq!(handle_line(&line), None, "{method}");
        }
    }

    #[test]
    fn unknown_methods_are_method_not_found() {
        let out = reply(r#"{"jsonrpc":"2.0","id":3,"method":"resources/list"}"#);
        assert_eq!(out["error"]["code"], json!(METHOD_NOT_FOUND));
        assert_eq!(
            out["error"]["message"],
            json!("Method not found: resources/list")
        );
        assert_eq!(out["id"], json!(3));
    }

    #[test]
    fn malformed_input_is_a_parse_error_and_a_malformed_request_invalid() {
        let out = reply("{not json");
        assert_eq!(out["error"]["code"], json!(PARSE_ERROR));
        assert!(out.get("id").is_none());

        let out = reply(r#"{"jsonrpc":"2.0","id":4}"#);
        assert_eq!(out["error"]["code"], json!(INVALID_REQUEST));
        assert_eq!(out["id"], json!(4), "the id is kept when it can be read");

        let out = reply(r#"{"jsonrpc":"1.0","id":5,"method":"ping"}"#);
        assert_eq!(out["error"]["code"], json!(INVALID_REQUEST));
        assert_eq!(
            out["error"]["message"],
            json!("Invalid Request: jsonrpc must be \"2.0\", got \"1.0\"")
        );

        let out = reply("[]");
        assert_eq!(out["error"]["code"], json!(INVALID_REQUEST));
    }

    #[test]
    fn a_batch_gets_one_reply_per_request_and_none_for_notifications() {
        let out = reply(
            r#"[{"jsonrpc":"2.0","id":1,"method":"ping"},
                {"jsonrpc":"2.0","method":"notifications/initialized"},
                {"jsonrpc":"2.0","id":2,"method":"nope"}]"#,
        );
        let replies = out.as_array().unwrap();
        assert_eq!(replies.len(), 2);
        assert_eq!(
            replies[0],
            json!({ "jsonrpc": "2.0", "id": 1, "result": {} })
        );
        assert_eq!(replies[1]["error"]["code"], json!(METHOD_NOT_FOUND));
        assert_eq!(
            handle_line(r#"[{"jsonrpc":"2.0","method":"notifications/initialized"}]"#),
            None
        );
    }

    #[test]
    fn tools_list_and_tools_call_go_through_the_tools() {
        let out = reply(r#"{"jsonrpc":"2.0","id":6,"method":"tools/list"}"#);
        assert_eq!(out["result"], protocol::tools_list());

        // A tool error is a successful response carrying `isError`.
        let out = reply(
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"tarn_run","arguments":{"pth":"x"}}}"#,
        );
        assert_eq!(out["result"]["isError"], json!(true));
        assert_eq!(
            out["result"]["error"]["code"],
            json!(tools::ERR_INVALID_PARAM)
        );
        let text: Value =
            serde_json::from_str(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text, out["result"]["error"]);

        let out = reply(
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"tarn_nope"}}"#,
        );
        assert_eq!(
            out["result"]["error"]["code"],
            json!(tools::ERR_UNKNOWN_TOOL)
        );

        let out = reply(r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{}}"#);
        assert_eq!(out["error"]["code"], json!(protocol::INVALID_PARAMS));
        assert_eq!(
            out["error"]["message"],
            json!("tools/call needs `name`, the tool to call")
        );
    }

    #[test]
    fn a_successful_tool_call_returns_its_result_as_text() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("tarn.config.yaml"), "test_dir: .\n").unwrap();
        std::fs::write(
            tmp.path().join("a.tarn.yaml"),
            "name: a\nsteps:\n  - name: s\n    request: { method: GET, url: http://x }\n",
        )
        .unwrap();
        let line = json!({
            "jsonrpc": "2.0", "id": 10, "method": "tools/call",
            "params": { "name": "tarn_validate", "arguments": { "cwd": tmp.path() } }
        })
        .to_string();
        let out = reply(&line);
        assert!(out["result"].get("isError").is_none(), "{out}");
        let text: Value =
            serde_json::from_str(out["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text["valid"], json!(true));
    }
}
