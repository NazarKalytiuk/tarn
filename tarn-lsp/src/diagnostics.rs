//! Convert Tarn validation messages into LSP diagnostics and push them to
//! the client.
//!
//! This module owns three things:
//!
//! 1. [`tarn_messages_to_diagnostics`] — a **pure** conversion from the
//!    `Vec<ValidationMessage>` returned by `tarn::validation` into the
//!    `lsp_types::Diagnostic` shape, each range spanning the token at the
//!    message's position. It has no side effects and is exhaustively
//!    unit-tested.
//! 2. [`document_diagnostics`] — every diagnostic for a buffer: the
//!    validator's (with `{{ env.* }}` checked against the environment a
//!    run would resolve) and, for a buffer without errors, `tarn lint`'s
//!    findings (TL001–TL008).
//! 3. [`validate_and_publish`] — the orchestrator called from `server.rs`.
//!    It reads the current buffer out of the `DocumentStore`, computes its
//!    diagnostics and pushes a `publishDiagnostics` notification onto the
//!    connection's sender.
//! 4. [`publish_empty`] — used from `didClose` to clear any stale
//!    diagnostics for a closed URI.
//!
//! The module also pins the LSP `source` field (`"tarn"`) and centralises
//! the 1-based → 0-based line/column conversion so there is exactly one place
//! that can get off-by-one wrong.

use std::error::Error;
use std::path::Path;

use lsp_server::{Connection, Message, Notification};
use lsp_types::notification::{Notification as _, PublishDiagnostics};
use lsp_types::{
    Diagnostic, DiagnosticSeverity, NumberOrString, Position, PublishDiagnosticsParams, Range, Url,
};
use tarn::lint::{self, Finding, LintOptions, Severity as LintSeverity};
use tarn::model::Location;
use tarn::validation::{self, Severity as TarnSeverity, ValidationMessage};

use crate::server::{is_tarn_file_uri, DocumentStore};

/// LSP `Diagnostic.source` value. Keep this as a single constant so editors
/// that filter by source (Claude Code does) can anchor on one stable string.
pub const DIAGNOSTIC_SOURCE: &str = "tarn";

/// Read the current in-memory text for `uri`, run Tarn's validator, and push
/// a `publishDiagnostics` notification to the connected client.
///
/// If `uri` has no open document in `store` this is a no-op — the server
/// would otherwise publish diagnostics for a buffer the client has already
/// closed, which some clients treat as a protocol violation.
///
/// Non-`*.tarn.yaml` URIs are silently skipped: tarn-lsp is attached to
/// every `.yaml` file by Claude Code's extension-based LSP matcher, so
/// this guard keeps us from running the Tarn validator against foreign
/// YAML (Kubernetes manifests, Compose files, etc.) and polluting the
/// client's diagnostic panel.
pub fn validate_and_publish(
    store: &DocumentStore,
    uri: &Url,
    connection: &Connection,
) -> Result<(), Box<dyn Error + Sync + Send>> {
    if !is_tarn_file_uri(uri) {
        return Ok(());
    }
    let Some(source) = store.get(uri) else {
        return Ok(());
    };
    let path = uri_to_path(uri);
    publish(connection, uri, document_diagnostics(&path, source))
}

/// Every diagnostic for `source`, the buffer of the file at `path`: the
/// validator's, with `{{ env.* }}` references checked against the
/// environment `tarn run` would resolve for the file (no `--env`), and,
/// when the buffer has no errors, `tarn lint`'s findings at its default
/// threshold (warning).
pub fn document_diagnostics(path: &Path, source: &str) -> Vec<Diagnostic> {
    let messages = validation::validate_with_env(path, source, None, &[]);
    let mut diagnostics = tarn_messages_to_diagnostics(&messages, source);
    let has_errors = messages
        .iter()
        .any(|m| matches!(m.severity, TarnSeverity::Error));
    if !has_errors {
        if let Ok(test_file) = tarn::parser::parse_str(source, path) {
            let findings = lint::lint_file(
                &test_file,
                &path.display().to_string(),
                &LintOptions::default(),
            );
            // `tarn lint`'s default threshold: info findings (TL008,
            // absolute URLs) are opt-in there, so they are not shown here.
            diagnostics.extend(
                findings
                    .iter()
                    .filter(|f| f.severity >= LintSeverity::Warning)
                    .map(|f| finding_to_diagnostic(f, source)),
            );
        }
    }
    diagnostics
}

