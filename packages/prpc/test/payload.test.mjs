import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import { test } from "node:test";
import WebSocket from "ws";
import { connectSocket } from "../dist/browser.js";
import { defineService, pojocCodec, unary } from "../dist/index.js";
import * as generated from "../../../crates/tests/typescript/generated/typescript_open.ts";
import * as evolving from "../../../crates/tests/typescript/generated/seek_retype.ts";

async function withService(service, handlers, run) {
  const server = createServer();
  const listener = service.attach(server, handlers);
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  try {
    await run(new URL(`ws://127.0.0.1:${server.address().port}/payload`));
  } finally {
    for (const socket of listener.clients) socket.terminate();
    await Promise.all([
      new Promise((resolve) => listener.close(resolve)),
      new Promise((resolve) => server.close(resolve)),
    ]);
  }
}

test("v1 sends bounded payloads and preserves event bytes", async () => {
  const codec = pojocCodec(generated);
  const service = defineService("/payload", { echo: unary(codec, codec) });
  const value = { id: 42, name: "Zoë" };
  const payload = generated.encodePayloadForVersion(value, 1);
  const framed = generated.encode(value);
  assert.equal(framed.length - payload.length, 5);
  assert.deepEqual(payload, framed.subarray(5));
  const eventPayload = Uint8Array.of(1, 0xaa);
  await withService(service, { echo: (v, peer) => { peer.sendEvent(7, eventPayload); return v; } }, async (url) => {
    const client = await service.connect(url);
    assert.deepEqual(await client.echo(value), value);
    client.connection.close();
    const events = [];
    const browser = await connectSocket(url, [1, 1], {
      onEvent: (id, bytes) => events.push({ id, bytes }),
    });
    const answer = await browser.call(0, (version) => generated.encodePayloadForVersion(value, version));
    assert.deepEqual(answer, { bytes: payload, version: 1 });
    assert.deepEqual(events, [{ id: 7, bytes: eventPayload }]);
    browser.close();

    const socket = new WebSocket(url);
    await once(socket, "open");
    let response = once(socket, "message");
    socket.send(Uint8Array.of(0, 1, 1, 1));
    assert.deepEqual(new Uint8Array((await response)[0]), Uint8Array.of(1, 1, 1, 1));
    response = once(socket, "message");
    socket.send(Uint8Array.of(2, 0, 1, ...payload));
    assert.deepEqual(new Uint8Array((await response)[0]), Uint8Array.of(3, 1, ...payload));
    response = once(socket, "message");
    socket.send(Uint8Array.of(2, 0, 2));
    assert.deepEqual(new Uint8Array((await response)[0]), Uint8Array.of(4, 2, ...new TextEncoder().encode("invalid_request")));
    socket.close();
  });
});

test("v1 uses the negotiated old layout and checks downgrade before dispatch", async () => {
  const codec = pojocCodec(evolving, {
    versions: [1, 2],
    canDowngrade(value) { return value.label !== null; },
  });
  const service = defineService("/payload", { echo: unary(codec, codec) });
  let calls = 0;
  await withService(service, { echo: (v) => { calls++; return v; } }, async (url) => {
    const client = await service.connect(url, {
      versions: { echo: { request: [1], response: [1] } },
    });
    await assert.rejects(client.echo({ id: 12, label: null }), { code: "unsupported_feature" });
    assert.equal(calls, 0);
    const safe = { id: 12, label: "hello" };
    assert.deepEqual(await client.echo(safe), safe);
    assert.equal(calls, 1);
    client.connection.close();
  });
});

test("v1 requires payload codecs and rejects wire revisions 2 and 3", async () => {
  const codec = pojocCodec(generated);
  const legacy = { versions: codec.versions, encode: codec.encode, decode: codec.decode };
  const legacyService = defineService("/payload", { echo: unary(legacy, legacy) });
  const currentService = defineService("/payload", { echo: unary(codec, codec) });
  assert.throws(() => legacyService.attach(createServer(), { echo: (v) => v }), { code: "unsupported_operation" });
  await withService(currentService, { echo: (v) => v }, async (url) => {
    await assert.rejects(legacyService.connect(url), { code: "unsupported_operation" });
    for (const protocol of [2, 3]) {
      const socket = new WebSocket(url);
      await once(socket, "open");
      const closed = once(socket, "close");
      socket.send(Uint8Array.of(0, protocol, 1, 1));
      assert.equal((await closed)[0], 1002);
    }
  });
});

test("connect and attach enforce custom bodyLimit and bound failure codes", async () => {
  const codec = pojocCodec(generated);
  const service = defineService("/payload", { echo: unary(codec, codec) });
  const largeValue = { id: 1, name: "a".repeat(6000) };
  const server = createServer();
  const listener = service.attach(server, { echo: (v) => v }, { bodyLimit: 16384 });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  try {
    const url = new URL(`ws://127.0.0.1:${server.address().port}/payload`);
    // Default bodyLimit (4096) rejects large outbound payload.
    const defaultClient = await service.connect(url);
    await assert.rejects(defaultClient.echo(largeValue), { code: "body_too_large" });
    defaultClient.connection.close();

    // Matching custom bodyLimit succeeds for payloads > 4096 bytes.
    const largeClient = await service.connect(url, { bodyLimit: 16384 });
    assert.deepEqual(await largeClient.echo(largeValue), largeValue);
    largeClient.connection.close();
  } finally {
    for (const socket of listener.clients) socket.terminate();
    await Promise.all([
      new Promise((resolve) => listener.close(resolve)),
      new Promise((resolve) => server.close(resolve)),
    ]);
  }
});
