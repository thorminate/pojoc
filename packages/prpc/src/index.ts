import WebSocket, { WebSocketServer } from "ws";
import type { Server } from "node:http";
import { reservedMethodNames } from "./method-names.ts";
import {
  assertBodyLimit,
  BODY_LIMIT,
  CALL,
  DEADLINE,
  EVENT,
  EVENT_PROTOCOL,
  FAILURE,
  HELLO,
  LIMIT,
  PROTOCOL_VERSION,
  READY,
  RESULT,
  RpcError,
  readCallId,
  rpcError,
  writeFrame,
} from "./wire.ts";
import { runClientSession } from "./session.ts";
import { httpClientMethod, httpHandler } from "./http.ts";
export { BODY_LIMIT, DEADLINE, readVarint, RpcError } from "./wire.ts";

export interface Codec<Value, Input = Value> {
  versions: readonly number[];
  encode(value: Input, version: number): Uint8Array;
  decode(bytes: Uint8Array, version: number): Value;
  encodePayload?(value: Input, version: number): Uint8Array;
  decodePayload?(bytes: Uint8Array, version: number): Value;
}

export function pojocCodec<Value>(
  generated: {
    version: bigint | number;
    encodeForVersion(value: Value, version: number): Uint8Array;
    decodeFrom(bytes: Uint8Array): { value: Value; version: bigint; offset: number };
    encodePayloadForVersion?(value: Value, version: number): Uint8Array;
    decodePayloadForVersion?(bytes: Uint8Array, version: number): Value;
  },
  options: { versions?: readonly number[]; canDowngrade?: (value: Value, version: number) => boolean } = {},
): Codec<Value> {
  const latest = Number(generated.version);
  const check = (value: Value, ver: number) => {
    if (ver < latest && !options.canDowngrade?.(value, ver)) throw new RpcError("unsupported_feature");
  };
  const codec: Codec<Value> = {
    versions: options.versions ?? [latest],
    encode(value, ver) {
      check(value, ver);
      return generated.encodeForVersion(value, ver);
    },
    decode(bytes, ver) {
      const frame = generated.decodeFrom(bytes);
      if (frame.offset !== bytes.length || frame.version !== BigInt(ver)) throw new RpcError("invalid_frame");
      return frame.value;
    },
  };
  if (generated.encodePayloadForVersion && generated.decodePayloadForVersion) {
    codec.encodePayload = (value, ver) => {
      check(value, ver);
      return generated.encodePayloadForVersion!(value, ver);
    };
    codec.decodePayload = (bytes, ver) => generated.decodePayloadForVersion!(bytes, ver);
  }
  return codec;
}

type Method<Input, Request, Reply> = {
  request: Codec<Request, Input>;
  response: Codec<Reply>;
  id?: number;
  httpGet?: boolean;
};

export function unary<Input, Request, Reply>(
  request: Codec<Request, Input>,
  response: Codec<Reply>,
  id?: number,
  options: { httpGet?: boolean } = {},
): Method<Input, Request, Reply> {
  return { request, response, id, httpGet: options.httpGet };
}

type Methods = Record<string, Method<any, any, any>>;
export type SocketPeer = {
  sendEvent(event: number, payload: Uint8Array): void;
  close(): void;
};
type Handlers<M extends Methods, Context extends unknown[] = []> = {
  [K in keyof M]: (
    request: ReturnType<M[K]["request"]["decode"]>,
    ...context: Context
  ) => ReturnType<M[K]["response"]["decode"]> | Promise<ReturnType<M[K]["response"]["decode"]>>;
};
type Client<M extends Methods> = {
  [K in keyof M]: (
    input: Parameters<M[K]["request"]["encode"]>[0],
  ) => Promise<ReturnType<M[K]["response"]["decode"]>>;
};
type VersionOptions<M extends Methods> = Partial<
  Record<keyof M, { request?: readonly number[]; response?: readonly number[] }>
>;
type ReservedMethod = (typeof reservedMethodNames)[number];

