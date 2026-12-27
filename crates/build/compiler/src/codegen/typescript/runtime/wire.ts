import type { Cursor, Input, ReadTable } from "./types.js";

export const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

export function invalid(reason: string): never {
  throw new RangeError(reason);
}

export function checkedVarint32(value: unknown): number {
  if (typeof value !== "number" || value >>> 0 !== value)
    invalid("Integer out of range for varint32");
  return value;
}

export function varint32Size(value: number): number {
  return ((38 - Math.clz32(value | 1)) / 7) | 0;
}

export function writeVarint32Unrolled(
  data: Uint8Array,
  pos: number,
  value: number,
): number {
  if (value < 0x80) {
    data[pos] = value;
    return pos + 1;
  }
  data[pos] = value | 0x80;
  if (value < 0x4000) {
    data[pos + 1] = value >>> 7;
    return pos + 2;
  }
  data[pos + 1] = (value >>> 7) | 0x80;
  if (value < 0x20_0000) {
    data[pos + 2] = value >>> 14;
    return pos + 3;
  }
  data[pos + 2] = (value >>> 14) | 0x80;
  if (value < 0x1000_0000) {
    data[pos + 3] = value >>> 21;
    return pos + 4;
  }
  data[pos + 3] = (value >>> 21) | 0x80;
  data[pos + 4] = value >>> 28;
  return pos + 5;
}

export function decodeUtf8(data: Uint8Array, start: number, end: number): string {
  return textDecoder.decode(data.subarray(start, end));
}

function invalidUtf8(): never {
  throw new TypeError("Invalid UTF-8 string");
}

function decodeUtf8Short(
  data: Uint8Array,
  start: number,
  end: number,
  prefix: string,
): string {
  let out = prefix;
  let i = start;
  while (i < end) {
    const b0 = data[i++]!;
    if (b0 < 0x80) {
      out += String.fromCharCode(b0);
    } else if (b0 < 0xe0) {
      if (b0 < 0xc2 || i >= end) invalidUtf8();
      const b1 = data[i++]!;
      if ((b1 & 0xc0) !== 0x80) invalidUtf8();
      out += String.fromCharCode(((b0 & 0x1f) << 6) | (b1 & 0x3f));
    } else if (b0 < 0xf0) {
      if (i + 1 >= end) invalidUtf8();
      const b1 = data[i++]!;
      const b2 = data[i++]!;
      if (
        (b1 & 0xc0) !== 0x80 ||
        (b2 & 0xc0) !== 0x80 ||
        (b0 === 0xe0 && b1 < 0xa0) ||
        (b0 === 0xed && b1 >= 0xa0)
      )
        invalidUtf8();
      out += String.fromCharCode(
        ((b0 & 0x0f) << 12) | ((b1 & 0x3f) << 6) | (b2 & 0x3f),
      );
    } else {
      if (b0 > 0xf4 || i + 2 >= end) invalidUtf8();
      const b1 = data[i++]!;
      const b2 = data[i++]!;
      const b3 = data[i++]!;
      if (
        (b1 & 0xc0) !== 0x80 ||
        (b2 & 0xc0) !== 0x80 ||
        (b3 & 0xc0) !== 0x80 ||
        (b0 === 0xf0 && b1 < 0x90) ||
        (b0 === 0xf4 && b1 >= 0x90)
      )
        invalidUtf8();
      const cp =
        (((b0 & 0x07) << 18) |
          ((b1 & 0x3f) << 12) |
          ((b2 & 0x3f) << 6) |
          (b3 & 0x3f)) -
        0x1_0000;
      out += String.fromCharCode(0xd800 + (cp >> 10), 0xdc00 + (cp & 0x3ff));
    }
  }
  return out;
}

function decodeText(data: Uint8Array, start: number, end: number): string {
  const len = end - start;
  if (len === 0) return "";
  if (len > 48) return decodeUtf8(data, start, end);
  let value = "";
  let i = start;
  for (; i <= end - 8; i += 8) {
    const a = data[i]!;
    const b = data[i + 1]!;
    const c = data[i + 2]!;
    const d = data[i + 3]!;
    const e = data[i + 4]!;
    const f = data[i + 5]!;
    const g = data[i + 6]!;
    const h = data[i + 7]!;
    if ((a | b | c | d | e | f | g | h) >= 0x80)
      return decodeUtf8Short(data, i, end, value);
    value += String.fromCharCode(a, b, c, d, e, f, g, h);
  }
  if (i <= end - 4) {
    const a = data[i]!;
    const b = data[i + 1]!;
    const c = data[i + 2]!;
    const d = data[i + 3]!;
    if ((a | b | c | d) >= 0x80) return decodeUtf8Short(data, i, end, value);
    value += String.fromCharCode(a, b, c, d);
    i += 4;
  }
  for (; i < end; i++) {
    const a = data[i]!;
    if (a >= 0x80) return decodeUtf8Short(data, i, end, value);
    value += String.fromCharCode(a);
  }
  return value;
}

