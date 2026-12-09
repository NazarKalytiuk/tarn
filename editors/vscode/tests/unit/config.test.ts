import { describe, it, expect, beforeEach } from "vitest";
import * as vscodeMock from "./__mocks__/vscode";
import { readConfig, type TarnConfig } from "../../src/config";
import manifest from "../../package.json";

/**
 * `readConfig` repeats each setting's default for when VS Code has no
 * value; it must be the default `package.json` declares, or the
 * extension behaves differently from what the Settings UI shows.
 */
const SETTING_OF: Record<keyof TarnConfig, string> = {
  binaryPath: "tarn.binaryPath",
  testFileGlob: "tarn.testFileGlob",
  excludeGlobs: "tarn.excludeGlobs",
  defaultEnvironment: "tarn.defaultEnvironment",
  defaultTags: "tarn.defaultTags",
  parallel: "tarn.parallel",
  jsonMode: "tarn.jsonMode",
  requestTimeoutMs: "tarn.requestTimeoutMs",
  showCodeLens: "tarn.showCodeLens",
  statusBarEnabled: "tarn.statusBar.enabled",
  validateOnSave: "tarn.validateOnSave",
  notificationsFailure: "tarn.notifications.failure",
  cookieJarMode: "tarn.cookieJarMode",
};

function declaredDefault(setting: string): unknown {
  const configuration = manifest.contributes.configuration as unknown;
  const sections = Array.isArray(configuration) ? configuration : [configuration];
  for (const section of sections as { properties: Record<string, { default?: unknown }> }[]) {
    if (setting in section.properties) {
      return section.properties[setting].default;
    }
  }
  throw new Error(`package.json declares no setting ${setting}`);
}

describe("readConfig defaults", () => {
  beforeEach(() => {
    vscodeMock.__setMockConfig({});
  });

  it.each(Object.entries(SETTING_OF) as [keyof TarnConfig, string][])(
    "%s is the default package.json declares for %s",
    (field, setting) => {
      expect(readConfig()[field]).toEqual(declaredDefault(setting));
    },
  );

  it("runs files one at a time unless asked, as tarn does", () => {
    expect(readConfig().parallel).toBe(false);
  });
});
