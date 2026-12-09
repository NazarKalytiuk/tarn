use crate::error::{AppError, AppResult};
use crate::sidecar::event::TarnEvent;
use crate::state::AppState;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio::sync::mpsc;

/// A live run, as `cancel_run` reaches it. The child process and its
/// lifecycle are owned by the task streaming its output.
pub struct RunHandle {
    cancel: mpsc::UnboundedSender<()>,
}

impl RunHandle {
    /// Ask the run to stop: the first time gracefully (tarn finishes the
    /// step in flight and runs teardown), the second time at once.
    /// `false` when the run has already ended.
    pub fn cancel(&self) -> bool {
        self.cancel.send(()).is_ok()
    }
}

/// What to run: `tarn run`'s selection and environment.
#[derive(Debug, Clone, Default)]
pub struct RunSpec {
    /// `FILE[::TEST[::STEP]]` selectors; mirrors `tarn run --select`.
    pub selectors: Vec<String>,
    pub env: Option<String>,
    pub tag: Option<String>,
    pub vars: Vec<(String, String)>,
}

impl RunSpec {
    /// The `tarn run` arguments. `--verbose-responses` puts full
    /// request/response bodies in the report for every step; the NDJSON
    /// stream does not carry bodies (ADR 0002 section 7).
    fn args(&self) -> Vec<String> {
        let mut args: Vec<String> = ["run", "--ndjson", "--verbose-responses"]
            .map(String::from)
            .to_vec();
        for selector in &self.selectors {
            args.extend(["--select".into(), selector.clone()]);
        }
        if let Some(env) = &self.env {
            args.extend(["--env".into(), env.clone()]);
        }
        if let Some(tag) = &self.tag {
            args.extend(["--tag".into(), tag.clone()]);
        }
        for (k, v) in &self.vars {
            args.extend(["--var".into(), format!("{k}={v}")]);
        }
        args
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RunStarted<'a> {
    pub run_id: &'a str,
    pub project: &'a str,
}

#[derive(Debug, Clone, Serialize)]
pub struct WrappedEvent<'a> {
    pub run_id: &'a str,
    #[serde(flatten)]
    pub event: TarnEvent,
}

#[derive(Debug, Clone, Serialize)]
pub struct SidecarLog<'a> {
    pub run_id: &'a str,
    pub level: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunReportReady<'a> {
    pub run_id: &'a str,
    pub report: serde_json::Value,
}

