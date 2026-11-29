import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { cpus } from "node:os";
import * as flat from "flatbuffers";
import * as msgpack from "@msgpack/msgpack";
import protobuf from "protobufjs";
import { Message } from "capnp-es";
import { Player as FlatPlayer } from "./generated/fbs/player.js";
import { Batch as FlatBatch } from "./generated/fbs/batch.js";
import {
  Player as CapPlayer,
  Batch as CapBatch,
} from "./generated/capnp/corpus.js";
import { measure, specialize } from "./measure.mjs";

const runtime = process.versions.bun ? "bun" : "node";
const profile = process.env.BENCH_PROFILE ?? runtime;
assert.ok(
  ["portable", "node", "bun"].includes(profile),
  "Unknown BENCH_PROFILE",
);
const schema = protobuf.parse(
  readFileSync(new URL("corpus.proto", import.meta.url), "utf8"),
).root;
const protoPlayer = schema.lookupType("Player");
const protoBatch = schema.lookupType("Batch");
const pojocPlayer = await import(`./generated/${profile}/player.ts`);
const pojocBatch = await import(`./generated/${profile}/batch.ts`);
const portablePlayer = await import("./generated/portable/player.ts");
const portableBatch = await import("./generated/portable/batch.ts");
const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });

function capnpRoot(bytes, type, packed) {
  const input =
    bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength
      ? bytes.buffer
      : bytes;
  return new Message(input, packed).getRoot(type);
}
function fillCapPlayer(row, value) {
  row.id = value.id;
  row.name = value.name;
}
function readCapPlayer(row) {
  return { id: row.id, name: row.name };
}
function encodeCap(value, batch, packed) {
  const message = new Message();
  if (batch) {
    const rows = message.initRoot(CapBatch)._initRows(value.rows.length);
    for (let i = 0; i < value.rows.length; i++)
      fillCapPlayer(rows[i], value.rows[i]);
  } else fillCapPlayer(message.initRoot(CapPlayer), value);
  return new Uint8Array(
    packed ? message.toPackedArrayBuffer() : message.toArrayBuffer(),
  );
}
function decodeCap(bytes, batch, packed) {
  if (!batch) return readCapPlayer(capnpRoot(bytes, CapPlayer, packed));
  const list = capnpRoot(bytes, CapBatch, packed).rows;
  const rows = [];
  for (let i = 0, count = list.length; i < count; i++)
    rows.push(readCapPlayer(list[i]));
  return { rows };
}

function writeFlatPlayer(builder, value) {
  return FlatPlayer.createPlayer(
    builder,
    value.id,
    builder.createString(value.name),
  );
}
function encodeFlat(value, batch) {
  const builder = new flat.Builder(1024);
  if (batch) {
    const children = value.rows.map((row) => writeFlatPlayer(builder, row));
    const rows = FlatBatch.createRowsVector(builder, children);
    builder.finish(FlatBatch.createBatch(builder, rows));
  } else builder.finish(writeFlatPlayer(builder, value));
  return builder.asUint8Array();
}
function readFlatPlayer(row) {
  return { id: row.id(), name: row.name() };
}
function decodeFlat(bytes, batch) {
  const buffer = new flat.ByteBuffer(bytes);
  if (!batch) return readFlatPlayer(FlatPlayer.getRootAsPlayer(buffer));
  const view = FlatBatch.getRootAsBatch(buffer);
  const rows = [];
  const cursor = new FlatPlayer();
  for (let i = 0, count = view.rowsLength(); i < count; i++) {
    rows.push(readFlatPlayer(view.rows(i, cursor)));
  }
  return { rows };
}