export function defineService<M extends Methods>(
  path: string,
  methods: M & Partial<Record<ReservedMethod, never>>,
  { httpBodyLimit = BODY_LIMIT }: { httpBodyLimit?: number } = {},
) {
  assertBodyLimit(httpBodyLimit, "pRPC HTTP body limit must be a positive integer");
  if (!path.startsWith("/") || path.includes("?") || path.includes("#")) {
    throw new TypeError("pRPC service path must be an absolute path");
  }
  for (const name of reservedMethodNames) {
    if (Object.hasOwn(methods, name)) throw new TypeError(`pRPC method name '${name}' is reserved`);
  }
  const entries = Object.entries(methods);
  if (!entries.length || entries.length > 256) throw new RangeError("Expected 1 to 256 pRPC methods");
  const explicit = entries.some(([, m]) => m.id !== undefined);
  const ids = new Set<number>();
  const methodsById = entries.map(([name, method], idx) => {
    const id = explicit ? method.id : idx;
    if (id === undefined || !Number.isInteger(id) || id < 0 || id > 255 || ids.has(id)) {
      throw new RangeError("pRPC method IDs must be distinct integers from 0 to 255");
    }
    ids.add(id);
    return { name, method, id };
  });
  const masks = Array<number>(2 * (Math.max(...ids) + 1)).fill(0);
  for (const { method, id } of methodsById) {
    masks[id * 2] = versionMask(method.request.versions);
    masks[id * 2 + 1] = versionMask(method.response.versions);
  }
  const supportsPayloads = methodsById.every(({ method: m }) =>
    [m.request, m.response].every((c) => c.encodePayload && c.decodePayload),
  );
  function bind<Context extends unknown[]>(handlers: Handlers<M, Context>, payloadOnly = false) {
    return new Map(
      methodsById.map(({ name, method, id }) => {
        const handler = handlers[name];
        if (!Object.hasOwn(handlers, name) || typeof handler !== "function") {
          throw new TypeError(`Missing handler for ${name}`);
        }
        const read = payloadOnly
          ? method.request.decodePayload!.bind(method.request)
          : method.request.decode.bind(method.request);
        const write = payloadOnly
          ? method.response.encodePayload!.bind(method.response)
          : method.response.encode.bind(method.response);
        const invoke = (bytes: Uint8Array, reqVer: number, resVer: number, ...ctx: Context) => {
          let req;
          try {
            req = read(bytes, reqVer);
          } catch (e) {
            throw rpcError(e, "invalid_request");
          }
          const encode = (reply: ReturnType<typeof method.response.decode>) => {
            try {
              return write(reply, resVer);
            } catch (e) {
              throw rpcError(e, "invalid_response");
            }
          };
          const reply = handler(req, ...ctx);
          return reply != null && typeof (reply as PromiseLike<unknown>).then === "function"
            ? Promise.resolve(reply).then(encode)
            : encode(reply);
        };
        return [id, invoke] as const;
      }),
    );
  }

  return {
    attach(
      server: Server,
      handlers: Handlers<M, [SocketPeer]>,
      options: { bodyLimit?: number; origin?: string; onClose?: (peer: SocketPeer) => void } = {},
    ) {
      if (!supportsPayloads) throw new RpcError("unsupported_operation");
      return attach(server, path, masks, bind(handlers, true), explicit, options);
    },
    httpHandler(handlers: Handlers<M>) {
      return httpHandler(
        path,
        masks,
        bind(handlers),
        new Set(methodsById.filter(({ method }) => method.httpGet).map(({ id }) => id)),
        httpBodyLimit,
      );
    },
    client(url: string | URL, options: { fresh?: boolean; versions?: VersionOptions<M> } = {}): Client<M> {
      const origin = new URL(url);
      const base = path.replace(/\/$/, "") + "/";
      return Object.fromEntries(
        methodsById.map(({ name, method, id }) => {
          const sel = options.versions?.[name];
          return [
            name,
            httpClientMethod(
              new URL(base + id, origin),
              method.request,
              method.response,
              supportedVersions(masks[2 * id], sel?.request),
              supportedVersions(masks[2 * id + 1], sel?.response),
              options.fresh,
              method.httpGet,
              httpBodyLimit,
            ),
          ];
        }),
      ) as Client<M>;
    },
    async connect(
      url: string | URL,
      options: {
        bodyLimit?: number;
        versions?: VersionOptions<M>;
        onEvent?: (id: number, bytes: Uint8Array) => void;
        onClose?: () => void;
      } = {},
    ) {
      const endpoint = new URL(url);
      endpoint.pathname = path;
      if (!supportsPayloads) throw new RpcError("unsupported_operation");
      const offered = masks.slice();
      for (const { name, id } of methodsById) {
        const c = options.versions?.[name];
        if (c?.request) offered[2 * id] &= versionMask(c.request);
        if (c?.response) offered[2 * id + 1] &= versionMask(c.response);
      }
      const session = await connect(endpoint, offered, options);
      const client = Object.fromEntries(
        methodsById.map(({ name, method, id }) => [
          name,
          async (input: unknown) => {
            const { bytes, version } = await session.call(id, (v) => method.request.encodePayload!(input, v));
            try {
              return method.response.decodePayload!(bytes, version);
            } catch (e) {
              throw rpcError(e, "invalid_response");
            }
          },
        ]),
      ) as Client<M>;
      return Object.assign(client, { connection: { close: session.close } });
    },
  };
}

