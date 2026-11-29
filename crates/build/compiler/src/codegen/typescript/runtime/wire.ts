import type { Cursor, CursorOps, Input, ReadTable } from "./types.js";

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

function invalid(reason: string): never {
  throw new RangeError(reason);
}

function checkedVarint32(value: unknown): number {
  if (typeof value !== "number" || value >>> 0 !== value) {
    invalid("Integer out of range for varint32");
  }
  return value;
}

function varint32Size(value: number): number {
  // Round up to groups of seven bits. Zero still needs one group.
  const bits = 32 - Math.clz32(value | 1);
  return ((bits + 6) / 7) | 0;
}

function writeVarint32(data: Uint8Array, pos: number, value: number): number {
  while (value >= 128) {
    data[pos++] = (value & 127) | 128;
    value >>>= 7;
  }
  data[pos++] = value;
  return pos;
}

function writeVarint32Unrolled(
  data: Uint8Array,
  pos: number,
  value: number,
): number {
  if (value < 0x80) {
    data[pos] = value;
    return pos + 1;
  }
  // Uint8Array stores the low byte, so forcing bit seven leaves seven payload bits.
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

function decodeUtf8(data: Uint8Array, start: number, end: number): string {
  return textDecoder.decode(data.subarray(start, end));
}

function decodeText(data: Uint8Array, start: number, end: number): string {
  // Callers have already checked that the complete span is in bounds.
  if (end - start <= 32) {
    let value = "";
    let i = start;
    for (; i <= end - 16; i += 16) {
      const first = data[i]!;
      if (first >= 0x80) return textDecoder.decode(data.subarray(start, end));
      const block = decodeAscii16(data, i, first);
      if (block === undefined)
        return textDecoder.decode(data.subarray(start, end));
      value += block;
    }
    for (; i < end; i++) {
      const byte = data[i]!;
      if (byte >= 0x80) return textDecoder.decode(data.subarray(start, end));
      value += String.fromCharCode(byte);
    }
    return value;
  }
  return textDecoder.decode(data.subarray(start, end));
}

function decodeAscii16(
  data: Uint8Array,
  start: number,
  b0: number,
): string | undefined {
  // decodeText calls this only when all sixteen bytes are in bounds.
  const b1 = data[start + 1]!;
  const b2 = data[start + 2]!;
  const b3 = data[start + 3]!;
  const b4 = data[start + 4]!;
  const b5 = data[start + 5]!;
  const b6 = data[start + 6]!;
  const b7 = data[start + 7]!;
  const b8 = data[start + 8]!;
  const b9 = data[start + 9]!;
  const b10 = data[start + 10]!;
  const b11 = data[start + 11]!;
  const b12 = data[start + 12]!;
  const b13 = data[start + 13]!;
  const b14 = data[start + 14]!;
  const b15 = data[start + 15]!;
  if (
    (b0 |
      b1 |
      b2 |
      b3 |
      b4 |
      b5 |
      b6 |
      b7 |
      b8 |
      b9 |
      b10 |
      b11 |
      b12 |
      b13 |
      b14 |
      b15) >=
    0x80
  )
    return undefined;
  return String.fromCharCode(
    b0,
    b1,
    b2,
    b3,
    b4,
    b5,
    b6,
    b7,
    b8,
    b9,
    b10,
    b11,
    b12,
    b13,
    b14,
    b15,
  );
}

function cursorView(r: Cursor): DataView {
  const data = r.data;
  return (r.view ??= new DataView(
    data.buffer,
    data.byteOffset,
    data.byteLength,
  ));
}

function takeBytes(r: Cursor, count: number): number {
  const start = r.pos;
  if (!Number.isSafeInteger(count) || count < 0 || count > r.end - start) {
    invalid("Unexpected end of Pojoc payload");
  }
  r.pos = start + count;
  return start;
}

function readBytes(r: Cursor, count: number): Uint8Array {
  const start = takeBytes(r, count);
  return r.data.subarray(start, r.pos);
}

function readByte(r: Cursor): number {
  return r.data[takeBytes(r, 1)]!;
}

function readUint(r: Cursor, width: number): number {
  const start = takeBytes(r, width);
  if (width === 1) return r.data[start]!;
  const data = r.data;
  const low = data[start]! | (data[start + 1]! << 8);
  if (width === 2) return low;
  return (low | (data[start + 2]! << 16) | (data[start + 3]! << 24)) >>> 0;
}

function readVarint(r: Cursor): bigint {
  let byte = readByte(r);
  if (byte < 128) return BigInt(byte);

  // The low 35 bits and remaining 29 bits each fit exactly in a number.
  let low = byte & 127;
  for (let factor = 128; factor <= 0x1000_0000; factor *= 128) {
    byte = readByte(r);
    low += (byte & 127) * factor;
    if (byte < 128) return BigInt(low);
  }

  let high = 0;
  for (let factor = 1; factor < 0x1000_0000; factor *= 128) {
    byte = readByte(r);
    high += (byte & 127) * factor;
    if (byte < 128) return (BigInt(high) << 35n) | BigInt(low);
  }

  byte = readByte(r);
  if (byte > 1) return invalid("Pojoc varint overflow");
  return (BigInt(high + byte * 0x1000_0000) << 35n) | BigInt(low);
}

function readVarint32(r: Cursor, extendedLength = false): number {
  const { data, end } = r;
  let pos = r.pos;
  if (pos >= end) invalid("Unexpected end of Pojoc payload");
  const first = data[pos++]!;
  if (first < 128) {
    r.pos = pos;
    return first;
  }
  if (end - pos < 4) return readVarint32Slow(r, extendedLength);

  // The length check above guarantees four bytes for this fast path.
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
  const first = readByte(r);
  let value = first & 127;
  for (let shift = 7; shift <= 28; shift += 7) {
    const byte = readByte(r);
    const bits = byte & 127;
    if (shift === 28 && bits > 15) invalid("Pojoc varint32 overflow");
    value |= bits << shift;
    if (byte < 128) return value >>> 0;
  }
  // Lengths are encoded as u64 on the wire, but this target limits them to u32.
  if (extendedLength) return readVarint32Extension(r, value);
  return invalid("Pojoc varint32 overflow");
}

function readVarint32Extension(r: Cursor, value: number): number {
  for (let i = 5; i < 10; i++) {
    const byte = readByte(r);
    if (byte === 0) return value >>> 0;
    if (byte !== 128) break;
  }
  return invalid("Pojoc varint32 overflow");
}

function readLength(r: Cursor): number {
  return readVarint32(r, true);
}

function readVarint32Array(r: Cursor, count: number): number[] {
  if (count > r.end - r.pos) invalid("Unexpected end of Pojoc payload");
  const result: number[] = [];
  for (let i = 0; i < count; i++) result.push(readVarint32(r));
  return result;
}

function readString(r: Cursor): string {
  const count = readLength(r);
  const start = r.pos;
  const end = start + count;
  if (end > r.end) invalid("Unexpected end of Pojoc payload");
  r.pos = end;
  return decodeText(r.data, start, end);
}

function readTailString(r: Cursor): string {
  const start = r.pos;
  r.pos = r.end;
  return decodeText(r.data, start, r.end);
}

function tailArrayCount(r: Cursor, width: number): number {
  const bytes = r.end - r.pos;
  if (bytes % width !== 0) invalid("Invalid Pojoc tail array width");
  return bytes / width;
}

function tailStringsCount(r: Cursor, fixed: number | null): number {
  const count = fixed ?? readLength(r);
  limitCollection(count);
  const remaining = r.end - r.pos;
  if (count - 1 > remaining) invalid("Unexpected end of Pojoc payload");
  if (count === 0 && remaining !== 0)
    invalid("Invalid Pojoc tail array length");
  return count;
}

function readTailStrings(r: Cursor, count: number): string[] {
  const values: string[] = [];
  for (let i = 1; i < count; i++) values.push(readString(r));
  if (count !== 0) values.push(readTailString(r));
  return values;
}

function skipTailStrings(r: Cursor, fixed: number | null): void {
  const count = tailStringsCount(r, fixed);
  for (let i = 1; i < count; i++) takeBytes(r, readLength(r));
  r.pos = r.end;
}

function readSeekString(r: Cursor): string {
  const count = readLength(r);
  const start = takeBytes(r, count);
  if (count <= 8) return decodeText(r.data, start, r.pos);
  return textDecoder.decode(r.data.subarray(start, r.pos));
}

function readIntern(r: Cursor, table: ReadTable): string {
  const pos = r.pos;
  const first = pos < r.end ? r.data[pos]! : 0x80;
  let index: number;
  if (first < 0x80) {
    index = first;
    r.pos = pos + 1;
  } else index = readLength(r);
  const entry = table[index];
  if (entry === undefined) invalid("Invalid Pojoc intern index");
  return typeof entry === "string"
    ? entry
    : resolveIntern(r, table, index, entry);
}

function resolveIntern(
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

const cursorReads: CursorOps = {
  take: takeBytes,
  view: cursorView,
  varint32: readVarint32,
  varint: readVarint,
  string: readString,
  intern: readIntern,
};

function limitCollection(count: number): void {
  // Variable-size values can consume zero bytes, so byte bounds alone cannot
  // rule out a huge number of objects in an otherwise tiny envelope.
  if (count > 16_777_216)
    invalid("Pojoc collection exceeds the object decode limit");
}

function tableLength(r: Cursor): number {
  const count = readLength(r);
  if (count > r.end - r.pos) invalid("Invalid Pojoc intern table length");
  limitCollection(count);
  return count;
}

function readTable(r: Cursor): ReadTable {
  return readTableEntries(r, tableLength(r));
}

function readTableEntries(r: Cursor, count: number): ReadTable {
  const table: string[] = [];
  for (let i = 0; i < count; i++) table.push(readString(r));
  return table;
}

function readTableOffsets(r: Cursor): ReadTable {
  return readTableOffsetEntries(r, tableLength(r));
}

function readTableOffsetEntries(r: Cursor, count: number): ReadTable {
  if (count === 0) return emptyTable;
  const table: number[] = [];
  for (let i = 0; i < count; i++) {
    table.push(r.pos);
    takeBytes(r, readLength(r));
  }
  return table;
}

const emptyTable: ReadTable = [];

type Envelope = Cursor & { version: bigint };

function openEnvelope(
  input: Input,
  offset: number,
  current: bigint,
  shortVersion: number,
): Envelope {
  const data = input instanceof Uint8Array ? input : new Uint8Array(input);
  if (!Number.isSafeInteger(offset) || offset < 0 || offset > data.length)
    invalid("Invalid Pojoc offset");
  const currentVersion = data[offset] === shortVersion;
  const firstLength = data[offset + 1];
  if (currentVersion && firstLength !== undefined && firstLength < 128) {
    const pos = offset + 2;
    const size = firstLength;
    if (size > data.length - pos) invalid("Unexpected end of Pojoc payload");
    return { data, view: undefined, pos, end: pos + size, version: current };
  }
  const envelope = {
    data,
    view: undefined,
    pos: currentVersion ? offset + 1 : offset,
    end: data.length,
    version: current,
  };
  if (!currentVersion) envelope.version = readVarint(envelope);
  const size = readVarint32(envelope);
  if (size > envelope.end - envelope.pos)
    invalid("Unexpected end of Pojoc payload");
  envelope.end = envelope.pos + size;
  return envelope;
}

function openSchemaEnvelope(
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
  const latest = data[offset] === shortVersion;
  const r = {
    data,
    view: undefined,
    pos: latest ? offset + 1 : offset,
    end: data.length,
    version: current,
  };
  if (!latest) r.version = readVarint(r);
  const size = (latest ? currentSize : fixedSize(r.version)) ?? readUint(r, 4);
  if (size > r.end - r.pos) invalid("Unexpected end of Pojoc payload");
  r.end = r.pos + size;
  return r;
}

function openTwoByteSchemaEnvelope(
  input: Input,
  offset: number,
  current: bigint,
  packedVersion: number,
  fixedSize: (version: bigint) => number | undefined,
): Envelope {
  const data = input instanceof Uint8Array ? input : new Uint8Array(input);
  if (!Number.isSafeInteger(offset) || offset < 0 || offset > data.length)
    invalid("Invalid Pojoc offset");
  const latest =
    data[offset] === (packedVersion & 255) &&
    data[offset + 1] === packedVersion >>> 8;
  const r = {
    data,
    view: undefined,
    pos: latest ? offset + 2 : offset,
    end: data.length,
    version: current,
  };
  if (!latest) r.version = readVarint(r);
  const size = fixedSize(r.version) ?? readUint(r, 4);
  if (size > r.end - r.pos) invalid("Unexpected end of Pojoc payload");
  r.end = r.pos + size;
  return r;
}

export type { Envelope };
export {
  textEncoder,
  decodeText,
  decodeUtf8,
  invalid,
  checkedVarint32,
  varint32Size,
  writeVarint32,
  writeVarint32Unrolled,
  cursorView,
  takeBytes,
  readBytes,
  readByte,
  readUint,
  readVarint,
  readVarint32,
  readVarint32Extension,
  readLength,
  readVarint32Array,
  readString,
  readTailString,
  readTailStrings,
  skipTailStrings,
  tailArrayCount,
  tailStringsCount,
  readSeekString,
  readIntern,
  resolveIntern,
  cursorReads,
  limitCollection,
  tableLength,
  readTable,
  readTableEntries,
  readTableOffsets,
  readTableOffsetEntries,
  emptyTable,
  openEnvelope,
  openSchemaEnvelope,
  openTwoByteSchemaEnvelope,
};
