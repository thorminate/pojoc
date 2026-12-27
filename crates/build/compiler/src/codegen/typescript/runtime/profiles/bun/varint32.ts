import type { Cursor } from "../../types.js";
import { invalid, readVarint32Extension } from "../../wire.js";

export function readVarint32Bun(r: Cursor, extendedLength = false): number {
  const { data, end } = r;
  let pos = r.pos;
  if (pos >= end) invalid("Unexpected end of Pojoc payload");
  let byte = data[pos++]!;
  if (byte < 128) {
    r.pos = pos;
    return byte;
  }
  let value = byte & 127;
  for (let shift = 7; shift <= 21; shift += 7) {
    if (pos >= end) {
      r.pos = pos;
      invalid("Unexpected end of Pojoc payload");
    }
    byte = data[pos++]!;
    value |= (byte & 127) << shift;
    if (byte < 128) {
      r.pos = pos;
      return value;
    }
  }
  if (pos >= end) {
    r.pos = pos;
    invalid("Unexpected end of Pojoc payload");
  }
  byte = data[pos++]!;
  if (byte > 15) {
    if (extendedLength) {
      r.pos = pos;
      const bits = byte & 127;
      if (bits <= 15) return readVarint32Extension(r, value | (bits << 28));
    }
    invalid("Pojoc varint32 overflow");
  }
  r.pos = pos;
  return (value | (byte << 28)) >>> 0;
}

export function readLengthBun(r: Cursor): number {
  return readVarint32Bun(r, true);
}
