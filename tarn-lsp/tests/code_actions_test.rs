//! End-to-end integration tests for L3 code actions (NAZ-303, NAZ-304).
//!
//! Drives the full `initialize → didOpen → codeAction → shutdown →
//! exit` loop over an in-memory `lsp_server::Connection`, the same
//! transport the other Phase L3 handler tests use. Unit tests under
//! `src/code_actions/*` exercise each pure renderer in isolation;
//! this file confirms the dispatcher, server wiring, and on-disk
//! integration (sidecar response file) behave as a client would see
//! them.

use std::thread;
use std::time::{Duration, Instant};

use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{
    DidOpenTextDocument, Exit, Initialized, Notification as _, PublishDiagnostics,
};
use lsp_types::request::{CodeActionRequest, Initialize, Request as _, Shutdown};
use lsp_types::{
    ClientCapabilities, CodeActionContext, CodeActionKind, CodeActionOrCommand, CodeActionParams,
    Diagnostic, DidOpenTextDocumentParams, InitializeParams, InitializedParams,
    PartialResultParams, Position, PublishDiagnosticsParams, Range, TextDocumentIdentifier,
    TextDocumentItem, Uri, WorkDoneProgressParams,
};

const FIXTURE_NO_ENV: &str = "name: fixture\nsteps:\n  - name: s1\n    request:\n      method: GET\n      url: http://example.com/items\n";

const FIXTURE_COLLISION: &str = "name: fixture\nenv:\n  new_env_key: already taken\nsteps:\n  - name: s1\n    request:\n      method: GET\n      url: http://example.com/items\n";

#[test]
fn code_action_extracts_env_var_with_workspace_edit_and_refactor_kind() {
    let (server_conn, client_conn) = Connection::memory();
    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });
    handshake(&client_conn);

    let uri = "file:///tmp/ca-extract.tarn.yaml".parse::<Uri>().unwrap();
    send_did_open(&client_conn, &uri, FIXTURE_NO_ENV);
    drain_publish_diagnostics_for(&client_conn, &uri);

    // Cursor inside `http://example.com/items` on line 6 (0-based: 5).
    let range = Range::new(Position::new(5, 15), Position::new(5, 15));
    let actions = request_code_action(&client_conn, &uri, range);
    assert_eq!(
        actions.len(),
        1,
        "expected exactly one extract-env action, got {actions:#?}"
    );

    let action = actions
        .into_iter()
        .next()
        .and_then(|ac| match ac {
            CodeActionOrCommand::CodeAction(a) => Some(a),
            CodeActionOrCommand::Command(_) => None,
        })
        .expect("response must carry a CodeAction, not a bare Command");

    assert_eq!(action.title, "Extract to env var…");
    assert_eq!(action.kind, Some(CodeActionKind::REFACTOR_EXTRACT));
    let edit = action.edit.expect("action must carry a workspace edit");
    let changes = edit.changes.expect("workspace edit must have changes");
    let edits = changes.get(&uri).expect("edits for the current uri");
    assert_eq!(
        edits.len(),
        2,
        "extract env var always emits literal + env block edits, got {edits:#?}"
    );
    let any_interpolation = edits
        .iter()
        .any(|e| e.new_text.contains("{{ env.new_env_key }}"));
    assert!(
        any_interpolation,
        "one edit must replace the literal with the interpolation, got {edits:#?}"
    );
    let any_env_block = edits
        .iter()
        .any(|e| e.new_text.contains("new_env_key: http://example.com/items"));
    assert!(
        any_env_block,
        "one edit must insert the env key into the env block, got {edits:#?}"
    );

    shutdown_and_join(client_conn, server_thread);
}

#[test]
fn code_action_on_non_eligible_node_returns_empty_array() {
    let (server_conn, client_conn) = Connection::memory();
    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });
    handshake(&client_conn);

    let uri = "file:///tmp/ca-no-op.tarn.yaml".parse::<Uri>().unwrap();
    send_did_open(&client_conn, &uri, FIXTURE_NO_ENV);
    drain_publish_diagnostics_for(&client_conn, &uri);

    // Cursor on the step `name: s1` value — extract should decline.
    let range = Range::new(Position::new(2, 12), Position::new(2, 12));
    let actions = request_code_action(&client_conn, &uri, range);
    assert!(
        actions.is_empty(),
        "cursor on step name must not yield an extract-env action, got {actions:#?}"
    );

    shutdown_and_join(client_conn, server_thread);
}