function codec(name, encode, decode, readId) {
  return {
    name,
    encode,
    decode,
    readId: readId ?? ((bytes) => decode(bytes).id),
  };
}
function codecs(batch) {
  const native = batch ? pojocBatch : pojocPlayer;
  const portable = batch ? portableBatch : portablePlayer;
  const protobuf = batch ? protoBatch : protoPlayer;
  return [
    codec("Pojoc " + profile, native.encode, native.decode, (bytes) =>
      native.seek(bytes, "id"),
    ),
    ...(profile === "portable"
      ? []
      : [
          codec("Pojoc portable", portable.encode, portable.decode, (bytes) =>
            portable.seek(bytes, "id"),
          ),
        ]),
    codec(
      "protobuf.js",
      (value) => protobuf.encode(value).finish(),
      (bytes) => protobuf.decode(bytes),
    ),
    codec(
      "FlatBuffers",
      (value) => encodeFlat(value, batch),
      (bytes) => decodeFlat(bytes, batch),
      (bytes) => FlatPlayer.getRootAsPlayer(new flat.ByteBuffer(bytes)).id(),
    ),
    codec(
      "Cap’n Proto",
      (value) => encodeCap(value, batch, false),
      (bytes) => decodeCap(bytes, batch, false),
      (bytes) => capnpRoot(bytes, CapPlayer, false).id,
    ),
    codec(
      "Cap’n Proto packed",
      (value) => encodeCap(value, batch, true),
      (bytes) => decodeCap(bytes, batch, true),
      (bytes) => capnpRoot(bytes, CapPlayer, true).id,
    ),
    codec("MessagePack", msgpack.encode, msgpack.decode),
    codec(
      "JSON UTF-8",
      (value) => encoder.encode(JSON.stringify(value)),
      (bytes) => JSON.parse(decoder.decode(bytes)),
    ),
  ];
}

function player(i) {
  return {
    id: process.env.BENCH_SMALL_IDS
      ? i + 1
      : Math.imul(i + 1, 0x9e3779b1) >>> 0 || 1,
    name: i % 8 === 0 ? `北🐦-${i}` : `player-${i}`,
  };
}
const payloads = [
  {
    name: "Player",
    batch: false,
    values: Array.from({ length: 64 }, (_, i) => player(i)),
    passes: 260,
  },
  {
    name: "128 players",
    batch: true,
    values: Array.from({ length: 32 }, (_, i) => ({
      rows: Array.from({ length: 128 }, (_, j) => player(i * 128 + j)),
    })),
    passes: 22,
  },
];
const repeat = Number(process.env.BENCH_RUN ?? 1);
assert.ok(Number.isSafeInteger(repeat) && repeat > 0, "Invalid BENCH_RUN");
const rounds = 15;
const output = {
  runtime,
  profile,
  version: process.versions.bun ?? process.version,
  cpu: cpus()[0]?.model,
  repeat,
  rounds,
  idCorpus: process.env.BENCH_SMALL_IDS ? "sequential" : "full-range",
  workloads: [],
};
for (const { name, batch, values, passes } of payloads) {
  const prepared = codecs(batch).map((impl) => {
    const frames = values.map(impl.encode);
    for (let i = 0; i < values.length; i++) {
      const actual = impl.decode(frames[i]);
      const projected = batch
        ? { rows: actual.rows.map(({ id, name }) => ({ id, name })) }
        : { id: actual.id, name: actual.name };
      assert.deepEqual(projected, values[i], impl.name);
      if (!batch) assert.equal(impl.readId(frames[i]), values[i].id, impl.name);
    }
    const meanBytes =
      frames.reduce((sum, bytes) => sum + bytes.byteLength, 0) / frames.length;
    return { ...impl, frames, meanBytes };
  });
  const results = {};
  for (const operation of process.env.BENCH_SIZE_ONLY
    ? []
    : batch
      ? ["encode", "decode"]
      : ["encode", "decode", "readId"]) {
    const methods = prepared.map((impl) => ({
      name: impl.name,
      run: specialize(
        impl[operation],
        operation === "encode" ? values : impl.frames,
        operation === "readId",
      ),
    }));
    if (repeat % 2 === 0) methods.reverse();
    results[operation] = measure(methods, {
      rounds,
      passes: process.env.BENCH_SMOKE ? 2 : passes,
      operationsPerPass: values.length,
    });
  }
  output.workloads.push({
    name,
    rows: prepared.map(({ name, meanBytes }) => ({
      codec: name,
      meanBytes,
      ...Object.fromEntries(
        Object.entries(results).map(([op, times]) => [op, times.get(name)]),
      ),
    })),
  });
}
console.log(JSON.stringify(output, null, 2));
