import {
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
  writeFrame,
} from "./wire.ts";

type Pending = {
  resolve: (bytes: Uint8Array) => void;
  reject: (error: Error) => void;
  timer: ReturnType<typeof setTimeout>;
};

export type ClientSession = {
  call(
    operation: number,
    encode: (version: number) => Uint8Array,
  ): Promise<{ bytes: Uint8Array; version: number }>;
  close(): void;
};

export type SessionTransport = {
  isOpen(): boolean;
  protocol(): string;
  send(bytes: Uint8Array, onError: (error: unknown) => void): void;
  close(): void;
  closeProtocolError(): void;
  abortHandshake(): void;
  listen(handlers: {
    onOpen(): void;
    onMessage(bytes: Uint8Array | null): void;
    onError(error: unknown): void;
    onClose(): void;
  }): void;
};

const utf8 = new TextDecoder();

export function runClientSession(
  transport: SessionTransport,
  offered: readonly number[],
  options: {
    bodyLimit?: number;
    onEvent?: (event: number, bytes: Uint8Array) => void;
    onClose?: () => void;
  } = {},
): Promise<ClientSession> {
  const { bodyLimit = BODY_LIMIT, onEvent, onClose } = options;
  if (!Number.isSafeInteger(bodyLimit) || bodyLimit < 1) {
    throw new RangeError("Invalid pRPC body limit");
  }
  if (
    offered.length < 2 ||
    offered.length > 512 ||
    offered.length % 2 ||
    offered.some((mask) => !Number.isInteger(mask) || mask < 0 || mask > 255)
  ) {
    throw new RangeError("Invalid pRPC version masks");
  }

  const pending = new Map<number, Pending>();
  let versions: Uint8Array | undefined;
  let nextId = 0;

  async function call(operation: number, encode: (version: number) => Uint8Array) {
    if (!versions || !transport.isOpen()) throw new RpcError("connection_closed");
    if (pending.size >= LIMIT) throw new RpcError("too_many_calls");
    const requestVersion = versions[operation * 2];
    const version = versions[operation * 2 + 1];
    if (!requestVersion || !version) throw new RpcError("unsupported_operation");
    let body: Uint8Array;
    try {
      body = encode(requestVersion);
    } catch (error) {
      throw error instanceof RpcError ? error : new RpcError("invalid_request");
    }
    if (body.length > bodyLimit) throw new RpcError("body_too_large");
    if (nextId === 0xffff_ffff) throw new RpcError("call_ids_exhausted");
    const id = ++nextId;
    const message = writeFrame(CALL, id, body, operation);
    const bytes = await new Promise<Uint8Array>((resolve, reject) => {
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new RpcError("request_timeout"));
      }, DEADLINE);
      pending.set(id, { resolve, reject, timer });
      transport.send(message, (error) => {
        pending.delete(id);
        clearTimeout(timer);
        reject(error);
      });
    });
    return { bytes, version };
  }

  return new Promise((resolve, reject) => {
    const handshake = setTimeout(() => {
      reject(new RpcError("request_timeout"));
      transport.abortHandshake();
    }, DEADLINE);

    transport.listen({
      onOpen() {
        transport.send(Uint8Array.of(HELLO, PROTOCOL_VERSION, ...offered), (error) => {
          clearTimeout(handshake);
          reject(error);
        });
      },
      onError(error) {
        reject(error);
      },
      onClose() {
        clearTimeout(handshake);
        const error = new RpcError("connection_closed");
        reject(error);
        for (const item of pending.values()) {
          clearTimeout(item.timer);
          item.reject(error);
        }
        pending.clear();
        if (versions) onClose?.();
      },
      onMessage(bytes) {
        if (bytes === null) {
          transport.closeProtocolError();
          return;
        }
        if (!versions) {
          if (
            bytes.length !== offered.length + 2 ||
            bytes[0] !== READY ||
            bytes[1] !== PROTOCOL_VERSION ||
            bytes
              .subarray(2)
              .some((v, i) => v > 8 || (v !== 0 && !(offered[i] & (1 << (v - 1)))))
          ) {
            transport.closeProtocolError();
            return;
          }
          versions = bytes.subarray(2);
          clearTimeout(handshake);
          resolve({ call, close: () => transport.close() });
          return;
        }
        if (bytes[0] === EVENT) {
          if (
            !onEvent ||
            transport.protocol() !== EVENT_PROTOCOL ||
            bytes.length < 2 ||
            bytes.length - 2 > bodyLimit
          ) {
            transport.closeProtocolError();
            return;
          }
          try {
            onEvent(bytes[1], bytes.subarray(2));
          } catch {
            transport.closeProtocolError();
          }
          return;
        }
        if (bytes.length < 2 || (bytes[0] !== RESULT && bytes[0] !== FAILURE)) {
          transport.closeProtocolError();
          return;
        }
        let header;
        try {
          header = readCallId(bytes, 1);
        } catch {
          transport.closeProtocolError();
          return;
        }
        const { id, offset } = header;
        if (id === 0 || bytes.length - offset > bodyLimit) {
          transport.closeProtocolError();
          return;
        }
        const item = pending.get(id);
        if (!item) return; // A reply can arrive after its caller's deadline.
        pending.delete(id);
        clearTimeout(item.timer);
        const body = bytes.subarray(offset);
        if (bytes[0] === FAILURE) {
          item.reject(new RpcError(utf8.decode(body)));
        } else {
          item.resolve(body);
        }
      },
    });
  });
}
