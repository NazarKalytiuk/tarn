import * as vscode from "vscode";
import type {
  BenchResult,
  EnvReport,
  Report,
  ScopedListFileStrict,
  ValidateReport,
} from "../util/schemaGuards";

export interface RunOptions {
  files: string[];
  cwd: string;
  environment?: string | null;
  tags?: string[];
  /** Array of FILE[::TEST[::STEP]] selectors forwarded as --select. */
  selectors?: string[];
  vars?: Record<string, string>;
  dryRun?: boolean;
  parallel?: boolean;
  jsonMode?: "verbose" | "compact";
  /** When true, spawn with --ndjson and stream events via onEvent. */
  streamNdjson?: boolean;
  onEvent?: (event: NdjsonEvent) => void;
  token: vscode.CancellationToken;
}

export interface RunOutcome {
  report: Report | undefined;
  exitCode: number | null;
  stdout: string;
  stderr: string;
  cancelled: boolean;
}

export type NdjsonEvent =
  | { event: "file_started"; file: string; file_name: string }
  | {
      event: "step_started";
      file: string;
      phase: "setup" | "test" | "teardown";
      test: string;
      step: string;
      step_index: number;
      progress?: { index: number; total: number };
    }
  | {
      event: "step_finished";
      file: string;
      phase: "setup" | "test" | "teardown";
      test: string;
      step: string;
      step_index: number;
      status: "PASSED" | "FAILED";
      duration_ms: number;
      failure_category?: string;
      error_code?: string;
      assertion_failures?: Array<{
        assertion: string;
        expected?: string;
        actual?: string;
        message?: string;
        diff?: string;
      }>;
    }
  | {
      event: "test_finished";
      file: string;
      test: string;
      status: "PASSED" | "FAILED";
      duration_ms: number;
      steps: { total: number; passed: number; failed: number };
    }
  | {
      event: "file_finished";
      file: string;
      file_name: string;
      status: "PASSED" | "FAILED";
      duration_ms: number;
      summary: { total: number; passed: number; failed: number };
    }
  | {
      event: "done";
      duration_ms: number;
      summary: {
        files: number;
        tests: number;
        steps: { total: number; passed: number; failed: number };
        status: "PASSED" | "FAILED";
      };
    };

export interface BenchOptions {
  /** Workspace-relative path to the .tarn.yaml file to benchmark. */
  file: string;
  cwd: string;
  stepIndex: number;
  requests: number;
  concurrency: number;
  /** Ramp-up duration in Tarn format (e.g. "5s", "500ms"). */
  rampUp?: string;
  environment?: string | null;
  vars?: Record<string, string>;
  token: vscode.CancellationToken;
}

export interface BenchOutcome {
  result: BenchResult | undefined;
  exitCode: number | null;
  stdout: string;
  stderr: string;
}

export interface HtmlReportOptions {
  files: string[];
  cwd: string;
  environment?: string | null;
  tags?: string[];
  selectors?: string[];
  token: vscode.CancellationToken;
}

export interface HtmlReportOutcome {
  /** Absolute path to the generated HTML report, or undefined on failure. */
  htmlPath: string | undefined;
  exitCode: number | null;
  stderr: string;
}

export type ListFileOutcome =
  | { ok: true; file: ScopedListFileStrict }
  | { ok: false; reason: "file_error"; error: string }
  | { ok: false; reason: "unsupported" };

export interface TarnBackend {
  run(options: RunOptions): Promise<RunOutcome>;
  runHtmlReport(options: HtmlReportOptions): Promise<HtmlReportOutcome>;
  runBench(options: BenchOptions): Promise<BenchOutcome>;
  validate(
    files: string[],
    cwd: string,
    token: vscode.CancellationToken,
  ): Promise<{ exitCode: number | null; stdout: string; stderr: string }>;
  /**
   * Structured validate: spawns `tarn validate --format json` and parses
   * the output. Returns `undefined` if the process failed or the stdout
   * could not be parsed as a valid report (e.g., older Tarn versions
   * without T52).
   */
  validateStructured(
    files: string[],
    cwd: string,
    token: vscode.CancellationToken,
  ): Promise<ValidateReport | undefined>;
  /**
   * Structured environments: spawns `tarn env --json` and parses the
   * output. Returns `undefined` on failure (missing config, older Tarn
   * without T56, parse errors) so callers can decide whether to fall
   * back to the file-glob discovery path.
   */
  envStructured(
    cwd: string,
    token: vscode.CancellationToken,
  ): Promise<EnvReport | undefined>;
  /**
   * Scoped discovery: spawns `tarn list --file <path> --format json`
   * and parses the JSON envelope. Distinguishes three outcomes so
   * `WorkspaceIndex` can keep scoped discovery enabled across a
   * per-file parse error without losing the capability for the
   * rest of the session:
   *   - `{ ok: true, file }` — Tarn parsed the file and returned
   *     the canonical structure.
   *   - `{ ok: false, reason: "file_error", error }` — Tarn ran but
   *     rejected this specific YAML (parse error, schema violation).
   *     Caller should fall back to the AST for this file only.
   *   - `{ ok: false, reason: "unsupported" }` — the binary failed
   *     to produce a parseable envelope (older Tarn without
   *     `--file`, spawn error, watchdog, cancellation). Caller
   *     should disable scoped discovery for the rest of the
   *     session to avoid spawning Tarn on every subsequent edit.
   */
  listFile(
    absolutePath: string,
    cwd: string,
    token: vscode.CancellationToken,
  ): Promise<ListFileOutcome>;
  exportCurl(
    files: string[],
    cwd: string,
    mode: "all" | "failed",
    token: vscode.CancellationToken,
  ): Promise<{ exitCode: number | null; stdout: string; stderr: string }>;
  initProject(
    cwd: string,
    token: vscode.CancellationToken,
  ): Promise<{ exitCode: number | null; stdout: string; stderr: string }>;
  importHurl(
    source: string,
    dest: string,
    cwd: string,
    token: vscode.CancellationToken,
  ): Promise<{ exitCode: number | null; stdout: string; stderr: string }>;
  /**
   * Format a document's content via `tarn fmt`. The backend is
   * responsible for routing the content through a tmp file (since
   * `tarn fmt` operates in place) and returning the formatted text.
   * `error` is set when `tarn fmt` fails with a parse error, in which
   * case `formatted` is unchanged.
   */
  formatDocument(
    content: string,
    cwd: string,
    token: vscode.CancellationToken,
  ): Promise<{ formatted: string; error?: string }>;
}
