import { execFileSync } from "node:child_process";
import { createRequire } from "node:module";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";

const cwd = fileURLToPath(new URL(".", import.meta.url));
const root = fileURLToPath(new URL("../../", import.meta.url));
const compiler =
  process.env.PRPC_BIN ??
  join(
    root,
    "target",
    "debug",
    process.platform === "win32" ? "prpc.exe" : "prpc",
  );
const schemas = ["settings", "drawing", "recovery", "snapshot", "ack"].map(
  (name) => name + ".pojoc",
);
execFileSync(
  compiler,
  [
    "generate",
    "--out-dir",
    "generated",
    "board.prpc",
    ...schemas,
  ],
  {
    cwd,
    stdio: "inherit",
  },
);

// Deepkit needs emitted reflection metadata for the controller and its values.
const require = createRequire(import.meta.url);
const { default: plugin } = require("@deepkit/type-compiler");
const config = ts.getParsedCommandLineOfConfigFile(
  join(cwd, "tsconfig.deepkit.json"),
  {},
  {
    ...ts.sys,
    onUnRecoverableConfigFileDiagnostic(diagnostic) {
      throw new Error(
        ts.flattenDiagnosticMessageText(diagnostic.messageText, "\n"),
      );
    },
  },
);
const program = ts.createProgram(config.fileNames, config.options);
const { before } = plugin(program, {});
const result = program.emit(undefined, undefined, undefined, false, {
  before: [before],
});
const diagnostics = [
  ...config.errors,
  ...ts.getPreEmitDiagnostics(program),
  ...result.diagnostics,
];
if (diagnostics.length) {
  throw new Error(
    ts.formatDiagnosticsWithColorAndContext(diagnostics, {
      getCurrentDirectory: ts.sys.getCurrentDirectory,
      getCanonicalFileName: (name) => name,
      getNewLine: () => "\n",
    }),
  );
}
