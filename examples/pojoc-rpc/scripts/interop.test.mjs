import WebSocket from "ws";
import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { createServer, request } from "node:http";
import { defineService, pojocCodec, unary } from "@pojoc/prpc";
import { connectSocket } from "@pojoc/prpc/browser";
import { connect } from "node:http2";
import { createInterface } from "node:readline";
import { after, before, test } from "node:test";
import { promisify } from "node:util";
import { build } from "./build.mjs";

const exec = promisify(execFile);
const binary = build();
const { ACCEPT_VERSIONS, callListTenantUsers, callListUsers, MEDIA_TYPE, ROUTE, TENANT_ROUTE } = await import("../src/directory.ts");
const { startServer } = await import("../src/server.ts");
const queryCodec = await import("../generated/user_query.ts");
const { create, encodeForVersion } = queryCodec;
const { create: createTenantQuery, encode: encodeTenantQuery } = await import("../generated/tenant_user_query.ts");
const { decodeFrom } = await import("../generated/user_batch.ts");
const { decodePayloadForVersion: decodeCompactPayload } = await import("../generated/compact_user_batch.ts");

let rustServer;
let rustUrl;
let tsServer;

before(async () => {
  rustServer = spawn(binary, ["serve", "0"], { stdio: ["ignore", "pipe", "inherit"] });
  const lines = createInterface({ input: rustServer.stdout });
  await Promise.race([
    once(lines, "line", { signal: AbortSignal.timeout(5000) }).then(([line]) => { rustUrl = line; }),
    once(rustServer, "exit").then(([code]) => { throw new Error(`Rust server exited (${code})`); }),
  ]);
  tsServer = await startServer(0);
});

after(async () => {
  if (tsServer) {
    await new Promise((resolve, reject) => tsServer.server.close(error => error ? reject(error) : resolve()));
  }
  if (rustServer && rustServer.exitCode === null && rustServer.signalCode === null) {
    const exited = once(rustServer, "exit");
    rustServer.kill();
    await exited;
  }
});

async function rustCall(url, request, response, ...region) {
  const { stdout } = await exec(binary, ["call", url, request, response, ...region], { timeout: 7000 });
  return JSON.parse(stdout);
}

function expectReply(reply, ids, source) {
  assert.deepEqual(reply.users.map(user => user.id), ids);
  assert.equal(reply.source, source);
}

test("TypeScript client → Rust server", async () => {
  expectReply(await callListUsers(rustUrl, { region: "eu" }, 2, [1]), [1, 3], "");
  expectReply(await callListUsers(rustUrl, {}, 1, [1]), [1, 2, 3], "");
  expectReply(await callListUsers(rustUrl, {}, 1, [1, 3]), [1, 2, 3], "demo");
  await assert.rejects(
    callListUsers("http://unused.invalid", { region: "eu" }, 1, [1]),
    { code: "unsupported_feature" },
  );
});

test("Rust client → TypeScript server", async () => {
  expectReply(await rustCall(tsServer.url, "2", "1", "eu"), [1, 3], "");
  expectReply(await rustCall(tsServer.url, "1", "1"), [1, 2, 3], "");
  expectReply(await rustCall(tsServer.url, "1", "1,3"), [1, 2, 3], "demo");
  await assert.rejects(
    rustCall("http://unused.invalid", "1", "1", "eu"),
    { stderr: "unsupported_feature\n" },
  );
});

function post(url, body, versions, mediaType = MEDIA_TYPE, route = ROUTE) {
  const headers = { "content-type": mediaType };
  if (versions !== undefined) headers[ACCEPT_VERSIONS] = versions;
  return fetch(url + route, { method: "POST", headers, body, signal: AbortSignal.timeout(6000) });
}

