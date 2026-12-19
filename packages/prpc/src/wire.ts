export const PROTOCOL_VERSION = 1;
export const BODY_LIMIT = 4096;
export const DEADLINE = 5000;
export const LIMIT = 64;
export const HELLO = 0;
export const READY = 1;
export const CALL = 2;
export const RESULT = 3;
export const FAILURE = 4;
export const EVENT = 5;
export const EVENT_PROTOCOL = "prpc.events";

export class RpcError extends Error {
  constructor(readonly code: string) { super(code); }
}

export function varintSize(id: number): number {
  return Math.ceil((32 - Math.clz32(id)) / 7);
}

export function writeFrame(type: number, id: number, body: Uint8Array, operation?: number): Uint8Array {
  let offset = operation === undefined ? 1 : 2;
  const message = new Uint8Array(offset + varintSize(id) + body.length);
  message[0] = type;
  if (operation !== undefined) message[1] = operation;
  let remaining = id;
  while (remaining >= 128) {
    message[offset++] = (remaining & 127) | 128;
    remaining >>>= 7;
  }
  message[offset++] = remaining;
  message.set(body, offset);
  return message;
}

export function readVarint(bytes: Uint8Array, offset = 0) {
  const first = bytes[offset];
  if (first < 128) return { value: BigInt(first), offset: offset + 1 };
  let value = 0n;
  for (let index = 0; index < 10 && offset < bytes.length; index++) {
    const byte = bytes[offset++];
    if (index === 9 && byte > 1) break;
    value |= BigInt(byte & 127) << BigInt(index * 7);
    if (byte < 128) return { value, offset };
  }
  throw new RangeError("Invalid Pojoc varint");
}

export function readCallId(bytes: Uint8Array, start: number) {
  let id = 0;
  const length = Math.min(bytes.length - start, 5);
  for (let i = 0; i < length; i++) {
    const byte = bytes[start + i];
    if (i === 4 && byte > 15) break;
    id |= (byte & 127) << (i * 7);
    if (byte < 128) {
      if (byte === 0) break;
      return { id: id >>> 0, offset: start + i + 1 };
    }
  }
  throw new RpcError("invalid_call_id");
}
