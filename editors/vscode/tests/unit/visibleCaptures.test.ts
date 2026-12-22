import { describe, it, expect } from "vitest";
import { collectVisibleCaptures } from "../../src/language/completion/captures";

const SOURCE = `name: Fixture
setup:
  - name: Authenticate
    request:
      method: POST
      url: "http://localhost/auth"
    capture:
      auth_token: "$.token"
      session_id: "$.sid"

tests:
  create_flow:
    steps:
      - name: Create user
        request:
          method: POST
          url: "http://localhost/users"
        capture:
          user_id: "$.id"
          created_at: "$.createdAt"
      - name: Verify user
        request:
          method: GET
          url: "http://localhost/users/1"
        capture:
          display_name: "$.name"
      - name: Delete user
        request:
          method: DELETE
          url: "http://localhost/users/1"
    teardown:
      - name: Purge user
        request:
          method: DELETE
          url: "http://localhost/purge"
        capture:
          purged: "$.ok"
      - name: Confirm purge
        request:
          method: GET
          url: "http://localhost/confirm"
  other_flow:
    steps:
      - name: Unrelated
        request:
          method: GET
          url: "http://localhost/ping"
        capture:
          pong: "$.pong"

teardown:
  - name: Clean up
    request:
      method: POST
      url: "http://localhost/cleanup"
    capture:
      cleaned: "$.n"
  - name: Report
    request:
      method: GET
      url: "http://localhost/report"
`;

function offsetOf(needle: string): number {
  const idx = SOURCE.indexOf(needle);
  if (idx < 0) {
    throw new Error(`needle not found in source: ${needle}`);
  }
  return idx;
}

describe("collectVisibleCaptures", () => {
  it("returns setup captures when cursor is outside any step", () => {
    // offset at the top of the document — before setup runs
    const captures = collectVisibleCaptures(SOURCE, 0);
    const names = captures.map((c) => c.name).sort();
    expect(names).toEqual(["auth_token", "session_id"]);
  });

  it("earlier setup steps are visible from later setup steps", () => {
    // Setup has only one step, so no earlier steps. Returns empty.
    const offset = offsetOf("http://localhost/auth");
    const captures = collectVisibleCaptures(SOURCE, offset);
    const names = captures.map((c) => c.name);
    expect(names).toEqual([]);
  });

  it("inside the first test step, only setup captures are visible", () => {
    const offset = offsetOf("http://localhost/users\"");
    const captures = collectVisibleCaptures(SOURCE, offset);
    const names = captures.map((c) => c.name).sort();
    expect(names).toEqual(["auth_token", "session_id"]);
  });

  it("inside the second test step, captures from step 0 are visible plus setup", () => {
    const offset = offsetOf("http://localhost/users/1\"");
    const captures = collectVisibleCaptures(SOURCE, offset);
    const names = captures.map((c) => c.name).sort();
    expect(names).toEqual(["auth_token", "created_at", "session_id", "user_id"]);
  });

  it("inside the third test step, captures from steps 0 and 1 are visible", () => {
    const offset = offsetOf("method: DELETE");
    const captures = collectVisibleCaptures(SOURCE, offset);
    const names = captures.map((c) => c.name).sort();
    expect(names).toEqual([
      "auth_token",
      "created_at",
      "display_name",
      "session_id",
      "user_id",
    ]);
  });

  it("captures from another test are not visible", () => {
    const offset = offsetOf("method: DELETE");
    const captures = collectVisibleCaptures(SOURCE, offset);
    expect(captures.find((c) => c.name === "pong")).toBeUndefined();
  });

  it("inside a sibling test, the first test's captures are not visible", () => {
    const offset = offsetOf("http://localhost/ping");
    const captures = collectVisibleCaptures(SOURCE, offset);
    const names = captures.map((c) => c.name).sort();
    expect(names).toEqual(["auth_token", "session_id"]);
  });

  it("inside a test's teardown, every capture of its steps is in scope", () => {
    const offset = offsetOf("http://localhost/purge");
    const captures = collectVisibleCaptures(SOURCE, offset);
    const names = captures.map((c) => c.name).sort();
    expect(names).toEqual([
      "auth_token",
      "created_at",
      "display_name",
      "session_id",
      "user_id",
    ]);
    expect(captures.find((c) => c.name === "user_id")?.testName).toBe("create_flow");
  });

  it("a test's teardown also sees its own earlier teardown steps", () => {
    const offset = offsetOf("http://localhost/confirm");
    const names = collectVisibleCaptures(SOURCE, offset).map((c) => c.name);
    expect(names).toContain("purged");
    expect(names).not.toContain("pong");
  });

  it("inside the file's teardown, only setup and earlier teardown captures are in scope", () => {
    // Tests work on copies of the setup captures: none reaches the
    // file's teardown.
    const first = collectVisibleCaptures(SOURCE, offsetOf("http://localhost/cleanup"));
    expect(first.map((c) => c.name).sort()).toEqual(["auth_token", "session_id"]);
    const second = collectVisibleCaptures(SOURCE, offsetOf("http://localhost/report"));
    expect(second.map((c) => c.name).sort()).toEqual(["auth_token", "cleaned", "session_id"]);
  });

  it("returns nothing for malformed YAML without throwing", () => {
    const broken = `name: "unclosed
tests:
  t:
    steps:
      - name: s
`;
    expect(() => collectVisibleCaptures(broken, 20)).not.toThrow();
    expect(collectVisibleCaptures(broken, 20)).toEqual([]);
  });
});

const CLEANUP = `name: Cleanup
after_each:
  - name: sweep
    request: { method: GET, url: "http://x/sweep" }
    capture: { swept: "$.n" }
  - name: sweep again
    request: { method: GET, url: "http://x/again" }
tests:
  main:
    steps:
      - name: create
        request: { method: POST, url: "http://x/create" }
        capture: { user_id: "$.id" }
        defer:
          - name: undo
            request: { method: GET, url: "http://x/undo" }
            capture: { undone: "$.ok" }
          - name: check
            request: { method: GET, url: "http://x/check" }
      - name: later
        request: { method: POST, url: "http://x/later" }
        capture: { later_id: "$.id" }
  other:
    steps:
      - name: read
        request: { method: GET, url: "http://x/read" }
        capture: { other_id: "$.id" }
`;

describe("collectVisibleCaptures in clean-up", () => {
  it.each([
    ["undo", ["user_id"]],
    ["check", ["undone", "user_id"]],
    ["later", ["user_id"]],
    ["sweep", ["later_id", "other_id", "user_id"]],
    ["again", ["later_id", "other_id", "swept", "user_id"]],
  ])("at /%s sees %j", (path, expected) => {
    const offset = CLEANUP.indexOf(`http://x/${path}"`);
    const names = collectVisibleCaptures(CLEANUP, offset).map((c) => c.name);
    expect(names.sort()).toEqual(expected);
  });
});
