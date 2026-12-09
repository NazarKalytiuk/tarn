//! `workspace/executeCommand` forms of refactors the server also offers
//! as code actions and `textDocument/rename`, for callers that want the
//! edit without a code-action round trip:
//!
//! - `tarn.captureField` `{ uri, position }` — capture the `assert.body`
//!   JSONPath under the cursor (the "Capture as capture variable…"
//!   code action).
//! - `tarn.scaffoldAssertFromResponse` `{ uri, position }` — add
//!   `assert.body` entries from the step's last recorded response (the
//!   "Scaffold assert.body from last response" code action).
//! - `tarn.renameCapture` `{ uri, position, newName }` — rename the
//!   capture or env key at the cursor across the workspace.
//!
//! Each returns `{ schema_version, data: { edit } }`, `edit` being the
//! `WorkspaceEdit` for the client to apply; nothing is changed on the
//! server. The document is the open buffer, or the file on disk when it
//! is not open. A position where the refactor does not apply is an
//! `InvalidParams` error saying so.

use lsp_server::{ErrorCode, ResponseError};
use lsp_types::{ExecuteCommandParams, Position, Uri};
use serde::Deserialize;
use serde_json::Value;

use crate::code_actions::{refactor_edit, Refactor};
use crate::envelope;
use crate::server::ServerState;

pub const CAPTURE_FIELD_COMMAND: &str = "tarn.captureField";
pub const SCAFFOLD_ASSERT_COMMAND: &str = "tarn.scaffoldAssertFromResponse";
pub const RENAME_CAPTURE_COMMAND: &str = "tarn.renameCapture";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RefactorArgs {
    uri: Uri,
    position: Position,
    #[serde(default)]
    new_name: Option<String>,
}

/// Run one of the refactor commands; `params.command` must be one of the
/// three ids above.
pub fn dispatch(
    state: &mut ServerState,
    params: ExecuteCommandParams,
) -> Result<Value, ResponseError> {
    let command = params.command.as_str();
    let args: RefactorArgs = match params.arguments.first() {
        Some(first) => serde_json::from_value(first.clone())
            .map_err(|e| invalid_params(format!("{command}: invalid argument shape: {e}")))?,
        None => {
            return Err(invalid_params(format!(
                "{command} requires one argument object"
            )))
        }
    };
    let source = document_text(state, &args.uri).map_err(|e| {
        invalid_params(format!("{command}: cannot read {}: {e}", args.uri.as_str()))
    })?;
    let at = format!(
        "{}:{}:{}",
        args.uri.as_str(),
        args.position.line + 1,
        args.position.character + 1
    );

    let edit = match command {
        CAPTURE_FIELD_COMMAND => refactor_edit(&args.uri, &source, args.position, Refactor::CaptureField)
            .ok_or_else(|| invalid_params(format!("{command}: no assert.body JSONPath to capture at {at}")))?,
        SCAFFOLD_ASSERT_COMMAND => {
            refactor_edit(&args.uri, &source, args.position, Refactor::ScaffoldAssert).ok_or_else(|| {
                invalid_params(format!(
                    "{command}: nothing to scaffold at {at} (the position must be inside a step's \
                     `request:`, and the step needs a recorded response with fields not yet asserted)"
                ))
            })?
        }
        RENAME_CAPTURE_COMMAND => {
            let new_name = args
                .new_name
                .ok_or_else(|| invalid_params(format!("{command} requires `newName`")))?;
            if crate::token::resolve_interpolation_token(&source, args.position).is_none() {
                return Err(invalid_params(format!(
                    "{command}: no `{{{{ capture.* }}}}` or `{{{{ env.* }}}}` reference at {at}"
                )));
            }
            // Renaming to the same name is an empty edit, not an error.
            crate::rename::rename_edit(state, &args.uri, source, args.position, new_name).map_err(
                |e| ResponseError {
                    message: format!("{command}: {}", e.message),
                    ..e
                },
            )?
        }
        other => return Err(invalid_params(format!("{other} is not a refactor command"))),
    };
    envelope::wrap(serde_json::json!({ "edit": edit })).map_err(|e| ResponseError {
        code: ErrorCode::InternalError as i32,
        message: format!("{command}: failed to serialise the edit: {e}"),
        data: None,
    })
}

/// The open buffer for `uri`, else the file on disk.
fn document_text(state: &ServerState, uri: &Uri) -> std::io::Result<String> {
    if let Some(text) = state.documents.get(uri) {
        return Ok(text.to_owned());
    }
    let path = crate::uri::to_file_path(uri)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a file URI"))?;
    std::fs::read_to_string(path)
}