#[test]
fn code_action_collision_suffix_flows_through_server_round_trip() {
    let (server_conn, client_conn) = Connection::memory();
    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });
    handshake(&client_conn);

    let uri = "file:///tmp/ca-collide.tarn.yaml".parse::<Uri>().unwrap();
    send_did_open(&client_conn, &uri, FIXTURE_COLLISION);
    drain_publish_diagnostics_for(&client_conn, &uri);

    // Cursor inside the URL literal. The existing env block already
    // holds `new_env_key`, so the server must suffix the new key with
    // `_2` instead of colliding.
    let range = Range::new(Position::new(7, 15), Position::new(7, 15));
    let actions = request_code_action(&client_conn, &uri, range);
    assert_eq!(actions.len(), 1);
    let action = match actions.into_iter().next().unwrap() {
        CodeActionOrCommand::CodeAction(a) => a,
        CodeActionOrCommand::Command(_) => panic!("expected CodeAction, got Command"),
    };
    let edit = action.edit.expect("workspace edit");
    let changes = edit.changes.expect("changes");
    let edits = changes.get(&uri).expect("edits");
    let any_suffixed_interpolation = edits
        .iter()
        .any(|e| e.new_text.contains("{{ env.new_env_key_2 }}"));
    assert!(
        any_suffixed_interpolation,
        "collision must suffix the env key to new_env_key_2, got {edits:#?}"
    );

    shutdown_and_join(client_conn, server_thread);
}

// -- L3.3 (NAZ-304): capture-field + scaffold-assert ------------------

const FIXTURE_CAPTURE_FIELD: &str = "name: fixture\nsteps:\n  - name: s1\n    request:\n      method: GET\n      url: http://example.com/items\n    assert:\n      body:\n        \"$.data[0].id\":\n          eq: 5\n";

