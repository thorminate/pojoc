import {
  type WriteCursor,
  reserveWrite,
  writeVarint,
  writeVarint64Parts,
} from "./writer.js";
import type { Cursor } from "./types.js";
import { checkedWide } from "./scalar_writes.js";
import {
  cursorView,
  invalid,
  limitCollection,
  readByte,
  readVarint,
  readVarint64Parts,
  readVarint32,
  takeBytes,
  writeVarint32Unrolled,
} from "./wire.js";

type SmallIntArray =
  | Uint8Array
  | Int8Array
  | Uint16Array
  | Int16Array
  | Uint32Array
  | Int32Array;
type TypedArray =
  | SmallIntArray
  | BigUint64Array
  | BigInt64Array
  | Float32Array
  | Float64Array;
type TypedArrayCtor<T extends TypedArray = TypedArray> = {
  readonly BYTES_PER_ELEMENT: number;
  new (length: number): T;
  new (buffer: ArrayBufferLike, offset?: number, length?: number): T;
};

export const littleEndian = new Uint8Array(new Uint16Array([1]).buffer)[0] === 1;

export function readPacked<T extends TypedArray>(
  r: Cursor,
  Ctor: TypedArrayCtor<T>,
  count: number,
): T {
  const width = Ctor.BYTES_PER_ELEMENT;
  const bytes = count * width;
  const start = takeBytes(r, bytes);
  const data = r.data;
  const offset = data.byteOffset + start;
  if (width === 1 || (littleEndian && (offset & (width - 1)) === 0)) {
    return new Ctor(data.buffer, offset, count);
  }
  if (count === 0) return new Ctor(0);
  if (littleEndian && bytes <= 256) {
    if ((Ctor as unknown) === Float32Array) {
      const out = new Float32Array(count);
      const view = cursorView(r);
      for (let i = 0, p = start; i < count; i++, p += 4)
        out[i] = view.getFloat32(p, true);
      return out as T;
    }
    if (width === 2) {
      const u16 = new Uint16Array(count);
      for (let i = 0, p = start; i < count; i++, p += 2) {
        u16[i] = data[p]! | (data[p + 1]! << 8);
      }
      return (
        (Ctor as unknown) === Uint16Array ? u16 : new Ctor(u16.buffer)
      ) as T;
    }
    const words = bytes >>> 2;
    const u32 = new Uint32Array(words);
    for (let i = 0, p = start; i < words; i++, p += 4) {
      u32[i] =
        data[p]! |
        (data[p + 1]! << 8) |
        (data[p + 2]! << 16) |
        (data[p + 3]! << 24);
    }
    return (
      (Ctor as unknown) === Uint32Array ? u32 : new Ctor(u32.buffer)
    ) as T;
  }
  const buffer = data.buffer.slice(offset, offset + bytes);
  if (!littleEndian) {
    const copy = new Uint8Array(buffer);
    for (let i = 0; i < copy.length; i += width)
      copy.subarray(i, i + width).reverse();
  }
  return new Ctor(buffer, 0, count);
}

export function readI8(r: Cursor): number {
  return (readByte(r) << 24) >> 24;
}
export function readBool(r: Cursor): boolean {
  return readByte(r) !== 0;
}
export function readU16(r: Cursor): number {
  const s = takeBytes(r, 2);
  return r.data[s]! | (r.data[s + 1]! << 8);
}
export function readI16(r: Cursor): number {
  return (readU16(r) << 16) >> 16;
}
export function readI32(r: Cursor): number {
  const s = takeBytes(r, 4);
  const d = r.data;
  return d[s]! | (d[s + 1]! << 8) | (d[s + 2]! << 16) | (d[s + 3]! << 24);
}
export function readU32(r: Cursor): number {
  return readI32(r) >>> 0;
}
export function readU64(r: Cursor): bigint {
  return cursorView(r).getBigUint64(takeBytes(r, 8), true);
}
export function readI64(r: Cursor): bigint {
  return cursorView(r).getBigInt64(takeBytes(r, 8), true);
}
export function readF32(r: Cursor): number {
  return cursorView(r).getFloat32(takeBytes(r, 4), true);
}
export function readF64(r: Cursor): number {
  return cursorView(r).getFloat64(takeBytes(r, 8), true);
}

