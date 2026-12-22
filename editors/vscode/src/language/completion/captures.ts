import { LineCounter, parseDocument, isMap, isScalar, isSeq } from "yaml";
import type {
  Document as YAMLDocument,
  YAMLMap as YAMLMapType,
  YAMLSeq as YAMLSeqType,
} from "yaml";

export type CapturePhase = "setup" | "test" | "after_each" | "teardown";

/**
 * One capture variable declared by a prior step. `stepIndex` is 0-based
 * within the phase (setup / test). `phase` lets callers prefer setup
 * captures over same-test captures when naming collides, and adds
 * useful context to the completion UI.
 */
export interface VisibleCapture {
  name: string;
  stepIndex: number;
  /** A test's own teardown counts as `test`, with its `testName`. */
  phase: CapturePhase;
  testName?: string;
  stepName: string;
}

/**
 * Compute which captures are visible at a given byte offset in a Tarn
 * test file. Rules (matching the Rust runner):
 *
 *   * Setup captures are visible from every step in every test.
 *   * Within a test, captures from strictly earlier steps are visible.
 *   * A test's own `teardown:` sees every capture of its test's steps,
 *     and those of its earlier teardown steps.
 *   * `after_each:` runs after every test, so it sees the captures of all
 *     of them, and its own earlier ones.
 *   * A step in a `defer:` also sees those of the step that defers it and
 *     of the deferred ones before it.
 *   * The file's `teardown:` sees the setup captures and its own earlier
 *     ones: each test works on a copy, so test captures never reach it.
 *   * Captures from the same step, later steps, or other tests are not.
 *
 * Parses the YAML via the shared `yaml` library and walks the CST so
 * we do not need to keep a separate AST in sync with the workspace
 * index.
 */
export function collectVisibleCaptures(
  source: string,
  offset: number,
): VisibleCapture[] {
  const lineCounter = new LineCounter();
  let doc: YAMLDocument.Parsed;
  try {
    doc = parseDocument(source, { lineCounter, keepSourceTokens: false });
  } catch {
    return [];
  }
  if (doc.errors.length > 0) {
    return [];
  }
  const root = doc.contents;
  if (!isMap(root)) {
    return [];
  }

  const cursor = locateCursor(root, offset);
  return [...capturesOfSection(root, cursor), ...cursor.deferred];
}

function capturesOfSection(
  root: YAMLMapType,
  { testName, stepIndex, location }: CursorInfo,
): VisibleCapture[] {
  const setupCaptures = collectStepSequence(root, "setup", "setup", undefined);

  if (location === "outside") {
    return setupCaptures;
  }

  if (location === "setup") {
    return setupCaptures.filter((c) => c.stepIndex < stepIndex);
  }

  if (location === "flat-steps") {
    // Simple-format file: `steps:` at the root. The whole document is
    // one pseudo-test; setup captures plus prior steps are visible.
    const flatCaptures = collectStepSequence(
      root,
      "steps",
      "test",
      undefined,
    );
    return [
      ...setupCaptures,
      ...flatCaptures.filter((c) => c.stepIndex < stepIndex),
    ];
  }

  if (location === "test" && testName) {
    const testsNode = getMapValue(root, "tests");
    if (isMap(testsNode)) {
      const testValue = getMapValue(testsNode, testName);
      if (isMap(testValue)) {
        const testCaptures = collectStepSequence(
          testValue,
          "steps",
          "test",
          testName,
        );
        return [
          ...setupCaptures,
          ...testCaptures.filter((c) => c.stepIndex < stepIndex),
        ];
      }
    }
    return setupCaptures;
  }

  if (location === "test-teardown" && testName) {
    const testsNode = getMapValue(root, "tests");
    const testValue = isMap(testsNode) ? getMapValue(testsNode, testName) : undefined;
    if (isMap(testValue)) {
      return [
        ...setupCaptures,
        ...collectStepSequence(testValue, "steps", "test", testName),
        ...collectStepSequence(testValue, "teardown", "test", testName).filter(
          (c) => c.stepIndex < stepIndex,
        ),
      ];
    }
    return setupCaptures;
  }

  if (location === "after_each") {
    const captures = [
      ...setupCaptures,
      ...collectStepSequence(root, "steps", "test", undefined),
    ];
    const testsNode = getMapValue(root, "tests");
    for (const { key, value } of isMap(testsNode) ? testsNode.items : []) {
      if (!isScalar(key) || !isMap(value)) continue;
      const name = String(key.value);
      captures.push(
        ...collectStepSequence(value, "steps", "test", name),
        ...collectStepSequence(value, "teardown", "test", name),
      );
    }
    captures.push(
      ...collectStepSequence(root, "after_each", "after_each", undefined).filter(
        (c) => c.stepIndex < stepIndex,
      ),
    );
    return captures;
  }

  if (location === "teardown") {
    return [
      ...setupCaptures,
      ...collectStepSequence(root, "teardown", "teardown", undefined).filter(
        (c) => c.stepIndex < stepIndex,
      ),
    ];
  }

  return setupCaptures;
}

