import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  AppError,
  BinaryInfo,
  DiscoverResult,
  Environment,
  FileFinishedEvent,
  FileStartedEvent,
  RunDoneEvent,
  RunEntry,
  RunReport,
  RunReportReadyEvent,
  RunSelector,
  RunStartedEvent,
  RunStartedResponse,
  SidecarLogEvent,
  StepFinishedEvent,
  TestFinishedEvent,
} from "./types";

export async function discoverTests(project: string): Promise<DiscoverResult> {
  return invoke<DiscoverResult>("discover_tests", { project });
}

export async function runTests(
  project: string,
  selector: RunSelector,
): Promise<RunStartedResponse> {
  return invoke<RunStartedResponse>("run_tests", { project, selector });
}

/** The first call stops the run gracefully (teardown still runs); the
 *  next stops it at once. */
export async function cancelRun(runId: string): Promise<void> {
  await invoke("cancel_run", { runId });
}

export async function listEnvironments(project: string): Promise<Environment[]> {
  return invoke<Environment[]>("list_environments", { project });
}

/** The project's most recent archived runs, newest first. */
export async function listRuns(project: string, limit: number): Promise<RunEntry[]> {
  return invoke<RunEntry[]>("list_runs", { project, limit });
}

/** A run's report, at the path `listRuns` gave. */
export async function readRunReport(report: string): Promise<RunReport> {
  return invoke<RunReport>("read_run_report", { report });
}

export async function getTarnBinary(): Promise<BinaryInfo> {
  return invoke<BinaryInfo>("get_tarn_binary");
}

/** Run `path` as `tarn` from now on, or with `null` the binary Studio
 *  finds itself. Rejects a path that does not answer `--version`. */
export async function setTarnBinary(path: string | null): Promise<BinaryInfo> {
  return invoke<BinaryInfo>("set_tarn_binary", { path });
}

/** A command's rejection as an `AppError`; anything else (a bug in the
 *  frontend, say) becomes kind `other`. */
export function asAppError(err: unknown): AppError {
  if (
    typeof err === "object" &&
    err !== null &&
    "kind" in err &&
    "message" in err &&
    typeof err.message === "string"
  ) {
    return err as AppError;
  }
  return {
    kind: "other",
    message: err instanceof Error ? err.message : String(err),
  };
}

type RunEventHandlers = {
  onRunStarted?: (e: RunStartedEvent) => void;
  onFileStarted?: (e: FileStartedEvent) => void;
  onStepFinished?: (e: StepFinishedEvent) => void;
  onTestFinished?: (e: TestFinishedEvent) => void;
  onFileFinished?: (e: FileFinishedEvent) => void;
  onRunDone?: (e: RunDoneEvent) => void;
  onRunReportReady?: (e: RunReportReadyEvent) => void;
  onSidecarLog?: (e: SidecarLogEvent) => void;
};

/**
 * Subscribe to all Tauri run events. Returns a cleanup function that
 * detaches every listener — call it in `onCleanup` of a Solid root.
 */
export async function listenToRunEvents(
  handlers: RunEventHandlers,
): Promise<UnlistenFn> {
  const unlisteners: UnlistenFn[] = [];

  const pairs: [keyof RunEventHandlers, string][] = [
    ["onRunStarted", "test:run-started"],
    ["onFileStarted", "test:file-started"],
    ["onStepFinished", "test:step-finished"],
    ["onTestFinished", "test:test-finished"],
    ["onFileFinished", "test:file-finished"],
    ["onRunDone", "test:run-done"],
    ["onRunReportReady", "test:run-report-ready"],
    ["onSidecarLog", "sidecar:log"],
  ];

  for (const [key, topic] of pairs) {
    const handler = handlers[key];
    if (!handler) continue;
    const fn = handler as (payload: unknown) => void;
    const un = await listen(topic, (e) => fn(e.payload));
    unlisteners.push(un);
  }

  return () => {
    unlisteners.forEach((u) => u());
  };
}