/// Run `tarn <args>` in `project_dir` and return its stdout, or the
/// exit status and stderr when it fails.
pub async fn tarn_output(binary: &Path, project_dir: &Path, args: &[&str]) -> AppResult<String> {
    let output = Command::new(binary)
        .args(args)
        .current_dir(project_dir)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|source| AppError::Spawn {
            binary: binary.display().to_string(),
            source,
        })?;
    if !output.status.success() {
        return Err(AppError::Exit {
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Read a run's JSON report.
pub async fn read_report(path: &Path) -> AppResult<serde_json::Value> {
    let text = tokio::fs::read_to_string(path).await?;
    Ok(serde_json::from_str(&text)?)
}

/// Spawn `tarn run --ndjson` for `spec` in `project_dir` and stream it
/// to the frontend from a background task, which also owns the child
/// and removes the run from `state` once it has exited. When the run
/// ends, the report its `done` event names is read and sent.
pub async fn run_tests(
    app: AppHandle,
    state: &AppState,
    project_dir: &Path,
    run_id: String,
    spec: RunSpec,
) -> AppResult<()> {
    let binary = state.tarn()?;
    let mut child = Command::new(&binary)
        .args(spec.args())
        .current_dir(project_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|source| AppError::Spawn {
            binary: binary.display().to_string(),
            source,
        })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AppError::Other("tarn child has no stdout".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AppError::Other("tarn child has no stderr".into()))?;

    let (cancel, cancelled) = mpsc::unbounded_channel();
    state.runs.insert(run_id.clone(), RunHandle { cancel });
    let _ = app.emit(
        "test:run-started",
        RunStarted {
            run_id: &run_id,
            project: &project_dir.display().to_string(),
        },
    );
    tokio::spawn(
        RunStream {
            app,
            state: state.clone(),
            run_id,
            child,
            cancelled,
        }
        .follow(stdout, stderr),
    );
    Ok(())
}

/// A running `tarn run --ndjson`, followed to its end.
struct RunStream {
    app: AppHandle,
    state: AppState,
    run_id: String,
    child: Child,
    /// One message per press of Cancel.
    cancelled: mpsc::UnboundedReceiver<()>,
}

impl RunStream {
    async fn follow(mut self, stdout: ChildStdout, stderr: ChildStderr) {
        let mut lines = BufReader::new(stdout).lines();
        let mut err_lines = BufReader::new(stderr).lines();
        let mut cancels = 0usize;
        let mut report: Option<PathBuf> = None;

        loop {
            tokio::select! {
                biased;

                Some(()) = self.cancelled.recv() => {
                    cancels += 1;
                    self.cancel(cancels);
                }

                line = lines.next_line() => match line {
                    Ok(Some(text)) => {
                        if let Some(path) = self.forward(&text) {
                            report = Some(path);
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        self.log("error", format!("stdout read error: {err}"));
                        break;
                    }
                },

                err_line = err_lines.next_line() => {
                    if let Ok(Some(text)) = err_line {
                        if !text.is_empty() {
                            self.log("info", text);
                        }
                    }
                }
            }
        }

        // Drain any remaining stderr lines until the child fully exits, so
        // panic backtraces or shutdown logs don't get silently dropped.
        let _ = self.child.wait().await;
        while let Ok(Some(text)) = err_lines.next_line().await {
            if !text.is_empty() {
                self.log("info", text);
            }
        }
        self.state.runs.remove(&self.run_id);

        match report {
            Some(path) => match read_report(&path).await {
                Ok(report) => {
                    let _ = self.app.emit(
                        "test:run-report-ready",
                        RunReportReady {
                            run_id: &self.run_id,
                            report,
                        },
                    );
                }
                Err(err) => self.log(
                    "error",
                    format!("failed to read the report {}: {err}", path.display()),
                ),
            },
            None => self.log(
                "warn",
                "the run named no report (archiving is off, or the tarn binary predates Studio), so step details are unavailable".into(),
            ),
        }
    }

    /// Send one NDJSON line to the frontend. Returns the report path a
    /// `done` event names.
    fn forward(&self, text: &str) -> Option<PathBuf> {
        if text.is_empty() {
            return None;
        }
        let event = match serde_json::from_str::<TarnEvent>(text) {
            Ok(event) => event,
            Err(err) => {
                self.log("warn", format!("ndjson parse error: {err} — line: {text}"));
                return None;
            }
        };
        let (topic, report) = match &event {
            TarnEvent::FileStarted(_) => ("test:file-started", None),
            TarnEvent::StepFinished(_) => ("test:step-finished", None),
            TarnEvent::TestFinished(_) => ("test:test-finished", None),
            TarnEvent::FileFinished(_) => ("test:file-finished", None),
            TarnEvent::Done(done) => ("test:run-done", done.report.as_ref().map(PathBuf::from)),
            TarnEvent::Other => ("test:other", None),
        };
        let _ = self.app.emit(
            topic,
            WrappedEvent {
                run_id: &self.run_id,
                event,
            },
        );
        report
    }

    /// The `nth` press of Cancel: the first asks tarn to stop
    /// gracefully, the next stops it at once.
    fn cancel(&mut self, nth: usize) {
        if nth == 1 {
            match request_stop(&mut self.child) {
                Ok(()) if GRACEFUL_STOP => self.log(
                    "info",
                    "Cancelling: tarn finishes the step in flight, then runs teardown. Cancel again to stop at once.".into(),
                ),
                Ok(()) => self.log(
                    "warn",
                    "Cancelled: tarn was stopped at once; teardown did not run.".into(),
                ),
                Err(err) => self.log("error", format!("failed to cancel the run: {err}")),
            }
        } else if let Err(err) = self.child.start_kill() {
            self.log("error", format!("failed to stop the run: {err}"));
        } else {
            self.log(
                "warn",
                "Stopped at once; the rest of teardown did not run.".into(),
            );
        }
    }

    fn log(&self, level: &'static str, message: String) {
        let _ = self.app.emit(
            "sidecar:log",
            SidecarLog {
                run_id: &self.run_id,
                level,
                message,
            },
        );
    }
}

/// Whether [`request_stop`] lets tarn stop gracefully — finish the step
/// in flight and run teardown — rather than killing it.
const GRACEFUL_STOP: bool = cfg!(unix);

/// Ask tarn to stop gracefully: SIGINT, which tarn answers by finishing
/// the step in flight and running teardown.
#[cfg(unix)]
fn request_stop(child: &mut Child) -> std::io::Result<()> {
    let pid = child
        .id()
        .ok_or_else(|| std::io::Error::other("the run has already exited"))?;
    let pid = libc::pid_t::try_from(pid).map_err(std::io::Error::other)?;
    // SAFETY: `kill` has no memory-safety preconditions; `pid` is our
    // own child, which has not been reaped (`id()` returned it).
    if unsafe { libc::kill(pid, libc::SIGINT) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// A GUI app on Windows cannot send Ctrl-C to a console child, so the
/// run is stopped at once there.
#[cfg(not(unix))]
fn request_stop(child: &mut Child) -> std::io::Result<()> {
    child.start_kill()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapped_done_event_keeps_studios_run_id() {
        let line = r#"{"event":"done","duration_ms":4,"summary":{},"run_id":"tarn-archive-id","report":"/p/r.json"}"#;
        let wrapped = WrappedEvent {
            run_id: "studio-id",
            event: serde_json::from_str(line).unwrap(),
        };
        let value = serde_json::to_value(&wrapped).unwrap();
        assert_eq!(value["run_id"], "studio-id");
        assert_eq!(value["archive_run_id"], "tarn-archive-id");
        assert_eq!(value["report"], "/p/r.json");
        assert_eq!(
            serde_json::to_string(&wrapped)
                .unwrap()
                .matches("\"run_id\"")
                .count(),
            1
        );
    }

    #[test]
    fn run_args_carry_the_selection_and_environment() {
        let spec = RunSpec {
            selectors: vec!["a.tarn.yaml::login".into()],
            env: Some("staging".into()),
            tag: Some("smoke".into()),
            vars: vec![("user".into(), "ann".into())],
        };
        assert_eq!(
            spec.args(),
            [
                "run",
                "--ndjson",
                "--verbose-responses",
                "--select",
                "a.tarn.yaml::login",
                "--env",
                "staging",
                "--tag",
                "smoke",
                "--var",
                "user=ann"
            ]
        );
        assert_eq!(
            RunSpec::default().args(),
            ["run", "--ndjson", "--verbose-responses"]
        );
    }

    #[tokio::test]
    async fn tarn_output_reports_a_failing_command_with_its_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let shell = if cfg!(windows) { "cmd" } else { "sh" };
        let args: &[&str] = if cfg!(windows) {
            &["/C", "echo bad 1>&2 & exit 2"]
        } else {
            &["-c", "echo bad >&2; exit 2"]
        };
        let err = tarn_output(Path::new(shell), dir.path(), args)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, AppError::Exit { code: Some(2), stderr } if stderr.trim() == "bad"),
            "{err:?}"
        );
        let out = tarn_output(
            Path::new(shell),
            dir.path(),
            if cfg!(windows) {
                &["/C", "echo ok"]
            } else {
                &["-c", "echo ok"]
            },
        )
        .await
        .unwrap();
        assert_eq!(out.trim(), "ok");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn request_stop_sends_sigint() {
        use std::os::unix::process::ExitStatusExt;
        let mut child = Command::new("sleep").arg("30").spawn().unwrap();
        request_stop(&mut child).unwrap();
        let status = child.wait().await.unwrap();
        assert_eq!(status.signal(), Some(libc::SIGINT));
    }
}
