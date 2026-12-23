import { z } from "zod";

// Mirrors `failureCategory` / `errorCode` in schemas/v1/report.json
// (a unit test keeps them equal): a value missing here would make
// `parseReport` reject the whole report.
export const failureCategory = z.enum([
  "assertion_failed",
  "response_shape_mismatch",
  "connection_error",
  "timeout",
  "parse_error",
  "capture_error",
  "unresolved_template",
  "skipped_due_to_failed_capture",
  "skipped_due_to_fail_fast",
  "skipped_by_condition",
  "skipped_by_policy",
  "skipped_by_mark",
  "skipped_due_to_interrupt",
  "command_failed",
  "auth_failed",
]);

/**
 * Categories of a step that did not run by intent: an `if:` / `unless:`
 * skip, a test marked `skip:` or left out by `only:`, a `command:` step
 * without `--allow-exec`. Such a step is reported `PASSED`.
 */
const INTENTIONAL_SKIPS: ReadonlySet<string> = new Set([
  "skipped_by_condition",
  "skipped_by_policy",
  "skipped_by_mark",
]);

export function isIntentionalSkip(category: string | undefined): boolean {
  return category !== undefined && INTENTIONAL_SKIPS.has(category);
}

export const errorCode = z.enum([
  "assertion_mismatch",
  "capture_extraction_failed",
  "poll_condition_not_met",
  "request_timed_out",
  "connection_refused",
  "dns_resolution_failed",
  "tls_verification_failed",
  "redirect_limit_exceeded",
  "network_error",
  "interpolation_failed",
  "validation_failed",
  "configuration_error",
  "parse_error",
  "skipped_dependency",
  "command_failed",
  "auth_failed",
  "interrupted",
]);

export const statusEnum = z.enum(["PASSED", "FAILED"]);

// Tarn T55 (NAZ-260) added optional `location` metadata on every
// step and assertion detail that maps back to a YAML operator key.
// Line and column are 1-based; `file` matches the path tarn prints
// in other report fields. The field is optional because older Tarn
// versions omit it and because `include:`-expanded steps degrade
// cleanly to `location: None`.
export const locationSchema = z.object({
  file: z.string(),
  line: z.number().int().positive(),
  column: z.number().int().positive(),
});

export type Location = z.infer<typeof locationSchema>;

// Tarn's JSON reporter emits one shape for `assertions.details[]`
// (both passes and failures, each with `passed: bool`) and another
// shape for `assertions.failures[]` (failed entries only — `passed`
// is omitted because it is always false). Both shapes also emit
// `diff: null` when there is no structural diff. Accept both so the
// extension can parse a report that contains at least one failing
// step without the whole payload bouncing at the schema gate.
const assertionDetailSchema = z.object({
  assertion: z.string(),
  passed: z.boolean().optional(),
  expected: z.string().optional(),
  actual: z.string().optional(),
  message: z.string().optional(),
  diff: z.string().nullish(),
  location: locationSchema.optional(),
});

const assertionsSchema = z.object({
  total: z.number(),
  passed: z.number(),
  failed: z.number(),
  details: z.array(assertionDetailSchema).optional(),
  failures: z.array(assertionDetailSchema).optional(),
});

const requestSchema = z.object({
  method: z.string(),
  url: z.string(),
  headers: z.record(z.string(), z.string()).optional(),
  body: z.unknown().optional(),
  /** A `body_file` sent byte for byte (non-JSON Content-Type); `body` is null. */
  body_file: z.object({ path: z.string(), bytes: z.number() }).optional(),
});

const responseSchema = z.object({
  status: z.number(),
  headers: z.record(z.string(), z.string()).optional(),
  body: z.unknown().optional(),
});

export const stepResultSchema = z.object({
  name: z.string(),
  status: statusEnum,
  duration_ms: z.number(),
  response_status: z.number().optional(),
  response_summary: z.string().optional(),
  captures_set: z.array(z.string()).optional(),
  assertions: assertionsSchema.optional(),
  failure_category: failureCategory.optional(),
  error_code: errorCode.optional(),
  remediation_hints: z.array(z.string()).optional(),
  location: locationSchema.optional(),
  request: requestSchema.optional(),
  response: responseSchema.optional(),
});

/**
 * Where a step runs: the file's setup, a test's steps, a test's own
 * `teardown:`, or the file's teardown.
 */
export type StepPhase = "setup" | "test" | "test_teardown" | "teardown";

