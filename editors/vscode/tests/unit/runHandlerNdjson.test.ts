import { describe, expect, it } from "vitest";
import * as vscode from "vscode";
import { handleNdjsonEvent } from "../../src/testing/runHandler";
import { ids } from "../../src/testing/discovery";
import type { ParsedFile } from "../../src/workspace/WorkspaceIndex";
import type { NdjsonEvent } from "../../src/backend/TarnBackend";

function fakeRun() {
  const calls: string[] = [];
  const run = {
    appendOutput: (text: string) => calls.push(`output ${text.trim()}`),
    started: (item: { id: string }) => calls.push(`started ${item.id}`),
    passed: (item: { id: string }) => calls.push(`passed ${item.id}`),
    skipped: (item: { id: string }) => calls.push(`skipped ${item.id}`),
  } as unknown as vscode.TestRun;
  return { run, calls };
}

const uri = vscode.Uri.file("/ws/tests/users.tarn.yaml");
const parsedByPath = new Map<string, ParsedFile>([
  [uri.fsPath, { uri } as unknown as ParsedFile],
]);
const stepId = ids.step(uri, "login", 1);
const itemsById = new Map<string, vscode.TestItem>([
  [stepId, { id: stepId } as unknown as vscode.TestItem],
]);

function stepStarted(overrides: Partial<NdjsonEvent & { event: "step_started" }> = {}): NdjsonEvent {
  return {
    event: "step_started",
    file: "tests/users.tarn.yaml",
    phase: "test",
    test: "login",
    step: "POST /session",
    step_index: 1,
    ...overrides,
  } as NdjsonEvent;
}

function handle(event: NdjsonEvent) {
  const { run, calls } = fakeRun();
  handleNdjsonEvent(event, run, parsedByPath, itemsById, new Set(), new Set());
  return calls;
}

describe("handleNdjsonEvent step_started", () => {
  it("marks the step running when it starts", () => {
    expect(handle(stepStarted())).toEqual([`started ${stepId}`]);
  });

  it("ignores setup and teardown steps, which have no test item", () => {
    expect(handle(stepStarted({ phase: "setup", test: "" }))).toEqual([]);
    expect(handle(stepStarted({ phase: "teardown", test: "" }))).toEqual([]);
  });

  it("ignores steps of files and tests it does not know", () => {
    expect(handle(stepStarted({ file: "tests/other.tarn.yaml" }))).toEqual([]);
    expect(handle(stepStarted({ step_index: 7 }))).toEqual([]);
  });
});

describe("handleNdjsonEvent step_finished", () => {
  it("writes a test teardown step as an output line naming its test", () => {
    const calls = handle({
      event: "step_finished",
      file: "tests/users.tarn.yaml",
      phase: "test_teardown",
      test: "login",
      step: "DELETE /session",
      step_index: 1,
      status: "PASSED",
      duration_ms: 4,
    });
    // Index 1 of the test's teardown is not the test's step 1.
    expect(calls).toEqual(["output [tarn]   ✓ login teardown: DELETE /session (4ms)"]);
  });
});

describe("handleNdjsonEvent step_finished for a skipped step", () => {
  it("marks a step skipped on purpose as skipped, not passed", () => {
    const calls = handle({
      event: "step_finished",
      file: "tests/users.tarn.yaml",
      phase: "test",
      test: "login",
      step: "POST /session",
      step_index: 1,
      status: "PASSED",
      duration_ms: 0,
      failure_category: "skipped_by_mark",
    });
    expect(calls.filter((c) => !c.startsWith("output"))).toEqual([
      `started ${stepId}`,
      `skipped ${stepId}`,
    ]);
  });
});