#[test]
fn code_action_capture_field_happy_path_returns_refactor_action() {
    let (server_conn, client_conn) = Connection::memory();
    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });
    handshake(&client_conn);

    let uri = "file:///tmp/ca-capture-field.tarn.yaml"
        .parse::<Uri>()
        .unwrap();
    send_did_open(&client_conn, &uri, FIXTURE_CAPTURE_FIELD);
    drain_publish_diagnostics_for(&client_conn, &uri);

    // Cursor on the JSONPath key `"$.data[0].id"` — line 9 (0-based 8).
    let range = Range::new(Position::new(8, 12), Position::new(8, 12));
    let actions = request_code_action(&client_conn, &uri, range);

    let capture = actions
        .iter()
        .find_map(|ac| match ac {
            CodeActionOrCommand::CodeAction(a) if a.title.contains("Capture") => Some(a.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected a capture-field action, got {actions:#?}"));
    assert_eq!(capture.kind, Some(CodeActionKind::REFACTOR));
    let edit = capture.edit.expect("workspace edit");
    let changes = edit.changes.expect("changes");
    let edits = changes.get(&uri).expect("edits for current uri");
    let text = &edits[0].new_text;
    assert!(
        text.contains("capture:") && text.contains("id:") && text.contains("jsonpath:"),
        "expected fresh capture block, got: {text}"
    );

    shutdown_and_join(client_conn, server_thread);
}

#[test]
fn code_action_capture_field_declines_outside_jsonpath_position() {
    let (server_conn, client_conn) = Connection::memory();
    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });
    handshake(&client_conn);

    let uri = "file:///tmp/ca-capture-noop.tarn.yaml"
        .parse::<Uri>()
        .unwrap();
    send_did_open(&client_conn, &uri, FIXTURE_CAPTURE_FIELD);
    drain_publish_diagnostics_for(&client_conn, &uri);

    // Cursor on the step's `name: s1` scalar — never triggers
    // capture-field, since a step name is not a JSONPath literal.
    let range = Range::new(Position::new(2, 12), Position::new(2, 12));
    let actions = request_code_action(&client_conn, &uri, range);
    let any_capture = actions.iter().any(|ac| match ac {
        CodeActionOrCommand::CodeAction(a) => a.title.contains("Capture"),
        _ => false,
    });
    assert!(
        !any_capture,
        "capture-field must not fire on step name, got {actions:#?}"
    );

    shutdown_and_join(client_conn, server_thread);
}

#[test]
fn code_action_scaffold_assert_reads_sidecar_and_emits_assert_body() {
    // The production server wires up `DiskResponseSource`, which
    // reads sidecar files per the NAZ-304 convention:
    //   <file>.last-run/<test-slug>/<step-slug>.response.json
    //
    // We stage a real tempdir with a `.tarn.yaml` and the matching
    // sidecar so the production code path exercises real disk I/O
    // instead of a mock reader.
    let tmp = tempfile::tempdir().expect("tempdir");
    let yaml_path = tmp.path().join("scaffold.tarn.yaml");
    let yaml = "name: fixture\nsteps:\n  - name: get_user\n    request:\n      method: GET\n      url: http://example.com/users/1\n";
    std::fs::write(&yaml_path, yaml).unwrap();

    // Step name `get_user` and sentinel test slug `<flat>` for a
    // top-level flat steps sequence.
    let sidecar_dir = tmp.path().join("scaffold.tarn.yaml.last-run").join("flat");
    std::fs::create_dir_all(&sidecar_dir).unwrap();
    let sidecar_file = sidecar_dir.join("get_user.response.json");
    std::fs::write(
        &sidecar_file,
        r#"{"id": 1, "name": "Alice", "tags": ["admin"]}"#,
    )
    .unwrap();

    let (server_conn, client_conn) = Connection::memory();
    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });
    handshake(&client_conn);

    let uri = tarn_lsp::uri::from_file_path(&yaml_path).expect("file url");
    send_did_open(&client_conn, &uri, yaml);
    drain_publish_diagnostics_for(&client_conn, &uri);

    // Cursor inside the `url:` value on line 6 (0-based 5).
    let range = Range::new(Position::new(5, 15), Position::new(5, 15));
    let actions = request_code_action(&client_conn, &uri, range);
    let scaffold = actions
        .iter()
        .find_map(|ac| match ac {
            CodeActionOrCommand::CodeAction(a) if a.title.contains("Scaffold assert.body") => {
                Some(a.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!("expected scaffold-assert action for sidecar-backed step, got {actions:#?}")
        });
    assert_eq!(scaffold.kind, Some(CodeActionKind::REFACTOR));
    let edit = scaffold.edit.expect("workspace edit");
    let changes = edit.changes.expect("changes");
    let edits = changes.get(&uri).expect("edits for current uri");
    let text = &edits[0].new_text;
    assert!(
        text.contains("assert:") && text.contains("body:"),
        "expected fresh assert.body block, got: {text}"
    );
    assert!(text.contains("\"$.id\":"));
    assert!(text.contains("\"$.name\":"));
    assert!(text.contains("\"$.tags\":"));

    shutdown_and_join(client_conn, server_thread);
}

#[test]
fn code_action_dispatcher_returns_both_extract_and_scaffold_for_request_url() {
    // Cursor inside a request URL is a position that satisfies
    // BOTH `extract_env` (URL is a string literal inside a request
    // field) and `scaffold_assert` (cursor is inside a `request:`
    // block and a sidecar exists). The dispatcher must return both.
    let tmp = tempfile::tempdir().expect("tempdir");
    let yaml_path = tmp.path().join("both.tarn.yaml");
    let yaml = "name: fixture\nsteps:\n  - name: get_user\n    request:\n      method: GET\n      url: http://example.com/items\n";
    std::fs::write(&yaml_path, yaml).unwrap();

    // Plant the sidecar so scaffold_assert has a response to work
    // with. Uses the `_flat` slug for the top-level flat-steps
    // container and the step's own name slug for the file name.
    let sidecar_dir = tmp.path().join("both.tarn.yaml.last-run").join("flat");
    std::fs::create_dir_all(&sidecar_dir).unwrap();
    let sidecar_file = sidecar_dir.join("get_user.response.json");
    std::fs::write(&sidecar_file, r#"{"id": 1}"#).unwrap();

    let (server_conn, client_conn) = Connection::memory();
    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });
    handshake(&client_conn);

    let uri = tarn_lsp::uri::from_file_path(&yaml_path).expect("file url");
    send_did_open(&client_conn, &uri, yaml);
    drain_publish_diagnostics_for(&client_conn, &uri);

    // Cursor inside the `url:` value on line 6 (0-based 5).
    let range = Range::new(Position::new(5, 15), Position::new(5, 15));
    let actions = request_code_action(&client_conn, &uri, range);
    let any_extract = actions.iter().any(|ac| match ac {
        CodeActionOrCommand::CodeAction(a) => a.title.contains("Extract to env var"),
        _ => false,
    });
    assert!(
        any_extract,
        "extract-env must be returned for a request URL literal, got {actions:#?}"
    );
    // scaffold-assert must also fire for this position — the
    // sidecar is planted and the cursor is inside the request
    // block.
    let any_scaffold = actions.iter().any(|ac| match ac {
        CodeActionOrCommand::CodeAction(a) => a.title.contains("Scaffold assert.body"),
        _ => false,
    });
    assert!(
        any_scaffold,
        "expected scaffold-assert to fire alongside extract-env, got {actions:#?}"
    );
    assert!(
        actions.len() >= 2,
        "expected at least two actions, got {actions:#?}"
    );

    shutdown_and_join(client_conn, server_thread);
}

