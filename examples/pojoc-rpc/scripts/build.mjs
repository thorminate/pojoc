import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export function build() {
  const root = fileURLToPath(new URL("../", import.meta.url));
  const cargo = spawnSync("cargo", ["build", "--locked", "--message-format=json"], {
    cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "inherit"], maxBuffer: 8 * 1024 * 1024,
  });
  if (cargo.error) throw cargo.error;
  const messages = cargo.stdout.trim().split("\n").filter(Boolean).map(line => JSON.parse(line));
  if (cargo.status !== 0) {
    for (const message of messages) {
      if (message.message?.rendered) process.stderr.write(message.message.rendered);
    }
    throw new Error(`cargo build failed (${cargo.status})`);
  }
  const artifact = messages.find(message =>
    message.reason === "compiler-artifact" && message.target.name === "pojoc-rpc-example" && message.executable);
  const generated = messages.find(message =>
    message.reason === "build-script-executed" && message.package_id === artifact?.package_id);
  if (!artifact || !generated) throw new Error("Cargo did not report the example artifacts");
  const directory = join(root, "generated");
  mkdirSync(directory, { recursive: true });
  for (const name of ["user_query.ts", "user_batch.ts", "compact_user_batch.ts", "tenant_user_query.ts"]) {
    copyFileSync(join(generated.out_dir, name), join(directory, name));
  }
  return artifact.executable;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  console.log(build());
}
