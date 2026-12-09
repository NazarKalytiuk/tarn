import { describe, it, expect, beforeEach } from "vitest";
import * as vscode from "vscode";
import { __setMockConfig, Uri } from "./__mocks__/vscode";
import { TestCodeLensProvider } from "../../src/codelens/TestCodeLensProvider";
import { ids } from "../../src/testing/discovery";
import type { WorkspaceIndex, ParsedFile } from "../../src/workspace/WorkspaceIndex";
import type { TestRange } from "../../src/workspace/YamlAst";

const at = (line: number): vscode.Range =>
  new vscode.Range(new vscode.Position(line, 0), new vscode.Position(line, 8));

function lensesFor(tests: TestRange[]): Array<{ line: number; title: string; target: unknown }> {
  const uri = Uri.file("/ws/users.tarn.yaml");
  const parsed = {
    uri,
    ranges: { fileName: "users", fileNameRange: undefined, tests, setup: [], teardown: [] },
  } as unknown as ParsedFile;
  const index = {
    get: () => parsed,
    onDidChange: () => ({ dispose: () => undefined }),
  } as unknown as WorkspaceIndex;
  const lenses = new TestCodeLensProvider(index).provideCodeLenses(
    { uri } as unknown as vscode.TextDocument,
    {} as vscode.CancellationToken,
  ) as vscode.CodeLens[];
  return lenses.map((lens) => ({
    line: lens.range.start.line,
    title: lens.command?.title ?? "",
    target: lens.command?.arguments?.[0],
  }));
}

describe("TestCodeLensProvider", () => {
  beforeEach(() => __setMockConfig({}));

  it("gives each case of a parameterized test one Run lens named by its parameters", () => {
    const uri = Uri.file("/ws/users.tarn.yaml");
    const step = { index: 0, name: "POST /users", nameRange: at(9) };
    const lenses = lensesFor([
      {
        name: "create [role=admin]",
        caseOf: "create",
        description: null,
        nameRange: at(3),
        steps: [step],
      },
      {
        name: "create [role=guest]",
        caseOf: "create",
        description: null,
        nameRange: at(3),
        steps: [step],
      },
      { name: "plain", description: null, nameRange: at(12), steps: [{ ...step, nameRange: at(14) }] },
    ]);
    expect(lenses).toEqual([
      { line: 3, title: "$(play) Run [role=admin]", target: ids.test(uri as never, "create [role=admin]") },
      { line: 3, title: "$(play) Run [role=guest]", target: ids.test(uri as never, "create [role=guest]") },
      { line: 12, title: "$(play) Run", target: ids.test(uri as never, "plain") },
      { line: 12, title: "$(debug-alt-small) Dry Run", target: ids.test(uri as never, "plain") },
      { line: 14, title: "$(play) Run step", target: ids.step(uri as never, "plain", 0) },
    ]);
  });
});
