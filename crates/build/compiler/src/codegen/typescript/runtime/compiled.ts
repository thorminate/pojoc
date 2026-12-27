import type { Cursor, Obj, Version } from "./types.js";
import {
  invalid,
  limitCollection,
  readLength,
  readVarint,
  tableLength,
  takeBytes,
  varint32Size,
  writeVarint32Unrolled,
} from "./wire.js";
import {
  type WriteCursor,
  type WriteInterner,
  beginScratchWrite,
  finishScratchWrite,
  prependInternTable,
  releaseScratchWrite,
  takeWrite,
  writeBytes,
  writeLength,
  writeString,
  writeTailString,
  writeU32At,
  writeUint,
} from "./writer.js";
import { littleEndian, resized, sequence } from "./scalars.js";

export type WriteTable = WriteInterner | undefined;

export function object(value: unknown): Obj {
  if (typeof value !== "object" || value === null)
    throw new TypeError("Expected a Pojoc record");
  return value as Obj;
}

export function setField(target: Obj, name: string, value: unknown): void {
  if (name === "__proto__") {
    Object.defineProperty(target, name, {
      value,
      enumerable: true,
      writable: true,
      configurable: true,
    });
  } else target[name] = value;
}

export function versionNumber(version: Version): bigint {
  if (typeof version === "number" && !Number.isSafeInteger(version))
    invalid("Use bigint for a large Pojoc version");
  const number = BigInt(version);
  if (number < 0n || number > 0xffff_ffff_ffff_ffffn)
    invalid("Expected unsigned 64-bit varint");
  return number;
}

export function unsupported(version: bigint): never {
  return invalid(`Unsupported Pojoc version ${version}`);
}

export function finishDecode<T>(r: Cursor, value: Obj): T {
  if (r.pos !== r.end) invalid("Unexpected trailing Pojoc payload");
  return value as T;
}

export function writePayloadWithTable(
  w: WriteCursor,
  value: Obj,
  intern: boolean,
  write: (w: WriteCursor, value: Obj, table: WriteTable) => void,
): void {
  if (!intern) return write(w, value, undefined);
  const table: WriteInterner = {
    first: undefined,
    second: undefined,
    entries: undefined,
  };
  const start = w.pos;
  write(w, value, table);
  prependInternTable(w, start, table);
}

export function encodePayload(
  value: unknown,
  version: number | readonly number[] | undefined,
  intern: boolean,
  write: (w: WriteCursor, value: Obj, table: WriteTable) => void,
  initialCapacity = 128,
): Uint8Array<ArrayBuffer> {
  const w = beginScratchWrite(initialCapacity);
  try {
    let lengthPos = -1;
    if (typeof version === "number") {
      takeWrite(w, 5);
      w.data[0] = version;
      lengthPos = 1;
    } else if (version !== undefined) {
      const start = takeWrite(w, version.length);
      w.data.set(version, start);
      lengthPos = takeWrite(w, 4);
    }
    writePayloadWithTable(w, object(value), intern, write);
    const size = lengthPos >= 0 ? w.pos - lengthPos - 4 : w.pos;
    if (size > 0xffff_ffff) invalid("Pojoc payload exceeds its envelope");
    if (lengthPos >= 0) writeU32At(w.data, lengthPos, size);
    return finishScratchWrite(w);
  } catch (error) {
    releaseScratchWrite(w);
    throw error;
  }
}

export function encodeFixedPayload(
  value: unknown,
  header: Uint8Array<ArrayBuffer>,
  frameSize: number,
  write: (w: WriteCursor, value: Obj, table: WriteTable) => void,
): Uint8Array<ArrayBuffer> {
  const bytes = new Uint8Array(frameSize);
  bytes.set(header);
  const w: WriteCursor = { data: bytes, pos: header.length, view: undefined };
  write(w, object(value), undefined);
  if (w.pos !== frameSize) invalid("Unexpected Pojoc fixed payload length");
  return bytes;
}

