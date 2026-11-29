import type { Cursor } from "../../types.js";
import {
  checkedVarint32,
  invalid,
  readVarint32Extension,
  varint32Size,
  writeVarint32Unrolled,
} from "../../wire.js";
import { takeWrite, type WriteCursor } from "../../writer.js";

function readVarint32Bun(r: Cursor, extendedLength = false): number {
  const { data, end } = r;
  let pos = r.pos;
  if (pos >= end) invalid("Unexpected end of Pojoc payload");
  let byte = data[pos++]!;
  if (byte < 128) {
    r.pos = pos;
    return byte;
  }
  let value = byte & 127;
  if (pos >= end) {
    r.pos = pos;
    invalid("Unexpected end of Pojoc payload");
  }
  byte = data[pos++]!;
  value |= (byte & 127) << 7;
  if (byte < 128) {
    r.pos = pos;
    return value;
  }
  if (pos >= end) {
    r.pos = pos;
    invalid("Unexpected end of Pojoc payload");
  }
  byte = data[pos++]!;
  value |= (byte & 127) << 14;
  if (byte < 128) {
    r.pos = pos;
    return value;
  }
  if (pos >= end) {
    r.pos = pos;
    invalid("Unexpected end of Pojoc payload");
  }
  byte = data[pos++]!;
  value |= (byte & 127) << 21;
  if (byte < 128) {
    r.pos = pos;
    return value;
  }
  if (pos >= end) {
    r.pos = pos;
    invalid("Unexpected end of Pojoc payload");
  }
  byte = data[pos++]!;
  if (byte > 15) {
    if (extendedLength) {
      // The shared reader consumes the fifth byte even if its payload overflows.
      r.pos = pos;
      const bits = byte & 127;
      if (bits <= 15) return readVarint32Extension(r, value | (bits << 28));
    }
    invalid("Pojoc varint32 overflow");
  }
  r.pos = pos;
  return (value | (byte << 28)) >>> 0;
}

function readLengthBun(r: Cursor): number {
  return readVarint32Bun(r, true);
}

function writeVarint32ValueBun(w: WriteCursor, input: unknown): void {
  const value = checkedVarint32(input);
  const pos = w.pos;
  const data = w.data;
  if (value < 128 && pos < data.length) {
    w.pos = pos + 1;
    data[pos] = value;
    return;
  }
  if (data.length - pos >= 5) {
    w.pos = writeVarint32Unrolled(data, pos, value);
    return;
  }
  const start = takeWrite(w, varint32Size(value));
  writeVarint32Unrolled(w.data, start, value);
}

export { readVarint32Bun, readLengthBun, writeVarint32ValueBun };