/// A `tarn lint` finding as a diagnostic: its rule id as `code`, its
/// hint after the message.
fn finding_to_diagnostic(finding: &Finding, source: &str) -> Diagnostic {
    let message = match &finding.hint {
        Some(hint) => format!("{}\n{}", finding.message, hint),
        None => finding.message.clone(),
    };
    Diagnostic {
        range: token_range(source, finding.line, finding.column),
        severity: Some(match finding.severity {
            LintSeverity::Error => DiagnosticSeverity::ERROR,
            LintSeverity::Warning => DiagnosticSeverity::WARNING,
            LintSeverity::Info => DiagnosticSeverity::INFORMATION,
        }),
        code: Some(NumberOrString::String(finding.rule_id.to_owned())),
        source: Some(DIAGNOSTIC_SOURCE.to_owned()),
        message,
        ..Diagnostic::default()
    }
}

/// Push an empty `publishDiagnostics` for `uri` so any previously reported
/// diagnostics disappear from the client.
///
/// Non-`*.tarn.yaml` URIs are a no-op for the same reason
/// [`validate_and_publish`] is: we never published anything for them, so
/// there's nothing to clear.
pub fn publish_empty(
    connection: &Connection,
    uri: &Url,
) -> Result<(), Box<dyn Error + Sync + Send>> {
    if !is_tarn_file_uri(uri) {
        return Ok(());
    }
    publish(connection, uri, Vec::new())
}

/// Convert a slice of `tarn::validation::ValidationMessage` into LSP
/// diagnostics. This function is pure — it takes messages, returns
/// diagnostics, and talks to nothing else. Tests drive it directly.
///
/// Range computation (see [`token_range`]):
///   - If the message carries a [`Location`], the range starts at its
///     1-based `(line, column)`, converted to a 0-based LSP `Position`, and
///     spans the YAML token there (a key, a scalar, a quoted string) in
///     `source`, so clients underline the offending word.
///   - If the message has no location (e.g. a semantic "file must have
///     steps or tests" error), we fall back to a zero-zero range so the
///     diagnostic still surfaces rather than being dropped.
///
/// Field mapping:
///   - `severity`  → `Error` | `Warning` (we never emit Hint or Information)
///   - `source`    → `"tarn"` (always)
///   - `code`      → `NumberOrString::String(msg.code.as_str().to_owned())`
///   - `message`   → `msg.message`
pub fn tarn_messages_to_diagnostics(msgs: &[ValidationMessage], source: &str) -> Vec<Diagnostic> {
    msgs.iter()
        .map(|msg| message_to_diagnostic(msg, source))
        .collect()
}

fn message_to_diagnostic(msg: &ValidationMessage, source: &str) -> Diagnostic {
    let location = msg.location.as_ref();
    Diagnostic {
        range: token_range(
            source,
            location.map(|l: &Location| l.line),
            location.map(|l| l.column),
        ),
        severity: Some(severity_to_lsp(msg.severity)),
        code: Some(NumberOrString::String(msg.code.as_str().to_owned())),
        code_description: None,
        source: Some(DIAGNOSTIC_SOURCE.to_owned()),
        message: msg.message.clone(),
        related_information: None,
        tags: None,
        data: None,
    }
}

/// Map Tarn's [`Severity`](TarnSeverity) onto the LSP
/// [`DiagnosticSeverity`] enum.
fn severity_to_lsp(severity: TarnSeverity) -> DiagnosticSeverity {
    match severity {
        TarnSeverity::Error => DiagnosticSeverity::ERROR,
        TarnSeverity::Warning => DiagnosticSeverity::WARNING,
    }
}

