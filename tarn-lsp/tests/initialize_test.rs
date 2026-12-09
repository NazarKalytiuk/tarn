//! Integration tests for the `tarn-lsp` LSP lifecycle.
//!
//! These tests drive the server over an in-memory `lsp_server::Connection`.
//! rust-analyzer uses the same pattern — it's deterministic, does not touch
//! the filesystem, and avoids spawning a subprocess.

use std::thread;

use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument, Exit,
    Initialized, Notification as _,
};
use lsp_types::request::{Initialize, Request as _, Shutdown};
use lsp_types::{
    ClientCapabilities, DidChangeTextDocumentParams, DidCloseTextDocumentParams,
    DidOpenTextDocumentParams, DidSaveTextDocumentParams, InitializeParams, InitializedParams,
    ServerCapabilities, TextDocumentContentChangeEvent, TextDocumentIdentifier, TextDocumentItem,
    TextDocumentSyncCapability, TextDocumentSyncKind, Uri, VersionedTextDocumentIdentifier,
};

/// Sanity check: `server_capabilities()` is the single source of truth
/// for what the current phase advertises. Phase L1 is now complete and
/// Phase L2 has started shipping — every feature capability L1.1
/// through L1.5 must be present, plus any L2 ticket that has landed.
#[test]
fn server_capabilities_advertises_every_phase_l1_feature() {
    let caps = tarn_lsp::server_capabilities();

    assert_eq!(
        caps.text_document_sync,
        Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        "phase L1.1 must advertise Full text document sync"
    );

    // L1.3 (NAZ-292): hover is on.
    assert_eq!(
        caps.hover_provider,
        Some(lsp_types::HoverProviderCapability::Simple(true)),
        "L1.3 must advertise hover provider as Simple(true)"
    );

    // L1.4 (NAZ-293): completion is on with trigger characters `.` and `$`.
    let completion = caps
        .completion_provider
        .as_ref()
        .expect("L1.4 must advertise completion provider");
    assert_eq!(
        completion.trigger_characters.as_deref(),
        Some(&[".".to_owned(), "$".to_owned()][..]),
        "L1.4 must advertise `.` and `$` as completion trigger characters"
    );
    assert_eq!(
        completion.resolve_provider,
        Some(false),
        "L1.4 does not implement completionItem/resolve"
    );

    // L1.5 (NAZ-294): documentSymbol is on. We accept either variant of
    // `OneOf<bool, DocumentSymbolOptions>` since both advertise the same
    // server-side capability in Phase L1.
    assert_eq!(
        caps.document_symbol_provider,
        Some(lsp_types::OneOf::Left(true)),
        "L1.5 must advertise document_symbol_provider as OneOf::Left(true)"
    );

    // L2.1 (NAZ-297): go-to-definition is on.
    assert_eq!(
        caps.definition_provider,
        Some(lsp_types::OneOf::Left(true)),
        "L2.1 must advertise definition_provider as OneOf::Left(true)"
    );

    // L2.2 (NAZ-298): references is on.
    assert_eq!(
        caps.references_provider,
        Some(lsp_types::OneOf::Left(true)),
        "L2.2 must advertise references_provider as OneOf::Left(true)"
    );

    // L2.3 (NAZ-299): rename is on with prepare-rename support so the
    // client can highlight the renamable identifier under the cursor.
    match &caps.rename_provider {
        Some(lsp_types::OneOf::Right(opts)) => {
            assert_eq!(
                opts.prepare_provider,
                Some(true),
                "L2.3 must advertise prepare_provider = Some(true)"
            );
        }
        other => panic!("L2.3 must advertise rename_provider with options, got {other:?}"),
    }

    // L3.2 (NAZ-303): code actions is on, with the stable kind list
    // (`refactor.extract`, `refactor`, `quickfix`) and
    // `resolve_provider: Some(false)`.
    match &caps.code_action_provider {
        Some(lsp_types::CodeActionProviderCapability::Options(opts)) => {
            assert_eq!(
                opts.resolve_provider,
                Some(false),
                "L3.2 must advertise resolve_provider = Some(false)"
            );
            let kinds = opts
                .code_action_kinds
                .as_ref()
                .expect("L3.2 must advertise explicit code_action_kinds");
            assert!(kinds.contains(&lsp_types::CodeActionKind::REFACTOR_EXTRACT));
            assert!(kinds.contains(&lsp_types::CodeActionKind::REFACTOR));
            assert!(kinds.contains(&lsp_types::CodeActionKind::QUICKFIX));
        }
        other => panic!("L3.2 must advertise code_action_provider with options, got {other:?}"),
    }

    // L3.6 (NAZ-307) advertises `workspace/executeCommand` with a
    // single stable command id `tarn.evaluateJsonpath`. Shipping
    // L3.6 completes Phase L3 — tarn-lsp editing surface is done.
    let exec = caps
        .execute_command_provider
        .as_ref()
        .expect("L3.6 must advertise execute_command_provider");
    assert!(
        exec.commands.iter().any(|c| c == "tarn.evaluateJsonpath"),
        "L3.6 must register the tarn.evaluateJsonpath command, got {:?}",
        exec.commands
    );
}