export function cursorView(r: Cursor): DataView {
  const data = r.data;
  return (r.view ??= new DataView(
    data.buffer,
    data.byteOffset,
    data.byteLength,
  ));
}

export function takeBytes(r: Cursor, count: number): number {
  const start = r.pos;
  const next = start + count;
  if (count < 0 || !(next <= r.end)) invalid("Unexpected end of Pojoc payload");
  r.pos = next;
  return start;
}

export function readBytes(r: Cursor, count: number): Uint8Array {
  const start = takeBytes(r, count);
  return r.data.subarray(start, r.pos);
}

export function readByte(r: Cursor): number {
  return r.data[takeBytes(r, 1)]!;
}

export function readUint(r: Cursor, width: number): number {
  const start = takeBytes(r, width);
  const data = r.data;
  if (width === 1) return data[start]!;
  const low = data[start]! | (data[start + 1]! << 8);
  if (width === 2) return low;
  return (low | (data[start + 2]! << 16) | (data[start + 3]! << 24)) >>> 0;
}

export function readVarint64Parts(r: Cursor) {
  let lo = 0;
  let hi = 0;
  for (let shift = 0; shift <= 63; shift += 7) {
    const byte = readByte(r);
    const bits = byte & 127;
    if (shift < 32) lo |= bits << shift;
    if (shift === 28) hi = bits >>> 4;
    if (shift > 28) hi |= bits << (shift - 32);
    if (shift === 63 && byte > 1) invalid("Pojoc varint overflow");
    if (byte < 128) break;
  }
  return { lo: lo >>> 0, hi: hi >>> 0 };
}

export function readVarint(r: Cursor): bigint {
  const { lo, hi } = readVarint64Parts(r);
  return hi === 0 ? BigInt(lo) : (BigInt(hi) << 32n) | BigInt(lo);
}

export function readVarint32(r: Cursor, extendedLength = false): number {
  const { data, end } = r;
  let pos = r.pos;
  if (pos >= end) invalid("Unexpected end of Pojoc payload");
  const first = data[pos++]!;
  if (first < 128) {
    r.pos = pos;
    return first;
  }
  if (end - pos < 4) return readVarint32Slow(r, extendedLength);
  let value = first & 127;
  let byte = data[pos++]!;
  value |= (byte & 127) << 7;
  if (byte >= 128) {
    byte = data[pos++]!;
    value |= (byte & 127) << 14;
    if (byte >= 128) {
      byte = data[pos++]!;
      value |= (byte & 127) << 21;
      if (byte >= 128) {
        byte = data[pos++]!;
        if (byte > 15) {
          if (extendedLength) return readVarint32Slow(r, true);
          invalid("Pojoc varint32 overflow");
        }
        value |= byte << 28;
      }
    }
  }
  r.pos = pos;
  return value >>> 0;
}

function readVarint32Slow(r: Cursor, extendedLength: boolean): number {
  let value = readByte(r) & 127;
  for (let shift = 7; shift <= 28; shift += 7) {
    const byte = readByte(r);
    const bits = byte & 127;
    if (shift === 28 && bits > 15) invalid("Pojoc varint32 overflow");
    value |= bits << shift;
    if (byte < 128) return value >>> 0;
  }
  if (extendedLength) return readVarint32Extension(r, value);
  return invalid("Pojoc varint32 overflow");
}

export function readVarint32Extension(r: Cursor, value: number): number {
  for (let i = 5; i < 10; i++) {
    const byte = readByte(r);
    if (byte === 0) return value >>> 0;
    if (byte !== 128) break;
  }
  return invalid("Pojoc varint32 overflow");
}

export function readLength(r: Cursor): number {
  return readVarint32(r, true);
}

export function readVarint32Array(r: Cursor, count: number): number[] {
  const { data, end } = r;
  let pos = r.pos;
  if (count > end - pos) invalid("Unexpected end of Pojoc payload");
  const result = new Array<number>(count);
  for (let i = 0; i < count; i++) {
    if (pos >= end) invalid("Unexpected end of Pojoc payload");
    let b = data[pos++]!;
    if (b < 128) {
      result[i] = b;
      continue;
    }
    let value = b & 127;
    if (pos >= end) invalid("Unexpected end of Pojoc payload");
    b = data[pos++]!;
    value |= (b & 127) << 7;
    if (b < 128) {
      result[i] = value;
      continue;
    }
    if (pos >= end) invalid("Unexpected end of Pojoc payload");
    b = data[pos++]!;
    value |= (b & 127) << 14;
    if (b < 128) {
      result[i] = value;
      continue;
    }
    for (let shift = 21; ; shift += 7) {
      if (pos >= end) invalid("Unexpected end of Pojoc payload");
      b = data[pos++]!;
      if (shift === 28 && b > 15) invalid("Pojoc varint32 overflow");
      value |= (b & 127) << shift;
      if (b < 128) break;
    }
    result[i] = value >>> 0;
  }
  r.pos = pos;
  return result;
}

