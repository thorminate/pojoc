import type { Cursor, ReadTable } from "./types.js";
import { emptyTable, invalid, readTableOffsets, takeBytes } from "./wire.js";

export type FieldScan = {
  r: Cursor;
  table: ReadTable;
  header: number;
  start: number;
};
type SkipField = (scan: FieldScan, index: number) => void;
type ReadField = (scan: FieldScan, index: number) => unknown;

export function startFields(
  r: Cursor,
  table: ReadTable,
  bitmap: number,
  width: number,
): FieldScan {
  return { r, table, header: takeBytes(r, bitmap), start: takeBytes(r, width) };
}

export function hasField(r: Cursor, header: number, bit: number): boolean {
  return (r.data[header + (bit >> 3)]! & (1 << (bit & 7))) !== 0;
}

export function seekField(
  scan: FieldScan,
  index: number,
  fixedCount: number,
  offsets: readonly number[],
  skip: SkipField,
): void {
  const fixed = offsets[index] ?? -1;
  if (fixed >= 0) scan.r.pos = scan.start + fixed;
  else for (let i = fixedCount; i < index; i++) skip(scan, i);
}

export function cacheFields(
  read: (index: number) => unknown,
): (index: number) => unknown {
  const values: unknown[] = [];
  return (index) =>
    Object.hasOwn(values, index)
      ? values[index]
      : (values[index] = read(index));
}

export function fieldView(
  r: Cursor,
  intern: boolean,
  bitmap: number,
  width: number,
  fixedCount: number,
  offsets: readonly number[],
  skip: SkipField,
  read: ReadField,
): (index: number) => unknown {
  const positions: number[] = [];
  let values: unknown[] | undefined;
  let lastIndex = NaN;
  let lastValue: unknown;
  let scan: FieldScan | undefined;
  return (index) => {
    if (index === lastIndex) return lastValue;
    if (values && Object.hasOwn(values, index)) return values[index];
    if (!scan) {
      const start = r.pos;
      try {
        scan = startFields(
          r,
          intern ? readTableOffsets(r) : emptyTable,
          bitmap,
          width,
        );
        positions.push(r.pos);
      } catch (error) {
        r.pos = start;
        throw error;
      }
    }
    const fixed = offsets[index] ?? -1;
    const tailIndex = index - fixedCount;
    if (fixed >= 0) r.pos = scan.start + fixed;
    else {
      r.pos = positions[positions.length - 1]!;
      for (let i = positions.length - 1; i < tailIndex; i++) {
        skip(scan, i + fixedCount);
        positions.push(r.pos);
      }
      const position = positions[tailIndex];
      if (position === undefined) invalid("Invalid Pojoc field index");
      r.pos = position;
    }
    const value = read(scan, index);
    if (fixed < 0 && tailIndex + 1 === positions.length) positions.push(r.pos);
    if (!Number.isNaN(lastIndex)) (values ??= [])[lastIndex] = lastValue;
    lastIndex = index;
    return (lastValue = value);
  };
}