type CursorLocation =
  | "outside"
  | "setup"
  | "flat-steps"
  | "test"
  | "test-teardown"
  | "after_each"
  | "teardown";

interface CursorInfo {
  location: CursorLocation;
  testName?: string;
  /** The first step of the section whose captures the cursor cannot see. */
  stepIndex: number;
  /** In a `defer:`, the captures of the deferred steps before the cursor. */
  deferred: VisibleCapture[];
}

function locateCursor(root: YAMLMapType, offset: number): CursorInfo {
  const found =
    locateIn(root, "setup", "setup", offset) ??
    locateIn(root, "steps", "flat-steps", offset);
  if (found) {
    return found;
  }

  const testsNode = getMapValue(root, "tests");
  for (const { key, value } of isMap(testsNode) ? testsNode.items : []) {
    if (!isScalar(key) || !isMap(value)) continue;
    const name = String(key.value);
    const inTest =
      locateIn(value, "steps", "test", offset, name) ??
      locateIn(value, "teardown", "test-teardown", offset, name);
    if (inTest) {
      return inTest;
    }
  }

  return (
    locateIn(root, "after_each", "after_each", offset) ??
    locateIn(root, "teardown", "teardown", offset) ?? {
      location: "outside",
      stepIndex: 0,
      deferred: [],
    }
  );
}

const PHASE_OF: Record<Exclude<CursorLocation, "outside">, CapturePhase> = {
  setup: "setup",
  "flat-steps": "test",
  test: "test",
  "test-teardown": "test",
  after_each: "after_each",
  teardown: "teardown",
};

/** The step of the sequence `parent[key]` that contains `offset`. */
function locateIn(
  parent: YAMLMapType,
  key: string,
  location: Exclude<CursorLocation, "outside">,
  offset: number,
  testName?: string,
): CursorInfo | undefined {
  const steps = getMapValue(parent, key);
  const stepIndex = isSeq(steps)
    ? indexOfStepContainingOffset(steps, offset)
    : undefined;
  if (!isSeq(steps) || stepIndex === undefined) {
    return undefined;
  }
  const step = steps.items[stepIndex];
  const defer = isMap(step) ? getMapValue(step, "defer") : undefined;
  const deferIndex = isSeq(defer)
    ? indexOfStepContainingOffset(defer, offset)
    : undefined;
  if (!isMap(step) || deferIndex === undefined) {
    return { location, testName, stepIndex, deferred: [] };
  }
  return {
    location,
    testName,
    // Deferred steps run once the step that defers them has its captures.
    stepIndex: stepIndex + 1,
    deferred: collectStepSequence(
      step,
      "defer",
      PHASE_OF[location],
      testName,
    ).filter((c) => c.stepIndex < deferIndex),
  };
}

