import WebSocket, { WebSocketServer } from "ws";
import type { Server } from "node:http";
import { reservedMethodNames } from "./method-names.ts";

import { BODY_LIMIT, DEADLINE, EVENT, EVENT_PROTOCOL, PROTOCOL_VERSION, readCallId, RpcError } from "./wire.ts";
import { httpClientMethod, httpHandler } from "./http.ts";
export { BODY_LIMIT, DEADLINE, readVarint, RpcError } from "./wire.ts";

export interface Codec<Value, Input = Value> {
  versions: readonly number[];
  encode(value: Input, version: number): Uint8Array;
  decode(bytes: Uint8Array, version: number): Value;
  encodePayload?(value: Input, version: number): Uint8Array;
  decodePayload?(bytes: Uint8Array, version: number): Value;
}

export function pojocCodec<Value>(generated: {
  version: bigint | number;
  encodeForVersion(value: Value, version: number): Uint8Array;
  decodeFrom(bytes: Uint8Array): { value: Value; version: bigint; offset: number };
  encodePayloadForVersion?(value: Value, version: number): Uint8Array;
  decodePayloadForVersion?(bytes: Uint8Array, version: number): Value;
}, options: {
  versions?: readonly number[];
  canDowngrade?: (value: Value, version: number) => boolean;
} = {}): Codec<Value> {
  const latest = Number(generated.version);
  function checkDowngrade(value: Value, version: number) {
    if (version < latest && !options.canDowngrade?.(value, version)) {
      throw new RpcError("unsupported_feature");
    }
  }
  const codec: Codec<Value> = {
    versions: options.versions ?? [latest],
    encode(value, version) {
      checkDowngrade(value, version);
      return generated.encodeForVersion(value, version);
    },
    decode(bytes, version) {
      const frame = generated.decodeFrom(bytes);
      if (frame.offset !== bytes.length || frame.version !== BigInt(version)) {
        throw new RpcError("invalid_frame");
      }
      return frame.value;
    },
  };
  if (generated.encodePayloadForVersion && generated.decodePayloadForVersion) {
    codec.encodePayload = (value, version) => {
      checkDowngrade(value, version);
      return generated.encodePayloadForVersion!(value, version);
    };
    codec.decodePayload = (bytes, version) => generated.decodePayloadForVersion!(bytes, version);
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

// The heterogeneous object is erased at the wire boundary. Mapped types retain
// each method's own types at the public call and handler boundaries.
type Methods = Record<string, Method<any, any, any>>;
export type SocketPeer = {
  sendEvent(event: number, payload: Uint8Array): void;
  close(): void;
};

type Handlers<M extends Methods, Context extends unknown[] = []> = {
  [K in keyof M]: (request: ReturnType<M[K]["request"]["decode"]>, ...context: Context) =>
    ReturnType<M[K]["response"]["decode"]> | Promise<ReturnType<M[K]["response"]["decode"]>>;
};
type Client<M extends Methods> = {
  [K in keyof M]: (input: Parameters<M[K]["request"]["encode"]>[0]) =>
    Promise<ReturnType<M[K]["response"]["decode"]>>;
};

type VersionOptions<M extends Methods> = Partial<Record<keyof M, {
  request?: readonly number[];
  response?: readonly number[];
}>>;

type ReservedMethod = typeof reservedMethodNames[number];

export function defineService<M extends Methods>(
  path: string,
  methods: M & Partial<Record<ReservedMethod, never>>,
  { httpBodyLimit = BODY_LIMIT }: { httpBodyLimit?: number } = {},
) {
  if (!Number.isSafeInteger(httpBodyLimit) || httpBodyLimit < 1) {
    throw new RangeError("pRPC HTTP body limit must be a positive integer");
  }
  if (!path.startsWith("/") || path.includes("?") || path.includes("#")) {
    throw new TypeError("pRPC service path must be an absolute path");
  }
  for (const name of reservedMethodNames) {
    if (Object.hasOwn(methods, name)) throw new TypeError(`pRPC method name '${name}' is reserved`);
  }
  const entries = Object.entries(methods);
  if (!entries.length || entries.length > 256) throw new RangeError("Expected 1 to 256 pRPC methods");
  const explicit = entries.some(([, method]) => method.id !== undefined);
  const ids = new Set<number>();
  const methodsById = entries.map(([name, method], index) => {
    const id = explicit ? method.id : index;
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
  const supportsPayloads = methodsById.every(({ method }) =>
    [method.request, method.response].every(codec => codec.encodePayload && codec.decodePayload),
  );
  function bind<Context extends unknown[]>(handlers: Handlers<M, Context>, payloadOnly = false) {
    return new Map(methodsById.map(({ name, method, id }) => {
      const handler = handlers[name];
      if (!Object.hasOwn(handlers, name) || typeof handler !== "function") throw new TypeError(`Missing handler for ${name}`);
      const read = payloadOnly ? method.request.decodePayload!.bind(method.request) : method.request.decode.bind(method.request);
      const write = payloadOnly ? method.response.encodePayload!.bind(method.response) : method.response.encode.bind(method.response);
      const invoke = (bytes: Uint8Array, requestVersion: number, responseVersion: number, ...context: Context) => {
        let request;
        try { request = read(bytes, requestVersion); }
        catch (error) { throw rpcError(error, "invalid_request"); }
        const encode = (reply: ReturnType<typeof method.response.decode>) => {
          try { return write(reply, responseVersion); }
          catch (error) { throw rpcError(error, "invalid_response"); }
        };
        const reply = handler(request, ...context);
        return reply != null && typeof (reply as PromiseLike<unknown>).then === "function"
          ? Promise.resolve(reply).then(encode) : encode(reply);
      };
      return [id, invoke] as const;
    }));
  }

  function createClient(url: string | URL, options: { fresh?: boolean; versions?: VersionOptions<M> } = {}): Client<M> {
    const origin = new URL(url);
    return Object.fromEntries(methodsById.map(({ name, method, id }) => {
      const selected = options.versions?.[name];
      const requests = supportedVersions(masks[2 * id], selected?.request);
      const responses = supportedVersions(masks[2 * id + 1], selected?.response);
      const endpoint = new URL(path.replace(/\/$/, "") + "/" + id, origin);
      return [name, httpClientMethod(endpoint, method.request, method.response, requests, responses, options.fresh, method.httpGet, httpBodyLimit)];
    })) as Client<M>;
  }

  return {
    attach(server: Server, handlers: Handlers<M, [SocketPeer]>, options: {
      bodyLimit?: number; origin?: string; onClose?: (peer: SocketPeer) => void;
    } = {}) {
      if (!supportsPayloads) throw new RpcError("unsupported_operation");
      return attach(server, path, masks, bind(handlers, true), explicit, options);
    },
    httpHandler(handlers: Handlers<M>) {
      return httpHandler(path, masks, bind(handlers), new Set(methodsById.filter(({method}) => method.httpGet).map(({id}) => id)), httpBodyLimit);
    },
    client: createClient,
    async connect(url: string | URL, options: { versions?: VersionOptions<M>; onEvent?: (id: number, bytes: Uint8Array) => void } = {}) {
      const endpoint = new URL(url);
      endpoint.pathname = path;
      if (!supportsPayloads) throw new RpcError("unsupported_operation");
      const offered = masks.slice();
      for (const { name, id } of methodsById) {
        const choices = options.versions?.[name];
        if (choices?.request) offered[2 * id] &= versionMask(choices.request);
        if (choices?.response) offered[2 * id + 1] &= versionMask(choices.response);
      }
      const session = await connect(endpoint, offered, options.onEvent);
      const client = Object.fromEntries(methodsById.map(({ name, method, id }) => [
        name, (input: unknown) => session.call(
          id, version => method.request.encodePayload!(input, version),
          (bytes, version) => method.response.decodePayload!(bytes, version),
        ),
      ])) as Client<M>;
      return Object.assign(client, { connection: { close: session.close } });
    },
  };
}

function supportedVersions(mask: number, requested?: readonly number[]) {
  const allowed = requested ? mask & versionMask(requested) : mask;
  return Array.from({length: 8}, (_, i) => i + 1).filter(version => allowed & (1 << (version - 1)));
}

function versionMask(versions: readonly number[]) {
  let mask = 0;
  for (const version of versions) {
    if (!Number.isInteger(version) || version < 1 || version > 8) {
      throw new RangeError("pRPC sessions support schema versions 1 through 8");
    }
    mask |= 1 << (version - 1);
  }
  return mask;
}

function rpcError(error: unknown, fallback: string) {
  return error instanceof RpcError ? error : new RpcError(fallback);
}

const HELLO = 0, READY = 1, CALL = 2, RESULT = 3, FAILURE = 4;
const LIMIT = 64;
const SOCKET_OPTIONS = { maxPayload: BODY_LIMIT + 7, perMessageDeflate: false };

function latest(mask: number): number {
  return 32 - Math.clz32(mask);
}

function varintSize(id: number): number {
  return Math.ceil((32 - Math.clz32(id)) / 7);
}

function frame(type: number, id: number, body: Uint8Array, operation?: number) {
  let offset = operation === undefined ? 1 : 2;
  const idSize = varintSize(id);
  const message = Buffer.allocUnsafe(offset + idSize + body.length);
  message[0] = type;
  if (operation !== undefined) message[1] = operation;
  while (id >= 128) {
    message[offset++] = (id & 127) | 128;
    id >>>= 7;
  }
  message[offset++] = id;
  message.set(body, offset);
  return message;
}

function reply(socket: WebSocket, type: number, id: number, body: Uint8Array, bodyLimit = BODY_LIMIT) {
  if (socket.readyState !== WebSocket.OPEN) return;
  if (socket.bufferedAmount > LIMIT * (bodyLimit + 7)) {
    socket.terminate();
    return;
  }
  socket.send(frame(type, id, body));
}

type SocketOperations = ReadonlyMap<number, (body: Uint8Array, requestVersion: number, responseVersion: number, peer: SocketPeer) => Uint8Array | Promise<Uint8Array>>;

function attach(
  server: Server, path: string, masks: number[],
  operations: SocketOperations,
  explicit: boolean,
  { bodyLimit = BODY_LIMIT, origin, onClose }: { bodyLimit?: number; origin?: string; onClose?: (peer: SocketPeer) => void },
) {
  if (attachedServers.has(server)) throw new Error("This server already has a pRPC service");
  if (!Number.isSafeInteger(bodyLimit) || bodyLimit < 1) throw new RangeError("Invalid pRPC body limit");
  const listener = new WebSocketServer({
    ...SOCKET_OPTIONS, maxPayload: Math.max(514, bodyLimit + 7), server, path,
    verifyClient: origin === undefined ? undefined : (info: { origin: string }) => info.origin === origin,
  });
  attachedServers.add(server);
  listener.once("close", () => attachedServers.delete(server));
  listener.on("connection", socket => {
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
        if (socket.bufferedAmount > LIMIT * (bodyLimit + 7)) return socket.terminate();
        const bytes = Buffer.allocUnsafe(payload.length + 2);
        bytes[0] = EVENT;
        bytes[1] = event;
        bytes.set(payload, 2);
        socket.send(bytes);
      },
      close: () => socket.close(),
    };
    socket.once("close", () => {
      clearTimeout(handshake);
      onClose?.(peer);
    });

    socket.on("message", (message, binary) => {
      if (!binary || !Buffer.isBuffer(message)) return socket.close(1002);
      if (!versions) {
        if (message.length < 4 || message.length > 514 || message.length % 2 !== 0 ||
            (!explicit && message.length !== 2 + masks.length) ||
            message[0] !== HELLO || message[1] !== PROTOCOL_VERSION) return socket.close(1002);
        versions = Array.from(message.subarray(2), (mask, index) => latest(mask & (masks[index] ?? 0)));
        clearTimeout(handshake);
        socket.send(Buffer.from([READY, PROTOCOL_VERSION, ...versions]));
        return;
      }
      if (message.length < 3 || message[0] !== CALL) return socket.close(1002);
      const operation = message[1];
      let header;
      try {
        header = readCallId(message, 2);
      } catch {
        return socket.close(1002);
      }
      const { id, offset } = header;
      if (id === 0 || pending.has(id)) return socket.close(1002);
      if (pending.size >= LIMIT) {
        reply(socket, FAILURE, id, Buffer.from("too_many_calls"));
        return;
      }
      const requestVersion = versions[operation * 2];
      const responseVersion = versions[operation * 2 + 1];
      const handle = operations.get(operation);
      if (!handle || !requestVersion || !responseVersion) {
        reply(socket, FAILURE, id, Buffer.from("unsupported_operation"));
        return;
      }
      pending.add(id);
      function fail(error: unknown) {
        pending.delete(id);
        const reason = Buffer.from(rpcError(error, "internal_error").code);
        reply(socket, FAILURE, id, reason.length <= bodyLimit ? reason : Buffer.from("internal_error"), bodyLimit);
      }
      function succeed(result: Uint8Array) {
        pending.delete(id);
        if (result.length > bodyLimit) {
          return fail(new RpcError("invalid_response"));
        }
        reply(socket, RESULT, id, result, bodyLimit);
      }
      const bytes = message.subarray(offset);
      try {
        if (bytes.length > bodyLimit) throw new RpcError("body_too_large");
        const result = handle(bytes, requestVersion, responseVersion, peer);
        if (result instanceof Promise) void result.then(succeed).catch(fail);
        else succeed(result);
      } catch (error) {
        fail(error);
      }
    });
  });
  return listener;
}

const attachedServers = new WeakSet<Server>();

type PendingCall = {
  resolve: (body: Uint8Array) => void;
  reject: (error: Error) => void;
  timer: ReturnType<typeof setTimeout>;
};

async function connect(url: URL, offered: number[], onEvent?: (id: number, bytes: Uint8Array) => void) {
  const socket = new WebSocket(url, onEvent ? [EVENT_PROTOCOL] : [], SOCKET_OPTIONS);
  const pending = new Map<number, PendingCall>();
  let versions: Buffer | undefined;
  let nextId = 0;

  const ready = new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(new RpcError("request_timeout"));
      socket.terminate();
    }, DEADLINE);
    socket.once("open", () => socket.send(Buffer.from([HELLO, PROTOCOL_VERSION, ...offered])));
    socket.on("error", reject);
    socket.once("close", () => {
      clearTimeout(timer);
      const error = new RpcError("connection_closed");
      reject(error);
      for (const call of pending.values()) {
        clearTimeout(call.timer);
        call.reject(error);
      }
      pending.clear();
    });
    socket.on("message", (message, binary) => {
      if (!binary || !Buffer.isBuffer(message)) return socket.close(1002);
      if (!versions) {
        if (message.length !== 2 + offered.length || message[0] !== READY || message[1] !== PROTOCOL_VERSION ||
            message.subarray(2).some((v, index) => v > 8 || (v > 0 && !(offered[index] & (1 << (v - 1)))))) {
          return socket.close(1002);
        }
        versions = message.subarray(2);
        clearTimeout(timer);
        resolve();
        return;
      }
      if (message[0] === EVENT && onEvent) {
        if (message.length < 2 || message.length - 2 > BODY_LIMIT) return socket.close(1002);
        try { onEvent(message[1], message.subarray(2)); }
        catch { socket.close(1002); }
        return;
      }
      if (message.length < 2 || (message[0] !== RESULT && message[0] !== FAILURE)) {
        return socket.close(1002);
      }
      let header;
      try {
        header = readCallId(message, 1);
      } catch {
        return socket.close(1002);
      }
      const { id, offset } = header;
      if (id === 0 || message.length - offset > BODY_LIMIT) return socket.close(1002);
      const call = pending.get(id);
      if (!call) return; // A reply can arrive after its caller's deadline.
      pending.delete(id);
      clearTimeout(call.timer);
      try {
        if (message[0] === FAILURE) throw new RpcError(message.toString("utf8", offset));
        call.resolve(message.subarray(offset));
      } catch (error) {
        call.reject(error instanceof Error ? error : new RpcError("invalid_response"));
      }
    });
  });

  await ready;
  const selected = versions!;

  async function call<Reply>(
    operation: number,
    encode: (version: number) => Uint8Array,
    decode: (bytes: Uint8Array, version: number) => Reply,
  ): Promise<Reply> {
    if (socket.readyState !== WebSocket.OPEN) throw new RpcError("connection_closed");
    if (pending.size >= LIMIT) throw new RpcError("too_many_calls");
    const requestVersion = selected[operation * 2];
    const responseVersion = selected[operation * 2 + 1];
    if (!requestVersion || !responseVersion) throw new RpcError("unsupported_operation");
    let bytes: Uint8Array;
    try {
      bytes = encode(requestVersion);
    } catch (error) {
      throw rpcError(error, "invalid_request");
    }
    if (bytes.length > BODY_LIMIT) throw new RpcError("body_too_large");
    if (nextId === 0xffff_ffff) throw new RpcError("call_ids_exhausted");
    const id = ++nextId;
    const message = frame(CALL, id, bytes, operation);
    const response = await new Promise<Uint8Array>((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new RpcError("request_timeout"));
      }, DEADLINE);
      pending.set(id, { resolve, reject, timer });
      socket.send(message, error => {
        if (!error) return;
        pending.delete(id);
        clearTimeout(timer);
        reject(error);
      });
    });
    try {
      return decode(response, responseVersion);
    } catch (error) {
      throw rpcError(error, "invalid_response");
    }
  }

  return { call, close: () => socket.close() };
}