export type FixedRecordView<Row> = {
  readonly length: number;
  get<Key extends keyof Row>(index: number, key: Key): Row[Key];
};

function checkRecordIndex(index: number, count: number): void {
  if (!Number.isInteger(index) || index < 0 || index >= count)
    invalid("Pojoc row index out of bounds");
}

export function fixedRecordView(
  r: Cursor,
  count: number,
  width: number,
  read: (r: Cursor, pos: number, key: PropertyKey) => unknown,
): FixedRecordView<Obj> {
  limitCollection(count);
  const start = takeBytes(r, count * width);
  return {
    length: count,
    get(index, key) {
      checkRecordIndex(index, count);
      return read(r, start + index * width, key);
    },
  };
}

export function materializedRecordView<Row extends object>(
  rows: readonly Row[],
): FixedRecordView<Row> {
  return {
    length: rows.length,
    get(index, key) {
      checkRecordIndex(index, rows.length);
      const row = rows[index];
      if (!row || !Object.hasOwn(row, key)) invalid("Unknown Pojoc row field");
      return row[key];
    },
  };
}

export function finishVariant(w: WriteCursor, lengthPos: number, start: number): void {
  const end = w.pos;
  const length = end - start;
  if (length < 0x80) {
    w.data[lengthPos] = length;
    return;
  }
  if (length > 0xffff_ffff) invalid("Invalid Pojoc length");
  const extra = varint32Size(length) - 1;
  takeWrite(w, extra);
  w.data.copyWithin(start + extra, start, end);
  writeVarint32Unrolled(w.data, lengthPos, length);
}

export function writeUnknownVariant(
  w: WriteCursor,
  value: unknown,
  width: number,
  discriminant: unknown,
): void {
  if (
    typeof discriminant !== "number" ||
    !Number.isInteger(discriminant) ||
    discriminant < 0
  )
    invalid("Invalid Pojoc union kind");
  if (discriminant >= 2 ** (width * 8))
    invalid("Pojoc union discriminant overflow");
  if (!(value instanceof Uint8Array))
    throw new TypeError("Expected bytes for unknown union variant");
  writeUint(w, width, discriminant);
  writeLength(w, value.length);
  writeBytes(w, value);
}

export function writeFixedBytes(
  w: WriteCursor,
  value: unknown,
  width: number,
  bitsetWidth?: number,
): void {
  if (!(value instanceof Uint8Array) || value.length !== (bitsetWidth ?? width))
    invalid(
      bitsetWidth === undefined
        ? "Invalid fixed bytes length"
        : "Invalid bitset width",
    );
  writeBytes(
    w,
    bitsetWidth === undefined || bitsetWidth === width
      ? value
      : resized(value, width),
  );
}

export function writeVFloat(
  w: WriteCursor,
  value: unknown,
  width: number,
  min: number,
  step: number,
): void {
  if (typeof value !== "number") throw new TypeError("Expected a Pojoc vfloat");
  const steps = Math.round((Math.fround(value) - min) / step);
  writeUint(w, width, Math.min(2 ** (width * 8) - 1, Math.max(0, steps || 0)));
}

export function arrayItems(
  w: WriteCursor,
  value: unknown,
  count: number | null,
): ArrayLike<unknown> {
  const items = sequence(value);
  if (count === null) writeLength(w, items.length);
  else if (items.length !== count) invalid("Invalid fixed array length");
  return items;
}

export function writeTailStrings(
  w: WriteCursor,
  value: unknown,
  count: number | null,
): void {
  const items = arrayItems(w, value, count);
  for (let i = 1; i < items.length; i++) writeString(w, items[i - 1]);
  if (items.length !== 0) writeTailString(w, items[items.length - 1]);
}