/// End-to-end handshake test over an in-memory transport.
///
/// This drives the full LSP lifecycle the ticket requires:
///   initialize → initialized → didOpen → didChange → didSave → didClose
///   → shutdown → exit
#[test]
fn full_lifecycle_over_memory_transport() {
    let (server_conn, client_conn) = Connection::memory();

    // Spawn the server loop on a worker thread so this test can act as the
    // client on the main thread. `run_with_connection` runs until the
    // receiver end of the connection is closed (which happens when the
    // client drops its sender on `exit`).
    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });

    // ---- initialize ----
    let initialize_params = InitializeParams {
        capabilities: ClientCapabilities::default(),
        ..Default::default()
    };

    let init_id: RequestId = 1.into();
    client_conn
        .sender
        .send(Message::Request(Request {
            id: init_id.clone(),
            method: Initialize::METHOD.to_owned(),
            params: serde_json::to_value(initialize_params).unwrap(),
        }))
        .unwrap();

    let init_resp = recv_response(&client_conn, &init_id);
    let result = init_resp
        .response_result
        .unwrap_or_else(|error| panic!("initialize returned error: {error:?}"));

    // serverInfo must report name + version for client log panes.
    let server_info = result
        .get("serverInfo")
        .expect("initialize result must include serverInfo");
    assert_eq!(server_info["name"], "tarn-lsp");
    assert_eq!(server_info["version"], env!("CARGO_PKG_VERSION"));

    // Capabilities must round-trip cleanly and declare Full text sync
    // plus the L1.3 hover provider.
    let caps_json = result
        .get("capabilities")
        .expect("initialize result must include capabilities");
    let caps: ServerCapabilities =
        serde_json::from_value(caps_json.clone()).expect("server capabilities must deserialize");
    assert_eq!(
        caps.text_document_sync,
        Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
    );
    assert_eq!(
        caps.hover_provider,
        Some(lsp_types::HoverProviderCapability::Simple(true))
    );
    // L1.4 wires completion with trigger characters `.` and `$`.
    let completion = caps
        .completion_provider
        .as_ref()
        .expect("L1.4 must advertise completion provider");
    assert_eq!(
        completion.trigger_characters.as_deref(),
        Some(&[".".to_owned(), "$".to_owned()][..])
    );

    // ---- initialized ----
    client_conn
        .sender
        .send(Message::Notification(Notification {
            method: Initialized::METHOD.to_owned(),
            params: serde_json::to_value(InitializedParams {}).unwrap(),
        }))
        .unwrap();

    // ---- didOpen ----
    let uri = "file:///tmp/smoke.tarn.yaml".parse::<Uri>().unwrap();
    let open_params = DidOpenTextDocumentParams {
        text_document: TextDocumentItem {
            uri: uri.clone(),
            language_id: "tarn".to_owned(),
            version: 1,
            text: "name: smoke\nsteps: []\n".to_owned(),
        },
    };
    client_conn
        .sender
        .send(Message::Notification(Notification {
            method: DidOpenTextDocument::METHOD.to_owned(),
            params: serde_json::to_value(open_params).unwrap(),
        }))
        .unwrap();

    // ---- didChange (full sync) ----
    let change_params = DidChangeTextDocumentParams {
        text_document: VersionedTextDocumentIdentifier {
            uri: uri.clone(),
            version: 2,
        },
        content_changes: vec![TextDocumentContentChangeEvent {
            range: None,
            range_length: None,
            text: "name: smoke\nsteps:\n  - name: ping\n".to_owned(),
        }],
    };
    client_conn
        .sender
        .send(Message::Notification(Notification {
            method: DidChangeTextDocument::METHOD.to_owned(),
            params: serde_json::to_value(change_params).unwrap(),
        }))
        .unwrap();

    // ---- didSave (no-op in L1.1 but must be accepted) ----
    let save_params = DidSaveTextDocumentParams {
        text_document: TextDocumentIdentifier { uri: uri.clone() },
        text: None,
    };
    client_conn
        .sender
        .send(Message::Notification(Notification {
            method: DidSaveTextDocument::METHOD.to_owned(),
            params: serde_json::to_value(save_params).unwrap(),
        }))
        .unwrap();

    // ---- didClose ----
    let close_params = DidCloseTextDocumentParams {
        text_document: TextDocumentIdentifier { uri: uri.clone() },
    };
    client_conn
        .sender
        .send(Message::Notification(Notification {
            method: DidCloseTextDocument::METHOD.to_owned(),
            params: serde_json::to_value(close_params).unwrap(),
        }))
        .unwrap();

    // ---- shutdown ----
    let shutdown_id: RequestId = 2.into();
    client_conn
        .sender
        .send(Message::Request(Request {
            id: shutdown_id.clone(),
            method: Shutdown::METHOD.to_owned(),
            params: serde_json::Value::Null,
        }))
        .unwrap();

    let shutdown_resp = recv_response(&client_conn, &shutdown_id);
    assert!(
        shutdown_resp.response_result.is_ok(),
        "shutdown returned error: {:?}",
        shutdown_resp.response_result
    );

    // ---- exit ----
    client_conn
        .sender
        .send(Message::Notification(Notification {
            method: Exit::METHOD.to_owned(),
            params: serde_json::Value::Null,
        }))
        .unwrap();

    // Drop the client's sender so the server's receiver loop terminates
    // cleanly. `Connection::memory()` wires the two halves together, so the
    // server only sees EOF once every client-side sender is dropped.
    drop(client_conn);

    server_thread.join().expect("server thread panicked");
}

