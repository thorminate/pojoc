import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";

const cwd = fileURLToPath(new URL(".", import.meta.url));
const root = fileURLToPath(new URL("../../", import.meta.url));
const compiler =
  process.env.POJOC_BIN ??
  join(
    root,
    "target",
    "debug",
    process.platform === "win32" ? "pojoc.exe" : "pojoc",
  );
const run = (bin, args) => execFileSync(bin, args, { cwd, stdio: "inherit" });

mkdirSync(join(cwd, "generated/fbs"), { recursive: true });
mkdirSync(join(cwd, "generated/capnp"), { recursive: true });
run("flatc", ["--ts", "--ts-flat-files", "-o", "generated/fbs", "corpus.fbs"]);
run(process.execPath, [
  "node_modules/capnp-es/dist/compiler/capnpc-js.mjs",
  "-ojs:generated/capnp",
  "corpus.capnp",
]);
for (const name of ["player", "batch"]) {
  const file = join(cwd, "generated/fbs", name);
  writeFileSync(
    file + ".js",
    ts.transpile(readFileSync(file + ".ts", "utf8"), {
      target: ts.ScriptTarget.ES2022,
      module: ts.ModuleKind.ESNext,
    }),
  );
}
for (const profile of ["portable", "node", "bun"]) {
  for (const schema of ["player", "batch"]) {
    const flags = profile === "portable" ? [] : ["--" + profile];
    run(compiler, [
      "build",
      schema + ".pojoc",
      "--target",
      "typescript",
      "--standalone",
      "-o",
      "generated/" + profile,
      ...flags,
    ]);
  }
}
