import { createSignal, type JSX, Show } from "solid-js";
import { asAppError, listRuns, readRunReport } from "../ipc";
import type { RunEntry } from "../ipc/types";
import { projectState } from "../stores/project";
import { runState, showArchivedRun } from "../stores/run";
import { IconButton } from "./atoms/Button";
import { Menu } from "./atoms/Dropdown";
import StatusDot from "./atoms/StatusDot";

/** How many past runs the history lists (ADR 0002: the last 10). */
const HISTORY_LENGTH = 10;

/**
 * The Titlebar's run history: the project's last runs, as tarn archived
 * them; picking one shows its results in the tree.
 */
export default function RunHistory(props: { icon: JSX.Element }) {
  const [open, setOpen] = createSignal(false);
  const [runs, setRuns] = createSignal<RunEntry[]>([]);
  const [error, setError] = createSignal<string | null>(null);
  const running = () => runState.status === "running";

  async function toggle() {
    if (open()) {
      setOpen(false);
      return;
    }
    const project = projectState.path;
    if (!project) return;
    setError(null);
    setOpen(true);
    try {
      setRuns(await listRuns(project, HISTORY_LENGTH));
    } catch (err) {
      setRuns([]);
      setError(asAppError(err).message);
    }
  }

  async function pick(runId: string) {
    const entry = runs().find((r) => r.run_id === runId);
    if (!entry || running()) return;
    try {
      showArchivedRun(entry.run_id, await readRunReport(entry.report));
      setOpen(false);
    } catch (err) {
      setError(asAppError(err).message);
    }
  }

  const footer = () => {
    if (error()) return <span style={{ color: "var(--failed)" }}>{error()}</span>;
    if (running()) return "Showing a past run waits until this one ends.";
    if (runs().length === 0) return "No runs yet: run the tests to start a history.";
    return undefined;
  };

  return (
    <div style={{ position: "relative" }}>
      <IconButton title="Run history" active={open()} onClick={() => void toggle()}>
        {props.icon}
      </IconButton>
      <Show when={open()}>
        <Menu
          style={{ "min-width": "320px" }}
          value={runState.archiveRunId ?? undefined}
          onPick={(id) => void pick(id)}
          footer={footer()}
          items={runs().map((r) => ({
            label: formatStart(r.started_at),
            value: r.run_id,
            hint: runHint(r),
            icon: <StatusDot status={r.exit_code === 0 ? "passed" : "failed"} size={7} />,
          }))}
        />
      </Show>
    </div>
  );
}

/** `12/09 14:03:27`, in local time. */
export function formatStart(startedAt: string): string {
  const date = new Date(startedAt);
  if (Number.isNaN(date.getTime())) return startedAt;
  return date.toLocaleString(undefined, {
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

/** `12 steps`, `2 of 12 steps failed`, or why the run stopped. */
export function runHint(run: RunEntry): string {
  if (run.exit_code === 130) return "interrupted";
  if (run.exit_code === 2) return "configuration error";
  const steps = `${run.totals.steps} step${run.totals.steps === 1 ? "" : "s"}`;
  if (run.failed.steps === 0) return steps;
  return `${run.failed.steps} of ${steps} failed`;
}