/// Unknown request types should come back as `MethodNotFound` rather than
/// crashing the server. This guards against later tickets breaking the
/// method-not-found fallthrough.
#[test]
fn unknown_request_returns_method_not_found() {
    let (server_conn, client_conn) = Connection::memory();

    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });

    // Drive initialize first so the server leaves the handshake phase.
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
    let _ = recv_response(&client_conn, &init_id);

    client_conn
        .sender
        .send(Message::Notification(Notification {
            method: Initialized::METHOD.to_owned(),
            params: serde_json::to_value(InitializedParams {}).unwrap(),
        }))
        .unwrap();

    // Send a bogus request that no L1 ticket will ever implement. We can
    // no longer use `textDocument/hover` here because NAZ-292 (L1.3)
    // handles it; pick an obviously-unsupported method instead.
    let bogus_id: RequestId = 42.into();
    client_conn
        .sender
        .send(Message::Request(Request {
            id: bogus_id.clone(),
            method: "workspace/definitelyNotARealMethod".to_owned(),
            params: serde_json::Value::Null,
        }))
        .unwrap();

    let resp = recv_response(&client_conn, &bogus_id);
    let err = resp
        .response_result
        .expect_err("unsupported request must return an error");
    assert_eq!(err.code, lsp_server::ErrorCode::MethodNotFound as i32);

    // Shutdown + exit so the server thread exits cleanly.
    let shutdown_id: RequestId = 99.into();
    client_conn
        .sender
        .send(Message::Request(Request {
            id: shutdown_id.clone(),
            method: Shutdown::METHOD.to_owned(),
            params: serde_json::Value::Null,
        }))
        .unwrap();
    let _ = recv_response(&client_conn, &shutdown_id);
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

/// Block until a response with the expected id arrives on `conn`. Any other
/// messages received in the meantime (notifications, out-of-band responses)
/// are ignored, which mirrors how a real LSP client would dispatch.
fn recv_response(conn: &Connection, expected: &RequestId) -> Response {
    loop {
        let msg = conn
            .receiver
            .recv()
            .expect("connection closed before response arrived");
        if let Message::Response(resp) = msg {
            if &resp.id == expected {
                return resp;
            }
        }
    }
}