function supportedVersions(mask: number, requested?: readonly number[]) {
  const allowed = requested ? mask & versionMask(requested) : mask;
  return Array.from({ length: 8 }, (_, i) => i + 1).filter((v) => allowed & (1 << (v - 1)));
}

function versionMask(versions: readonly number[]) {
  let mask = 0;
  for (const v of versions) {
    if (!Number.isInteger(v) || v < 1 || v > 8) {
      throw new RangeError("pRPC sessions support schema versions 1 through 8");
    }
    mask |= 1 << (v - 1);
  }
  return mask;
}

const INTERNAL_ERROR = Buffer.from("internal_error");
const attachedServers = new WeakSet<Server>();

function failureBody(code: string, bodyLimit: number): Buffer {
  const reason = Buffer.from(code);
  return reason.length <= bodyLimit
    ? reason
    : INTERNAL_ERROR.subarray(0, Math.min(bodyLimit, INTERNAL_ERROR.length));
}

function sendFrame(socket: WebSocket, bytes: Uint8Array, bodyLimit: number) {
  if (socket.readyState !== WebSocket.OPEN) return;
  if (socket.bufferedAmount > LIMIT * (bodyLimit + 7)) return socket.terminate();
  socket.send(bytes);
}

type SocketOperations = ReadonlyMap<
  number,
  (body: Uint8Array, reqVer: number, resVer: number, peer: SocketPeer) => Uint8Array | Promise<Uint8Array>
>;

