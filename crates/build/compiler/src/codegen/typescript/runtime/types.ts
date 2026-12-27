export type Cursor = {
  readonly data: Uint8Array;
  view: DataView | undefined;
  pos: number;
  end: number;
};
export type ReadTable = (string | number)[];
export type Obj = Record<string, unknown>;
export type Input = Uint8Array | ArrayBuffer;
export type Version = number | bigint;
