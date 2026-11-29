import type { Cursor } from "../../types.js";
import { decodeUtf8, readLength, takeBytes } from "../../wire.js";

function decodeTextNode(data: Uint8Array, start: number, end: number): string {
  if (end - start > 32) return decodeUtf8(data, start, end);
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
      return decodeUtf8(data, start, end);
    value += String.fromCharCode(a, b, c, d, e, f, g, h);
  }
  for (; i < end; i++) {
    const byte = data[i]!;
    if (byte >= 0x80) return decodeUtf8(data, start, end);
    value += String.fromCharCode(byte);
  }
  return value;
}

function readStringNode(r: Cursor): string {
  const start = takeBytes(r, readLength(r));
  return decodeTextNode(r.data, start, r.pos);
}

function readTailStringNode(r: Cursor): string {
  const start = r.pos;
  r.pos = r.end;
  return decodeTextNode(r.data, start, r.end);
}

function readTailStringsNode(r: Cursor, count: number): string[] {
  const values: string[] = [];
  for (let i = 1; i < count; i++) values.push(readStringNode(r));
  if (count !== 0) values.push(readTailStringNode(r));
  return values;
}

export { readStringNode, readTailStringNode, readTailStringsNode };