export function writePacked(
  w: WriteCursor,
  value: unknown,
  ctor: { new (length: number): Exclude<ArrayBufferView, DataView> },
): boolean {
  if (!littleEndian || !(value instanceof ctor)) return false;
  if (value instanceof Uint8Array) {
    writeBytes(w, value);
    return true;
  }
  const byteLength = value.byteLength;
  if (
    byteLength <= 32 &&
    (value instanceof Uint32Array || value instanceof Int32Array)
  ) {
    const start = takeWrite(w, byteLength);
    for (let i = 0, p = start; i < value.length; i++, p += 4)
      writeU32At(w.data, p, value[i]!);
    return true;
  }
  writeBytes(w, new Uint8Array(value.buffer, value.byteOffset, byteLength));
  return true;
}

export function skipTable(r: Cursor): void {
  const count = tableLength(r);
  const { data, end } = r;
  let pos = r.pos;
  for (let i = 0; i < count; i++) {
    const length = pos < end ? data[pos]! : 0x80;
    if (length < 0x80) {
      pos += 1 + length;
      if (pos > end) invalid("Unexpected end of Pojoc payload");
    } else {
      r.pos = pos;
      takeBytes(r, readLength(r));
      pos = r.pos;
    }
  }
  r.pos = pos;
}

export function skipDelta(r: Cursor, count: number): void {
  limitCollection(count);
  if (count > r.end - r.pos) invalid("Truncated Pojoc delta array");
  for (let i = 0; i < count; i++) readVarint(r);
}

function utf8ByteLength(value: string): number {
  let bytes = 0;
  for (let i = 0; i < value.length; i++) {
    const c = value.charCodeAt(i);
    if (c < 0x80) bytes += 1;
    else if (c < 0x800) bytes += 2;
    else if (c >= 0xd800 && c <= 0xdbff && i + 1 < value.length) {
      const low = value.charCodeAt(i + 1);
      if (low >= 0xdc00 && low <= 0xdfff) {
        bytes += 4;
        i++;
      } else bytes += 3;
    } else bytes += 3;
  }
  return bytes;
}

export function validateRange(
  value: unknown,
  min: number | null,
  max: number | null,
  field: string,
): void {
  const n =
    typeof value === "string"
      ? utf8ByteLength(value)
      : value instanceof Map
        ? value.size
        : Array.isArray(value) || ArrayBuffer.isView(value)
          ? sequence(value).length
          : Number(value);
  if ((min !== null && n < min) || (max !== null && n > max))
    invalid(`Constraint violation in ${field}`);
}

export function castInteger(
  value: unknown,
  fromFloat: boolean,
  bits: number,
  signed: boolean,
): number | bigint {
  let n: bigint;
  if (fromFloat) {
    const min = signed ? -(1n << BigInt(bits - 1)) : 0n;
    const max = (1n << BigInt(signed ? bits - 1 : bits)) - 1n;
    const num = Number(value);
    n = Number.isNaN(num)
      ? 0n
      : num <= Number(min)
        ? min
        : num >= Number(max)
          ? max
          : BigInt(Math.trunc(num));
  } else {
    n = BigInt(value as number | bigint | boolean);
    n = signed ? BigInt.asIntN(bits, n) : BigInt.asUintN(bits, n);
  }
  return bits === 64 ? n : Number(n);
}

export function arrayDefault(
  count: number,
  make: (index: number) => unknown,
): unknown[] {
  return Array.from({ length: count }, (_, i) => make(i));
}

export function adaptArray(
  value: unknown,
  count: number | null,
  make: () => unknown,
): unknown[] {
  if (value instanceof Map) {
    return arrayDefault(count ?? value.size, (i) =>
      value.has(i) ? value.get(i) : make(),
    );
  }
  const items = sequence(value);
  return arrayDefault(count ?? items.length, (i) =>
    i < items.length ? items[i] : make(),
  );
}

export function resizeMap(
  value: unknown,
  count: number,
  make: () => [unknown, unknown],
): [unknown, unknown][] {
  const items = (value as [unknown, unknown][]).slice(0, count);
  while (items.length < count) items.push(make());
  return items;
}
