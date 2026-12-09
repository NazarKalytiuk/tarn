import { open } from "@tauri-apps/plugin-dialog";
import { asAppError, discoverTests, listEnvironments } from "../ipc";
import { applyDiscovery, projectState, setProjectState } from "../stores/project";
import { rememberProject } from "../stores/recent";
import { appendLog } from "../stores/run";
import { setActiveEnv, setEnvironments, toolbarState } from "../stores/toolbar";

/**
 * Visual surfaces for opening a project live in the Titlebar and the
 * EmptyState component (per the design handoff). This file holds the
 * actions they share.
 */

export async function openProjectAtPath(path: string): Promise<void> {
  setProjectState({ path, loading: true, error: null });
  try {
    await loadProject(path);
    setProjectState("loading", false);
    await rememberProject(path);
  } catch (err) {
    setProjectState({ loading: false, error: asAppError(err) });
  }
}

/**
 * Re-read the open project's tests and environments, so edits made
 * since it was opened show up. A failure (a file mid-edit that does not
 * parse, say) keeps the tree as it was and is logged.
 */
export async function refreshProject(): Promise<void> {
  const path = projectState.path;
  if (!path || projectState.loading || projectState.error) return;
  try {
    await loadProject(path);
  } catch (err) {
    appendLog(`[warn] could not refresh the test list: ${asAppError(err).message}`);
  }
}

async function loadProject(path: string): Promise<void> {
  const [discovery, envs] = await Promise.all([
    discoverTests(path),
    listEnvironments(path),
  ]);
  if (projectState.path !== path) return;
  applyDiscovery(discovery);
  setEnvironments(envs);
  const active = toolbarState.activeEnv;
  if (active !== null && !envs.some((e) => e.name === active)) setActiveEnv(null);
}

export async function pickProject(): Promise<void> {
  const selected = await open({ directory: true, multiple: false });
  if (typeof selected !== "string") return;
  await openProjectAtPath(selected);
}
