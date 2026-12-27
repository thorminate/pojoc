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
  constructor(readonly code: string) {
    super(code);
  }
}

export function rpcError(error: unknown, fallback: string): RpcError {
  return error instanceof RpcError ? error : new RpcError(fallback);
}

export function assertBodyLimit(limit: number, message = "Invalid pRPC body limit"): void {
  if (!Number.isSafeInteger(limit) || limit < 1) throw new RangeError(message);
}

export function assertMasks(offered: readonly number[]): void {
  if (
    offered.length < 2 ||
    offered.length > 512 ||
    offered.length % 2 ||
    offered.some((m) => !Number.isInteger(m) || m < 0 || m > 255)
  ) {
    throw new RangeError("Invalid pRPC version masks");
  }
}

export function varintSize(id: number): number {
  return Math.ceil((32 - Math.clz32(id)) / 7);
}

export function writeFrame(type: number, id: number, body: Uint8Array, operation?: number): Uint8Array {
  let off = operation === undefined ? 1 : 2;
  const msg = new Uint8Array(off + varintSize(id) + body.length);
  msg[0] = type;
  if (operation !== undefined) msg[1] = operation;
  let rem = id;
  while (rem >= 128) {
    msg[off++] = (rem & 127) | 128;
    rem >>>= 7;
  }
  msg[off++] = rem;
  msg.set(body, off);
  return msg;
}

export function readVarint(bytes: Uint8Array, offset = 0) {
  const first = bytes[offset];
  if (first < 128) return { value: BigInt(first), offset: offset + 1 };
  let value = 0n;
  for (let i = 0; i < 10 && offset < bytes.length; i++) {
    const b = bytes[offset++];
    if (i === 9 && b > 1) break;
    value |= BigInt(b & 127) << BigInt(i * 7);
    if (b < 128) return { value, offset };
  }
  throw new RangeError("Invalid Pojoc varint");
}

export function readCallId(bytes: Uint8Array, start: number) {
  let id = 0;
  const len = Math.min(bytes.length - start, 5);
  for (let i = 0; i < len; i++) {
    const b = bytes[start + i];
    if (i === 4 && b > 15) break;
    id |= (b & 127) << (i * 7);
    if (b < 128) {
      if (b === 0) break;
      return { id: id >>> 0, offset: start + i + 1 };
    }
  }
  throw new RpcError("invalid_call_id");
}
