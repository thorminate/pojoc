import { once } from "node:events";
import { createServer } from "node:http";
import { fileURLToPath } from "node:url";
import grpc from "@grpc/grpc-js";
import { loadSync } from "@grpc/proto-loader";
import { Server as SocketServer } from "socket.io";
import { io } from "socket.io-client";
import { connectSocket } from "@pojoc/prpc/browser";
import { Board } from "./generated/board.ts";
import * as settings from "./generated/settings.ts";
import * as drawing from "./generated/drawing.ts";
import * as recovery from "./generated/recovery.ts";
import * as snapshot from "./generated/snapshot.ts";
import * as ack from "./generated/ack.ts";
import { openDeepkit, serveDeepkit } from "./generated/deepkit.cjs";

// Leave room for the drawing in both requests and responses.
const bodyLimit = 16 * 1024;
const events = {
  settings: { id: 0, codec: settings },
  submit: { id: 1, codec: drawing },
};
const eventNames = Object.keys(events);
const operations = {
  settings: { id: 0, request: settings, reply: ack },
  submit: { id: 1, request: drawing, reply: ack },
  recover: { id: 2, request: recovery, reply: snapshot },
};
const methods = Object.keys(operations);
const versionMasks = methods.flatMap(() => [1, 1]);

async function listen(server) {
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return server.address().port;
}

async function servePrpc(handlers, disconnect) {
  const server = createServer();
  const peers = new WeakMap();
  const bound = Object.fromEntries(
    methods.map((method) => [
      method,
      (input, socket) => {
        let peer = peers.get(socket);
        if (!peer) {
          peer = {
            send({ kind, value }) {
              const { id, codec } = events[kind];
              socket.sendEvent(id, codec.encodePayloadForVersion(value, 1));
            },
          };
          peers.set(socket, peer);
        }
        return handlers[method](input, peer);
      },
    ]),
  );
  Board.attach(server, bound, {
    bodyLimit,
    onClose(socket) {
      disconnect(peers.get(socket));
    },
  });
  return listen(server);
}

async function openPrpc(base, onEvent) {
  const url = new URL(base);
  url.protocol = "ws:";
  url.pathname = "/board";
  const session = await connectSocket(url, versionMasks, {
    bodyLimit,
    onEvent(id, bytes) {
      const kind = eventNames[id];
      onEvent({
        kind,
        value: events[kind].codec.decodePayloadForVersion(bytes, 1),
      });
    },
  });
  return {
    async call(method, value) {
      const { id, request, reply } = operations[method];
      const { bytes, version } = await session.call(id, (version) =>
        request.encodePayloadForVersion(value, version),
      );
      return reply.decodePayloadForVersion(bytes, version);
    },
    close: session.close,
  };
}

async function serveSocketIo(handlers, disconnect) {
  const server = createServer();
  const sockets = new SocketServer(server, {
    transports: ["websocket"],
    perMessageDeflate: false,
  });
  sockets.on("connection", (socket) => {
    const peer = { send: (update) => socket.emit("update", update) };
    for (const method of methods) {
      socket.on(method, (input, reply) => reply(handlers[method](input, peer)));
    }
    socket.once("disconnect", () => disconnect(peer));
  });
  return listen(server);
}

async function openSocketIo(base, onEvent) {
  const socket = io(base, {
    autoConnect: false,
    transports: ["websocket"],
    reconnection: false,
  });
  socket.on("update", onEvent);
  const ready = once(socket, "connect", { signal: AbortSignal.timeout(5000) });
  socket.connect();
  try {
    await ready;
    return {
      call: (method, value) => socket.timeout(5000).emitWithAck(method, value),
      close: () => socket.disconnect(),
    };
  } catch (error) {
    socket.disconnect();
    throw error;
  }
}

const schema = fileURLToPath(new URL("./board.proto", import.meta.url));
const GrpcBoard = grpc.loadPackageDefinition(
  loadSync(schema, {
    defaults: true,
    oneofs: true,
  }),
).benchmark.Board;

function serveGrpc(handlers, disconnect) {
  const server = new grpc.Server();
  server.addService(GrpcBoard.service, {
    session(stream) {
      const peer = {
        send({ kind, value }) {
          stream.write({ [kind === "submit" ? "drawing" : "settings"]: value });
        },
      };
      const close = () => disconnect(peer);
      stream
        .on("error", close)
        .on("cancelled", close)
        .on("end", () => {
          close();
          stream.end();
        });
      stream.on("data", ({ id, method, [method]: input }) => {
        const reply = handlers[method](input, peer);
        stream.write({
          id,
          [method === "recover" ? "snapshot" : "ack"]: reply,
        });
      });
      stream.write({ ready: true });
    },
  });
  return new Promise((resolve, reject) => {
    server.bindAsync(
      "127.0.0.1:0",
      grpc.ServerCredentials.createInsecure(),
      (error, port) => {
        if (error) reject(error);
        else resolve(port);
      },
    );
  });
}

async function openGrpc(base, onEvent) {
  const client = new GrpcBoard(
    new URL(base).host,
    grpc.credentials.createInsecure(),
    { "grpc.use_local_subchannel_pool": 1 },
  );
  const stream = client.session();
  const pending = new Map();
  const ready = Promise.withResolvers();
  let id = 0;
  let failure;
  const fail = (error) => {
    failure ??= error;
    ready.reject(failure);
    for (const entry of pending.values()) entry.reject(failure);
  };
  stream
    .on("error", fail)
    .on("end", () => fail(new Error("gRPC stream ended")));
  stream.on("data", (frame) => {
    switch (frame.message) {
      case "ready":
        ready.resolve();
        break;
      case "drawing":
        onEvent({ kind: "submit", value: frame.drawing });
        break;
      case "settings":
        onEvent({ kind: "settings", value: frame.settings });
        break;
      case "snapshot":
      case "ack":
        pending.get(frame.id)?.resolve(frame[frame.message]);
        break;
    }
  });
  const timer = setTimeout(
    () => fail(new Error("gRPC stream did not become ready")),
    5000,
  );
  try {
    await ready.promise;
  } catch (error) {
    client.close();
    throw error;
  } finally {
    clearTimeout(timer);
  }
  return {
    async call(method, value) {
      if (failure) throw failure;
      const callId = ++id;
      const entry = Promise.withResolvers();
      pending.set(callId, entry);
      const timeout = setTimeout(
        () => entry.reject(new Error("gRPC call timed out")),
        5000,
      );
      try {
        stream.write({ id: callId, [method]: value });
        return await entry.promise;
      } finally {
        clearTimeout(timeout);
        pending.delete(callId);
      }
    },
    close() {
      stream.cancel();
      client.close();
    },
  };
}

export const transports = {
  prpc: { serve: servePrpc, open: openPrpc },
  socketio: { serve: serveSocketIo, open: openSocketIo },
  grpc: { serve: serveGrpc, open: openGrpc },
  deepkit: { serve: serveDeepkit, open: openDeepkit },
};