export function readString(r: Cursor): string {
  const { data, pos, end } = r;
  if (pos < end) {
    const first = data[pos]!;
    if (first < 128) {
      const start = pos + 1;
      const next = start + first;
      if (next > end) invalid("Unexpected end of Pojoc payload");
      r.pos = next;
      return decodeText(data, start, next);
    }
  }
  const start = takeBytes(r, readLength(r));
  return decodeText(data, start, r.pos);
}

export function readTailString(r: Cursor): string {
  const start = r.pos;
  r.pos = r.end;
  return decodeText(r.data, start, r.end);
}

export function tailArrayCount(r: Cursor, width: number): number {
  const bytes = r.end - r.pos;
  if (bytes % width !== 0) invalid("Invalid Pojoc tail array width");
  return bytes / width;
}

export function tailStringsCount(r: Cursor, fixed: number | null): number {
  const count = fixed ?? readLength(r);
  limitCollection(count);
  const remaining = r.end - r.pos;
  if (count - 1 > remaining) invalid("Unexpected end of Pojoc payload");
  if (count === 0 && remaining !== 0)
    invalid("Invalid Pojoc tail array length");
  return count;
}

export function readTailStrings(r: Cursor, count: number): string[] {
  const values = new Array<string>(count);
  for (let i = 1; i < count; i++) values[i - 1] = readString(r);
  if (count !== 0) values[count - 1] = readTailString(r);
  return values;
}

export function skipTailStrings(r: Cursor, fixed: number | null): void {
  const count = tailStringsCount(r, fixed);
  for (let i = 1; i < count; i++) takeBytes(r, readLength(r));
  r.pos = r.end;
}

export function readIntern(r: Cursor, table: ReadTable): string {
  const pos = r.pos;
  const first = pos < r.end ? r.data[pos]! : 0x80;
  const index = first < 0x80 ? ((r.pos = pos + 1), first) : readLength(r);
  const entry = table[index];
  if (entry === undefined) invalid("Invalid Pojoc intern index");
  return typeof entry === "string"
    ? entry
    : resolveIntern(r, table, index, entry);
}

export function resolveIntern(
  r: Cursor,
  table: ReadTable,
  index: number,
  entry: number,
): string {
  const pos = r.pos;
  r.pos = entry;
  try {
    const value = readString(r);
    table[index] = value;
    return value;
  } finally {
    r.pos = pos;
  }
}

export function limitCollection(count: number): void {
  if (count > 16_777_216)
    invalid("Pojoc collection exceeds the object decode limit");
}

export function tableLength(r: Cursor): number {
  const count = readLength(r);
  if (count > r.end - r.pos) invalid("Invalid Pojoc intern table length");
  limitCollection(count);
  return count;
}

export function readTable(r: Cursor): ReadTable {
  const count = tableLength(r);
  const table = new Array<string>(count);
  for (let i = 0; i < count; i++) table[i] = readString(r);
  return table;
}

export function readTableOffsets(r: Cursor): ReadTable {
  const count = tableLength(r);
  if (count === 0) return emptyTable;
  const table = new Array<number>(count < 1024 ? count : 0);
  for (let i = 0; i < count; i++) {
    table[i] = r.pos;
    takeBytes(r, readLength(r));
  }
  return table;
}

export const emptyTable: ReadTable = [];

export type Envelope = Cursor & { version: bigint };

export function openSchemaEnvelope(
  input: Input,
  offset: number,
  current: bigint,
  shortVersion: number,
  currentSize: number | undefined,
  fixedSize: (version: bigint) => number | undefined,
): Envelope {
  const data = input instanceof Uint8Array ? input : new Uint8Array(input);
  if (!Number.isSafeInteger(offset) || offset < 0 || offset > data.length)
    invalid("Invalid Pojoc offset");
  const latest =
    shortVersion < 0
      ? false
      : shortVersion < 128
        ? data[offset] === shortVersion
        : data[offset] === (shortVersion & 255) &&
          data[offset + 1] === shortVersion >>> 8;
  const r = {
    data,
    view: undefined,
    pos: latest ? offset + (shortVersion < 128 ? 1 : 2) : offset,
    end: data.length,
    version: current,
  };
  if (!latest) r.version = readVarint(r);
  const size = (latest ? currentSize : fixedSize(r.version)) ?? readUint(r, 4);
  if (size > r.end - r.pos) invalid("Unexpected end of Pojoc payload");
  r.end = r.pos + size;
  return r;
}