/// A client that implements some commands itself names them in
/// `initializationOptions.clientCommands`; the server leaves them out of
/// `executeCommandProvider.commands` (vscode-languageclient registers
/// every advertised command and fails on one the extension already
/// has) but still executes them.
#[test]
fn commands_the_client_implements_are_not_advertised_but_still_run() {
    let (server_conn, client_conn) = Connection::memory();
    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });

    let initialize_params = InitializeParams {
        capabilities: ClientCapabilities::default(),
        initialization_options: Some(serde_json::json!({
            "clientCommands": ["tarn.runFile", "tarn.debugTest", "tarn.notAServerCommand"]
        })),
        ..Default::default()
    };
    let init_id: RequestId = 1.into();
    client_conn
        .sender
        .send(Message::Request(Request {
            id: init_id.clone(),
            method: Initialize::METHOD.to_owned(),
            params: serde_json::to_value(initialize_params).unwrap(),
        }))
        .unwrap();
    let result = recv_response(&client_conn, &init_id)
        .response_result
        .expect("initialize must return a result");
    let caps: ServerCapabilities = serde_json::from_value(result["capabilities"].clone()).unwrap();
    let advertised = caps.execute_command_provider.unwrap().commands;
    let mut expected: Vec<String> = tarn_lsp::server_capabilities()
        .execute_command_provider
        .unwrap()
        .commands
        .into_iter()
        .filter(|c| c != "tarn.runFile" && c != "tarn.debugTest")
        .collect();
    expected.sort();
    let mut advertised_sorted = advertised.clone();
    advertised_sorted.sort();
    assert_eq!(advertised_sorted, expected);
    assert!(advertised.iter().any(|c| c == "tarn.runTest"));

    client_conn
        .sender
        .send(Message::Notification(Notification {
            method: Initialized::METHOD.to_owned(),
            params: serde_json::json!({}),
        }))
        .unwrap();

    // The server still answers a command it did not advertise.
    let exec_id: RequestId = 2.into();
    client_conn
        .sender
        .send(Message::Request(Request {
            id: exec_id.clone(),
            method: "workspace/executeCommand".to_owned(),
            params: serde_json::json!({ "command": "tarn.debugTest", "arguments": [] }),
        }))
        .unwrap();
    let exec = recv_response(&client_conn, &exec_id);
    assert!(
        exec.response_result
            .as_ref()
            .err()
            .map(|e| e.code != lsp_server::ErrorCode::MethodNotFound as i32)
            .unwrap_or(true),
        "tarn.debugTest must still be dispatched: {exec:?}"
    );

    let shutdown_id: RequestId = 3.into();
    client_conn
        .sender
        .send(Message::Request(Request {
            id: shutdown_id.clone(),
            method: Shutdown::METHOD.to_owned(),
            params: serde_json::Value::Null,
        }))
        .unwrap();
    let _ = recv_response(&client_conn, &shutdown_id);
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

#[test]
fn without_client_commands_every_command_is_advertised() {
    assert_eq!(
        tarn_lsp::server_capabilities_for(None),
        tarn_lsp::server_capabilities()
    );
    assert_eq!(
        tarn_lsp::server_capabilities_for(Some(&serde_json::json!({ "other": 1 }))),
        tarn_lsp::server_capabilities()
    );
}

/// Initialize a server over an in-memory connection; returns the client
/// end and the server thread.
fn start_server() -> (Connection, thread::JoinHandle<()>) {
    let (server_conn, client_conn) = Connection::memory();
    let server_thread = thread::spawn(move || {
        tarn_lsp::run_with_connection(server_conn).expect("server loop failed");
    });
    let init_id: RequestId = 1.into();
    client_conn
        .sender
        .send(Message::Request(Request {
            id: init_id.clone(),
            method: Initialize::METHOD.to_owned(),
            params: serde_json::to_value(InitializeParams::default()).unwrap(),
        }))
        .unwrap();
    recv_response(&client_conn, &init_id);
    send_notification(&client_conn, Initialized::METHOD, serde_json::json!({}));
    (client_conn, server_thread)
}

fn send_notification(conn: &Connection, method: &str, params: serde_json::Value) {
    conn.sender
        .send(Message::Notification(Notification {
            method: method.to_owned(),
            params,
        }))
        .unwrap();
}

/// The next notification `method` from the server, within 5 s.
fn recv_notification(conn: &Connection, method: &str) -> serde_json::Value {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match conn.receiver.recv_timeout(left) {
            Ok(Message::Notification(note)) if note.method == method => return note.params,
            Ok(_) => continue,
            Err(e) => panic!("no {method} notification: {e}"),
        }
    }
}

