import { copyFile, cp, mkdir, rm } from "node:fs/promises";

const source = new URL("../../crates/build/compiler/src/codegen/typescript/runtime/", import.meta.url);
const staging = new URL("./.build/", import.meta.url);
const dist = new URL("./dist/", import.meta.url);
await rm(staging, { recursive: true, force: true });
await rm(dist, { recursive: true, force: true });
await mkdir(staging, { recursive: true });
await cp(source, staging, { recursive: true });
await copyFile(new URL("../../LICENSE", import.meta.url), new URL("./LICENSE", import.meta.url));
