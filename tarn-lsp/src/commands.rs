//! Central registry for every stable `workspace/executeCommand`
//! identifier tarn-lsp advertises.
//!
//! The goal of this module is to be the one place a reader can find
//! the full list of commands — every consumer (`docs/commands.json`,
//! the capability struct, the server dispatcher) pulls from
//! [`ALL_COMMAND_IDS`] so we cannot accidentally ship an advertised
//! command without a handler or vice versa.
//!
//! [`dispatch`] runs any of them. The server sends the run commands
//! through [`crate::run_commands::prepare`] itself, to run them off its
//! message loop; everything else comes here.

use lsp_server::{ErrorCode, ResponseError};
use lsp_types::ExecuteCommandParams;
use serde_json::Value;

use std::sync::Arc;

use crate::debug_session::{
    DEBUG_CONTINUE_COMMAND, DEBUG_RERUN_STEP_COMMAND, DEBUG_RESTART_COMMAND,
    DEBUG_STEP_OVER_COMMAND, DEBUG_STOP_COMMAND, DEBUG_TEST_COMMAND, GET_CAPTURE_STATE_COMMAND,
};
use crate::diff::DIFF_LAST_PASSING_COMMAND;
use crate::explain_failure::{workspace_explain_failure, EXPLAIN_FAILURE_COMMAND};
use crate::fixtures::{
    workspace_clear_fixtures, workspace_get_fixture, CLEAR_FIXTURES_COMMAND, GET_FIXTURE_COMMAND,
};
use crate::jsonpath_eval::{dispatch_evaluate_jsonpath, EVALUATE_JSONPATH_COMMAND};
use crate::refactor_commands::{
    CAPTURE_FIELD_COMMAND, RENAME_CAPTURE_COMMAND, SCAFFOLD_ASSERT_COMMAND,
};
use crate::run_commands::{
    NotificationSink, RUN_FILE_COMMAND, RUN_LAST_FAILURES_COMMAND, RUN_STEP_COMMAND,
    RUN_TEST_COMMAND,
};
use crate::server::ServerState;

/// Full list of stable command ids — **source of truth**.
///
/// Keep in sync with `docs/commands.json` (the generator test uses
/// this list as the authoritative order).
pub const ALL_COMMAND_IDS: &[&str] = &[
    RUN_TEST_COMMAND,
    RUN_STEP_COMMAND,
    RUN_FILE_COMMAND,
    DEBUG_TEST_COMMAND,
    DEBUG_CONTINUE_COMMAND,
    DEBUG_STEP_OVER_COMMAND,
    DEBUG_RERUN_STEP_COMMAND,
    DEBUG_RESTART_COMMAND,
    DEBUG_STOP_COMMAND,
    RUN_LAST_FAILURES_COMMAND,
    EXPLAIN_FAILURE_COMMAND,
    DIFF_LAST_PASSING_COMMAND,
    EVALUATE_JSONPATH_COMMAND,
    GET_CAPTURE_STATE_COMMAND,
    CAPTURE_FIELD_COMMAND,
    SCAFFOLD_ASSERT_COMMAND,
    RENAME_CAPTURE_COMMAND,
    GET_FIXTURE_COMMAND,
    CLEAR_FIXTURES_COMMAND,
];

/// Central dispatcher for `workspace/executeCommand`: runs any command
/// in [`ALL_COMMAND_IDS`], sending its notifications (run progress,
/// debug events) to `sink`. A run command runs to its end before this
/// returns. Unknown ids are `MethodNotFound`, listing the known ones.
pub fn dispatch(
    state: &mut ServerState,
    params: ExecuteCommandParams,
    sink: Arc<dyn NotificationSink + Send + Sync>,
) -> Result<Value, ResponseError> {
    if let Some(job) =
        crate::run_commands::prepare(&params.command, &params.arguments, &state.documents)
    {
        return job.and_then(|job| job.execute(sink.as_ref()));
    }
    if let Some(res) = crate::debug_session::dispatch(
        &params.command,
        &params.arguments,
        &state.debug_sessions,
        sink,
    ) {
        return res;
    }
    if let Some(res) = crate::diff::dispatch(&params.command, &params.arguments) {
        return res;
    }
    match params.command.as_str() {
        EVALUATE_JSONPATH_COMMAND => dispatch_evaluate_jsonpath(params),
        GET_FIXTURE_COMMAND => workspace_get_fixture(state, params),
        CLEAR_FIXTURES_COMMAND => workspace_clear_fixtures(state, params),
        EXPLAIN_FAILURE_COMMAND => workspace_explain_failure(state, params),
        CAPTURE_FIELD_COMMAND | SCAFFOLD_ASSERT_COMMAND | RENAME_CAPTURE_COMMAND => {
            crate::refactor_commands::dispatch(state, params)
        }
        other => Err(ResponseError {
            code: ErrorCode::MethodNotFound as i32,
            message: format!(
                "workspace/executeCommand: unknown command `{other}`. Known commands: {:?}",
                ALL_COMMAND_IDS
            ),
            data: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_commands::CapturingSink;

    fn run(state: &mut ServerState, command: &str) -> Result<Value, ResponseError> {
        dispatch(
            state,
            ExecuteCommandParams {
                command: command.into(),
                arguments: Vec::new(),
                work_done_progress_params: Default::default(),
            },
            Arc::new(CapturingSink::new()),
        )
    }

    #[test]
    fn unknown_command_returns_method_not_found() {
        let err = run(&mut ServerState::new(), "tarn.unknownCommand").unwrap_err();
        assert_eq!(err.code, ErrorCode::MethodNotFound as i32);
        assert!(err.message.contains("tarn.unknownCommand"));
    }

    #[test]
    fn commands_reach_their_handlers() {
        let mut state = ServerState::new();
        // Each handler's own complaint about the missing argument.
        assert_eq!(
            run(&mut state, RUN_TEST_COMMAND).unwrap_err().message,
            "tarn.runTest requires one argument object"
        );
        assert_eq!(
            run(&mut state, GET_CAPTURE_STATE_COMMAND)
                .unwrap_err()
                .message,
            "tarn.getCaptureState requires a sessionId argument"
        );
        assert_eq!(
            run(&mut state, CAPTURE_FIELD_COMMAND).unwrap_err().message,
            "tarn.captureField requires one argument object"
        );
    }

    #[test]
    fn every_advertised_command_is_handled() {
        let mut state = ServerState::new();
        for cmd in ALL_COMMAND_IDS {
            // Most commands reject the missing argument (InvalidParams);
            // none may be unknown to the dispatcher.
            if let Err(err) = run(&mut state, cmd) {
                assert_ne!(
                    err.code,
                    ErrorCode::MethodNotFound as i32,
                    "advertised command {cmd} is not routed in dispatch()"
                );
            }
        }
    }
}