for (const target of ["Rust", "TypeScript"]) {
  test(`${target} server wire contract`, async () => {
    const url = target === "Rust" ? rustUrl : tsServer.url;
    const v2Query = encodeForVersion(create({ region: "eu" }), 2);
    const reply = await post(url, v2Query, "4, 1");
    assert.equal(reply.status, 200);
    assert.equal(reply.headers.get("content-type"), MEDIA_TYPE);
    const body = new Uint8Array(await reply.arrayBuffer());
    const frame = decodeFrom(body);
    assert.equal(frame.version, 1n);
    assert.equal(frame.offset, body.length);
    expectReply(frame.value, [1, 3], "");

    const responses = [
      [v2Query, "1", "application/json", 415, "unsupported_media_type"],
      [v2Query, undefined, MEDIA_TYPE, 400, "invalid_response_versions"],
      [v2Query, "1,,2", MEDIA_TYPE, 400, "invalid_response_versions"],
      [v2Query, "4", MEDIA_TYPE, 406, "unsupported_response_version"],
      [Uint8Array.of(3), "1", MEDIA_TYPE, 422, "unsupported_request_version"],
      [v2Query.subarray(0, -1), "1", MEDIA_TYPE, 400, "invalid_request"],
      [Uint8Array.of(...v2Query, 0), "1", MEDIA_TYPE, 400, "invalid_request"],
      [new Uint8Array(4097), "1", MEDIA_TYPE, 413, "body_too_large"],
    ];
    for (const [bytes, versions, mediaType, status, code] of responses) {
      const error = await post(url, bytes, versions, mediaType);
      assert.equal(error.status, status, code);
      assert.deepEqual(await error.json(), { code });
    }
  });
}

test("Tenant operation uses a separate v1 schema in both directions", async () => {
  expectReply(await callListTenantUsers(rustUrl, { tenant_id: "north" }, [1]), [1, 3], "");
  const { stdout } = await exec(binary, ["call-tenant", tsServer.url, "south"], { timeout: 7000 });
  expectReply(JSON.parse(stdout), [2], "demo");
  await assert.rejects(callListTenantUsers(rustUrl, {}), { code: "invalid_request" });
  await assert.rejects(
    exec(binary, ["call-tenant", tsServer.url, ""], { timeout: 7000 }),
    { stderr: "invalid_request\n" },
  );

  const generalV1 = encodeForVersion(create(), 1);
  const tenantV1 = encodeTenantQuery(createTenantQuery({ tenant_id: "north" }));
  assert.equal(generalV1[0], 1);
  assert.equal(tenantV1[0], 1);
  for (const url of [rustUrl, tsServer.url]) {
    for (const [bytes, route] of [[generalV1, TENANT_ROUTE], [tenantV1, ROUTE]]) {
      const error = await post(url, bytes, "1", MEDIA_TYPE, route);
      assert.equal(error.status, 400);
      assert.deepEqual(await error.json(), { code: "invalid_request" });
    }
    const generalV2 = encodeForVersion(create(), 2);
    const unsupported = await post(url, generalV2, "1", MEDIA_TYPE, TENANT_ROUTE);
    assert.equal(unsupported.status, 422);
    assert.deepEqual(await unsupported.json(), { code: "unsupported_request_version" });
  }
});

test("Node server accepts an envelope split across HTTP chunks", async () => {
  const bytes = encodeForVersion(create({ region: "eu" }), 2);
  const client = request(tsServer.url + ROUTE, {
    method: "POST",
    headers: { "content-type": MEDIA_TYPE, [ACCEPT_VERSIONS]: "1" },
  });
  const response = once(client, "response");
  client.write(bytes.subarray(0, 3));
  client.end(bytes.subarray(3));

  const [incoming] = await response;
  assert.equal(incoming.statusCode, 200);
  const chunks = [];
  for await (const chunk of incoming) chunks.push(chunk);
  expectReply(decodeFrom(Buffer.concat(chunks)).value, [1, 3], "");
});

test("pRPC multiplexes calls on a reusable HTTP/2 session", async () => {
  const h2 = await startServer(0, "http2");
  let sessions = 0;
  h2.server.on("session", () => { sessions++; });
  try {
    const replies = await Promise.all(Array.from({ length: 16 }, () =>
      callListUsers(h2.url, { region: "eu" }, 2, [1])));
    for (const reply of replies) expectReply(reply, [1, 3], "");
    expectReply(await callListTenantUsers(h2.url, { tenant_id: "south" }), [2], "demo");
    assert.equal(sessions, 1);
  } finally {
    await h2.close();
  }
});

