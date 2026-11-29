import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { cpus } from "node:os";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { benchmarkLink } from "./link.mjs";
import { transports } from "./transports.mjs";

const shaped = process.argv.includes("--shaped");
const smoke = process.argv.includes("--smoke");
const rate = shaped ? 4096 : 0;
const repeats = count("BENCH_REPEATS", smoke ? 1 : shaped ? 3 : 6);
const batchSize = count("BENCH_BATCH", smoke ? 1 : shaped ? 1 : 500);
const warmup = count("BENCH_WARMUP", smoke ? 0 : shaped ? 1 : 300, 0);
const server = fileURLToPath(new URL("./server.mjs", import.meta.url));
const children = [];
const links = new Map();
const peers = [];

function count(key, fallback, min = 1) {
  const value = Number(process.env[key] ?? fallback);
  if (!Number.isSafeInteger(value) || value < min)
    throw new Error(`Invalid ${key}`);
  return value;
}

async function start(transport) {
  const child = spawn(process.execPath, [server, transport], {
    stdio: ["ignore", "pipe", "inherit"],
  });
  children.push(child);
  const timer = setTimeout(() => child.kill(), 10_000);
  try {
    for await (const line of createInterface({ input: child.stdout })) {
      const match = /^Ready (\d+)$/.exec(line);
      if (match) return `http://127.0.0.1:${match[1]}`;
    }
    throw new Error(`Benchmark server failed to start: ${transport}`);
  } finally {
    clearTimeout(timer);
  }
}

const drawings = ["AAAA", "BBBB"].map(
  (pattern) => "data:image/png;base64," + pattern.repeat(1600),
);
const studentId = 1;

async function workload(open, base) {
  let onStudent;
  let onTeacher;
  const teacher = await open(base, (event) => onTeacher?.(event));
  peers.push(teacher);
  const student = await open(base, (event) => onStudent?.(event));
  peers.push(student);
  // Register both peers and warm their transport-level setup before measuring.
  await teacher.call("recover", { studentId });
  await student.call("recover", { studentId });
  let showScore = false;
  let showAnswer = false;
  let dataUrl = "";

  async function callAndObserve(sender, receiver, method, input) {
    const event = Promise.withResolvers();
    if (receiver === student) onStudent = event.resolve;
    else onTeacher = event.resolve;
    try {
      const [reply, update] = await Promise.all([
        sender.call(method, input),
        event.promise,
      ]);
      return () => {
        assert.deepEqual(reply, { success: true });
        assert.deepEqual(update, { kind: method, value: input });
      };
    } finally {
      onStudent = undefined;
      onTeacher = undefined;
    }
  }

  return {
    "Update settings + live push"() {
      showScore = !showScore;
      showAnswer = true;
      return callAndObserve(teacher, student, "settings", {
        showScore,
        showAnswer,
      });
    },
    "Submit 6.4 KB drawing + live push"() {
      dataUrl = dataUrl === drawings[0] ? drawings[1] : drawings[0];
      return callAndObserve(student, teacher, "submit", { dataUrl });
    },
    async "Fetch student recovery snapshot"() {
      const snapshot = await student.call("recover", { studentId });
      return () =>
        assert.deepEqual(snapshot, {
          studentId,
          showScore,
          showAnswer,
          dataUrl,
        });
    },
  };
}

function percentile(values, fraction) {
  const sorted = values.toSorted((a, b) => a - b);
  return Number(sorted[Math.ceil(sorted.length * fraction) - 1].toFixed(3));
}

async function sample(operation, link) {
  const deadline = Promise.withResolvers();
  const timer = setTimeout(
    () => deadline.reject(new Error("Benchmark operation timed out")),
    15_000,
  );
  try {
    const before = { ...link.bytes };
    const start = performance.now();
    const verify = await Promise.race([operation(), deadline.promise]);
    const ms = performance.now() - start;
    verify();
    await link.drain();
    const up = link.bytes.up - before.up;
    const down = link.bytes.down - before.down;
    return { ms, up, down, total: up + down };
  } finally {
    clearTimeout(timer);
  }
}

try {
  const workloads = new Map();
  for (const [name, { open }] of Object.entries(transports)) {
    const link = await benchmarkLink(await start(name), rate);
    links.set(name, link);
    workloads.set(name, await workload(open, link.base));
    await link.drain();
  }
  const names = [...workloads.keys()];
  const results = {};
  for (const operation of Object.keys(workloads.get("prpc"))) {
    const samples = new Map(names.map((name) => [name, []]));
    async function run(transport, count, collect) {
      for (let i = 0; i < count; i++) {
        const result = await sample(
          workloads.get(transport)[operation],
          links.get(transport),
        );
        if (collect) samples.get(transport).push(result);
      }
    }
    for (const name of names) await run(name, warmup, false);
    for (let round = 0; round < repeats; round++) {
      const first = round % names.length;
      for (const name of [...names.slice(first), ...names.slice(0, first)]) {
        await run(name, batchSize, true);
      }
    }
    results[operation] = Object.fromEntries(
      Array.from(samples, ([name, readings]) => {
        const quantile = (key, p = 0.5) =>
          percentile(
            readings.map((sample) => sample[key]),
            p,
          );
        return [
          name,
          {
            samples: readings.length,
            p50Ms: quantile("ms"),
            p95Ms: quantile("ms", 0.95),
            bytes: {
              up: quantile("up"),
              down: quantile("down"),
              total: quantile("total"),
            },
          },
        ];
      }),
    );
  }
  console.log(
    JSON.stringify(
      {
        node: process.version,
        cpu: cpus()[0]?.model,
        bytesPerSecondPerDirectionPerPeer: rate || null,
        workloads: results,
      },
      null,
      2,
    ),
  );
} finally {
  for (const peer of peers) peer.close();
  for (const link of links.values()) link.close();
  await Promise.all(
    children.map(async (child) => {
      if (child.exitCode !== null || child.signalCode !== null) return;
      const exit = once(child, "exit");
      child.kill();
      await exit;
    }),
  );
}