export const testResultSchema = z.object({
  name: z.string(),
  description: z.string().nullable().optional(),
  status: statusEnum,
  duration_ms: z.number(),
  steps: z.array(stepResultSchema),
  /** The test's own `teardown:` steps; absent when it has none. */
  teardown: z.array(stepResultSchema).optional(),
  captures: z.record(z.string(), z.unknown()).optional(),
});

export const fileResultSchema = z.object({
  file: z.string(),
  name: z.string(),
  status: statusEnum,
  duration_ms: z.number(),
  summary: z.object({
    total: z.number(),
    passed: z.number(),
    failed: z.number(),
  }),
  setup: z.array(stepResultSchema).optional(),
  tests: z.array(testResultSchema),
  teardown: z.array(stepResultSchema).optional(),
});

export const reportSchema = z.object({
  schema_version: z.number().optional(),
  version: z.string().optional(),
  timestamp: z.string().optional(),
  duration_ms: z.number(),
  files: z.array(fileResultSchema),
  summary: z.object({
    files: z.number(),
    tests: z.number(),
    steps: z.object({
      total: z.number(),
      passed: z.number(),
      failed: z.number(),
    }),
    status: statusEnum,
  }),
});

export type Report = z.infer<typeof reportSchema>;
export type FileResult = z.infer<typeof fileResultSchema>;
export type TestResult = z.infer<typeof testResultSchema>;
export type StepResult = z.infer<typeof stepResultSchema>;
export type AssertionDetail = z.infer<typeof assertionDetailSchema>;

export function parseReport(raw: string): Report {
  const json = JSON.parse(raw);
  return reportSchema.parse(json);
}

/**
 * The `tarn-mcp` `tarn_run` reply for `report_mode: "full"`: the run's
 * exit code and the same report `tarn run --format json` prints, in an
 * envelope that also names the run and its artifacts.
 */
const mcpRunResponseSchema = z.object({
  exit_code: z.number().int(),
  report_mode: z.literal("full"),
  report: reportSchema,
});

export type McpRunResponse = z.infer<typeof mcpRunResponseSchema>;

export function parseMcpRunResponse(payload: unknown): McpRunResponse {
  return mcpRunResponseSchema.parse(payload);
}

const validateErrorSchema = z.object({
  message: z.string(),
  line: z.number().int().nonnegative().optional(),
  column: z.number().int().nonnegative().optional(),
});

const validateFileSchema = z.object({
  file: z.string(),
  valid: z.boolean(),
  errors: z.array(validateErrorSchema),
});

export const validateReportSchema = z.object({
  files: z.array(validateFileSchema),
  error: z.string().optional(),
});

export type ValidateReport = z.infer<typeof validateReportSchema>;
export type ValidateFileResult = z.infer<typeof validateFileSchema>;
export type ValidateError = z.infer<typeof validateErrorSchema>;

export function parseValidateReport(raw: string): ValidateReport {
  const json = JSON.parse(raw);
  return validateReportSchema.parse(json);
}

const latencyStatsSchema = z.object({
  min_ms: z.number(),
  max_ms: z.number(),
  mean_ms: z.number(),
  median_ms: z.number(),
  p95_ms: z.number(),
  p99_ms: z.number(),
  stdev_ms: z.number(),
});

const benchGateSchema = z.object({
  name: z.string(),
  expected: z.string().optional(),
  actual: z.string().optional(),
  passed: z.boolean(),
  message: z.string().optional(),
});

export const benchResultSchema = z.object({
  step_name: z.string(),
  method: z.string(),
  url: z.string(),
  concurrency: z.number(),
  ramp_up_ms: z.number().nullable().optional(),
  total_requests: z.number(),
  successful: z.number(),
  failed: z.number(),
  error_rate: z.number(),
  total_duration_ms: z.number(),
  throughput_rps: z.number(),
  latency: latencyStatsSchema,
  timings: z
    .object({
      total: latencyStatsSchema.optional(),
      ttfb: latencyStatsSchema.optional(),
      body_read: latencyStatsSchema.optional(),
      connect: latencyStatsSchema.nullable().optional(),
      tls: latencyStatsSchema.nullable().optional(),
    })
    .optional(),
  status_codes: z.record(z.string(), z.number()).optional(),
  errors: z.array(z.string()).optional(),
  gates: z.array(benchGateSchema).optional(),
  passed_gates: z.boolean().optional(),
  /** The verdict of the run: gates and failed requests. Since Tarn 0.16. */
  passed: z.boolean().optional(),
});