export function sequence(value: unknown): ArrayLike<unknown> {
  if (
    Array.isArray(value) ||
    (ArrayBuffer.isView(value) && !(value instanceof DataView))
  ) {
    return value as ArrayLike<unknown>;
  }
  throw new TypeError("Expected a Pojoc array");
}

export function unsignedBytes(value: bigint, width: number): Uint8Array {
  const bytes = new Uint8Array(width);
  for (let n = 0; n < width; n++, value >>= 8n) bytes[n] = Number(value & 255n);
  return bytes;
}

export function bytesAsInt(bytes: Uint8Array): bigint {
  let value = 0n;
  for (let i = Math.min(bytes.length, 16) - 1; i >= 0; i--)
    value = (value << 8n) | BigInt(bytes[i]!);
  return value;
}

function readWideDelta32(r: Cursor, first: number): number {
  const byte = readByte(r);
  if (byte < 128) return (((first & 127) >>> 1) | (byte << 6)) ^ -(first & 1);
  r.pos -= 2;
  const { lo, hi } = readVarint64Parts(r);
  return ((lo >>> 1) | (hi << 31)) ^ -(lo & 1);
}

export function decodeDelta32<T extends SmallIntArray>(
  r: Cursor,
  count: number,
  Ctor: TypedArrayCtor<T>,
  signed: boolean,
): T {
  limitCollection(count);
  if (count > r.end - r.pos) invalid("Truncated Pojoc delta array");
  if (count === 0) return new Ctor(0);
  const w4 = Ctor.BYTES_PER_ELEMENT === 4;
  const items = w4 ? new Uint32Array(count) : new Ctor(count);
  let previous = 0;
  let i = 0;
  if (!signed) {
    previous = readVarint32(r);
    items[0] = previous;
    i = 1;
  }
  const { data, end } = r;
  let pos = r.pos;
  for (; i < count; i++) {
    if (pos >= end) invalid("Unexpected end of Pojoc payload");
    const byte = data[pos++]!;
    let delta: number;
    if (byte < 128) delta = (byte >>> 1) ^ -(byte & 1);
    else {
      r.pos = pos;
      delta = readWideDelta32(r, byte);
      pos = r.pos;
    }
    previous = (previous + delta) | 0;
    items[i] = previous;
  }
  r.pos = pos;
  return (
    w4 && (Ctor as unknown) !== Uint32Array ? new Ctor(items.buffer) : items
  ) as T;
}

export function decodeDelta64<T extends BigUint64Array | BigInt64Array>(
  r: Cursor,
  count: number,
  Ctor: TypedArrayCtor<T>,
  signed: boolean,
): T {
  limitCollection(count);
  if (count > r.end - r.pos) invalid("Truncated Pojoc delta array");
  const items = new Ctor(count);
  if (count === 0) return items;
  if (!littleEndian) {
    let previous = 0n;
    for (let i = 0; i < count; i++) {
      let next: bigint;
      if (i === 0 && !signed) next = readVarint(r);
      else {
        const v = readVarint(r);
        next = previous + ((v >> 1n) ^ -(v & 1n));
      }
      previous = signed ? BigInt.asIntN(64, next) : BigInt.asUintN(64, next);
      items[i] = previous;
    }
    return items;
  }
  const words = new Uint32Array(items.buffer);
  const { data, end } = r;
  let pos = r.pos;
  let lo = 0;
  let hi = 0;
  if (!signed) {
    ({ lo, hi } = readVarint64Parts(r));
    pos = r.pos;
    words[0] = lo;
    words[1] = hi;
  }
  for (let i = signed ? 0 : 1; i < count; i++) {
    if (pos >= end) invalid("Unexpected end of Pojoc payload");
    const b0 = data[pos++]!;
    let dLo: number;
    let dHi: number;
    if (b0 < 128) {
      const d = (b0 >>> 1) ^ -(b0 & 1);
      dLo = d >>> 0;
      dHi = d < 0 ? 0xffff_ffff : 0;
    } else {
      r.pos = pos - 1;
      const { lo: rLo, hi: rHi } = readVarint64Parts(r);
      pos = r.pos;
      const sign = -(rLo & 1);
      dLo = (((rLo >>> 1) | (rHi << 31)) ^ sign) >>> 0;
      dHi = ((rHi >>> 1) ^ sign) >>> 0;
    }
    const nextLo = (lo + dLo) >>> 0;
    hi = (hi + dHi + (nextLo < lo ? 1 : 0)) >>> 0;
    lo = nextLo;
    words[i * 2] = lo;
    words[i * 2 + 1] = hi;
  }
  r.pos = pos;
  return items;
}

