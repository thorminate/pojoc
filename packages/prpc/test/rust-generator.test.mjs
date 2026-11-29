import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { copyFileSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath, pathToFileURL } from "node:url";
import { test } from "node:test";

const root = fileURLToPath(new URL("../../../", import.meta.url));
const fixture = fileURLToPath(new URL("./fixtures/directory.prpc", import.meta.url));

test("a .prpc file generates interoperable typed Rust services with checked downgrades", async () => {
  // Generate under this package so the TypeScript fixture resolves @pojoc/prpc.
  const temp = mkdtempSync(join(root, "packages/prpc/.rust-test-"));
  try {
    const { target_directory: target } = JSON.parse(execFileSync("cargo", [
      "metadata", "--locked", "--no-deps", "--format-version", "1",
    ], { cwd: root, encoding: "utf8" }));
    let compiler = process.env.PRPC_BIN;
    if (!compiler) {
      execFileSync("cargo", ["build", "--locked", "-p", "pojoc-cli"], { cwd: root, stdio: "inherit" });
      compiler = join(target, "debug", process.platform === "win32" ? "prpc.exe" : "prpc");
    }
    for (const options of [["--target", "rust"], []]) {
      execFileSync(compiler, ["generate", ...options, "--out-dir", join(temp, "generated"), fixture], {
        stdio: "inherit",
      });
    }
    copyFileSync(new URL("./fixtures/generated-service.rs", import.meta.url), join(temp, "main.rs"));
    copyFileSync(join(root, "Cargo.lock"), join(temp, "Cargo.lock"));
    writeFileSync(join(temp, "Cargo.toml"), `
[package]
name = "prpc-generated-service-test"
version = "0.0.0"
edition = "2024"
publish = false

[workspace]

[[bin]]
name = "prpc-generated-service-test"
path = "main.rs"

[dependencies]
pojoc = { path = ${JSON.stringify(join(root, "crates/runtime"))} }
pojoc-prpc = { path = ${JSON.stringify(join(root, "crates/prpc"))} }
tokio = { version = "1", features = ["macros", "net", "rt-multi-thread"] }
`);
    execFileSync("cargo", ["run", "--quiet"], {
      cwd: temp, env: { ...process.env, CARGO_TARGET_DIR: target },
      stdio: "inherit", timeout: 120_000,
    });
    const executable = join(target, "debug", process.platform === "win32"
      ? "prpc-generated-service-test.exe" : "prpc-generated-service-test");
    const { Directory } = await import(pathToFileURL(join(temp, "generated/directory.ts")).href);
    const server = spawn(executable, ["serve"], { stdio: ["ignore", "pipe", "inherit"] });
    const lines = createInterface({ input: server.stdout });
    let client;
    try {
      const [url] = await once(lines, "line", { signal: AbortSignal.timeout(5000) });
      client = await Directory.connect(url);
      const query = { label: "São Paulo", region: "Brasil" };
      assert.deepEqual(await client.lookupUser(query), {
        ...query, stats: { score: 9 }, detail: "complete",
      });
      assert.deepEqual(await client.ping({ value: 53 }), { value: 53 });
    } finally {
      client?.connection.close();
      lines.close();
      if (server.exitCode === null && server.signalCode === null) {
        const exited = once(server, "exit");
        server.kill();
        await exited;
      }
    }
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
});
