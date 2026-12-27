import type { Cursor, ReadTable } from "../../types.js";
import {
  decodeUtf8,
  invalid,
  readLength,
  resolveIntern,
  takeBytes,
} from "../../wire.js";

function decodeTextBun(data: Uint8Array, start: number, end: number): string {
  const len = end - start;
  if (len === 0) return "";
  if (len <= 12) {
    let value = "";
    for (let i = start; i < end; i++) {
      const byte = data[i]!;
      if (byte >= 0x80) return decodeUtf8(data, start, end);
      value += String.fromCharCode(byte);
    }
    return value;
  }
  return decodeUtf8(data, start, end);
}

export function readStringBun(r: Cursor): string {
  const { data, pos, end } = r;
  if (pos < end && data[pos]! < 128) {
    const start = pos + 1;
    const next = start + data[pos]!;
    if (next > end) invalid("Unexpected end of Pojoc payload");
    r.pos = next;
    return decodeTextBun(data, start, next);
  }
  const start = takeBytes(r, readLength(r));
  return decodeTextBun(data, start, r.pos);
}

export function readTailStringBun(r: Cursor): string {
  const { data, pos, end } = r;
  r.pos = end;
  return decodeTextBun(data, pos, end);
}

export function readTailStringsBun(r: Cursor, count: number): string[] {
  const values = new Array<string>(count);
  for (let i = 1; i < count; i++) values[i - 1] = readStringBun(r);
  if (count !== 0) values[count - 1] = readTailStringBun(r);
  return values;
}

export function readSeekInternBun(r: Cursor, table: ReadTable): string {
  const index = readLength(r);
  const entry = table[index];
  if (entry === undefined) invalid("Invalid Pojoc intern index");
  if (typeof entry === "string") return entry;
  if (entry < r.end && r.data[entry]! < 128) {
    const start = entry + 1;
    const end = start + r.data[entry]!;
    if (end > r.end) invalid("Unexpected end of Pojoc payload");
    return (table[index] = decodeTextBun(r.data, start, end));
  }
  return resolveIntern(r, table, index, entry);
}