function indexOfStepContainingOffset(
  seq: YAMLSeqType,
  offset: number,
): number | undefined {
  const seqRange = getNodeRange(seq);
  if (!seqRange) {
    return undefined;
  }
  const [seqStart, , seqNodeEnd] = seqRange;
  const seqEnd = seqNodeEnd ?? seqRange[1];
  if (offset < seqStart || offset >= seqEnd) {
    // Offset is outside the whole sequence — not our responsibility.
    return undefined;
  }

  const items = seq.items;
  if (items.length === 0) {
    return undefined;
  }

  // For each item, claim the half-open range [item.start, nextItem.start)
  // so lines that belong to item i (like its request/assert/capture
  // sub-blocks) resolve to i even though nodeEnd may report an earlier
  // offset. The final item claims everything up to the sequence end.
  for (let i = 0; i < items.length; i++) {
    const range = getNodeRange(items[i]);
    if (!range) continue;
    const [start] = range;
    const next = items[i + 1];
    const nextRange = next ? getNodeRange(next) : undefined;
    const effectiveEnd = nextRange ? nextRange[0] : seqEnd;
    if (offset >= start && offset < effectiveEnd) {
      return i;
    }
    if (i === 0 && offset < start) {
      return undefined;
    }
  }
  return undefined;
}

function collectStepSequence(
  parent: YAMLMapType,
  key: string,
  phase: VisibleCapture["phase"],
  testName: string | undefined,
): VisibleCapture[] {
  const value = getMapValue(parent, key);
  if (!isSeq(value)) {
    return [];
  }
  const captures: VisibleCapture[] = [];
  value.items.forEach((item, index) => {
    if (!isMap(item)) return;
    const stepName = getScalarString(item, "name") ?? `step ${index + 1}`;
    const captureBlock = getMapValue(item, "capture");
    if (!isMap(captureBlock)) return;
    for (const pair of captureBlock.items) {
      if (!isScalar(pair.key)) continue;
      const name = String(pair.key.value);
      captures.push({
        name,
        stepIndex: index,
        phase,
        testName,
        stepName,
      });
    }
  });
  return captures;
}

function getMapValue(map: YAMLMapType, key: string): unknown {
  for (const pair of map.items) {
    if (isScalar(pair.key) && pair.key.value === key) {
      return pair.value;
    }
  }
  return undefined;
}

function getScalarString(map: YAMLMapType, key: string): string | undefined {
  const value = getMapValue(map, key);
  if (isScalar(value)) {
    return typeof value.value === "string" ? value.value : String(value.value);
  }
  return undefined;
}

function getNodeRange(node: unknown): [number, number, number | undefined] | undefined {
  if (!node || typeof node !== "object") return undefined;
  const r = (node as { range?: [number, number, number] }).range;
  if (!r) return undefined;
  return [r[0], r[1], r[2]];
}

// ---------------------------------------------------------------------------
// Capture symbol index (definition / references / rename)
// ---------------------------------------------------------------------------

/**
 * A single `capture: { name: ... }` declaration in a test file. Byte
 * offsets point at the scalar key node so providers can turn them into
 * VS Code ranges via `document.positionAt`.
 */
export interface CaptureDeclaration {
  name: string;
  phase: CapturePhase;
  testName?: string;
  stepIndex: number;
  stepName: string;
  /** Byte offset range of the capture key node (the `name:` scalar). */
  keyStart: number;
  keyEnd: number;
}

/**
 * Searchable index of every capture declaration in a file. Returned by
 * `buildCaptureIndex` and consumed by definition / references / rename
 * providers.
 */
export interface CaptureIndex {
  readonly declarations: readonly CaptureDeclaration[];
  findDeclarationAt(offset: number): CaptureDeclaration | undefined;
  findByName(name: string): CaptureDeclaration[];
}

