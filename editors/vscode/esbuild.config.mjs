import { builtinModules } from "node:module";
import { build, context } from "esbuild";

const watch = process.argv.includes("--watch");

// The VSIX is packaged with `vsce package --no-dependencies`, so it
// ships no `node_modules`: everything the extension loads at runtime
// must be in `out/extension.js`. Only `vscode` (injected by the
// extension host) and Node's built-in modules may stay external.
const RUNTIME_PROVIDED = new Set([
  "vscode",
  ...builtinModules,
  ...builtinModules.map((name) => `node:${name}`),
]);

const options = {
  entryPoints: ["src/extension.ts"],
  bundle: true,
  outfile: "out/extension.js",
  external: ["vscode"],
  format: "cjs",
  platform: "node",
  target: "node18",
  sourcemap: true,
  minify: !watch,
  metafile: true,
  logLevel: "info",
};

/**
 * Fail the build if the bundle imports a module the packaged
 * extension will not have, which would only surface as "Cannot find
 * module" once a user reached the code path.
 */
function assertSelfContained(metafile) {
  const missing = new Set();
  for (const output of Object.values(metafile.outputs)) {
    for (const imported of output.imports) {
      if (imported.external && !RUNTIME_PROVIDED.has(imported.path)) {
        missing.add(imported.path);
      }
    }
  }
  if (missing.size > 0) {
    throw new Error(
      `out/extension.js imports modules the VSIX does not ship: ${[...missing].join(", ")}. ` +
        "Bundle them instead of marking them external.",
    );
  }
}

if (watch) {
  const ctx = await context(options);
  await ctx.watch();
  console.log("esbuild: watching...");
} else {
  const result = await build(options);
  assertSelfContained(result.metafile);
}
