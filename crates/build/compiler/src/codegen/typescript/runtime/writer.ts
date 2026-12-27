import {
  invalid,
  textEncoder,
  varint32Size,
  writeVarint32Unrolled,
} from "./wire.js";

const loneSurrogate = /[\uD800-\uDFFF]/u;
const maxU64 = 0xffff_ffff_ffff_ffffn;

const writeScratch = {
  active: false,
  cursor: {
    data: new Uint8Array(4096) as Uint8Array<ArrayBuffer>,
    pos: 0,
    view: undefined as DataView | undefined,
  },
};

export type WriteCursor = {
  data: Uint8Array<ArrayBuffer>;
  pos: number;
  view: DataView | undefined;
};

export type WriteInterner = {
  first: string | undefined;
  second: string | undefined;
  entries: Map<string, number> | undefined;
};

export function beginScratchWrite(initialCapacity = 128): WriteCursor {
  if (!writeScratch.active) {
    const w = writeScratch.cursor;
    w.pos = 0;
    if (w.data.length < initialCapacity) {
      w.data = new Uint8Array(initialCapacity);
      w.view = undefined;
    }
    writeScratch.active = true;
    return w;
  }
  return { data: new Uint8Array(initialCapacity), pos: 0, view: undefined };
}

export function releaseScratchWrite(w: WriteCursor): void {
  if (w === writeScratch.cursor) {
    if (w.data.length > 262_144) {
      w.data = new Uint8Array(4096);
      w.view = undefined;
    }
    writeScratch.active = false;
  }
}

export function finishScratchWrite(w: WriteCursor): Uint8Array<ArrayBuffer> {
  if (w === writeScratch.cursor) {
    const out = w.data.slice(0, w.pos);
    releaseScratchWrite(w);
    return out;
  }
  return w.data.subarray(0, w.pos);
}

export function writeView(w: WriteCursor): DataView {
  return (w.view ??= new DataView(w.data.buffer));
}

export function writeU32At(data: Uint8Array, pos: number, value: number): void {
  data[pos] = value;
  data[pos + 1] = value >>> 8;
  data[pos + 2] = value >>> 16;
  data[pos + 3] = value >>> 24;
}

export function reserveWrite(w: WriteCursor, end: number): void {
  if (end <= w.data.length) return;
  if (end > 0xffff_ffff + 16) invalid("Pojoc payload too large");
  const next = new Uint8Array(
    Math.min(0xffff_ffff + 16, Math.max(end, w.data.length * 2)),
  );
  next.set(w.data);
  w.data = next;
  w.view = undefined;
}

export function takeWrite(w: WriteCursor, count: number): number {
  const start = w.pos;
  const end = start + count;
  if (end > w.data.length) reserveWrite(w, end);
  w.pos = end;
  return start;
}

export function takeWriteZero(w: WriteCursor, count: number): number {
  const start = takeWrite(w, count);
  if (count === 1) w.data[start] = 0;
  else w.data.fill(0, start, start + count);
  return start;
}

export function writeBytes(w: WriteCursor, value: Uint8Array): void {
  const len = value.length;
  const start = takeWrite(w, len);
  const data = w.data;
  if (len === 1) data[start] = value[0]!;
  else if (len === 2) {
    const a = value[0]!;
    const b = value[1]!;
    data[start] = a;
    data[start + 1] = b;
  } else data.set(value, start);
}

export function writeByte(w: WriteCursor, value: number): void {
  const pos = takeWrite(w, 1);
  w.data[pos] = value;
}

export function writeUint(w: WriteCursor, width: number, value: number): void {
  const start = takeWrite(w, width);
  if (width === 1) w.data[start] = value;
  else if (width === 2) {
    w.data[start] = value;
    w.data[start + 1] = value >>> 8;
  } else writeU32At(w.data, start, value);
}

export function writeVarint(w: WriteCursor, value: bigint): void {
  if (value < 0n || value > maxU64) invalid("Expected unsigned 64-bit varint");
  if (value <= 0xffff_ffffn) return writeU32Varint(w, Number(value));
  reserveWrite(w, w.pos + 10);
  const lo = Number(value & 0xffff_ffffn);
  w.pos = writeVarint64Parts(w.data, w.pos, lo, Number(value >> 32n));
}

export function writeVarint64Parts(
  data: Uint8Array,
  pos: number,
  lo: number,
  hi: number,
): number {
  if (hi === 0) return writeVarint32Unrolled(data, pos, lo);
  data[pos++] = lo | 0x80;
  data[pos++] = (lo >>> 7) | 0x80;
  data[pos++] = (lo >>> 14) | 0x80;
  data[pos++] = (lo >>> 21) | 0x80;
  const rest = (lo >>> 28) | ((hi & 7) << 4);
  let high = hi >>> 3;
  if (high === 0) {
    data[pos++] = rest;
    return pos;
  }
  data[pos++] = rest | 0x80;
  while (high >= 128) {
    data[pos++] = (high & 127) | 0x80;
    high >>>= 7;
  }
  data[pos++] = high;
  return pos;
}

export function writeLength(w: WriteCursor, value: number): void {
  if (typeof value !== "number" || value !== value >>> 0)
    invalid("Invalid Pojoc length");
  writeU32Varint(w, value);
}

export function writeU32Varint(w: WriteCursor, value: number): void {
  const pos = w.pos;
  const data = w.data;
  if (value < 0x80 && pos < data.length) {
    data[pos] = value;
    w.pos = pos + 1;
    return;
  }
  if (pos + 5 <= data.length) {
    w.pos = writeVarint32Unrolled(data, pos, value);
    return;
  }
  const start = takeWrite(w, varint32Size(value));
  writeVarint32Unrolled(w.data, start, value);
}