fn stop_server(conn: Connection, server_thread: thread::JoinHandle<()>) {
    let shutdown_id: RequestId = 999.into();
    conn.sender
        .send(Message::Request(Request {
            id: shutdown_id.clone(),
            method: Shutdown::METHOD.to_owned(),
            params: serde_json::Value::Null,
        }))
        .unwrap();
    let _ = recv_response(&conn, &shutdown_id);
    send_notification(&conn, Exit::METHOD, serde_json::Value::Null);
    drop(conn);
    server_thread.join().expect("server thread panicked");
}

/// A notification whose params do not parse cannot be answered; the
/// server drops it and keeps serving instead of exiting.
#[test]
fn a_malformed_notification_does_not_stop_the_server() {
    let (conn, server_thread) = start_server();
    for method in [
        "textDocument/didOpen",
        "textDocument/didChange",
        "textDocument/didSave",
        "textDocument/didClose",
    ] {
        send_notification(&conn, method, serde_json::json!({ "textDocument": 3 }));
    }

    let uri = "file:///tmp/still-serving.tarn.yaml";
    send_notification(
        &conn,
        "textDocument/didOpen",
        serde_json::json!({
            "textDocument": {
                "uri": uri, "languageId": "tarn", "version": 1,
                "text": "name: ok\nsteps:\n  - name: s\n    request: { method: GET, url: http://x }\n"
            }
        }),
    );
    let published = recv_notification(&conn, "textDocument/publishDiagnostics");
    assert_eq!(published["uri"], uri);
    assert_eq!(published["diagnostics"], serde_json::json!([]));

    stop_server(conn, server_thread);
}

/// A run waits on the network; the server must keep answering the
/// editor meanwhile, and run the open buffer rather than the file.
#[test]
fn a_run_in_flight_does_not_block_other_requests_and_runs_the_buffer() {
    use std::io::{Read, Write};
    use std::sync::mpsc;

    // An API that takes the request, then answers only when released.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (arrived_tx, arrived) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let api = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 2048];
        let _ = stream.read(&mut buf).unwrap();
        arrived_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
            .unwrap();
    });

    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("slow.tarn.yaml");
    let file = |status: u16| {
        format!(
            "name: slow\nsteps:\n  - name: get\n    request:\n      method: GET\n      url: \"http://127.0.0.1:{port}/\"\n    assert:\n      status: {status}\n"
        )
    };
    // On disk the step expects 500; the unsaved buffer expects 200.
    std::fs::write(&path, file(500)).unwrap();
    let uri = tarn_lsp::uri::from_file_path(&path).unwrap();

    let (conn, server_thread) = start_server();
    send_notification(
        &conn,
        DidOpenTextDocument::METHOD,
        serde_json::to_value(DidOpenTextDocumentParams {
            text_document: TextDocumentItem::new(uri.clone(), "tarn".into(), 1, file(200)),
        })
        .unwrap(),
    );
    let run_id: RequestId = 10.into();
    conn.sender
        .send(Message::Request(Request {
            id: run_id.clone(),
            method: "workspace/executeCommand".to_owned(),
            params: serde_json::json!({
                "command": "tarn.runFile",
                "arguments": [{ "file": uri }],
            }),
        }))
        .unwrap();
    arrived
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the run reached the API");

    // The run is waiting on the API; another request is answered.
    let symbols_id: RequestId = 11.into();
    conn.sender
        .send(Message::Request(Request {
            id: symbols_id.clone(),
            method: "textDocument/documentSymbol".to_owned(),
            params: serde_json::json!({ "textDocument": { "uri": uri } }),
        }))
        .unwrap();
    let symbols = recv_response_within(&conn, &symbols_id, std::time::Duration::from_secs(5));
    assert!(symbols.response_result.is_ok(), "{symbols:?}");

    release.send(()).unwrap();
    let run = recv_response_within(&conn, &run_id, std::time::Duration::from_secs(10));
    let data = &run.response_result.expect("run result")["data"];
    assert_eq!(
        data["summary"]["status"], "PASSED",
        "the buffer ran: {data}"
    );
    api.join().unwrap();
    stop_server(conn, server_thread);
}

/// The response with id `expected`, failing if none comes within `limit`.
fn recv_response_within(
    conn: &Connection,
    expected: &RequestId,
    limit: std::time::Duration,
) -> Response {
    let deadline = std::time::Instant::now() + limit;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match conn.receiver.recv_timeout(left) {
            Ok(Message::Response(resp)) if &resp.id == expected => return resp,
            Ok(_) => continue,
            Err(e) => panic!("no response {expected:?} within {limit:?}: {e}"),
        }
    }
}