export type BenchResult = z.infer<typeof benchResultSchema>;
export type BenchGate = z.infer<typeof benchGateSchema>;

export function parseBenchResult(raw: string): BenchResult {
  const json = JSON.parse(raw);
  return benchResultSchema.parse(json);
}

// Tarn T57 (NAZ-261) added scoped `tarn list --file PATH --format json`,
// which returns the same top-level envelope as the unscoped list but
// contains exactly one `files[]` entry. The per-file shape for a
// well-parsed YAML is:
//   { file, name, tags, setup[], steps[], tests[], after_each[], teardown[] }
// where every step and test carries `{ name }` (tests additionally
// expose `description` and their own `steps[]` / `tags[]`, and
// `teardown[]` when they have one).
//
// When Tarn cannot parse a scoped path it emits a degraded file
// entry of the shape `{ file, error }` with no `name` / `setup` /
// `steps` / `tests` / `teardown` fields. We deliberately model both
// shapes in a single schema (with arrays and `name` optional) so the
// extension can differentiate a "file-level Tarn parse error" (fall
// back to the client YAML AST for this one file, keep scoped
// discovery enabled for the rest of the session) from a "binary
// missing or completely wrong shape" (disable scoped discovery and
// degrade to AST globally).
const scopedListStepSchema = z.object({
  name: z.string(),
});

const scopedListTestSchema = z.object({
  name: z.string(),
  description: z.string().nullable().optional(),
  tags: z.array(z.string()).optional(),
  steps: z.array(scopedListStepSchema),
  /** The test's own `teardown:` steps; absent when it has none. */
  teardown: z.array(scopedListStepSchema).optional(),
  /** For a case of a parameterized test, the name it is written under. */
  case_of: z.string().optional(),
});

export const scopedListFileSchema = z.object({
  file: z.string(),
  name: z.string().optional(),
  tags: z.array(z.string()).optional(),
  setup: z.array(scopedListStepSchema).optional(),
  steps: z.array(scopedListStepSchema).optional(),
  tests: z.array(scopedListTestSchema).optional(),
  /** Absent when the file has none, or before Tarn 0.16. */
  after_each: z.array(scopedListStepSchema).optional(),
  teardown: z.array(scopedListStepSchema).optional(),
  /** Present when Tarn rejected the scoped file at parse time. */
  error: z.string().optional(),
});

export const scopedListResultSchema = z.object({
  files: z.array(scopedListFileSchema),
  /** Top-level error envelope for command-level failures (e.g., missing config). */
  error: z.string().optional(),
});

export type ScopedListFile = z.infer<typeof scopedListFileSchema>;
export type ScopedListStep = z.infer<typeof scopedListStepSchema>;
export type ScopedListTest = z.infer<typeof scopedListTestSchema>;
export type ScopedListResult = z.infer<typeof scopedListResultSchema>;

/**
 * Strictly-validated scoped list file entry used by consumers after
 * `listFile` has already asserted that none of the authoritative
 * fields are missing. Separating the strict shape from the raw zod
 * inference lets the schema stay permissive enough to accept Tarn's
 * per-file error envelope while keeping the downstream merge
 * function free of redundant `undefined` checks.
 */
export interface ScopedListFileStrict {
  readonly file: string;
  readonly name: string;
  readonly tags?: readonly string[];
  readonly setup: ReadonlyArray<ScopedListStep>;
  readonly steps: ReadonlyArray<ScopedListStep>;
  readonly tests: ReadonlyArray<ScopedListTest>;
  readonly after_each?: ReadonlyArray<ScopedListStep>;
  readonly teardown: ReadonlyArray<ScopedListStep>;
}

export function parseScopedListResult(raw: string): ScopedListResult {
  const json = JSON.parse(raw);
  return scopedListResultSchema.parse(json);
}

const envEntrySchema = z.object({
  name: z.string(),
  source_file: z.string(),
  vars: z.record(z.string(), z.string()),
});

export const envReportSchema = z.object({
  project_root: z.string().optional(),
  default_env_file: z.string().optional(),
  environments: z.array(envEntrySchema),
});

export type EnvReport = z.infer<typeof envReportSchema>;
export type EnvEntry = z.infer<typeof envEntrySchema>;

export function parseEnvReport(raw: string): EnvReport {
  const json = JSON.parse(raw);
  return envReportSchema.parse(json);
}
