import { BODY_LIMIT, DEADLINE, EVENT, EVENT_PROTOCOL, PROTOCOL_VERSION, readCallId, RpcError } from "./wire.ts";

type Pending = {
  resolve: (bytes: Uint8Array) => void;
  reject: (error: Error) => void;
  timer: ReturnType<typeof setTimeout>;
};

export type BrowserSession = {
  call(operation: number, encode: (version: number) => Uint8Array): Promise<{ bytes: Uint8Array; version: number }>;
  close(): void;
};

export function connectSocket(url: URL, offered: readonly number[], options: {
  bodyLimit?: number;
  onEvent?: (event: number, bytes: Uint8Array) => void;
  onClose?: () => void;
  open?: (url: URL, protocol?: string) => WebSocket;
} = {}): Promise<BrowserSession> {
  const { bodyLimit = BODY_LIMIT, onEvent, onClose, open = (url, protocol) => new WebSocket(url, protocol) } = options;
  if (!Number.isSafeInteger(bodyLimit) || bodyLimit < 1) throw new RangeError("Invalid pRPC body limit");
  if (offered.length < 2 || offered.length > 512 || offered.length % 2 ||
      offered.some(mask => !Number.isInteger(mask) || mask < 0 || mask > 255)) {
    throw new RangeError("Invalid pRPC version masks");
  }
  const socket = open(url, onEvent ? EVENT_PROTOCOL : undefined);
  socket.binaryType = "arraybuffer";
  const pending = new Map<number, Pending>();
  let versions: Uint8Array | undefined;
  let nextId = 0;

  async function call(operation: number, encode: (version: number) => Uint8Array) {
    if (!versions || socket.readyState !== 1) throw new RpcError("connection_closed");
    if (pending.size >= 64) throw new RpcError("too_many_calls");
    const requestVersion = versions[operation * 2];
    const version = versions[operation * 2 + 1];
    if (!requestVersion || !version) throw new RpcError("unsupported_operation");
    const body = encode(requestVersion);
    if (body.length > bodyLimit) throw new RpcError("body_too_large");
    if (nextId === 0xffff_ffff) throw new RpcError("call_ids_exhausted");
    const id = ++nextId;
    const frame = new Uint8Array(2 + Math.ceil((32 - Math.clz32(id)) / 7) + body.length);
    frame[0] = 2;
    frame[1] = operation;
    let cursor = 2;
    let remaining = id;
    while (remaining >= 128) {
      frame[cursor++] = (remaining & 127) | 128;
      remaining >>>= 7;
    }
    frame[cursor++] = remaining;
    frame.set(body, cursor);
    const bytes = await new Promise<Uint8Array>((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new RpcError("request_timeout"));
      }, DEADLINE);
      pending.set(id, { resolve, reject, timer });
      try { socket.send(frame); }
      catch (error) {
        pending.delete(id);
        clearTimeout(timer);
        reject(error);
      }
    });
    return { bytes, version };
  }

  return new Promise((resolve, reject) => {
    const handshake = setTimeout(() => {
      reject(new RpcError("request_timeout"));
      socket.close();
    }, DEADLINE);
    socket.addEventListener("open", () => socket.send(Uint8Array.of(0, PROTOCOL_VERSION, ...offered)), { once: true });
    socket.addEventListener("close", () => {
      clearTimeout(handshake);
      const error = new RpcError("connection_closed");
      reject(error);
      for (const item of pending.values()) {
        clearTimeout(item.timer);
        item.reject(error);
      }
      pending.clear();
      if (versions) onClose?.();
    }, { once: true });
    socket.addEventListener("message", event => {
      try {
        if (!(event.data instanceof ArrayBuffer)) throw new RpcError("invalid_frame");
        const bytes = new Uint8Array(event.data);
        if (!versions) {
          if (bytes.length !== offered.length + 2 || bytes[0] !== 1 || bytes[1] !== PROTOCOL_VERSION ||
              bytes.subarray(2).some((v, i) => v > 8 || (v !== 0 && !(offered[i] & (1 << (v - 1)))))) {
            throw new RpcError("invalid_frame");
          }
          versions = bytes.subarray(2);
          clearTimeout(handshake);
          resolve({ call, close: () => socket.close() });
          return;
        }
        if (bytes[0] === EVENT) {
          if (!onEvent || socket.protocol !== EVENT_PROTOCOL || bytes.length < 2 || bytes.length - 2 > bodyLimit) throw new RpcError("invalid_event");
          onEvent(bytes[1], bytes.subarray(2));
          return;
        }
        if (bytes[0] !== 3 && bytes[0] !== 4) throw new RpcError("invalid_frame");
        const { id, offset } = readCallId(bytes, 1);
        if (bytes.length - offset > bodyLimit) throw new RpcError("invalid_frame");
        const item = pending.get(id);
        if (!item) return;
        pending.delete(id);
        clearTimeout(item.timer);
        const body = bytes.subarray(offset);
        if (bytes[0] === 4) item.reject(new RpcError(new TextDecoder().decode(body)));
        else item.resolve(body);
      } catch {
        // Browsers only allow 1000 and user-defined close codes from JavaScript.
        socket.close(4002, "Invalid pRPC frame");
      }
    });
  });
}