/// The LSP `Range` of the token at 1-based `(line, column)` in `source`:
/// from that position to the end of the YAML token there. A quoted
/// string runs to its closing quote; anything else stops at whitespace,
/// a flow delimiter (`,` `[` `]` `{` `}`) or a key's `:` (one followed by
/// a space or the end of the line, so `http://x` is one token). A
/// position past the line's text, or no position, is zero-width.
///
/// This is the single chokepoint for 1-based → 0-based conversion. Be
/// defensive against the pathological `line == 0` / `column == 0` edge case:
/// saturating subtraction keeps us at `0` so we never underflow. Columns
/// count characters; LSP characters are UTF-16 code units.
pub(crate) fn token_range(source: &str, line: Option<usize>, column: Option<usize>) -> Range {
    let (Some(line), Some(column)) = (line, column) else {
        return Range::new(Position::new(0, 0), Position::new(0, 0));
    };
    let line_index = line.saturating_sub(1);
    let start_char = column.saturating_sub(1);
    let text: Vec<char> = source
        .lines()
        .nth(line_index)
        .unwrap_or("")
        .chars()
        .collect();
    let utf16 = |chars: &[char]| chars.iter().map(|c| c.len_utf16()).sum::<usize>() as u32;
    let start = Position::new(
        line_index as u32,
        if start_char <= text.len() {
            utf16(&text[..start_char])
        } else {
            start_char as u32
        },
    );
    if start_char >= text.len() {
        return Range::new(start, start);
    }
    let rest = &text[start_char..];
    let len = match rest[0] {
        quote @ ('"' | '\'') => rest[1..]
            .iter()
            .position(|&c| c == quote)
            .map(|close| close + 2)
            .unwrap_or(rest.len()),
        _ => rest
            .iter()
            .enumerate()
            .position(|(i, &c)| {
                c.is_whitespace()
                    || matches!(c, ',' | '[' | ']' | '{' | '}')
                    || (c == ':' && rest.get(i + 1).is_none_or(|next| next.is_whitespace()))
            })
            .unwrap_or(rest.len()),
    };
    let end = Position::new(start.line, start.character + utf16(&rest[..len]));
    Range::new(start, end)
}

/// Serialize and dispatch a `textDocument/publishDiagnostics` notification.
fn publish(
    connection: &Connection,
    uri: &Url,
    diagnostics: Vec<Diagnostic>,
) -> Result<(), Box<dyn Error + Sync + Send>> {
    let params = PublishDiagnosticsParams {
        uri: uri.clone(),
        diagnostics,
        version: None,
    };
    let note = Notification {
        method: PublishDiagnostics::METHOD.to_owned(),
        params: serde_json::to_value(params)?,
    };
    connection.sender.send(Message::Notification(note))?;
    Ok(())
}