// -- L3.4 (NAZ-305): Quick Fix via shared fix-plan library ------------

const FIXTURE_TYPO_STEP: &str = "name: fixture\nstep: []\n";
const FIXTURE_NESTED_TYPO: &str = "name: fixture\nsteps:\n  - name: s1\n    request:\n      method: GET\n      url: http://example.com\n      header:\n        x: y\n    assert:\n      status: 200\n";
const FIXTURE_NO_FIX: &str = "name: fixture\nsteps:\n  - name: \"\"\n    request:\n      method: GET\n      url: http://example.com\n    assert:\n      status: 200\n";

#[test]
fn code_action_quick_fix_happy_path_returns_quickfix_for_unknown_field() {
    // didOpen a file with `step:` instead of `steps:`, wait for the
    // server to publish the corresponding diagnostic, and then fire
    // `textDocument/codeAction` with the real diagnostic in context.
    // The dispatcher must return a `QUICKFIX` code action whose edit
    // replaces `step` with `steps` on line 2.
    let (server_conn, client_conn) = Connection::memory();
    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });
    handshake(&client_conn);

    let uri = "file:///tmp/ca-quickfix-happy.tarn.yaml"
        .parse::<Uri>()
        .unwrap();
    send_did_open(&client_conn, &uri, FIXTURE_TYPO_STEP);
    let diagnostics = collect_publish_diagnostics_for(&client_conn, &uri);
    assert!(
        !diagnostics.is_empty(),
        "expected the validator to publish at least one diagnostic"
    );

    // The LSP client forwards the list back as CodeActionContext.
    let range = Range::new(Position::new(1, 0), Position::new(1, 0));
    let actions = request_code_action_with_diagnostics(&client_conn, &uri, range, diagnostics);

    let quick_fix = actions
        .iter()
        .find_map(|ac| match ac {
            CodeActionOrCommand::CodeAction(a) if a.kind == Some(CodeActionKind::QUICKFIX) => {
                Some(a.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected a QUICKFIX code action, got {actions:#?}"));
    assert!(quick_fix.title.starts_with("Apply fix:"));
    assert_eq!(quick_fix.is_preferred, Some(true));
    assert_eq!(
        quick_fix.diagnostics.as_ref().map(|v| v.len()),
        Some(1),
        "quick-fix must pin to exactly one diagnostic"
    );
    let edit = quick_fix.edit.expect("workspace edit");
    let changes = edit.changes.expect("changes");
    let edits = changes.get(&uri).expect("edits on current uri");
    assert_eq!(edits.len(), 1);
    let e = &edits[0];
    assert_eq!(e.new_text, "steps");
    // `step` begins at 0-based (1, 0) and spans 4 characters.
    assert_eq!(e.range.start, Position::new(1, 0));
    assert_eq!(e.range.end, Position::new(1, 4));

    shutdown_and_join(client_conn, server_thread);
}

#[test]
fn code_action_quick_fix_returns_no_action_when_diagnostic_has_no_fix_plan() {
    // A diagnostic with no "Did you mean …" clause (here the empty
    // step name check) must not produce any Quick Fix, even though
    // the diagnostic itself is a tarn-sourced validation message.
    let (server_conn, client_conn) = Connection::memory();
    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });
    handshake(&client_conn);

    let uri = "file:///tmp/ca-quickfix-nofix.tarn.yaml"
        .parse::<Uri>()
        .unwrap();
    send_did_open(&client_conn, &uri, FIXTURE_NO_FIX);
    let diagnostics = collect_publish_diagnostics_for(&client_conn, &uri);
    assert!(
        !diagnostics.is_empty(),
        "expected at least one diagnostic for the malformed fixture"
    );

    let range = Range::new(Position::new(0, 0), Position::new(0, 0));
    let actions = request_code_action_with_diagnostics(&client_conn, &uri, range, diagnostics);

    let any_quick_fix = actions.iter().any(|ac| match ac {
        CodeActionOrCommand::CodeAction(a) => a.kind == Some(CodeActionKind::QUICKFIX),
        _ => false,
    });
    assert!(
        !any_quick_fix,
        "non-fixable diagnostic must not yield a QUICKFIX, got {actions:#?}"
    );

    shutdown_and_join(client_conn, server_thread);
}

#[test]
fn code_action_quick_fix_nested_context_path_points_at_correct_line() {
    // The typo'd key (`header`) lives inside `steps[0].request`, so
    // the context-path-aware walker must resolve the nested location
    // and emit an edit at line 7 (1-based) rather than line 2.
    let (server_conn, client_conn) = Connection::memory();
    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });
    handshake(&client_conn);

    let uri = "file:///tmp/ca-quickfix-nested.tarn.yaml"
        .parse::<Uri>()
        .unwrap();
    send_did_open(&client_conn, &uri, FIXTURE_NESTED_TYPO);
    let diagnostics = collect_publish_diagnostics_for(&client_conn, &uri);
    assert!(
        !diagnostics.is_empty(),
        "expected a diagnostic for the nested typo fixture"
    );

    let range = Range::new(Position::new(6, 0), Position::new(6, 0));
    let actions = request_code_action_with_diagnostics(&client_conn, &uri, range, diagnostics);

    let quick_fix = actions
        .iter()
        .find_map(|ac| match ac {
            CodeActionOrCommand::CodeAction(a) if a.kind == Some(CodeActionKind::QUICKFIX) => {
                Some(a.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected a QUICKFIX for the nested typo, got {actions:#?}"));
    assert!(quick_fix.title.contains("'header' to 'headers'"));
    let edit = quick_fix.edit.expect("workspace edit");
    let edits = edit.changes.expect("changes").remove(&uri).unwrap();
    assert_eq!(edits.len(), 1);
    let e = &edits[0];
    // `header` sits on 0-based line 6, column 6 (six spaces of
    // indent + zero-based conversion from 1-based column 7).
    assert_eq!(e.range.start, Position::new(6, 6));
    assert_eq!(e.range.end, Position::new(6, 12));
    assert_eq!(e.new_text, "headers");

    shutdown_and_join(client_conn, server_thread);
}

// ---------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------

fn request_code_action(
    client_conn: &Connection,
    uri: &Uri,
    range: Range,
) -> Vec<CodeActionOrCommand> {
    let req_id: RequestId = 9303.into();
    let params = CodeActionParams {
        text_document: TextDocumentIdentifier { uri: uri.clone() },
        range,
        context: CodeActionContext {
            diagnostics: Vec::new(),
            only: None,
            trigger_kind: None,
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
    };
    client_conn
        .sender
        .send(Message::Request(Request {
            id: req_id.clone(),
            method: CodeActionRequest::METHOD.to_owned(),
            params: serde_json::to_value(params).unwrap(),
        }))
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for codeAction response");
        }
        match client_conn.receiver.recv_timeout(remaining) {
            Ok(Message::Response(Response {
                id,
                response_result,
            })) if id == req_id => {
                let value = response_result
                    .unwrap_or_else(|error| panic!("codeAction returned error: {error:?}"));
                // Tolerate `null` for empty responses.
                if value.is_null() {
                    return Vec::new();
                }
                return serde_json::from_value::<Vec<CodeActionOrCommand>>(value)
                    .expect("codeAction response shape");
            }
            Ok(_) => {}
            Err(e) => panic!("recv failed while waiting for codeAction response: {e}"),
        }
    }
}

fn drain_publish_diagnostics_for(client_conn: &Connection, expected: &Uri) {
    let _ = collect_publish_diagnostics_for(client_conn, expected);
}

fn collect_publish_diagnostics_for(client_conn: &Connection, expected: &Uri) -> Vec<Diagnostic> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!(
                "timed out waiting for publishDiagnostics for {}",
                expected.as_str()
            );
        }
        match client_conn.receiver.recv_timeout(remaining) {
            Ok(Message::Notification(note)) if note.method == PublishDiagnostics::METHOD => {
                let params: PublishDiagnosticsParams =
                    serde_json::from_value(note.params).expect("publishDiagnostics shape");
                if &params.uri == expected {
                    return params.diagnostics;
                }
            }
            Ok(_) => {}
            Err(e) => panic!("recv failed while draining diagnostics: {e}"),
        }
    }
}

fn request_code_action_with_diagnostics(
    client_conn: &Connection,
    uri: &Uri,
    range: Range,
    diagnostics: Vec<Diagnostic>,
) -> Vec<CodeActionOrCommand> {
    let req_id: RequestId = 9304.into();
    let params = CodeActionParams {
        text_document: TextDocumentIdentifier { uri: uri.clone() },
        range,
        context: CodeActionContext {
            diagnostics,
            only: None,
            trigger_kind: None,
        },
        work_done_progress_params: WorkDoneProgressParams::default(),
        partial_result_params: PartialResultParams::default(),
    };
    client_conn
        .sender
        .send(Message::Request(Request {
            id: req_id.clone(),
            method: CodeActionRequest::METHOD.to_owned(),
            params: serde_json::to_value(params).unwrap(),
        }))
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for codeAction response");
        }
        match client_conn.receiver.recv_timeout(remaining) {
            Ok(Message::Response(Response {
                id,
                response_result,
            })) if id == req_id => {
                let value = response_result
                    .unwrap_or_else(|error| panic!("codeAction returned error: {error:?}"));
                if value.is_null() {
                    return Vec::new();
                }
                return serde_json::from_value::<Vec<CodeActionOrCommand>>(value)
                    .expect("codeAction response shape");
            }
            Ok(_) => {}
            Err(e) => panic!("recv failed while waiting for codeAction response: {e}"),
        }
    }
}