export function writeVarint32Array(w: WriteCursor, items: ArrayLike<unknown>): void {
  const count = items.length;
  let pos = w.pos;
  reserveWrite(w, pos + (count <= 0x1fff_ffff ? count * 5 : count));
  let data = w.data;
  for (let i = 0; i < count; i++) {
    const value = items[i];
    if (typeof value !== "number" || value >>> 0 !== value)
      invalid("Integer out of range for varint32");
    if (pos + 5 > data.length) {
      reserveWrite(w, pos + varint32Size(value));
      data = w.data;
    }
    if (value < 0x80) data[pos++] = value;
    else if (value < 0x4000) {
      data[pos++] = value | 0x80;
      data[pos++] = value >>> 7;
    } else if (value < 0x20_0000) {
      data[pos++] = value | 0x80;
      data[pos++] = (value >>> 7) | 0x80;
      data[pos++] = value >>> 14;
    } else pos = writeVarint32Unrolled(data, pos, value);
  }
  w.pos = pos;
}

function writeUtf8Short(
  w: WriteCursor,
  value: string,
  start: number,
  index: number,
  at: number,
  prefixed: boolean,
): void {
  const len = value.length;
  reserveWrite(w, start + (prefixed ? 2 : 0) + len * 3);
  const data = w.data;
  for (let i = index; i < len; i++) {
    const c = value.charCodeAt(i);
    if (c < 0x80) data[at++] = c;
    else if (c < 0x800) {
      data[at++] = 0xc0 | (c >> 6);
      data[at++] = 0x80 | (c & 0x3f);
    } else if (c < 0xd800 || c >= 0xe000) {
      data[at++] = 0xe0 | (c >> 12);
      data[at++] = 0x80 | ((c >> 6) & 0x3f);
      data[at++] = 0x80 | (c & 0x3f);
    } else {
      const low = i + 1 < len ? value.charCodeAt(++i) : 0;
      if (c > 0xdbff || low < 0xdc00 || low > 0xdfff)
        throw new TypeError("Invalid Unicode string");
      const cp = 0x1_0000 + (((c & 0x3ff) << 10) | (low & 0x3ff));
      data[at++] = 0xf0 | (cp >> 18);
      data[at++] = 0x80 | ((cp >> 12) & 0x3f);
      data[at++] = 0x80 | ((cp >> 6) & 0x3f);
      data[at++] = 0x80 | (cp & 0x3f);
    }
  }
  if (!prefixed) {
    w.pos = at;
    return;
  }
  const written = at - (start + 1);
  if (written < 0x80) {
    data[start] = written;
    w.pos = at;
  } else {
    data.copyWithin(start + 2, start + 1, at);
    data[start] = (written & 0x7f) | 0x80;
    data[start + 1] = written >>> 7;
    w.pos = at + 1;
  }
}

function writeText(w: WriteCursor, value: unknown, prefixed: boolean): void {
  if (typeof value !== "string") throw new TypeError("Expected a Pojoc string");
  const len = value.length;
  if (len < 0x80) {
    const start = w.pos;
    const offset = start + (prefixed ? 1 : 0);
    const end = offset + len;
    if (end > w.data.length) reserveWrite(w, end);
    const data = w.data;
    let at = offset;
    let i = 0;
    for (; i <= len - 4; i += 4) {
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
    for (; i < len; i++) {
      const byte = value.charCodeAt(i);
      if (byte >= 0x80) return writeUtf8Short(w, value, start, i, at, prefixed);
      data[at++] = byte;
    }
    if (prefixed) data[start] = len;
    w.pos = end;
    return;
  }
  if (loneSurrogate.test(value)) throw new TypeError("Invalid Unicode string");
  const bytes = textEncoder.encode(value);
  if (prefixed) writeLength(w, bytes.length);
  writeBytes(w, bytes);
}

export function writeString(w: WriteCursor, value: unknown): void {
  writeText(w, value, true);
}

export function writeTailString(w: WriteCursor, value: unknown): void {
  writeText(w, value, false);
}

export function encodeTailString(value: unknown): Uint8Array<ArrayBuffer> {
  if (typeof value !== "string") throw new TypeError("Expected a Pojoc string");
  if (loneSurrogate.test(value)) throw new TypeError("Invalid Unicode string");
  const bytes = textEncoder.encode(value) as Uint8Array<ArrayBuffer>;
  if (bytes.length > 0xffff_ffff) invalid("Pojoc payload exceeds its envelope");
  return bytes;
}

export function prependInternTable(
  w: WriteCursor,
  bodyStart: number,
  table: WriteInterner,
): void {
  const bodyEnd = w.pos;
  const entries = table.entries;
  if (!entries) {
    const { first, second } = table;
    if (first === undefined) writeByte(w, 0);
    else {
      writeByte(w, second === undefined ? 1 : 2);
      writeString(w, first);
      if (second !== undefined) writeString(w, second);
    }
  } else {
    writeLength(w, entries.size);
    for (const text of entries.keys()) writeString(w, text);
  }
  if (bodyStart === bodyEnd) return;
  const data = w.data;
  const length = w.pos - bodyEnd;
  if (length === 1) {
    const count = data[bodyEnd]!;
    data.copyWithin(bodyStart + 1, bodyStart, bodyEnd);
    data[bodyStart] = count;
    return;
  }
  const prefix = data.slice(bodyEnd, w.pos);
  data.copyWithin(bodyStart + length, bodyStart, bodyEnd);
  data.set(prefix, bodyStart);
}