export function encodeDelta32(
  w: WriteCursor,
  value: ArrayLike<unknown>,
  Ctor: TypedArrayCtor<SmallIntArray>,
  bits: number,
  signed: boolean,
): void {
  const count = value.length;
  if (count === 0) return;
  let items: ArrayLike<number>;
  if (value instanceof Ctor) {
    items = value;
  } else {
    const bound = 2 ** (signed ? bits - 1 : bits);
    const min = signed ? -bound : 0;
    const copy = new Ctor(count);
    for (let i = 0; i < count; i++) {
      const raw = value[i];
      if (typeof raw !== "number" || !Number.isInteger(raw))
        throw new TypeError("Expected integer for delta array");
      if (raw < min || raw >= bound)
        invalid("Integer out of range for delta array");
      copy[i] = raw;
    }
    items = copy;
  }
  let pos = w.pos;
  if (count <= 0x1fff_ffff) reserveWrite(w, pos + count * 5);
  let data = w.data;
  let previous = 0;
  for (let i = 0; i < count; i++) {
    const next = items[i]!;
    const delta = next - previous;
    const encoded =
      i === 0 && !signed ? next : delta < 0 ? -2 * delta - 1 : 2 * delta;
    if (pos + 5 > data.length) {
      reserveWrite(w, pos + 5);
      data = w.data;
    }
    if (encoded < 0x80) data[pos++] = encoded;
    else if (encoded <= 0xffff_ffff)
      pos = writeVarint32Unrolled(data, pos, encoded);
    else {
      pos = writeVarint64Parts(data, pos, encoded >>> 0, 1);
    }
    previous = next;
  }
  w.pos = pos;
}

export function encodeDelta64(
  w: WriteCursor,
  value: ArrayLike<unknown>,
  signed: boolean,
): void {
  const count = value.length;
  if (count === 0) return;
  const Ctor = signed ? BigInt64Array : BigUint64Array;
  const kind = signed ? "i64" : "u64";
  if (littleEndian) {
    let arr: BigUint64Array | BigInt64Array;
    if (value instanceof Ctor) arr = value;
    else {
      arr = new Ctor(count);
      for (let i = 0; i < count; i++)
        arr[i] = checkedWide(value[i], signed, kind);
    }
    const words = new Uint32Array(arr.buffer, arr.byteOffset, count * 2);
    let pos = w.pos;
    if (count <= 0x0fff_ffff) reserveWrite(w, pos + count * 10);
    let data = w.data;
    let prevLo = 0;
    let prevHi = 0;
    for (let i = 0; i < count; i++) {
      const nLo = words[i * 2]!;
      const nHi = words[i * 2 + 1]!;
      if (pos + 10 > data.length) {
        reserveWrite(w, pos + 10);
        data = w.data;
      }
      if (i === 0 && !signed) pos = writeVarint64Parts(data, pos, nLo, nHi);
      else {
        const borrow = nLo < prevLo ? 1 : 0;
        const dLo = (nLo - prevLo) >>> 0;
        const dHi = (nHi - prevHi - borrow) >>> 0;
        const sign = dHi >> 31;
        pos = writeVarint64Parts(
          data,
          pos,
          ((dLo << 1) ^ sign) >>> 0,
          (((dHi << 1) | (dLo >>> 31)) ^ sign) >>> 0,
        );
      }
      prevLo = nLo;
      prevHi = nHi;
    }
    w.pos = pos;
    return;
  }
  let previous = 0n;
  for (let i = 0; i < count; i++) {
    const next = checkedWide(value[i], signed, kind);
    if (i || signed) {
      const wrapped = BigInt.asIntN(64, next - previous);
      writeVarint(w, (wrapped << 1n) ^ (wrapped >> 63n));
    } else writeVarint(w, next);
    previous = next;
  }
}

export function resized(bytes: Uint8Array, width: number): Uint8Array {
  if (bytes.length === width) return bytes;
  const result = new Uint8Array(width);
  result.set(bytes.subarray(0, width));
  return result;
}