test("HTTP/2 body limits reject one stream and keep its session usable", async () => {
  const h2 = await startServer(0, "http2");
  const session = connect(h2.url.replace("h2c:", "http:"));
  const call = async body => {
    const stream = session.request({
      ":method": "POST", ":path": ROUTE,
      "content-type": MEDIA_TYPE, [ACCEPT_VERSIONS]: "1",
    });
    const response = once(stream, "response");
    stream.end(body);
    const [headers] = await response;
    const chunks = [];
    for await (const chunk of stream) chunks.push(chunk);
    return { headers, body: Buffer.concat(chunks) };
  };
  try {
    const rejected = await call(new Uint8Array(4097));
    assert.equal(rejected.headers[":status"], 413);
    assert.deepEqual(JSON.parse(rejected.body), { code: "body_too_large" });
    const accepted = await call(encodeForVersion(create(), 1));
    assert.equal(accepted.headers[":status"], 200);
    assert.equal(accepted.headers.date, undefined);
    expectReply(decodeFrom(accepted.body).value, [1, 2, 3], "");
  } finally {
    session.destroy();
    await h2.close();
  }
});

test("WebSocket handshake pins versions across multiplexed calls", async () => {
  const ws = await startServer(0, "ws");
  const { connectDirectorySession } = await import("../src/session.ts");
  try {
    const session = await connectDirectorySession(ws.url, { listUsersRequest: 1, response: 1 });
    const replies = await Promise.all(Array.from({ length: 16 }, (_, index) =>
      index % 2 ? session.listUsers() : session.listTenantUsers({ tenant_id: "south" })));
    for (const [index, reply] of replies.entries()) {
      expectReply(reply, index % 2 ? [1, 2, 3] : [2], "");
    }
    await assert.rejects(session.listUsers({ region: "eu" }), { code: "unsupported_feature" });
    session.connection.close();
    await assert.rejects(session.listUsers(), { code: "connection_closed" });
    const latest = await connectDirectorySession(ws.url);
    expectReply(await latest.listUsers({ region: "eu" }), [1, 3], "demo");
    latest.connection.close();
  } finally {
    await ws.close();
  }
});

test("Persistent calls reject a lossy downgrade before encoding or sending", async () => {
  const path = "/rpc/v1/critical-region";
  const olderCodec = pojocCodec(queryCodec, { versions: [1], canDowngrade: query => query.region === null });
  const older = defineService(path, { lookup: unary(olderCodec, olderCodec, 7) });
  let encoded = 0;
  const callerCodec = pojocCodec({
    ...queryCodec,
    encodePayloadForVersion(value, version) {
      encoded++;
      assert.equal(version, 1);
      return queryCodec.encodePayloadForVersion(value, version);
    },
  }, { versions: [1, 2], canDowngrade: query => query.region === null });
  const caller = defineService(path, { lookup: unary(callerCodec, callerCodec, 7) });

  let received = 0;
  const server = createServer();
  const listener = older.attach(server, { lookup(query) { received++; return query; } });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  try {
    const session = await caller.connect(`http://127.0.0.1:${server.address().port}`);
    try {
      await assert.rejects(session.lookup(create({ region: "eu" })), { code: "unsupported_feature" });
      assert.equal(encoded, 0);
      assert.equal(received, 0);
      assert.deepEqual(await session.lookup(create({ offset: 5 })), create({ offset: 5 }));
      assert.equal(encoded, 1);
      assert.equal(received, 1);
    } finally {
      session.connection.close();
    }
  } finally {
    await new Promise(resolve => listener.close(resolve));
    await new Promise(resolve => server.close(resolve));
  }
});

test("HTTP replies use the selected schema layout and compact user IDs in v3", async () => {
  const request = encodeForVersion(create(), 2);
  const fixedUsers = "0301000000044d69726102657502000000034b6169027573030000000453616e61026575";
  const compactUsers = "0301044d69726102657502034b6169027573030453616e61026575";
  for (const url of [rustUrl, tsServer.url]) {
    for (const [version, expected] of [
      [1, "0124000000" + fixedUsers],
      [2, "0228000000" + fixedUsers + "64656d6f"],
      [3, "031f000000" + compactUsers + "64656d6f"],
    ]) {
      const reply = await post(url, request, String(version));
      assert.equal(reply.status, 200);
      assert.equal(Buffer.from(await reply.arrayBuffer()).toString("hex"), expected);
    }
  }
});