function attach(
  server: Server,
  path: string,
  masks: number[],
  operations: SocketOperations,
  explicit: boolean,
  { bodyLimit = BODY_LIMIT, origin, onClose }: { bodyLimit?: number; origin?: string; onClose?: (peer: SocketPeer) => void },
) {
  if (attachedServers.has(server)) throw new Error("This server already has a pRPC service");
  assertBodyLimit(bodyLimit);
  const listener = new WebSocketServer({
    perMessageDeflate: false,
    maxPayload: Math.max(514, bodyLimit + 7),
    server,
    path,
    verifyClient: origin === undefined ? undefined : (info: { origin: string }) => info.origin === origin,
  });
  attachedServers.add(server);
  listener.once("close", () => attachedServers.delete(server));
  listener.on("connection", (socket) => {
    let versions: number[] | undefined;
    const pending = new Set<number>();
    const handshake = setTimeout(() => socket.close(1002), DEADLINE);
    socket.on("error", () => socket.terminate());
    const peer: SocketPeer = {
      sendEvent(event, payload) {
        if (!versions || socket.protocol !== EVENT_PROTOCOL || socket.readyState !== WebSocket.OPEN) return;
        if (!Number.isInteger(event) || event < 0 || event > 255 || payload.length > bodyLimit) {
          throw new RpcError("invalid_event");
        }
        const bytes = Buffer.allocUnsafe(payload.length + 2);
        bytes[0] = EVENT;
        bytes[1] = event;
        bytes.set(payload, 2);
        sendFrame(socket, bytes, bodyLimit);
      },
      close: () => socket.close(),
    };
    socket.once("close", () => {
      clearTimeout(handshake);
      onClose?.(peer);
    });
    const sendReply = (type: number, id: number, body: Uint8Array) =>
      sendFrame(socket, writeFrame(type, id, body), bodyLimit);

    socket.on("message", (msg, binary) => {
      if (!binary || !Buffer.isBuffer(msg)) return socket.close(1002);
      if (!versions) {
        if (
          msg.length < 4 ||
          msg.length > 514 ||
          msg.length % 2 !== 0 ||
          (!explicit && msg.length !== 2 + masks.length) ||
          msg[0] !== HELLO ||
          msg[1] !== PROTOCOL_VERSION
        ) {
          return socket.close(1002);
        }
        versions = Array.from(msg.subarray(2), (m, i) => 32 - Math.clz32(m & (masks[i] ?? 0)));
        clearTimeout(handshake);
        return socket.send(Buffer.from([READY, PROTOCOL_VERSION, ...versions]));
      }
      if (msg.length < 3 || msg[0] !== CALL) return socket.close(1002);
      let header;
      try {
        header = readCallId(msg, 2);
      } catch {
        return socket.close(1002);
      }
      const { id, offset } = header;
      if (id === 0 || pending.has(id)) return socket.close(1002);
      if (pending.size >= LIMIT) return sendReply(FAILURE, id, failureBody("too_many_calls", bodyLimit));
      const op = msg[1];
      const reqVer = versions[op * 2];
      const resVer = versions[op * 2 + 1];
      const handle = operations.get(op);
      if (!handle || !reqVer || !resVer) {
        return sendReply(FAILURE, id, failureBody("unsupported_operation", bodyLimit));
      }
      pending.add(id);
      const fail = (e: unknown) => {
        pending.delete(id);
        sendReply(FAILURE, id, failureBody(rpcError(e, "internal_error").code, bodyLimit));
      };
      const succeed = (res: Uint8Array) => {
        pending.delete(id);
        if (res.length > bodyLimit) return fail(new RpcError("invalid_response"));
        sendReply(RESULT, id, res);
      };
      try {
        const bytes = msg.subarray(offset);
        if (bytes.length > bodyLimit) throw new RpcError("body_too_large");
        const res = handle(bytes, reqVer, resVer, peer);
        if (res instanceof Promise) void res.then(succeed, fail);
        else succeed(res);
      } catch (e) {
        fail(e);
      }
    });
  });
  return listener;
}

function connect(
  url: URL,
  offered: number[],
  options: { bodyLimit?: number; onEvent?: (id: number, bytes: Uint8Array) => void; onClose?: () => void } = {},
) {
  const { bodyLimit = BODY_LIMIT, onEvent, onClose } = options;
  assertBodyLimit(bodyLimit);
  const socket = new WebSocket(url, onEvent ? [EVENT_PROTOCOL] : [], {
    maxPayload: Math.max(514, bodyLimit + 7),
    perMessageDeflate: false,
  });
  return runClientSession(
    {
      isOpen: () => socket.readyState === WebSocket.OPEN,
      protocol: () => socket.protocol,
      send(bytes, onError) {
        socket.send(bytes, (e) => {
          if (e) onError(e);
        });
      },
      close: () => socket.close(),
      closeProtocolError: () => socket.close(1002),
      abortHandshake: () => socket.terminate(),
      listen({ onOpen, onMessage, onError, onClose: handleClose }) {
        socket.once("open", onOpen);
        socket.on("error", onError);
        socket.once("close", handleClose);
        socket.on("message", (msg, binary) => onMessage(binary && Buffer.isBuffer(msg) ? msg : null));
      },
    },
    offered,
    { bodyLimit, onEvent, onClose },
  );
}
