import { checkedVarint32, invalid } from "./wire.js";
import {
  type WriteCursor,
  type WriteInterner,
  takeWrite,
  writeByte,
  writeLength,
  writeU32At,
  writeU32Varint,
  writeUint,
  writeVarint,
  writeView,
} from "./writer.js";

export function writeU8(w: WriteCursor, value: unknown): void {
  if (typeof value !== "number" || (value & 0xff) !== value)
    invalid("Integer out of range for u8");
  writeByte(w, value);
}

export function writeI8(w: WriteCursor, value: unknown): void {
  if (typeof value !== "number" || (value << 24) >> 24 !== value)
    invalid("Integer out of range for i8");
  writeByte(w, value);
}

export function writeU16(w: WriteCursor, value: unknown): void {
  if (typeof value !== "number" || (value & 0xffff) !== value)
    invalid("Integer out of range for u16");
  writeUint(w, 2, value);
}

export function writeI16(w: WriteCursor, value: unknown): void {
  if (typeof value !== "number" || (value << 16) >> 16 !== value)
    invalid("Integer out of range for i16");
  writeUint(w, 2, value);
}

export function writeU32(w: WriteCursor, value: unknown): void {
  if (typeof value !== "number" || value >>> 0 !== value)
    invalid("Integer out of range for u32");
  const start = takeWrite(w, 4);
  writeU32At(w.data, start, value);
}

export function writeI32(w: WriteCursor, value: unknown): void {
  if (typeof value !== "number" || (value | 0) !== value)
    invalid("Integer out of range for i32");
  const start = takeWrite(w, 4);
  writeU32At(w.data, start, value);
}

export function checkedWide(value: unknown, signed: boolean, kind: string): bigint {
  if (typeof value !== "bigint")
    throw new TypeError(`Expected bigint for ${kind}`);
  const wrapped = signed ? BigInt.asIntN(64, value) : BigInt.asUintN(64, value);
  if (value !== wrapped) invalid(`Integer out of range for ${kind}`);
  return value;
}

export function writeU64(w: WriteCursor, value: unknown): void {
  const n = checkedWide(value, false, "u64");
  const p = takeWrite(w, 8);
  writeView(w).setBigUint64(p, n, true);
}

export function writeI64(w: WriteCursor, value: unknown): void {
  const n = checkedWide(value, true, "i64");
  const p = takeWrite(w, 8);
  writeView(w).setBigInt64(p, n, true);
}

export function writeF32(w: WriteCursor, value: unknown): void {
  if (typeof value !== "number") throw new TypeError("Expected a Pojoc number");
  const p = takeWrite(w, 4);
  writeView(w).setFloat32(p, value, true);
}

export function writeF64(w: WriteCursor, value: unknown): void {
  if (typeof value !== "number") throw new TypeError("Expected a Pojoc number");
  const p = takeWrite(w, 8);
  writeView(w).setFloat64(p, value, true);
}

export function writeBool(w: WriteCursor, value: unknown): void {
  if (typeof value !== "boolean")
    throw new TypeError("Expected a Pojoc boolean");
  writeByte(w, value ? 1 : 0);
}

export function writeVarint32Value(w: WriteCursor, value: unknown): void {
  writeU32Varint(w, checkedVarint32(value));
}

export function writeVarint64Value(w: WriteCursor, value: unknown): void {
  writeVarint(w, checkedWide(value, false, "varint64"));
}

export function writeIntern(
  w: WriteCursor,
  value: unknown,
  table: WriteInterner | undefined,
): void {
  if (!table) invalid("Missing Pojoc intern table");
  if (typeof value !== "string")
    throw new TypeError("Expected an interned string");
  const entries = table.entries;
  let index: number;
  if (entries) {
    const existing = entries.get(value);
    if (existing === undefined) {
      index = entries.size;
      writeLength(w, index);
      entries.set(value, index);
      return;
    }
    index = existing;
  } else if (table.first === value) index = 0;
  else if (table.second === value) index = 1;
  else if (table.first === undefined) {
    table.first = value;
    index = 0;
  } else if (table.second === undefined) {
    table.second = value;
    index = 1;
  } else {
    table.entries = new Map([
      [table.first, 0],
      [table.second, 1],
      [value, 2],
    ]);
    index = 2;
  }
  writeU32Varint(w, index);
}