test("pRPC v1 uses canonical varint call IDs and bounded payloads", async () => {
  const ws = await startServer(0, "ws");
  const socket = new WebSocket(ws.url);
  const exchange = async bytes => {
    const received = once(socket, "message");
    socket.send(bytes);
    return (await received)[0];
  };
  try {
    await once(socket, "open");
    const ready = await exchange(Buffer.from([0, 1, 3, 4, 1, 4]));
    assert.deepEqual([...ready], [1, 1, 2, 3, 1, 3]);
    for (const id of [[1], [127], [128, 1], [255, 255, 255, 255, 15]]) {
      const query = queryCodec.encodePayloadForVersion(create(), 2);
      const reply = await exchange(Buffer.concat([Buffer.from([2, 0, ...id]), query]));
      assert.deepEqual([...reply.subarray(0, id.length + 1)], [3, ...id]);
      assert.ok(decodeCompactPayload(reply.subarray(id.length + 1), 3));
      assert.equal(reply.length, 32 + id.length);
    }
  } finally {
    socket.close();
    await ws.close();
  }
});

test("Explicit method IDs survive reorder and added methods", async () => {
  const codec = pojocCodec(queryCodec);
  const older = defineService("/rpc/v1/stable", {
    hello: unary(codec, codec, 1),
    close: unary(codec, codec, 14),
  });
  const newer = defineService("/rpc/v1/stable", {
    close: unary(codec, codec, 14),
    hello: unary(codec, codec, 1),
    later: unary(codec, codec, 31),
  });
  const server = createServer();
  const listener = older.attach(server, {
    hello: query => ({ ...query, offset: 10 }),
    close: query => ({ ...query, offset: 20 }),
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const session = await newer.connect(`ws://127.0.0.1:${server.address().port}`);
  try {
    assert.equal((await session.hello(create())).offset, 10);
    assert.equal((await session.close(create())).offset, 20);
    await assert.rejects(session.later(create()), { code: "unsupported_operation" });
  } finally {
    session.connection.close();
    listener.close();
    const closed = once(server, "close");
    server.close();
    await closed;
  }
});

test("Event subscribers and unary-only clients can share a pRPC service", async () => {
  const codec = pojocCodec(queryCodec);
  const version = Number(queryCodec.version);
  const mask = 1 << (version - 1);
  const path = "/rpc/v1/events";
  const service = defineService(path, { update: unary(codec, codec, 0) });
  const server = createServer();
  const listener = service.attach(server, {
    update(query, peer) {
      const reply = { ...query, offset: 12 };
      peer.sendEvent(7, codec.encode(reply, version));
      return reply;
    },
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const base = `ws://127.0.0.1:${server.address().port}`;
  const events = [];
  const browser = await connectSocket(new URL(path, base), [mask, mask], {
    open: (url, protocol) => new WebSocket(url, protocol),
    onEvent: (id, bytes) => events.push([id, codec.decode(bytes, version).offset]),
  });
  const legacy = await service.connect(base);
  try {
    const { bytes, version } = await browser.call(0, version => codec.encodePayload(create(), version));
    assert.equal(codec.decodePayload(bytes, version).offset, 12);
    assert.deepEqual(events, [[7, 12]]);
    assert.equal((await legacy.update(create())).offset, 12);
  } finally {
    browser.close();
    legacy.connection.close();
    listener.close();
    const closed = once(server, "close");
    server.close();
    await closed;
  }
});

test("Connection lifecycle and Promise assimilation names are reserved", () => {
  const codec = pojocCodec(queryCodec);
  for (const name of ["connection", "then"]) {
    assert.throws(() => defineService("/rpc/v1/stable", { [name]: unary(codec, codec) }),
      { message: `pRPC method name '${name}' is reserved` });
  }
});

test("One-shot HTTP calls check versions and use fresh connections when requested", async () => {
  const codec = pojocCodec(queryCodec, {
    versions: [1, 2],
    canDowngrade: query => query.region === null,
  });
  const service = defineService("/rpc/v1/http-test", {
    lookup: unary(codec, codec, 7),
    read: unary(codec, codec, 8, { httpGet: true }),
  });
  let invocations = 0;
  const lookup = query => { invocations++; return { ...query, offset: 9 }; };
  const rpc = service.httpHandler({
    lookup,
    read: lookup,
  });
  const methods = [];
  const server = createServer((req, res) => {
    methods.push(req.method);
    if (!rpc(req, res)) { res.statusCode = 404; res.end(); }
  });
  let connections = 0;
  server.on("connection", () => { connections++; });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  try {
    const url = `http://127.0.0.1:${server.address().port}`;
    const client = service.client(url, { fresh: true, versions: { lookup: { request: [1], response: [1] } } });
    assert.equal((await client.lookup(create())).offset, 9);
    assert.equal((await client.lookup(create())).region, null);
    assert.equal((await client.read(create())).offset, 9);
    const longRegion = "x".repeat(600);
    assert.equal((await client.read(create({ region: longRegion }))).region, longRegion);
    await assert.rejects(client.lookup(create({ region: "eu" })), { code: "unsupported_feature" });
    assert.deepEqual(methods, ["POST", "POST", "GET", "POST"]);
    assert.equal(invocations, 4);
    assert.equal(connections, 4);
  } finally {
    const closed = once(server, "close");
    server.close();
    await closed;
  }
});

test("TypeScript browser session → Rust pRPC server", async () => {
  const server = spawn(binary, ["serve-ws", "0"], { stdio: ["ignore", "pipe", "inherit"] });
  const lines = createInterface({ input: server.stdout });
  let connection;
  try {
    const [endpoint] = await once(lines, "line", { signal: AbortSignal.timeout(5000) });
    const masks = Array(16).fill(0);
    masks[14] = 0b11;
    masks[15] = 0b10;
    const { promise: event, resolve } = Promise.withResolvers();
    connection = await connectSocket(new URL(endpoint), masks, {
      onEvent(id, bytes) {
        if (id === 9) resolve(queryCodec.decodePayloadForVersion(bytes, 2));
      },
    });
    const replies = await Promise.all([128, 129].map(offset => connection.call(7, version => {
      assert.equal(version, 1);
      return queryCodec.encodePayloadForVersion(create({ offset, limit: 4 }), version);
    })));
    for (const [index, { bytes, version }] of replies.entries()) {
      assert.equal(version, 2);
      assert.deepEqual(queryCodec.decodePayloadForVersion(bytes, version),
        { offset: 128 + index, limit: 4, region: "São Paulo" });
    }
    assert.equal((await Promise.race([event, once(server, "exit", { signal: AbortSignal.timeout(5000) })])).region, "São Paulo");
    await assert.rejects(connection.call(7, () => new Uint8Array()), { code: "invalid_request" });
  } finally {
    connection?.close();
    lines.close();
    if (server.exitCode === null && server.signalCode === null) {
      const exited = once(server, "exit");
      server.kill();
      await exited;
    }
  }
});

test("Rust pRPC client → TypeScript WebSocket server", async () => {
  const request = pojocCodec(queryCodec, { versions: [1] });
  const reply = pojocCodec(queryCodec, { versions: [2] });
  const service = defineService("/rpc/v1/echo", { bounce: unary(request, reply, 7) });
  const server = createServer();
  const listener = service.attach(server, {
    bounce(input, peer) {
      assert.deepEqual(input, { offset: 42, limit: 4, region: null });
      const value = { ...input, region: "São Paulo" };
      peer.sendEvent(9, queryCodec.encodePayloadForVersion(value, 2));
      return value;
    },
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  try {
    const url = `ws://127.0.0.1:${server.address().port}/rpc/v1/echo`;
    const { stdout } = await exec(binary, ["call-ws", url], { timeout: 10000 });
    assert.deepEqual(JSON.parse(stdout), { offset: 42, limit: 4, region: "São Paulo" });
  } finally {
    for (const socket of listener.clients) socket.terminate();
    await new Promise(resolve => listener.close(resolve));
    await new Promise(resolve => server.close(resolve));
  }
});