/// Convert an LSP `Url` to a `PathBuf` for the validator.
///
/// LSP clients send `file://` URIs. `Url::to_file_path` handles the common
/// case on every platform we care about. When the URI is not a file URI
/// (e.g. `untitled:` from some clients), we fall back to treating the URI
/// path segment as the display path — the resulting diagnostics will still
/// render, they just won't be anchored to a real file on disk.
fn uri_to_path(uri: &Url) -> std::path::PathBuf {
    uri.to_file_path()
        .unwrap_or_else(|_| std::path::PathBuf::from(uri.path()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tarn::validation::{Severity, ValidationCode};

    fn loc(line: usize, column: usize) -> Location {
        Location {
            file: "test.tarn.yaml".to_owned(),
            line,
            column,
        }
    }

    #[test]
    fn empty_messages_produce_empty_diagnostics() {
        let diagnostics = tarn_messages_to_diagnostics(&[], "");
        assert!(diagnostics.is_empty());
    }

    #[test]
    fn parse_error_maps_to_error_diagnostic_with_one_based_location_converted() {
        let msg = ValidationMessage {
            severity: Severity::Error,
            code: ValidationCode::TarnParse,
            message: "something broke".to_owned(),
            location: Some(loc(3, 5)),
        };
        let diagnostics = tarn_messages_to_diagnostics(&[msg], "");
        assert_eq!(diagnostics.len(), 1);
        let d = &diagnostics[0];
        assert_eq!(d.severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(d.source.as_deref(), Some("tarn"));
        assert_eq!(d.message, "something broke");
        assert_eq!(
            d.code,
            Some(NumberOrString::String("tarn_parse".to_owned()))
        );
        // 1-based (3, 5) must convert to 0-based (2, 4); no text there,
        // so the range is zero-width.
        assert_eq!(d.range.start.line, 2);
        assert_eq!(d.range.start.character, 4);
        assert_eq!(d.range.end.line, 2);
        assert_eq!(d.range.end.character, 4);
    }

    #[test]
    fn schema_violation_also_maps_to_error_severity() {
        let msg = ValidationMessage {
            severity: Severity::Error,
            code: ValidationCode::TarnValidation,
            message: "unknown field 'requestt'".to_owned(),
            location: Some(loc(7, 9)),
        };
        let d = &tarn_messages_to_diagnostics(&[msg], "")[0];
        assert_eq!(d.severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(
            d.code,
            Some(NumberOrString::String("tarn_validation".to_owned()))
        );
        assert_eq!(d.range.start.line, 6);
        assert_eq!(d.range.start.character, 8);
    }

    #[test]
    fn warning_severity_flips_to_lsp_warning() {
        // No current tarn check emits a warning, but the pipeline must be
        // ready for one. When `Severity::Warning` is produced, it must
        // surface as `DiagnosticSeverity::WARNING`, not ERROR.
        let msg = ValidationMessage {
            severity: Severity::Warning,
            code: ValidationCode::TarnValidation,
            message: "deprecated field".to_owned(),
            location: Some(loc(1, 1)),
        };
        let d = &tarn_messages_to_diagnostics(&[msg], "")[0];
        assert_eq!(d.severity, Some(DiagnosticSeverity::WARNING));
    }

    #[test]
    fn missing_location_falls_back_to_zero_zero_range() {
        let msg = ValidationMessage {
            severity: Severity::Error,
            code: ValidationCode::TarnParse,
            message: "Test file must have either 'steps' or 'tests'".to_owned(),
            location: None,
        };
        let d = &tarn_messages_to_diagnostics(&[msg], "")[0];
        // Still published — the diagnostic is not dropped.
        assert_eq!(d.range.start, Position::new(0, 0));
        assert_eq!(d.range.end, Position::new(0, 0));
    }

    #[test]
    fn location_with_zero_line_or_column_does_not_underflow() {
        // Defensive: if some future code path produced 1-based = 0 (illegal
        // but previously crashed the server), we must saturate, not panic.
        let msg = ValidationMessage {
            severity: Severity::Error,
            code: ValidationCode::YamlSyntax,
            message: "bad".to_owned(),
            location: Some(loc(0, 0)),
        };
        let d = &tarn_messages_to_diagnostics(&[msg], "")[0];
        assert_eq!(d.range.start, Position::new(0, 0));
    }

    #[test]
    fn yaml_syntax_code_is_preserved_on_diagnostic() {
        let msg = ValidationMessage {
            severity: Severity::Error,
            code: ValidationCode::YamlSyntax,
            message: "unexpected '['".to_owned(),
            location: Some(loc(2, 8)),
        };
        let d = &tarn_messages_to_diagnostics(&[msg], "")[0];
        assert_eq!(
            d.code,
            Some(NumberOrString::String("yaml_syntax".to_owned()))
        );
    }

    #[test]
    fn multiple_messages_preserve_order_and_count() {
        let msgs = vec![
            ValidationMessage {
                severity: Severity::Error,
                code: ValidationCode::YamlSyntax,
                message: "first".to_owned(),
                location: Some(loc(1, 1)),
            },
            ValidationMessage {
                severity: Severity::Warning,
                code: ValidationCode::TarnValidation,
                message: "second".to_owned(),
                location: None,
            },
            ValidationMessage {
                severity: Severity::Error,
                code: ValidationCode::TarnParse,
                message: "third".to_owned(),
                location: Some(loc(9, 2)),
            },
        ];
        let diagnostics = tarn_messages_to_diagnostics(&msgs, "");
        assert_eq!(diagnostics.len(), 3);
        assert_eq!(diagnostics[0].message, "first");
        assert_eq!(diagnostics[1].message, "second");
        assert_eq!(diagnostics[2].message, "third");
        assert_eq!(diagnostics[0].severity, Some(DiagnosticSeverity::ERROR));
        assert_eq!(diagnostics[1].severity, Some(DiagnosticSeverity::WARNING));
        assert_eq!(diagnostics[2].severity, Some(DiagnosticSeverity::ERROR));
    }

    #[test]
    fn a_range_spans_the_token_at_the_position() {
        let source =
            "name: x\nsteps:\n  - name: s\n    requestt: { method: GET, url: \"http://a b\" }\n";
        let range = |line, column| {
            let r = token_range(source, Some(line), Some(column));
            assert_eq!(r.start.line, r.end.line);
            let text: Vec<char> = source
                .lines()
                .nth(r.start.line as usize)
                .unwrap()
                .chars()
                .collect();
            text[r.start.character as usize..r.end.character as usize]
                .iter()
                .collect::<String>()
        };
        // A key stops at its `:`.
        assert_eq!(range(4, 5), "requestt");
        // Flow-mapping values stop at `,` and `}`.
        assert_eq!(range(4, 25), "GET");
        // A quoted string runs to its closing quote, spaces included.
        assert_eq!(range(4, 35), "\"http://a b\"");
        // `:` inside a scalar does not end it.
        assert_eq!(
            token_range("url: http://x/y\n", Some(1), Some(6))
                .end
                .character,
            15
        );
        // A bare scalar runs to the end of the line.
        assert_eq!(range(1, 7), "x");
    }

    #[test]
    fn a_range_with_no_text_or_no_position_is_zero_width() {
        let source = "name: x\n";
        for (line, column) in [(1, 99), (5, 1)] {
            let r = token_range(source, Some(line), Some(column));
            assert_eq!(r.start, r.end, "({line}, {column})");
        }
        let r = token_range(source, None, None);
        assert_eq!(r, Range::new(Position::new(0, 0), Position::new(0, 0)));
        // A space at the position: nothing to underline.
        let r = token_range("a:  b\n", Some(1), Some(3));
        assert_eq!(r.start, r.end);
    }

    #[test]
    fn a_range_counts_utf16_units() {
        // "é" is one UTF-16 unit, "😀" two.
        let r = token_range("k: é😀x\n", Some(1), Some(4));
        assert_eq!(r.start.character, 3);
        assert_eq!(r.end.character, 3 + 1 + 2 + 1);
        let r = token_range("😀: v\n", Some(1), Some(4));
        assert_eq!(r.start.character, 4);
        assert_eq!(r.end.character, 5);
    }

    #[test]
    fn an_unterminated_quote_runs_to_the_end_of_the_line() {
        let r = token_range("k: \"abc\n", Some(1), Some(4));
        assert_eq!((r.start.character, r.end.character), (3, 7));
    }

    #[test]
    fn document_diagnostics_reports_every_error_with_a_token_range() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("a.tarn.yaml");
        let source =
            "name: a\nsteps:\n  - name: one\n    requestt: {}\n  - name: two\n    reqest: {}\n";
        let diagnostics = document_diagnostics(&path, source);
        let errors: Vec<_> = diagnostics
            .iter()
            .filter(|d| d.severity == Some(DiagnosticSeverity::ERROR))
            .collect();
        assert!(errors.len() >= 2, "{diagnostics:#?}");
        for d in &errors {
            assert!(d.range.end.character > d.range.start.character, "{d:#?}");
        }
        assert!(diagnostics
            .iter()
            .all(|d| d.code != Some(NumberOrString::String("TL004".into()))));
    }

    #[test]
    fn document_diagnostics_adds_lint_findings_and_undefined_env() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("tarn.config.yaml"), "test_dir: .\n").unwrap();
        std::fs::write(
            tmp.path().join("tarn.env.yaml"),
            "base_url: http://localhost\n",
        )
        .unwrap();
        let path = tmp.path().join("a.tarn.yaml");
        // TL004 (warning) and TL008 (info: an absolute URL).
        let source = "name: a\nsteps:\n  - name: create\n    request: { method: POST, url: \"{{ env.base_url }}/{{ env.missing }}\" }\n    assert: { body: { \"$.id\": { exists: true } } }\n  - name: other\n    request: { method: GET, url: \"https://api.example.com/x\" }\n";
        let diagnostics = document_diagnostics(&path, source);
        let by_code = |code: &str| {
            diagnostics
                .iter()
                .find(|d| d.code == Some(NumberOrString::String(code.to_owned())))
                .unwrap_or_else(|| panic!("no {code} in {diagnostics:#?}"))
        };
        let lint = by_code("TL004");
        assert_eq!(lint.severity, Some(DiagnosticSeverity::WARNING));
        assert_eq!(lint.source.as_deref(), Some("tarn"));
        assert_eq!(lint.range.start.line, 2);
        assert!(
            lint.message.contains('\n'),
            "hint follows the message: {}",
            lint.message
        );
        let env = by_code("undefined_env");
        assert!(env.message.contains("missing"), "{}", env.message);
        assert!(
            !diagnostics.iter().any(|d| d.message.contains("base_url")),
            "{diagnostics:#?}"
        );
        assert!(
            !diagnostics
                .iter()
                .any(|d| d.code == Some(NumberOrString::String("TL008".into()))),
            "info findings are opt-in, as in `tarn lint`: {diagnostics:#?}"
        );
    }
}
