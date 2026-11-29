import type { Cursor, ReadTable } from "../../types.js";
import {
  emptyTable,
  invalid,
  readLength,
  readTableEntries,
  tableLength,
} from "../../wire.js";

function tableLengthNode(r: Cursor): number {
  const pos = r.pos;
  const remaining = r.end - pos;
  if (remaining > 0) {
    const count = r.data[pos]!;
    // The span includes the prefix. A one-byte count is below the object cap.
    if (count < 128 && count < remaining) {
      r.pos = pos + 1;
      return count;
    }
  }
  return tableLength(r);
}

function readTableNode(r: Cursor): ReadTable {
  return readTableEntries(r, tableLengthNode(r));
}

function readTableOffsetsNode(r: Cursor): ReadTable {
  return readTableOffsetEntriesNode(r, tableLengthNode(r));
}

function readTableOffsetEntriesNode(r: Cursor, count: number): ReadTable {
  if (count === 0) return emptyTable;
  // Limit eager allocation for malformed large tables; valid tables can grow.
  const table = new Array<number>(Math.min(count, 1024));
  for (let i = 0; i < count; i++) {
    table[i] = r.pos;
    const length = readLength(r);
    const next = r.pos + length;
    if (next > r.end) invalid("Unexpected end of Pojoc payload");
    r.pos = next;
  }
  return table;
}

export { readTableNode, readTableOffsetsNode };