/**
 * Walk a Tarn YAML file's CST and collect every capture declaration
 * (from setup, flat steps, named tests and their own teardowns,
 * `after_each`, the file's teardown, and the steps they defer). Returns
 * `undefined` when the document has parse errors so callers can bail
 * out before offering a broken rename.
 */
export function buildCaptureIndex(source: string): CaptureIndex | undefined {
  let doc: YAMLDocument.Parsed;
  try {
    doc = parseDocument(source, { keepSourceTokens: false });
  } catch {
    return undefined;
  }
  if (doc.errors.length > 0) {
    return undefined;
  }
  const root = doc.contents;
  if (!isMap(root)) {
    return undefined;
  }

  const declarations: CaptureDeclaration[] = [];

  const collectStepCaptures = (
    stepsNode: unknown,
    phase: CapturePhase,
    testName: string | undefined,
  ): void => {
    if (!isSeq(stepsNode)) return;
    stepsNode.items.forEach((item, index) => {
      if (!isMap(item)) return;
      const stepName = getScalarString(item, "name") ?? `step ${index + 1}`;
      collectStepCaptures(getMapValue(item, "defer"), phase, testName);
      const captureBlock = getMapValue(item, "capture");
      if (!isMap(captureBlock)) return;
      for (const pair of captureBlock.items) {
        if (!isScalar(pair.key)) continue;
        const name = String(pair.key.value);
        const range = getNodeRange(pair.key);
        if (!range) continue;
        declarations.push({
          name,
          phase,
          testName,
          stepIndex: index,
          stepName,
          keyStart: range[0],
          keyEnd: range[1],
        });
      }
    });
  };

  collectStepCaptures(getMapValue(root, "setup"), "setup", undefined);
  collectStepCaptures(getMapValue(root, "steps"), "test", undefined);

  const testsNode = getMapValue(root, "tests");
  if (isMap(testsNode)) {
    for (const pair of testsNode.items) {
      if (!isScalar(pair.key)) continue;
      const testName = String(pair.key.value);
      const value = pair.value;
      if (!isMap(value)) continue;
      collectStepCaptures(getMapValue(value, "steps"), "test", testName);
      collectStepCaptures(getMapValue(value, "teardown"), "test", testName);
    }
  }

  collectStepCaptures(getMapValue(root, "after_each"), "after_each", undefined);
  collectStepCaptures(getMapValue(root, "teardown"), "teardown", undefined);

  return {
    declarations,
    findDeclarationAt(offset: number): CaptureDeclaration | undefined {
      return declarations.find(
        (d) => offset >= d.keyStart && offset < d.keyEnd,
      );
    },
    findByName(name: string): CaptureDeclaration[] {
      return declarations.filter((d) => d.name === name);
    },
  };
}

/**
 * Regex-scan a document for every `{{ capture.NAME }}` reference.
 * Returns byte-offset ranges for the identifier portion only (not the
 * `{{` / `}}` punctuation) so providers can highlight the renameable
 * word precisely. `nameFilter` narrows results to a single name.
 */
export interface CaptureReference {
  name: string;
  nameStart: number;
  nameEnd: number;
}

export function findCaptureReferences(
  source: string,
  nameFilter?: string,
): CaptureReference[] {
  const pattern = /\{\{\s*capture\.([A-Za-z_][A-Za-z0-9_]*)\s*\}\}/g;
  const results: CaptureReference[] = [];
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(source)) !== null) {
    const fullMatch = match[0];
    const name = match[1];
    if (nameFilter && nameFilter !== name) {
      continue;
    }
    // Offset of the identifier inside the match: skip the `{{`, any
    // whitespace, and the `capture.` prefix.
    const identifierOffsetInMatch = fullMatch.indexOf(name);
    const nameStart = match.index + identifierOffsetInMatch;
    const nameEnd = nameStart + name.length;
    results.push({ name, nameStart, nameEnd });
  }
  return results;
}
