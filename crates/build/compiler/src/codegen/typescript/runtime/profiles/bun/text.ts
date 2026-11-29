import type { Cursor, ReadTable } from "../../types.js";
import { arrayItems } from "../../compiled.js";
import { reserveWrite, writeUtf8, type WriteCursor } from "../../writer.js";
import {
  decodeText,
  decodeUtf8,
  invalid,
  readLength,
  resolveIntern,
} from "../../wire.js";

function decodeTextBun(data: Uint8Array, start: number, end: number): string {
  return end - start <= 12
    ? decodeText(data, start, end)
    : decodeUtf8(data, start, end);
}

function readStringBun(r: Cursor): string {
  const count = readLength(r);
  const start = r.pos;
  const end = start + count;
  if (end > r.end) invalid("Unexpected end of Pojoc payload");
  r.pos = end;
  return decodeTextBun(r.data, start, end);
}

function readTailStringBun(r: Cursor): string {
  const start = r.pos;
  const end = r.end;
  r.pos = end;
  return decodeTextBun(r.data, start, end);
}

function readTailStringsBun(r: Cursor, count: number): string[] {
  const values: string[] = [];
  for (let i = 1; i < count; i++) values.push(readStringBun(r));
  if (count !== 0) values.push(readTailStringBun(r));
  return values;
}

function readSeekInternBun(r: Cursor, table: ReadTable): string {
  const index = readLength(r);
  const entry = table[index];
  if (entry === undefined) invalid("Invalid Pojoc intern index");
  return typeof entry === "string"
    ? entry
    : resolveInternBun(r, table, index, entry);
}

function resolveInternBun(
  r: Cursor,
  table: ReadTable,
  index: number,
  entry: number,
): string {
  if (entry < r.end) {
    const count = r.data[entry]!;
    if (count < 128) {
      const start = entry + 1;
      const end = start + count;
      if (end > r.end) invalid("Unexpected end of Pojoc payload");
      const value = decodeTextBun(r.data, start, end);
      table[index] = value;
      return value;
    }
  }
  return resolveIntern(r, table, index, entry);
}

function writeTextBun(w: WriteCursor, value: unknown, prefixed: boolean): void {
  if (typeof value !== "string") throw new TypeError("Expected a Pojoc string");
  if (value.length < 0x80) {
    const start = w.pos;
    const offset = start + (prefixed ? 1 : 0);
    const end = offset + value.length;
    reserveWrite(w, end);
    const data = w.data;
    let at = offset;
    let i = 0;
    for (; i <= value.length - 4; i += 4) {
      const a = value.charCodeAt(i);
      const b = value.charCodeAt(i + 1);
      const c = value.charCodeAt(i + 2);
      const d = value.charCodeAt(i + 3);
      if ((a | b | c | d) >= 0x80) break;
      data[at] = a;
      data[at + 1] = b;
      data[at + 2] = c;
      data[at + 3] = d;
      at += 4;
    }
    for (; i < value.length; i++) {
      const byte = value.charCodeAt(i);
      if (byte >= 0x80) break;
      data[at++] = byte;
    }
    if (at === end) {
      if (prefixed) data[start] = value.length;
      w.pos = end;
      return;
    }
  }
  writeUtf8(w, value, prefixed);
}

function writeStringBun(w: WriteCursor, value: unknown): void {
  writeTextBun(w, value, true);
}

function writeTailStringBun(w: WriteCursor, value: unknown): void {
  writeTextBun(w, value, false);
}

function writeTailStringsBun(
  w: WriteCursor,
  value: unknown,
  count: number | null,
): void {
  const items = arrayItems(w, value, count);
  for (let i = 1; i < items.length; i++) writeStringBun(w, items[i - 1]);
  if (items.length !== 0) writeTailStringBun(w, items[items.length - 1]);
}

export {
  readStringBun,
  readTailStringBun,
  readTailStringsBun,
  readSeekInternBun,
  writeStringBun,
  writeTailStringBun,
  writeTailStringsBun,
};