fn invalid_params(message: String) -> ResponseError {
    ResponseError {
        code: ErrorCode::InvalidParams as i32,
        message,
        data: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CAPTURE_FIELD_DOC: &str = "name: fixture\nsteps:\n  - name: s1\n    request:\n      method: GET\n      url: http://example.com/items\n    assert:\n      body:\n        \"$.data[0].id\":\n          eq: 5\n";

    fn run(state: &mut ServerState, command: &str, args: Value) -> Result<Value, ResponseError> {
        dispatch(
            state,
            ExecuteCommandParams {
                command: command.to_owned(),
                arguments: vec![args],
                work_done_progress_params: Default::default(),
            },
        )
    }

    fn file(dir: &std::path::Path, name: &str, text: &str) -> Uri {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        crate::uri::from_file_path(path).unwrap()
    }

    fn edit_text(response: &Value, uri: &Uri) -> String {
        assert_eq!(response["schema_version"], json!(1), "{response}");
        let edit: lsp_types::WorkspaceEdit =
            serde_json::from_value(response["data"]["edit"].clone()).unwrap();
        edit.changes.unwrap()[uri]
            .iter()
            .map(|e| e.new_text.as_str())
            .collect::<Vec<_>>()
            .join("|")
    }

    #[test]
    fn capture_field_returns_the_edit_its_code_action_applies() {
        let tmp = tempfile::tempdir().unwrap();
        let uri = file(tmp.path(), "a.tarn.yaml", CAPTURE_FIELD_DOC);
        let position = Position::new(8, 12);
        let response = run(
            &mut ServerState::new(),
            CAPTURE_FIELD_COMMAND,
            json!({ "uri": uri, "position": position }),
        )
        .unwrap();
        let expected =
            refactor_edit(&uri, CAPTURE_FIELD_DOC, position, Refactor::CaptureField).unwrap();
        assert_eq!(
            response["data"]["edit"],
            serde_json::to_value(expected).unwrap()
        );
        let text = edit_text(&response, &uri);
        assert!(
            text.contains("capture:") && text.contains("jsonpath:"),
            "{text}"
        );
    }

    #[test]
    fn the_open_buffer_wins_over_the_file_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        // On disk the step has no assert.body; the open buffer does.
        let uri = file(
            tmp.path(),
            "a.tarn.yaml",
            "name: fixture\nsteps:\n  - name: s1\n    request: { method: GET, url: http://x }\n",
        );
        let mut state = ServerState::new();
        state
            .documents
            .open(uri.clone(), CAPTURE_FIELD_DOC.to_owned());
        let response = run(
            &mut state,
            CAPTURE_FIELD_COMMAND,
            json!({ "uri": uri, "position": { "line": 8, "character": 12 } }),
        );
        assert!(response.is_ok(), "{response:?}");
    }

    #[test]
    fn capture_field_where_it_does_not_apply_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let uri = file(tmp.path(), "a.tarn.yaml", CAPTURE_FIELD_DOC);
        let err = run(
            &mut ServerState::new(),
            CAPTURE_FIELD_COMMAND,
            json!({ "uri": uri, "position": { "line": 2, "character": 12 } }),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams as i32);
        assert_eq!(
            err.message,
            format!(
                "tarn.captureField: no assert.body JSONPath to capture at {}:3:13",
                uri.as_str()
            )
        );
    }

    #[test]
    fn scaffold_assert_adds_the_recorded_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let doc = "name: fixture\nsteps:\n  - name: get_user\n    request:\n      method: GET\n      url: http://example.com/users/1\n";
        let uri = file(tmp.path(), "s.tarn.yaml", doc);
        let sidecar = tmp.path().join("s.tarn.yaml.last-run").join("flat");
        std::fs::create_dir_all(&sidecar).unwrap();
        std::fs::write(
            sidecar.join("get_user.response.json"),
            r#"{"id": 1, "name": "Alice"}"#,
        )
        .unwrap();

        let response = run(
            &mut ServerState::new(),
            SCAFFOLD_ASSERT_COMMAND,
            json!({ "uri": uri, "position": { "line": 5, "character": 15 } }),
        )
        .unwrap();
        let text = edit_text(&response, &uri);
        assert!(text.contains("$.id") && text.contains("$.name"), "{text}");

        // Without a recorded response there is nothing to scaffold.
        std::fs::remove_dir_all(tmp.path().join("s.tarn.yaml.last-run")).unwrap();
        let err = run(
            &mut ServerState::new(),
            SCAFFOLD_ASSERT_COMMAND,
            json!({ "uri": uri, "position": { "line": 5, "character": 15 } }),
        )
        .unwrap_err();
        assert!(
            err.message
                .starts_with("tarn.scaffoldAssertFromResponse: nothing to scaffold at "),
            "{}",
            err.message
        );
    }

    #[test]
    fn rename_capture_renames_its_uses() {
        let tmp = tempfile::tempdir().unwrap();
        let doc = "name: fixture\nsteps:\n  - name: login\n    request: { method: POST, url: http://x/login }\n    capture:\n      token: \"$.token\"\n  - name: me\n    request:\n      method: GET\n      url: \"http://x/me?t={{ capture.token }}\"\n";
        let uri = file(tmp.path(), "r.tarn.yaml", doc);
        let use_line = 9;
        let use_char = doc.lines().nth(use_line).unwrap().find("token }}").unwrap() as u32;
        let response = run(
            &mut ServerState::new(),
            RENAME_CAPTURE_COMMAND,
            json!({ "uri": uri, "position": { "line": use_line, "character": use_char }, "newName": "auth" }),
        )
        .unwrap();
        let text = edit_text(&response, &uri);
        assert_eq!(text, "auth|auth", "the capture and its use: {text}");

        let err = run(
            &mut ServerState::new(),
            RENAME_CAPTURE_COMMAND,
            json!({ "uri": uri, "position": { "line": use_line, "character": use_char } }),
        )
        .unwrap_err();
        assert_eq!(err.message, "tarn.renameCapture requires `newName`");

        // Renaming to the same name changes nothing.
        let same = run(
            &mut ServerState::new(),
            RENAME_CAPTURE_COMMAND,
            json!({ "uri": uri, "position": { "line": use_line, "character": use_char }, "newName": "token" }),
        )
        .unwrap();
        assert_eq!(same["data"]["edit"], json!({}));

        let err = run(
            &mut ServerState::new(),
            RENAME_CAPTURE_COMMAND,
            json!({ "uri": uri, "position": { "line": 0, "character": 40 }, "newName": "auth" }),
        )
        .unwrap_err();
        assert_eq!(
            err.message,
            format!(
                "tarn.renameCapture: no `{{{{ capture.* }}}}` or `{{{{ env.* }}}}` reference at {}:1:41",
                uri.as_str()
            )
        );
        // A reference that is not renamable (a builtin).
        let builtin = "name: f\nsteps:\n  - name: s\n    request: { method: GET, url: \"http://x/{{ $uuid }}\" }\n";
        let uri2 = file(tmp.path(), "b.tarn.yaml", builtin);
        let col = builtin.lines().nth(3).unwrap().find("uuid").unwrap() as u32;
        let err = run(
            &mut ServerState::new(),
            RENAME_CAPTURE_COMMAND,
            json!({ "uri": uri2, "position": { "line": 3, "character": col }, "newName": "auth" }),
        )
        .unwrap_err();
        assert_eq!(
            err.message,
            "tarn.renameCapture: the token under the cursor is not a renamable capture or env key"
        );
    }

    #[test]
    fn malformed_arguments_are_invalid_params() {
        let mut state = ServerState::new();
        let err = dispatch(
            &mut state,
            ExecuteCommandParams {
                command: CAPTURE_FIELD_COMMAND.to_owned(),
                arguments: vec![],
                work_done_progress_params: Default::default(),
            },
        )
        .unwrap_err();
        assert_eq!(
            err.message,
            "tarn.captureField requires one argument object"
        );
        let err = run(
            &mut state,
            CAPTURE_FIELD_COMMAND,
            json!({ "uri": "file:///x.tarn.yaml" }),
        )
        .unwrap_err();
        assert!(
            err.message
                .starts_with("tarn.captureField: invalid argument shape: "),
            "{}",
            err.message
        );
        let err = run(
            &mut state,
            CAPTURE_FIELD_COMMAND,
            json!({ "uri": "file:///nope/x.tarn.yaml", "position": { "line": 0, "character": 0 } }),
        )
        .unwrap_err();
        assert!(
            err.message
                .starts_with("tarn.captureField: cannot read file:///nope/x.tarn.yaml: "),
            "{}",
            err.message
        );
    }
}