fn handshake(client_conn: &Connection) {
    let init_id: RequestId = 1.into();
    client_conn
        .sender
        .send(Message::Request(Request {
            id: init_id.clone(),
            method: Initialize::METHOD.to_owned(),
            params: serde_json::to_value(InitializeParams {
                capabilities: ClientCapabilities::default(),
                ..Default::default()
            })
            .unwrap(),
        }))
        .unwrap();

    loop {
        let msg = client_conn
            .receiver
            .recv()
            .expect("connection closed before initialize response");
        if let Message::Response(resp) = msg {
            if resp.id == init_id {
                assert!(
                    resp.response_result.is_ok(),
                    "initialize failed: {:?}",
                    resp.response_result
                );
                break;
            }
        }
    }

    client_conn
        .sender
        .send(Message::Notification(Notification {
            method: Initialized::METHOD.to_owned(),
            params: serde_json::to_value(InitializedParams {}).unwrap(),
        }))
        .unwrap();
}

fn send_did_open(client_conn: &Connection, uri: &Uri, text: &str) {
    let open_params = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri.clone(),
            language_id: "tarn".to_owned(),
            version: 1,
            text: text.to_owned(),
        },
    };
    client_conn
        .sender
        .send(Message::Notification(Notification {
            method: DidOpenTextDocument::METHOD.to_owned(),
            params: serde_json::to_value(open_params).unwrap(),
        }))
        .unwrap();
}

fn shutdown_and_join(client_conn: Connection, server_thread: thread::JoinHandle<()>) {
    let shutdown_id: RequestId = 9999.into();
    client_conn
        .sender
        .send(Message::Request(Request {
            id: shutdown_id.clone(),
            method: Shutdown::METHOD.to_owned(),
            params: serde_json::Value::Null,
        }))
        .unwrap();

    loop {
        match client_conn.receiver.recv() {
            Ok(Message::Response(resp)) if resp.id == shutdown_id => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }

    client_conn
        .sender
        .send(Message::Notification(Notification {
            method: Exit::METHOD.to_owned(),
            params: serde_json::Value::Null,
        }))
        .unwrap();
    drop(client_conn);
    server_thread.join().expect("server thread panicked");
}
