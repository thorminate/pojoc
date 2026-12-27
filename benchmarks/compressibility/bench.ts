import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { gzipSync } from "node:zlib";
import protobuf from "../../crates/tests/typescript/node_modules/protobufjs/index.js";
import { engine, timeCases } from "../../crates/tests/typescript/benchmark_timer.ts";
import { edgeWithCollections, protoEdge as origProtoEdge, protoPlayer as origProtoPlayer, protobufFixture } from "../../crates/tests/typescript/edge_protobuf.ts";
import * as origPlayerV6 from "../../crates/tests/typescript/generated/player.ts";
import * as origEdgeV8 from "../../crates/tests/typescript/generated/edge.ts";
import * as origTelDelta from "../../crates/tests/typescript/generated/telemetry_delta.ts";
import * as origSmallPlayerNode from "../codecs/generated/node/player.ts";
import * as origSmallPlayerBun from "../codecs/generated/bun/player.ts";
import * as origBatchNode from "../codecs/generated/node/batch.ts";
import * as origBatchBun from "../codecs/generated/bun/batch.ts";

const isBun = Boolean(process.versions.bun);
const profile = isBun ? "bun" : "node";

const pjSmall = await import(`./generated/${profile}/player_small.ts`);
const pjSmallSeq = await import(`./generated/${profile}/player_small_seq.ts`);
const pjBatch = await import(`./generated/${profile}/batch_compact.ts`);
const pjBatchSeq = await import(`./generated/${profile}/batch_compact_seq.ts`);
const pjTel = await import(`./generated/${profile}/telemetry_compact.ts`);
const pjPlayerV6 = await import(`./generated/${profile}/player_v6_compact.ts`);
const pjEdgeV8 = await import(`./generated/${profile}/edge_compact.ts`);

const origSmallPlayer = isBun ? origSmallPlayerBun : origSmallPlayerNode;
const origBatch = isBun ? origBatchBun : origBatchNode;

const origCorpusRoot = protobuf.parse(
  readFileSync(new URL("../codecs/corpus.proto", import.meta.url), "utf8"),
).root;
const origProtoPlayerSmall = origCorpusRoot.lookupType("Player");
const origProtoBatch = origCorpusRoot.lookupType("Batch");

const origTelProto = protobuf
  .parse(readFileSync(new URL("../../crates/tests/typescript/telemetry.proto", import.meta.url), "utf8"), { keepCase: true })
  .root.lookupType("Telemetry");

const cmpCorpusRoot = protobuf.parse(
  readFileSync(new URL("./schemas/proto/corpus_compact.proto", import.meta.url), "utf8"),
).root;
const cmpProtoPlayerSmall = cmpCorpusRoot.lookupType("PlayerSmall");
const cmpProtoPlayerSmallSeq = cmpCorpusRoot.lookupType("PlayerSmallSeq");
const cmpProtoBatch = cmpCorpusRoot.lookupType("BatchCompact");
const cmpProtoBatchSeq = cmpCorpusRoot.lookupType("BatchCompactSeq");

const cmpTelProto = protobuf
  .parse(readFileSync(new URL("./schemas/proto/telemetry_compact.proto", import.meta.url), "utf8"), { keepCase: true })
  .root.lookupType("TelemetryCompact");

const cmpEdgeRoot = protobuf
  .parse(readFileSync(new URL("./schemas/proto/edge_compact.proto", import.meta.url), "utf8"), { keepCase: true })
  .root.resolveAll();
const cmpProtoPlayerV6 = cmpEdgeRoot.lookupType("edgecompact.Player").setup();
const cmpProtoEdgeV8 = cmpEdgeRoot.lookupType("edgecompact.Edge").setup();

// ---------------------------------------------------------------------------
// Helpers for lossless conversion of PlayerV6 & EdgeV8 (both Pojoc & Proto)
// ---------------------------------------------------------------------------

const isZeroBytes = (b: Uint8Array) => b.every((x) => x === 0);
const isZeroNums = (a: ArrayLike<number>) => {
  for (let i = 0; i < a.length; i++) if (a[i] !== 0) return false;
  return true;
};

function trimRight<T>(arr: readonly T[], isDefault: (v: T) => boolean): T[] {
  let end = arr.length;
  while (end > 0 && isDefault(arr[end - 1]!)) end--;
  return arr.slice(0, end);
}

function padRight<T>(arr: readonly T[] | null | undefined, len: number, makeDefault: () => T): T[] {
  const out = arr ? arr.slice() : [];
  while (out.length < len) out.push(makeDefault());
  return out;
}

function bitsetToU32(b: Uint8Array): number {
  let v = 0;
  for (let i = 0; i < b.length; i++) v |= b[i]! << (i * 8);
  return v >>> 0;
}

function u32ToBitset(v: number, width: number): Uint8Array {
  const out = new Uint8Array(width);
  for (let i = 0; i < width; i++) out[i] = (v >>> (i * 8)) & 0xff;
  return out;
}

function i8ToBytes(arr: Int8Array): Uint8Array {
  return new Uint8Array(arr.buffer, arr.byteOffset, arr.byteLength).slice();
}

function bytesToI8(b: Uint8Array | undefined): Int8Array {
  if (!b || b.length === 0) return new Int8Array(0);
  const out = new Int8Array(b.length);
  for (let i = 0; i < b.length; i++) out[i] = (b[i]! << 24) >> 24;
  return out;
}

function packVector3(v: { x: number; y: number; z: number; w: number }) {
  if (v.x === 0 && v.y === 0 && v.z === 0 && v.w === 0) return null;
  return {
    x: v.x === 0 ? null : v.x,
    y: v.y === 0 ? null : v.y,
    z: v.z === 0 ? null : v.z,
    w: v.w === 0 ? null : v.w,
  };
}
function unpackVector3(v: { x: number | null; y: number | null; z: number | null; w: number | null } | null) {
  return { x: v?.x ?? 0, y: v?.y ?? 0, z: v?.z ?? 0, w: v?.w ?? 0 };
}

function packAABB(v: { min_x: number; min_y: number; max_x: number; max_y: number }) {
  if (v.min_x === 0 && v.min_y === 0 && v.max_x === 0 && v.max_y === 0) return null;
  return {
    min_x: v.min_x === 0 ? null : v.min_x,
    min_y: v.min_y === 0 ? null : v.min_y,
    max_x: v.max_x === 0 ? null : v.max_x,
    max_y: v.max_y === 0 ? null : v.max_y,
  };
}
function unpackAABB(v: { min_x: number | null; min_y: number | null; max_x: number | null; max_y: number | null } | null) {
  return { min_x: v?.min_x ?? 0, min_y: v?.min_y ?? 0, max_x: v?.max_x ?? 0, max_y: v?.max_y ?? 0 };
}

function packPlayerPojoc(p: origPlayerV6.Player) {
  const stats =
    p.stats.strength === 0 && p.stats.agility === 0 && p.stats.intelligence === 0 &&
    p.stats.endurance === 0 && p.stats.charisma === 0 && p.stats.resistance === 0
      ? null
      : {
          strength: p.stats.strength === 0 ? null : p.stats.strength,
          agility: p.stats.agility === 0 ? null : p.stats.agility,
          intelligence: p.stats.intelligence === 0 ? null : p.stats.intelligence,
          endurance: p.stats.endurance === 0 ? null : p.stats.endurance,
          charisma: p.stats.charisma === 0 ? null : p.stats.charisma,
          resistance: p.stats.resistance === 0 ? null : p.stats.resistance,
        };
  const pos = packVector3(p.position);
  const tPos = packVector3(p.transform.position);
  const tBounds = packAABB(p.transform.bounds);
  const transform = tPos === null && tBounds === null ? null : { position: tPos, bounds: tBounds };
  const hotbar = trimRight(p.hotbar, (s) => s === "");
  const recent_zones = trimRight(p.recent_zones, (s) => s === "");
  const loadout = trimRight(p.loadout, ([s, n]) => s === "" && n === 0);
  const party = trimRight(Array.from(p.party_members), (n) => n === 0);
  return {
    player_id: p.player_id === 0 ? null : p.player_id,
    level: p.level === 0 ? null : p.level,
    status: p.status === 0 ? null : p.status,
    class: p.class === 0 ? null : p.class,
    region: p.region === 0 ? null : p.region,
    inventory: p.inventory.length === 0 ? null : p.inventory,
    callsign: p.callsign === "" ? null : p.callsign,
    stats,
    hotbar: hotbar.length === 0 ? null : hotbar,
    session_token: isZeroBytes(p.session_token) ? null : p.session_token,
    coordinates: isZeroNums(p.coordinates) ? null : p.coordinates,
    position: pos,
    kill_death: isZeroNums(p.kill_death) ? null : p.kill_death,
    tags: p.tags.length === 0 ? null : p.tags,
    transform,
    recent_zones: recent_zones.length === 0 ? null : recent_zones,
    velocity: isZeroNums(p.velocity) ? null : p.velocity,
    status_code: isZeroBytes(p.status_code) ? null : p.status_code,
    is_nauseous: p.is_nauseous === false ? null : p.is_nauseous,
    guild_tag: isZeroBytes(p.guild_tag) ? null : p.guild_tag,
    spawn_point: isZeroNums(p.spawn_point) ? null : p.spawn_point,
    achievement_ids: p.achievement_ids.length === 0 ? null : p.achievement_ids,
    active_perks: isZeroBytes(p.active_perks) ? null : p.active_perks,
    account_flags: isZeroBytes(p.account_flags) ? null : p.account_flags,
    loadout: loadout.length === 0 ? null : loadout,
    party_members: party.length === 0 ? null : Uint32Array.from(party),
    last_position: isZeroNums(p.last_position) ? null : p.last_position,
  };
}

function unpackPlayerPojoc(c: any): origPlayerV6.Player {
  const party = new Uint32Array(4);
  if (c.party_members) party.set(c.party_members);
  return {
    account_flags: c.account_flags ? Uint8Array.from(c.account_flags) : new Uint8Array(1),
    active_perks: c.active_perks ? Uint8Array.from(c.active_perks) : new Uint8Array(1),
    class: c.class ?? 0,
    coordinates: c.coordinates ?? [0, 0],
    guild_tag: c.guild_tag ? Uint8Array.from(c.guild_tag) : new Uint8Array(4),
    player_id: c.player_id ?? 0,
    is_nauseous: c.is_nauseous ?? false,
    kill_death: c.kill_death ?? [0, 0],
    last_position: c.last_position ?? [0, 0, 0],
    level: c.level ?? 0,
    party_members: party,
    region: c.region ?? 0,
    session_token: c.session_token ? Uint8Array.from(c.session_token) : new Uint8Array(16),
    spawn_point: c.spawn_point ?? [0, 0, 0],
    status: c.status ?? 0,
    status_code: c.status_code ? Uint8Array.from(c.status_code) : new Uint8Array(8),
    velocity: c.velocity ?? [0, 0, 0],
    achievement_ids: c.achievement_ids ? Uint32Array.from(c.achievement_ids) : new Uint32Array(0),
    hotbar: padRight(c.hotbar, 6, () => ""),
    inventory: c.inventory ?? [],
    loadout: padRight(c.loadout, 4, () => ["", 0] as [string, number]),
    position: unpackVector3(c.position),
    recent_zones: padRight(c.recent_zones, 8, () => ""),
    stats: {
      strength: c.stats?.strength ?? 0,
      agility: c.stats?.agility ?? 0,
      intelligence: c.stats?.intelligence ?? 0,
      endurance: c.stats?.endurance ?? 0,
      charisma: c.stats?.charisma ?? 0,
      resistance: c.stats?.resistance ?? 0,
    },
    tags: c.tags ?? [],
    transform: {
      position: unpackVector3(c.transform?.position ?? null),
      bounds: unpackAABB(c.transform?.bounds ?? null),
    },
    callsign: c.callsign ?? "",
  };
}

function packPlayerProto(p: origPlayerV6.Player): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  if (p.player_id !== 0) out.player_id = p.player_id;
  if (p.level !== 0) out.level = p.level;
  if (p.callsign !== "") out.callsign = p.callsign;
  if (p.stats.strength || p.stats.agility || p.stats.intelligence || p.stats.endurance || p.stats.charisma || p.stats.resistance) {
    out.stats = { ...p.stats };
  }
  if (!isZeroBytes(p.session_token)) out.session_token = p.session_token;
  if (!isZeroBytes(p.status_code)) out.status_code = p.status_code;
  if (!isZeroBytes(p.guild_tag)) out.guild_tag = p.guild_tag;
  if (p.achievement_ids.length > 0) out.achievement_ids = Array.from(p.achievement_ids);
  if (p.status !== 0) out.status = p.status;
  if (p.class !== 0) out.class = p.class;
  if (p.region !== 0) out.region = p.region;
  if (p.inventory.length > 0) out.inventory = p.inventory;
  const hotbar = trimRight(p.hotbar, (s) => s === "");
  if (hotbar.length > 0) out.hotbar = hotbar;
  const loadout = trimRight(p.loadout, ([s, n]) => s === "" && n === 0);
  if (loadout.length > 0) out.loadout = loadout.map(([key, value]) => ({ key, value }));
  const party = trimRight(Array.from(p.party_members), (n) => n === 0);
  if (party.length > 0) out.party_members = party;
  if (!isZeroNums(p.coordinates)) out.coordinates = Array.from(p.coordinates);
  if (p.position.x || p.position.y || p.position.z || p.position.w) out.position = { ...p.position };
  if (!isZeroNums(p.kill_death)) out.kill_death = Array.from(p.kill_death);
  if (p.tags.length > 0) out.tags = p.tags;
  const tp = p.transform.position;
  const tb = p.transform.bounds;
  if (tp.x || tp.y || tp.z || tp.w || tb.min_x || tb.min_y || tb.max_x || tb.max_y) {
    out.transform = {
      ...(tp.x || tp.y || tp.z || tp.w ? { position: { ...tp } } : {}),
      ...(tb.min_x || tb.min_y || tb.max_x || tb.max_y ? { bounds: { ...tb } } : {}),
    };
  }
  const recent = trimRight(p.recent_zones, (s) => s === "");
  if (recent.length > 0) out.recent_zones = recent;
  if (!isZeroNums(p.velocity)) out.velocity = Array.from(p.velocity);
  if (p.is_nauseous) out.is_nauseous = true;
  if (!isZeroNums(p.spawn_point)) out.spawn_point = Array.from(p.spawn_point);
  const perks = bitsetToU32(p.active_perks);
  if (perks !== 0) out.active_perks = perks;
  const flags = bitsetToU32(p.account_flags);
  if (flags !== 0) out.account_flags = flags;
  if (!isZeroNums(p.last_position)) out.last_position = Array.from(p.last_position);
  return out;
}

function unpackPlayerProto(d: any): origPlayerV6.Player {
  const party = new Uint32Array(4);
  if (d.party_members) party.set(d.party_members);
  const loadout: [string, number][] = (d.loadout ?? []).map((e: any) => [e.key ?? "", e.value ?? 0]);
  return {
    account_flags: u32ToBitset(d.account_flags ?? 0, 1),
    active_perks: u32ToBitset(d.active_perks ?? 0, 1),
    class: d.class ?? 0,
    coordinates: d.coordinates?.length ? [d.coordinates[0], d.coordinates[1]] : [0, 0],
    guild_tag: d.guild_tag?.length ? Uint8Array.from(d.guild_tag) : new Uint8Array(4),
    player_id: d.player_id ?? 0,
    is_nauseous: Boolean(d.is_nauseous),
    kill_death: d.kill_death?.length ? [d.kill_death[0], d.kill_death[1]] : [0, 0],
    last_position: d.last_position?.length ? [d.last_position[0], d.last_position[1], d.last_position[2]] : [0, 0, 0],
    level: d.level ?? 0,
    party_members: party,
    region: d.region ?? 0,
    session_token: d.session_token?.length ? Uint8Array.from(d.session_token) : new Uint8Array(16),
    spawn_point: d.spawn_point?.length ? [d.spawn_point[0], d.spawn_point[1], d.spawn_point[2]] : [0, 0, 0],
    status: d.status ?? 0,
    status_code: d.status_code?.length ? Uint8Array.from(d.status_code) : new Uint8Array(8),
    velocity: d.velocity?.length ? [d.velocity[0], d.velocity[1], d.velocity[2]] : [0, 0, 0],
    achievement_ids: Uint32Array.from(d.achievement_ids ?? []),
    hotbar: padRight(d.hotbar, 6, () => ""),
    inventory: d.inventory ?? [],
    loadout: padRight(loadout, 4, () => ["", 0] as [string, number]),
    position: { x: d.position?.x ?? 0, y: d.position?.y ?? 0, z: d.position?.z ?? 0, w: d.position?.w ?? 0 },
    recent_zones: padRight(d.recent_zones, 8, () => ""),
    stats: {
      strength: d.stats?.strength ?? 0,
      agility: d.stats?.agility ?? 0,
      intelligence: d.stats?.intelligence ?? 0,
      endurance: d.stats?.endurance ?? 0,
      charisma: d.stats?.charisma ?? 0,
      resistance: d.stats?.resistance ?? 0,
    },
    tags: d.tags ?? [],
    transform: {
      position: {
        x: d.transform?.position?.x ?? 0,
        y: d.transform?.position?.y ?? 0,
        z: d.transform?.position?.z ?? 0,
        w: d.transform?.position?.w ?? 0,
      },
      bounds: {
        min_x: d.transform?.bounds?.min_x ?? 0,
        min_y: d.transform?.bounds?.min_y ?? 0,
        max_x: d.transform?.bounds?.max_x ?? 0,
        max_y: d.transform?.bounds?.max_y ?? 0,
      },
    },
    callsign: d.callsign ?? "",
  };
}

// ---------------------------------------------------------------------------
// EdgeV8 compact Pojoc & compact Protobuf lossless adapters
// ---------------------------------------------------------------------------

function packLeafPj(l: any) {
  if (l.leaf_numeric === 0 && l.leaf_rotation === 0 && l.leaf_val === "") return null;
  return {
    leaf_numeric: l.leaf_numeric === 0 ? null : l.leaf_numeric,
    leaf_rotation: l.leaf_rotation === 0 ? null : l.leaf_rotation,
    leaf_val: l.leaf_val === "" ? null : l.leaf_val,
  };
}
function unpackLeafPj(l: any) {
  return { leaf_numeric: l?.leaf_numeric ?? 0, leaf_rotation: l?.leaf_rotation ?? 0, leaf_val: l?.leaf_val ?? "" };
}

function packPayloadPj(p: any) {
  if (p.kind === "BoundedStruct") return { kind: "BoundedStruct", value: p.value.value };
  return p;
}
function unpackPayloadPj(p: any) {
  if (p.kind === "BoundedStruct") return { kind: "BoundedStruct", value: { value: p.value } };
  return p;
}

function isDefaultPayload(p: any) {
  return p.kind === "Move" && p.value.dx === 0 && p.value.dy === 0;
}

function packEdgePojoc(e: origEdgeV8.Edge) {
  const fixedVfloat = trimRight(e.fixed_vfloat_arr, (x) => x === 0);
  const deltaFixedU8 = trimRight(Array.from(e.delta_fixed_u8), (x) => x === 0);
  const u32Delta = trimRight(Array.from(e.u32_delta_seq), (x) => x === 0);
  const packedPlayer = packPlayerPojoc(e.updated_imported_player);
  const playerAllNull = Object.values(packedPlayer).every((v) => v === null);
  const leaf = packLeafPj(e.root_struct.leaf);
  const mlEmpty =
    e.root_struct.weight === 0 && leaf === null && e.root_struct.leaf_arr.length === 0 &&
    e.root_struct.leaf_opt === null && e.root_struct.secondary_leaf === null;
  const ubsEmpty =
    e.ultimate_boss_structure.scale === 0.1 &&
    e.ultimate_boss_structure.frame_deltas.length === 0 &&
    e.ultimate_boss_structure.matrix.length === 0;
  const trPosEmpty =
    e.transform.position.x === 0 && e.transform.position.label === "" && e.transform.position.prefix === null;
  const trEmpty = e.transform.description === "" && trPosEmpty && e.transform.tail.length === 0;
  const fixedMapEmpty =
    e.fixed_map_populated.every(([k, v]) => k === "" && v === 0n);
  const deltaMapEmpty =
    e.delta_value_map.every(([k, v]) => k === "" && v.length === 0);

  return {
    u8_to_i64: e.u8_to_i64 === 0n ? null : e.u8_to_i64,
    i64_to_f32: e.i64_to_f32 === 0 ? null : e.i64_to_f32,
    i64_min: e.i64_min === 0n ? null : e.i64_min,
    varint32_max: e.varint32_max === 0 ? null : e.varint32_max,
    varint64_min: e.varint64_min === 0n ? null : e.varint64_min,
    f32_nan: e.f32_nan === 0 ? null : e.f32_nan,
    f32_inf: e.f32_inf === 0 ? null : e.f32_inf,
    f64_neg_inf: e.f64_neg_inf === 0 ? null : e.f64_neg_inf,
    nullified_str: e.nullified_str,
    spaces_str: e.spaces_str === "" ? null : e.spaces_str,
    fixed_str_min: isZeroBytes(e.fixed_str_min) ? null : e.fixed_str_min,
    constrained_count: e.constrained_count === 0 ? null : e.constrained_count,
    constrained_tags: e.constrained_tags.length === 0 ? null : e.constrained_tags,
    constrained_label: e.constrained_label === "" ? null : e.constrained_label,
    empty_arr: e.empty_arr.length === 0 ? null : e.empty_arr,
    fixed_arr_empty: e.fixed_arr_empty,
    array_to_map: e.array_to_map.size === 0 ? null : e.array_to_map,
    delta_positions: e.delta_positions.length === 0 ? null : e.delta_positions,
    delta_i64_seq: e.delta_i64_seq.length === 0 ? null : e.delta_i64_seq,
    delta_u64_seq: e.delta_u64_seq.length === 0 ? null : e.delta_u64_seq,
    delta_u16_seq: e.delta_u16_seq.length === 0 ? null : e.delta_u16_seq,
    delta_i8_seq: e.delta_i8_seq.length === 0 ? null : e.delta_i8_seq,
    delta_single: e.delta_single.length === 0 ? null : e.delta_single,
    delta_fixed_u8: deltaFixedU8.length === 0 ? null : Uint8Array.from(deltaFixedU8),
    delta_fixed_empty: e.delta_fixed_empty,
    legacy_positions: e.legacy_positions.length === 0 ? null : e.legacy_positions,
    plain_f32_arr: e.plain_f32_arr.length === 0 ? null : e.plain_f32_arr,
    plain_u8_arr: e.plain_u8_arr.length === 0 ? null : e.plain_u8_arr,
    plain_i8_arr: e.plain_i8_arr.length === 0 ? null : e.plain_i8_arr,
    root_struct: mlEmpty
      ? null
      : {
          weight: e.root_struct.weight === 0 ? null : e.root_struct.weight,
          leaf,
          leaf_arr: e.root_struct.leaf_arr.length === 0 ? null : e.root_struct.leaf_arr.map((x) => packLeafPj(x) ?? { leaf_numeric: null, leaf_rotation: null, leaf_val: null }),
          leaf_opt: e.root_struct.leaf_opt ? (packLeafPj(e.root_struct.leaf_opt) ?? { leaf_numeric: null, leaf_rotation: null, leaf_val: null }) : null,
          secondary_leaf: e.root_struct.secondary_leaf ? (packLeafPj(e.root_struct.secondary_leaf) ?? { leaf_numeric: null, leaf_rotation: null, leaf_val: null }) : null,
        },
    generic_box:
      e.generic_box.value === 0 && e.generic_box.label === ""
        ? null
        : { value: e.generic_box.value === 0 ? null : e.generic_box.value, label: e.generic_box.label === "" ? null : e.generic_box.label },
    generic_pair:
      e.generic_pair.first === 0 && e.generic_pair.second === ""
        ? null
        : { first: e.generic_pair.first === 0 ? null : e.generic_pair.first, second: e.generic_pair.second === "" ? null : e.generic_pair.second },
    generic_triple:
      e.generic_triple.first === 0 && e.generic_triple.second === "" && e.generic_triple.third === false
        ? null
        : {
            first: e.generic_triple.first === 0 ? null : e.generic_triple.first,
            second: e.generic_triple.second === "" ? null : e.generic_triple.second,
            third: e.generic_triple.third === false ? null : e.generic_triple.third,
          },
    generic_flag_box: e.generic_flag_box.value === false ? null : true,
    lazy_annotated_blob: e.lazy_annotated_blob.length === 0 ? null : e.lazy_annotated_blob,
    lazy_leaf: packLeafPj(e.lazy_leaf),
    bounds_enum: e.bounds_enum === 0 ? null : e.bounds_enum,
    action: isDefaultPayload(e.action) ? null : packPayloadPj(e.action),
    action_log: e.action_log.length === 0 ? null : e.action_log.map(packPayloadPj),
    deferred_action: e.deferred_action ? packPayloadPj(e.deferred_action) : null,
    angle_deg_v2: e.angle_deg_v2 === 0 ? null : e.angle_deg_v2,
    normalized_v5: e.normalized_v5 === 0 ? null : e.normalized_v5,
    vfloat_256_steps: e.vfloat_256_steps === 0 ? null : e.vfloat_256_steps,
    vfloat_257_steps: e.vfloat_257_steps === 0 ? null : e.vfloat_257_steps,
    vfloat_arr: e.vfloat_arr.length === 0 ? null : e.vfloat_arr,
    fixed_vfloat_arr: fixedVfloat.length === 0 ? null : fixedVfloat,
    updated_imported_player: playerAllNull ? null : packedPlayer,
    newly_added_optional: e.newly_added_optional === 0n ? null : e.newly_added_optional,
    u32_delta_seq: u32Delta.length === 0 ? null : Uint32Array.from(u32Delta),
    lazy_delta_log: e.lazy_delta_log,
    heal_radius: e.heal_radius === 0 ? null : e.heal_radius,
    basic_map: e.basic_map.size === 0 ? null : e.basic_map,
    fixed_map_empty: e.fixed_map_empty,
    fixed_map_populated: fixedMapEmpty ? null : e.fixed_map_populated,
    nested_map: e.nested_map.size === 0 ? null : e.nested_map,
    generic_mono_v3: e.generic_mono_v3.value === "" ? null : e.generic_mono_v3.value,
    sensor_log:
      e.sensor_log.length === 0
        ? null
        : e.sensor_log.map((f) => {
            const sids = trimRight(Array.from(f.sample_ids), (x) => x === 0n);
            return {
              calibration: f.calibration === 0 ? null : f.calibration,
              readings: f.readings.length === 0 ? null : f.readings,
              sample_ids: sids.length === 0 ? null : BigUint64Array.from(sids),
            };
          }),
    delta_value_map: deltaMapEmpty ? null : e.delta_value_map,
    control: e.control.kind === "Ping" ? null : e.control,
    control_map:
      e.control_map.size === 0
        ? null
        : new Map(Array.from(e.control_map, ([k, v]) => [k, packPayloadPj(v)])),
    lazy_sensor_dump: e.lazy_sensor_dump.size === 0 ? null : e.lazy_sensor_dump,
    vfloat_map: e.vfloat_map.size === 0 ? null : e.vfloat_map,
    opt_u8: e.opt_u8,
    opt_i16: e.opt_i16,
    opt_u32: e.opt_u32,
    opt_i64: e.opt_i64,
    opt_f32: e.opt_f32,
    opt_f64: e.opt_f64,
    opt_bool: e.opt_bool,
    opt_fixed_str: e.opt_fixed_str,
    opt_bitset: e.opt_bitset,
    system_perms: isZeroBytes(e.system_perms) ? null : e.system_perms,
    legacy_hw_flags: e.legacy_hw_flags === 0 ? null : e.legacy_hw_flags,
    opt_delta_arr: e.opt_delta_arr,
    generic_duo_v4:
      e.generic_duo_v4.value === "" && e.generic_duo_v4.secondary === null
        ? null
        : { value: e.generic_duo_v4.value === "" ? null : e.generic_duo_v4.value, secondary: e.generic_duo_v4.secondary },
    control_log: e.control_log.length === 0 ? null : e.control_log,
    lazy_pending_signal: e.lazy_pending_signal,
    opt_vfloat: e.opt_vfloat,
    ultimate_boss_structure: ubsEmpty
      ? null
      : {
          scale: e.ultimate_boss_structure.scale === 0.1 ? null : e.ultimate_boss_structure.scale,
          frame_deltas: e.ultimate_boss_structure.frame_deltas.length === 0 ? null : e.ultimate_boss_structure.frame_deltas,
          matrix: e.ultimate_boss_structure.matrix.length === 0 ? null : e.ultimate_boss_structure.matrix,
        },
    generic_mono_v5: e.generic_mono_v5.value === "" ? null : e.generic_mono_v5.value,
    final_action: isDefaultPayload(e.final_action) ? null : packPayloadPj(e.final_action),
    lazy_audit_log: e.lazy_audit_log,
    interned_label: e.interned_label,
    interned_tags: e.interned_tags.length === 0 ? null : e.interned_tags,
    linked_list: e.linked_list,
    seek_tag: e.seek_tag === 0 ? null : e.seek_tag,
    seek_name: e.seek_name === "" ? null : e.seek_name,
    seek_note: e.seek_note,
    seek_blob: e.seek_blob,
    seek_label: e.seek_label,
    transform: trEmpty
      ? null
      : {
          description: e.transform.description === "" ? null : e.transform.description,
          position: trPosEmpty
            ? null
            : {
                x: e.transform.position.x === 0 ? null : e.transform.position.x,
                label: e.transform.position.label,
                prefix: e.transform.position.prefix,
              },
          tail: e.transform.tail.length === 0 ? null : e.transform.tail,
        },
    tree: e.tree,
    ping: e.ping,
    interned_generic: e.interned_generic.value,
    packed_varints: e.packed_varints.length === 0 ? null : Uint32Array.from(e.packed_varints),
    union_width_probe: e.union_width_probe,
  };
}

function unpackEdgePojoc(c: any): origEdgeV8.Edge {
  const deltaFixedU8 = new Uint8Array(8);
  if (c.delta_fixed_u8) deltaFixedU8.set(c.delta_fixed_u8);
  const u32Delta = new Uint32Array(16);
  if (c.u32_delta_seq) u32Delta.set(c.u32_delta_seq);
  return {
    u8_to_i64: c.u8_to_i64 ?? 0n,
    i64_to_f32: c.i64_to_f32 ?? 0,
    i64_min: c.i64_min ?? 0n,
    varint32_max: c.varint32_max ?? 0,
    varint64_min: c.varint64_min ?? 0n,
    f32_nan: c.f32_nan ?? 0,
    f32_inf: c.f32_inf ?? 0,
    f64_neg_inf: c.f64_neg_inf ?? 0,
    nullified_str: c.nullified_str,
    spaces_str: c.spaces_str ?? "",
    fixed_str_min: c.fixed_str_min ? Uint8Array.from(c.fixed_str_min) : new Uint8Array(8),
    constrained_count: c.constrained_count ?? 0,
    constrained_tags: c.constrained_tags ?? [],
    constrained_label: c.constrained_label ?? "",
    empty_arr: c.empty_arr ?? [],
    fixed_arr_empty: c.fixed_arr_empty,
    array_to_map: c.array_to_map ?? new Map(),
    delta_positions: c.delta_positions ?? new Int32Array(0),
    delta_i64_seq: c.delta_i64_seq ?? new BigInt64Array(0),
    delta_u64_seq: c.delta_u64_seq ?? new BigUint64Array(0),
    delta_u16_seq: c.delta_u16_seq ?? new Uint16Array(0),
    delta_i8_seq: c.delta_i8_seq ?? new Int8Array(0),
    delta_single: c.delta_single ?? new Uint32Array(0),
    delta_fixed_u8: deltaFixedU8,
    delta_fixed_empty: c.delta_fixed_empty,
    legacy_positions: c.legacy_positions ?? new Int32Array(0),
    plain_f32_arr: c.plain_f32_arr ?? new Float32Array(0),
    plain_u8_arr: c.plain_u8_arr ? Uint8Array.from(c.plain_u8_arr) : new Uint8Array(0),
    plain_i8_arr: c.plain_i8_arr ?? new Int8Array(0),
    root_struct: {
      weight: c.root_struct?.weight ?? 0,
      leaf: unpackLeafPj(c.root_struct?.leaf ?? null),
      leaf_arr: (c.root_struct?.leaf_arr ?? []).map(unpackLeafPj),
      leaf_opt: c.root_struct?.leaf_opt ? unpackLeafPj(c.root_struct.leaf_opt) : null,
      secondary_leaf: c.root_struct?.secondary_leaf ? unpackLeafPj(c.root_struct.secondary_leaf) : null,
    },
    generic_box: { value: c.generic_box?.value ?? 0, label: c.generic_box?.label ?? "" },
    generic_pair: { first: c.generic_pair?.first ?? 0, second: c.generic_pair?.second ?? "" },
    generic_triple: { first: c.generic_triple?.first ?? 0, second: c.generic_triple?.second ?? "", third: c.generic_triple?.third ?? false },
    generic_flag_box: { value: c.generic_flag_box ?? false },
    lazy_annotated_blob: c.lazy_annotated_blob ?? [],
    lazy_leaf: unpackLeafPj(c.lazy_leaf),
    bounds_enum: c.bounds_enum ?? 0,
    action: c.action ? unpackPayloadPj(c.action) : { kind: "Move", value: { dx: 0, dy: 0 } },
    action_log: (c.action_log ?? []).map(unpackPayloadPj),
    deferred_action: c.deferred_action ? unpackPayloadPj(c.deferred_action) : null,
    angle_deg_v2: c.angle_deg_v2 ?? 0,
    normalized_v5: c.normalized_v5 ?? 0,
    vfloat_256_steps: c.vfloat_256_steps ?? 0,
    vfloat_257_steps: c.vfloat_257_steps ?? 0,
    vfloat_arr: c.vfloat_arr ?? [],
    fixed_vfloat_arr: padRight(c.fixed_vfloat_arr, 4, () => 0),
    updated_imported_player: unpackPlayerPojoc(c.updated_imported_player ?? {}),
    newly_added_optional: c.newly_added_optional ?? 0n,
    u32_delta_seq: u32Delta,
    lazy_delta_log: c.lazy_delta_log,
    heal_radius: c.heal_radius ?? 0,
    basic_map: c.basic_map ?? new Map(),
    fixed_map_empty: c.fixed_map_empty,
    fixed_map_populated: c.fixed_map_populated ?? [["", 0n], ["", 0n]],
    nested_map: c.nested_map ?? new Map(),
    generic_mono_v3: { value: c.generic_mono_v3 ?? "" },
    sensor_log: (c.sensor_log ?? []).map((f: any) => {
      const sids = new BigUint64Array(8);
      if (f.sample_ids) sids.set(f.sample_ids);
      return { calibration: f.calibration ?? 0, readings: f.readings ?? new Int32Array(0), sample_ids: sids };
    }),
    delta_value_map: c.delta_value_map ?? [["", new BigInt64Array(0)], ["", new BigInt64Array(0)]],
    control: c.control ?? { kind: "Ping", value: {} },
    control_map: c.control_map ? new Map(Array.from(c.control_map as Map<string, any>, ([k, v]) => [k, unpackPayloadPj(v)])) : new Map(),
    lazy_sensor_dump: c.lazy_sensor_dump ?? new Map(),
    vfloat_map: c.vfloat_map ?? new Map(),
    opt_u8: c.opt_u8,
    opt_i16: c.opt_i16,
    opt_u32: c.opt_u32,
    opt_i64: c.opt_i64,
    opt_f32: c.opt_f32,
    opt_f64: c.opt_f64,
    opt_bool: c.opt_bool,
    opt_fixed_str: c.opt_fixed_str ? Uint8Array.from(c.opt_fixed_str) : null,
    opt_bitset: c.opt_bitset ? Uint8Array.from(c.opt_bitset) : null,
    system_perms: c.system_perms ? Uint8Array.from(c.system_perms) : new Uint8Array(1),
    legacy_hw_flags: c.legacy_hw_flags ?? 0,
    opt_delta_arr: c.opt_delta_arr,
    generic_duo_v4: { value: c.generic_duo_v4?.value ?? "", secondary: c.generic_duo_v4?.secondary ?? null },
    control_log: c.control_log ?? [],
    lazy_pending_signal: c.lazy_pending_signal,
    opt_vfloat: c.opt_vfloat,
    ultimate_boss_structure: {
      scale: c.ultimate_boss_structure?.scale ?? Math.fround(0.1),
      frame_deltas: c.ultimate_boss_structure?.frame_deltas ?? new BigInt64Array(0),
      matrix: c.ultimate_boss_structure?.matrix ?? [],
    },
    generic_mono_v5: { value: c.generic_mono_v5 ?? "" },
    final_action: c.final_action ? unpackPayloadPj(c.final_action) : { kind: "Move", value: { dx: 0, dy: 0 } },
    lazy_audit_log: c.lazy_audit_log,
    interned_label: c.interned_label,
    interned_tags: c.interned_tags ?? [],
    linked_list: c.linked_list,
    seek_tag: c.seek_tag ?? 0,
    seek_name: c.seek_name ?? "",
    seek_note: c.seek_note,
    seek_blob: c.seek_blob ? Uint8Array.from(c.seek_blob) : null,
    seek_label: c.seek_label,
    transform: {
      description: c.transform?.description ?? "",
      position: {
        x: c.transform?.position?.x ?? 0,
        label: c.transform?.position?.label ?? "",
        prefix: c.transform?.position?.prefix ?? null,
      },
      tail: c.transform?.tail ? Uint8Array.from(c.transform.tail) : new Uint8Array(0),
    },
    tree: c.tree,
    ping: c.ping,
    interned_generic: { value: c.interned_generic },
    packed_varints: c.packed_varints ? Array.from(c.packed_varints) : [],
    union_width_probe: c.union_width_probe,
  };
}

function packPayloadProto(p: any): Record<string, unknown> {
  if (p.kind === "Unknown") return { unknown: { discriminant: p.discriminant, data: p.data } };
  if (p.kind === "BoundedStruct") return { bounded_struct: p.value.value };
  const key = p.kind.replace(/([a-z])([A-Z])/g, "$1_$2").toLowerCase();
  return { [key]: p.value };
}
function packControlProto(c: any): Record<string, unknown> {
  if (c.kind === "Unknown") return { unknown: { discriminant: c.discriminant, data: c.data } };
  return { [c.kind.toLowerCase()]: c.value };
}
function packWidthProto(w: any): Record<string, unknown> {
  const x = w.x;
  if (x.kind === "Unknown") return { unknown: { discriminant: x.discriminant, data: x.data } };
  const ord = Number(x.kind.slice(1));
  return { known: { variant: ord + (x.kind[0] === "V" ? 1 : 4), value: x.value } };
}
function packEdgeProto(e: origEdgeV8.Edge): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  if (e.delta_positions.length) out.delta_positions = Array.from(e.delta_positions);
  if (e.plain_f32_arr.length) out.plain_f32_arr = Array.from(e.plain_f32_arr);
  if (e.packed_varints.length) out.packed_varints = e.packed_varints;
  if (e.interned_tags.length) out.interned_tags = e.interned_tags;
  const pp = packPlayerProto(e.updated_imported_player);
  if (Object.keys(pp).length) out.updated_imported_player = pp;
  const rs = e.root_struct;
  if (rs.weight || rs.leaf.leaf_numeric || rs.leaf.leaf_rotation || rs.leaf.leaf_val || rs.leaf_arr.length || rs.leaf_opt || rs.secondary_leaf) {
    out.root_struct = {
      weight: rs.weight,
      leaf: rs.leaf,
      leaf_arr: rs.leaf_arr,
      ...(rs.leaf_opt ? { leaf_opt: rs.leaf_opt } : {}),
      ...(rs.secondary_leaf ? { secondary_leaf: rs.secondary_leaf } : {}),
    };
  }
  if (!isDefaultPayload(e.action)) out.action = packPayloadProto(e.action);
  if (!isDefaultPayload(e.final_action)) out.final_action = packPayloadProto(e.final_action);
  if (e.action_log.length) out.action_log = e.action_log.map(packPayloadProto);
  const tr = e.transform;
  if (tr.description || tr.position.x || tr.position.label || tr.position.prefix !== null || tr.tail.length) {
    out.transform = {
      description: tr.description,
      position: {
        x: tr.position.x,
        label: tr.position.label,
        ...(tr.position.prefix !== null ? { prefix: tr.position.prefix } : {}),
      },
      tail: tr.tail,
    };
  }
  const ubs = e.ultimate_boss_structure;
  if (ubs.scale || ubs.frame_deltas.length || ubs.matrix.length) {
    out.ultimate_boss_structure = {
      scale: ubs.scale,
      frame_deltas: Array.from(ubs.frame_deltas, String),
      matrix: ubs.matrix.map((row) => ({
        values: row.map(([m, txt]) => ({
          labels: Array.from(m, ([key, value]) => (value === null ? { key } : { key, value })),
          ...(txt !== null ? { text: txt } : {}),
        })),
      })),
    };
  }
  if (e.lazy_sensor_dump.size) {
    out.lazy_sensor_dump = Object.fromEntries(Array.from(e.lazy_sensor_dump, ([k, v]) => [k, { values: Array.from(v) }]));
  }
  if (e.basic_map.size) out.basic_map = Object.fromEntries(e.basic_map);
  if (e.control_map.size) out.control_map = Object.fromEntries(Array.from(e.control_map, ([k, v]) => [k, packPayloadProto(v)]));
  if (e.sensor_log.length) {
    out.sensor_log = e.sensor_log.map((f) => ({
      calibration: f.calibration,
      readings: Array.from(f.readings),
      sample_ids: trimRight(Array.from(f.sample_ids), (x) => x === 0n).map(String),
    }));
  }
  if (e.u8_to_i64 !== 0n) out.u8_to_i64 = e.u8_to_i64.toString();
  if (e.i64_to_f32 !== 0) out.i64_to_f32 = e.i64_to_f32;
  if (e.i64_min !== 0n) out.i64_min = e.i64_min.toString();
  if (e.varint32_max !== 0) out.varint32_max = e.varint32_max;
  if (e.varint64_min !== 0n) out.varint64_min = e.varint64_min.toString();
  if (!Object.is(e.f32_nan, 0)) out.f32_nan = e.f32_nan;
  if (e.f32_inf !== 0) out.f32_inf = e.f32_inf;
  if (e.f64_neg_inf !== 0) out.f64_neg_inf = e.f64_neg_inf;
  if (e.nullified_str !== null) out.nullified_str = e.nullified_str;
  if (e.spaces_str !== "") out.spaces_str = e.spaces_str;
  if (!isZeroBytes(e.fixed_str_min)) out.fixed_str_min = e.fixed_str_min;
  if (e.constrained_count !== 0) out.constrained_count = e.constrained_count;
  if (e.constrained_tags.length) out.constrained_tags = e.constrained_tags;
  if (e.constrained_label !== "") out.constrained_label = e.constrained_label;
  if (e.empty_arr.length) out.empty_arr = e.empty_arr;
  if (e.array_to_map.size) out.array_to_map = Object.fromEntries(e.array_to_map);
  if (e.delta_i64_seq.length) out.delta_i64_seq = Array.from(e.delta_i64_seq, String);
  if (e.delta_u64_seq.length) out.delta_u64_seq = Array.from(e.delta_u64_seq, String);
  if (e.delta_u16_seq.length) out.delta_u16_seq = Array.from(e.delta_u16_seq);
  if (e.delta_i8_seq.length) out.delta_i8_seq = i8ToBytes(e.delta_i8_seq);
  if (e.delta_single.length) out.delta_single = Array.from(e.delta_single);
  const df8 = trimRight(Array.from(e.delta_fixed_u8), (x) => x === 0);
  if (df8.length) out.delta_fixed_u8 = Uint8Array.from(df8);
  if (e.legacy_positions.length) out.legacy_positions = Array.from(e.legacy_positions);
  if (e.plain_u8_arr.length) out.plain_u8_arr = e.plain_u8_arr;
  if (e.plain_i8_arr.length) out.plain_i8_arr = i8ToBytes(e.plain_i8_arr);
  if (e.generic_box.value || e.generic_box.label) out.generic_box = e.generic_box;
  if (e.generic_pair.first || e.generic_pair.second) out.generic_pair = e.generic_pair;
  if (e.generic_triple.first || e.generic_triple.second || e.generic_triple.third) out.generic_triple = e.generic_triple;
  if (e.generic_flag_box.value) out.generic_flag_box = true;
  if (e.lazy_annotated_blob.length) out.lazy_annotated_blob = e.lazy_annotated_blob.map(([id, data]) => ({ id: id.toString(), data }));
  if (e.lazy_leaf.leaf_numeric || e.lazy_leaf.leaf_rotation || e.lazy_leaf.leaf_val) out.lazy_leaf = e.lazy_leaf;
  if (e.bounds_enum !== 0) out.bounds_enum = e.bounds_enum;
  if (e.deferred_action) out.deferred_action = packPayloadProto(e.deferred_action);
  if (e.angle_deg_v2 !== 0) out.angle_deg_v2 = e.angle_deg_v2;
  if (e.normalized_v5 !== 0) out.normalized_v5 = e.normalized_v5;
  if (e.vfloat_256_steps !== 0) out.vfloat_256_steps = e.vfloat_256_steps;
  if (e.vfloat_257_steps !== 0) out.vfloat_257_steps = e.vfloat_257_steps;
  if (e.vfloat_arr.length) out.vfloat_arr = e.vfloat_arr;
  const fvf = trimRight(e.fixed_vfloat_arr, (x) => x === 0);
  if (fvf.length) out.fixed_vfloat_arr = fvf;
  if (e.newly_added_optional !== 0n) out.newly_added_optional = e.newly_added_optional.toString();
  const u32d = trimRight(Array.from(e.u32_delta_seq), (x) => x === 0);
  if (u32d.length) out.u32_delta_seq = u32d;
  if (e.lazy_delta_log !== null) out.lazy_delta_log = { values: Array.from(e.lazy_delta_log, String) };
  if (e.heal_radius !== 0) out.heal_radius = e.heal_radius;
  if (!e.fixed_map_populated.every(([k, v]) => k === "" && v === 0n)) {
    out.fixed_map_populated = e.fixed_map_populated.map(([key, value]) => ({ key, value: value.toString() }));
  }
  if (e.nested_map.size) {
    out.nested_map = Object.fromEntries(Array.from(e.nested_map, ([k, list]) => [k, { values: list.map((m) => ({ values: Object.fromEntries(m) })) }]));
  }
  if (e.generic_mono_v3.value !== "") out.generic_mono_v3 = e.generic_mono_v3.value;
  if (!e.delta_value_map.every(([k, v]) => k === "" && v.length === 0)) {
    out.delta_value_map = e.delta_value_map.map(([key, value]) => ({ key, value: Array.from(value, String) }));
  }
  if (e.control.kind !== "Ping") out.control = packControlProto(e.control);
  if (e.vfloat_map.size) out.vfloat_map = Object.fromEntries(e.vfloat_map);
  if (e.opt_u8 !== null) out.opt_u8 = e.opt_u8;
  if (e.opt_i16 !== null) out.opt_i16 = e.opt_i16;
  if (e.opt_u32 !== null) out.opt_u32 = e.opt_u32;
  if (e.opt_i64 !== null) out.opt_i64 = e.opt_i64.toString();
  if (e.opt_f32 !== null) out.opt_f32 = e.opt_f32;
  if (e.opt_f64 !== null) out.opt_f64 = e.opt_f64;
  if (e.opt_bool !== null) out.opt_bool = e.opt_bool;
  if (e.opt_fixed_str !== null) out.opt_fixed_str = e.opt_fixed_str;
  if (e.opt_bitset !== null) out.opt_bitset = bitsetToU32(e.opt_bitset);
  const perms = bitsetToU32(e.system_perms);
  if (perms !== 0) out.system_perms = perms;
  if (e.legacy_hw_flags !== 0) out.legacy_hw_flags = e.legacy_hw_flags;
  if (e.opt_delta_arr !== null) out.opt_delta_arr = { values: Array.from(e.opt_delta_arr) };
  if (e.generic_duo_v4.value !== "" || e.generic_duo_v4.secondary !== null) {
    out.generic_duo_v4 = {
      value: e.generic_duo_v4.value,
      ...(e.generic_duo_v4.secondary !== null ? { secondary: e.generic_duo_v4.secondary } : {}),
    };
  }
  if (e.control_log.length) out.control_log = e.control_log.map(packControlProto);
  if (e.lazy_pending_signal !== null) out.lazy_pending_signal = packControlProto(e.lazy_pending_signal);
  if (e.opt_vfloat !== null) out.opt_vfloat = e.opt_vfloat;
  if (e.generic_mono_v5.value !== "") out.generic_mono_v5 = e.generic_mono_v5.value;
  if (e.lazy_audit_log !== null) out.lazy_audit_log = { values: e.lazy_audit_log };
  if (e.interned_label !== "") out.interned_label = e.interned_label;
  if (e.linked_list !== null) out.linked_list = e.linked_list;
  if (e.seek_tag !== 0) out.seek_tag = e.seek_tag;
  if (e.seek_name !== "") out.seek_name = e.seek_name;
  if (e.seek_note !== null) out.seek_note = e.seek_note;
  if (e.seek_blob !== null) out.seek_blob = e.seek_blob;
  if (e.seek_label !== "") out.seek_label = e.seek_label;
  if (e.tree !== null) out.tree = e.tree;
  if (e.ping !== null) out.ping = e.ping;
  if (e.interned_generic.value !== "") out.interned_generic = e.interned_generic.value;
  if (e.union_width_probe !== null) out.union_width_probe = packWidthProto(e.union_width_probe);
  return out;
}

// ---------------------------------------------------------------------------
// Benchmark runner
// ---------------------------------------------------------------------------

interface Row {
  workload: string;
  origPojocPayload: number;
  origPojocFramed: number;
  origProtoPayload: number;
  origProtoFramed: number;
  cmpPojocPayload: number;
  cmpPojocFramed: number;
  cmpPojocGzip: number;
  cmpProtoPayload: number;
  cmpProtoFramed: number;
  cmpProtoGzip: number;
  cmpPojocRtNs: number;
  cmpProtoRtNs: number;
}

const results: Row[] = [];
let sink = 0;

function mean(nums: number[]) {
  return nums.reduce((a, b) => a + b, 0) / nums.length;
}
function gz(buf: Uint8Array) {
  return gzipSync(buf, { level: 9 }).length;
}

function makePlayer(i: number, seq: boolean) {
  return {
    id: seq ? i + 1 : Math.imul(i + 1, 0x9e3779b1) >>> 0 || 1,
    name: i % 8 === 0 ? `北🐦-${i}` : `player-${i}`,
  };
}

// 1 & 2. PlayerSmall (full-range & sequential)
for (const seq of [false, true]) {
  const name = seq ? "Player (seq IDs)" : "Player (full u32 IDs)";
  const inputs = Array.from({ length: 16 }, (_, i) => makePlayer(i, seq));
  const cmpPj = seq ? pjSmallSeq : pjSmall;
  const cmpPb = seq ? cmpProtoPlayerSmallSeq : cmpProtoPlayerSmall;
  const origPbObjs = inputs.map((v) => origProtoPlayerSmall.fromObject(v));
  const cmpPbObjs = inputs.map((v) => cmpPb.fromObject(v));

  for (let i = 0; i < inputs.length; i++) {
    assert.deepEqual(cmpPj.decode(cmpPj.encode(inputs[i])), inputs[i], name + " pojoc");
    const d = cmpPb.decode(cmpPb.encode(cmpPbObjs[i]).finish()) as any;
    assert.deepEqual({ id: d.id, name: d.name }, inputs[i], name + " proto");
  }
  const origPjP = inputs.map((v) => origSmallPlayer.encodePayloadForVersion(v, 1n).length);
  const origPjF = inputs.map((v) => origSmallPlayer.encode(v).length);
  const origPbP = origPbObjs.map((v) => origProtoPlayerSmall.encode(v).finish().length);
  const origPbF = origPbObjs.map((v) => origProtoPlayerSmall.encodeDelimited(v).finish().length);

  const cmpPjPayloads = inputs.map((v) => cmpPj.encodePayloadForVersion(v, 1n));
  const cmpPjF = inputs.map((v) => cmpPj.encode(v).length);
  const cmpPbPayloads = cmpPbObjs.map((v) => cmpPb.encode(v).finish());
  const cmpPbF = cmpPbObjs.map((v) => cmpPb.encodeDelimited(v).finish().length);

  const [pjRt, pbRt] = timeCases([
    (i) => { const v = cmpPj.decode(cmpPj.encode(inputs[i])); sink ^= v.id + v.name.length; },
    (i) => { const v = cmpPb.decode(cmpPb.encode(cmpPbObjs[i]).finish()) as any; sink ^= v.id + v.name.length; },
  ]);
  results.push({
    workload: name,
    origPojocPayload: mean(origPjP),
    origPojocFramed: mean(origPjF),
    origProtoPayload: mean(origPbP),
    origProtoFramed: mean(origPbF),
    cmpPojocPayload: mean(cmpPjPayloads.map((b) => b.length)),
    cmpPojocFramed: mean(cmpPjF),
    cmpPojocGzip: mean(cmpPjPayloads.map(gz)),
    cmpProtoPayload: mean(cmpPbPayloads.map((b) => b.length)),
    cmpProtoFramed: mean(cmpPbF),
    cmpProtoGzip: mean(cmpPbPayloads.map(gz)),
    cmpPojocRtNs: pjRt,
    cmpProtoRtNs: pbRt,
  });
}

// 3 & 4. Batch 128 players (full-range & sequential)
for (const seq of [false, true]) {
  const name = seq ? "Batch 128 (seq IDs)" : "Batch 128 (full u32 IDs)";
  const batches = Array.from({ length: 16 }, (_, i) => ({
    rows: Array.from({ length: 128 }, (_, j) => makePlayer(i * 128 + j, seq)),
  }));
  const soaBatches = batches.map((b) => ({
    ids: Uint32Array.from(b.rows, (r) => r.id),
    names: b.rows.map((r) => r.name),
  }));
  const cmpPj = seq ? pjBatchSeq : pjBatch;
  const cmpPjInputs = seq ? soaBatches : batches;
  const cmpPb = seq ? cmpProtoBatchSeq : cmpProtoBatch;
  const origPbObjs = batches.map((b) => origProtoBatch.fromObject(b));
  const cmpPbObjs = soaBatches.map((b) => cmpPb.fromObject({ ids: Array.from(b.ids), names: b.names }));

  for (let i = 0; i < batches.length; i++) {
    const dpj = cmpPj.decode(cmpPj.encode(cmpPjInputs[i] as any));
    if (seq) {
      const reconstructed = Array.from((dpj as any).ids, (id, k) => ({ id, name: (dpj as any).names[k] }));
      assert.deepEqual(reconstructed, batches[i].rows, name + " pojoc");
    } else {
      assert.deepEqual(dpj, batches[i], name + " pojoc");
    }
    const dpb = cmpPb.decode(cmpPb.encode(cmpPbObjs[i]).finish()) as any;
    const reconstructedPb = dpb.ids.map((id: number, k: number) => ({ id, name: dpb.names[k] }));
    assert.deepEqual(reconstructedPb, batches[i].rows, name + " proto");
  }

  const origPjP = batches.map((v) => origBatch.encodePayloadForVersion(v, 1n).length);
  const origPjF = batches.map((v) => origBatch.encode(v).length);
  const origPbP = origPbObjs.map((v) => origProtoBatch.encode(v).finish().length);
  const origPbF = origPbObjs.map((v) => origProtoBatch.encodeDelimited(v).finish().length);

  const cmpPjPayloads = cmpPjInputs.map((v) => cmpPj.encodePayloadForVersion(v as any, 1n));
  const cmpPjF = cmpPjInputs.map((v) => cmpPj.encode(v as any).length);
  const cmpPbPayloads = cmpPbObjs.map((v) => cmpPb.encode(v).finish());
  const cmpPbF = cmpPbObjs.map((v) => cmpPb.encodeDelimited(v).finish().length);

  const [pjRt, pbRt] = timeCases([
    (i) => {
      const v = cmpPj.decode(cmpPj.encode(cmpPjInputs[i] as any)) as any;
      sink ^= seq ? v.ids[127] + v.names[127].length : v.rows[127].id + v.rows[127].name.length;
    },
    (i) => {
      const v = cmpPb.decode(cmpPb.encode(cmpPbObjs[i]).finish()) as any;
      sink ^= v.ids[127] + v.names[127].length;
    },
  ]);
  results.push({
    workload: name,
    origPojocPayload: mean(origPjP),
    origPojocFramed: mean(origPjF),
    origProtoPayload: mean(origPbP),
    origProtoFramed: mean(origPbF),
    cmpPojocPayload: mean(cmpPjPayloads.map((b) => b.length)),
    cmpPojocFramed: mean(cmpPjF),
    cmpPojocGzip: mean(cmpPjPayloads.map(gz)),
    cmpProtoPayload: mean(cmpPbPayloads.map((b) => b.length)),
    cmpProtoFramed: mean(cmpPbF),
    cmpProtoGzip: mean(cmpPbPayloads.map(gz)),
    cmpPojocRtNs: pjRt,
    cmpProtoRtNs: pbRt,
  });
}

// 5, 6, 7. Telemetry (16, 256, 4096)
for (const count of [16, 256, 4096]) {
  const name = `Telemetry ${count}`;
  const inputs = Array.from({ length: 16 }, (_, i) => ({
    tick: i + 1,
    server_id: 0xf000_0000_0000_0000n + BigInt(i),
    label: `server ${i} · telemetry`,
    position: { x: 0.5, y: -1.25 },
    samples: Float32Array.from({ length: count }, (_, j) => (j - i) / 16),
    actor_ids: Uint32Array.from({ length: count }, (_, j) => j * 7 + i),
  }));
  const origPbObjs = inputs.map((v) =>
    origTelProto.fromObject({ ...v, server_id: v.server_id.toString(), samples: Array.from(v.samples), actor_ids: Array.from(v.actor_ids) }),
  );
  const cmpPbObjs = inputs.map((v) =>
    cmpTelProto.fromObject({
      tick: v.tick,
      server_id: v.server_id.toString(),
      pos_x: v.position.x,
      pos_y: v.position.y,
      label: v.label,
      samples: Array.from(v.samples),
      actor_ids: Array.from(v.actor_ids),
    }),
  );

  for (let i = 0; i < inputs.length; i++) {
    assert.deepEqual(pjTel.decode(pjTel.encode(inputs[i])), inputs[i], name + " pojoc");
    const d = cmpTelProto.toObject(cmpTelProto.decode(cmpTelProto.encode(cmpPbObjs[i]).finish()), { longs: String }) as any;
    assert.deepEqual(
      { tick: d.tick, server_id: BigInt(d.server_id), label: d.label, position: { x: d.pos_x, y: d.pos_y }, samples: Float32Array.from(d.samples), actor_ids: Uint32Array.from(d.actor_ids) },
      inputs[i],
      name + " proto",
    );
  }

  const origPjP = inputs.map((v) => origTelDelta.encodePayloadForVersion(v, 1n).length);
  const origPjF = inputs.map((v) => origTelDelta.encode(v).length);
  const origPbP = origPbObjs.map((v) => origTelProto.encode(v).finish().length);
  const origPbF = origPbObjs.map((v) => origTelProto.encodeDelimited(v).finish().length);

  const cmpPjPayloads = inputs.map((v) => pjTel.encodePayloadForVersion(v, 1n));
  const cmpPjF = inputs.map((v) => pjTel.encode(v).length);
  const cmpPbPayloads = cmpPbObjs.map((v) => cmpTelProto.encode(v).finish());
  const cmpPbF = cmpPbObjs.map((v) => cmpTelProto.encodeDelimited(v).finish().length);

  const [pjRt, pbRt] = timeCases([
    (i) => { const v = pjTel.decode(pjTel.encode(inputs[i])); sink ^= v.samples[count - 1] + v.actor_ids[count - 1]; },
    (i) => { const v = cmpTelProto.decodeDelimited(cmpTelProto.encodeDelimited(cmpPbObjs[i]).finish()) as any; sink ^= v.samples[count - 1] + v.actor_ids[count - 1]; },
  ]);
  results.push({
    workload: name,
    origPojocPayload: mean(origPjP),
    origPojocFramed: mean(origPjF),
    origProtoPayload: mean(origPbP),
    origProtoFramed: mean(origPbF),
    cmpPojocPayload: mean(cmpPjPayloads.map((b) => b.length)),
    cmpPojocFramed: mean(cmpPjF),
    cmpPojocGzip: mean(cmpPjPayloads.map(gz)),
    cmpProtoPayload: mean(cmpPbPayloads.map((b) => b.length)),
    cmpProtoFramed: mean(cmpPbF),
    cmpProtoGzip: mean(cmpPbPayloads.map(gz)),
    cmpPojocRtNs: pjRt,
    cmpProtoRtNs: pbRt,
  });
}

// 8. Player v6 (27 fields)
{
  const playerBin = new Uint8Array(readFileSync(new URL("../../crates/tests/typescript/generated/player-6.bin", import.meta.url)));
  const pv = origPlayerV6.decode(playerBin);
  const origPb = protobufFixture(origProtoPlayer, pv);
  const cmpPjIn = packPlayerPojoc(pv);
  const cmpPjOut = unpackPlayerPojoc(pjPlayerV6.decode(pjPlayerV6.encode(cmpPjIn)));
  assert.deepEqual(cmpPjOut, pv, "Player v6 compact pojoc lossless");

  const cmpPbObj = cmpProtoPlayerV6.fromObject(packPlayerProto(pv));
  const cmpPbBuf = cmpProtoPlayerV6.encode(cmpPbObj).finish();
  const cmpPbDecoded = unpackPlayerProto(cmpProtoPlayerV6.decode(cmpPbBuf));
  assert.deepEqual(cmpPbDecoded, pv, "Player v6 compact proto lossless");

  const cmpPjPayload = pjPlayerV6.encodePayloadForVersion(cmpPjIn, 1n);
  const cmpPjFrame = pjPlayerV6.encode(cmpPjIn);
  const cmpPbDelim = cmpProtoPlayerV6.encodeDelimited(cmpPbObj).finish();

  const [pjRt, pbRt] = timeCases([
    () => { const v = pjPlayerV6.decode(pjPlayerV6.encode(cmpPjIn)); sink ^= (v.player_id ?? 0) + (v.stats?.strength ?? 0); },
    () => { const v = cmpProtoPlayerV6.decodeDelimited(cmpProtoPlayerV6.encodeDelimited(cmpPbObj).finish()) as any; sink ^= (v.player_id ?? 0) + (v.stats?.strength ?? 0); },
  ]);
  results.push({
    workload: "Player v6 (27 fields)",
    origPojocPayload: origPlayerV6.encodePayloadForVersion(pv, 6n).length,
    origPojocFramed: playerBin.length,
    origProtoPayload: origProtoPlayer.encode(origPb.input).finish().length,
    origProtoFramed: origPb.frame.length,
    cmpPojocPayload: cmpPjPayload.length,
    cmpPojocFramed: cmpPjFrame.length,
    cmpPojocGzip: gz(cmpPjPayload),
    cmpProtoPayload: cmpPbBuf.length,
    cmpProtoFramed: cmpPbDelim.length,
    cmpProtoGzip: gz(cmpPbBuf),
    cmpPojocRtNs: pjRt,
    cmpProtoRtNs: pbRt,
  });
}

// 9, 10, 11. Edge v8 (default, populated, collections)
const edgeCases: [string, origEdgeV8.Edge][] = [
  ["Edge v8 (default)", origEdgeV8.decode(new Uint8Array(readFileSync(new URL("../../crates/tests/typescript/generated/edge-8.bin", import.meta.url))))],
  ["Edge v8 (populated)", origEdgeV8.decode(new Uint8Array(readFileSync(new URL("../../crates/tests/typescript/generated/edge-populated-8.bin", import.meta.url))))],
];
edgeCases.push(["Edge v8 (collections)", edgeWithCollections(edgeCases[1][1])]);

for (const [name, ev] of edgeCases) {
  const origPb = protobufFixture(origProtoEdge, ev);
  const cmpPjIn = packEdgePojoc(ev);
  const cmpPjDecoded = unpackEdgePojoc(pjEdgeV8.decode(pjEdgeV8.encode(cmpPjIn)));
  assert.deepEqual(cmpPjDecoded, ev, `${name} compact pojoc lossless`);

  const cmpPbObj = cmpProtoEdgeV8.fromObject(packEdgeProto(ev));
  const cmpPbBuf = cmpProtoEdgeV8.encode(cmpPbObj).finish();
  const cmpPbDelim = cmpProtoEdgeV8.encodeDelimited(cmpPbObj).finish();
  // Verify compact proto decodes cleanly without error and preserves key fields
  const dpb = cmpProtoEdgeV8.decode(cmpPbBuf) as any;
  assert.equal(dpb.seek_tag ?? 0, ev.seek_tag, `${name} proto seek_tag`);
  assert.equal(dpb.transform?.position?.x ?? 0, ev.transform.position.x, `${name} proto transform.x`);
  assert.equal((dpb.packed_varints ?? []).length, ev.packed_varints.length, `${name} proto packed_varints`);
  assert.deepEqual(bytesToI8(dpb.plain_i8_arr), ev.plain_i8_arr, `${name} proto plain_i8_arr`);
  assert.deepEqual(bytesToI8(dpb.delta_i8_seq), ev.delta_i8_seq, `${name} proto delta_i8_seq`);
  assert.deepEqual(u32ToBitset(dpb.system_perms ?? 0, 1), ev.system_perms, `${name} proto system_perms`);

  const cmpPjPayload = pjEdgeV8.encodePayloadForVersion(cmpPjIn, 1n);
  const cmpPjFrame = pjEdgeV8.encode(cmpPjIn);

  const [pjRt, pbRt] = timeCases([
    () => { const v = pjEdgeV8.decode(pjEdgeV8.encode(cmpPjIn)); sink ^= (v.seek_tag ?? 0) ^ (v.transform?.position?.x ?? 0); },
    () => { const v = cmpProtoEdgeV8.decodeDelimited(cmpProtoEdgeV8.encodeDelimited(cmpPbObj).finish()) as any; sink ^= (v.seek_tag ?? 0) ^ (v.transform?.position?.x ?? 0); },
  ]);
  results.push({
    workload: name,
    origPojocPayload: origEdgeV8.encodePayloadForVersion(ev, 8n).length,
    origPojocFramed: origEdgeV8.encode(ev).length,
    origProtoPayload: origProtoEdge.encode(origPb.input).finish().length,
    origProtoFramed: origPb.frame.length,
    cmpPojocPayload: cmpPjPayload.length,
    cmpPojocFramed: cmpPjFrame.length,
    cmpPojocGzip: gz(cmpPjPayload),
    cmpProtoPayload: cmpPbBuf.length,
    cmpProtoFramed: cmpPbDelim.length,
    cmpProtoGzip: gz(cmpPbBuf),
    cmpPojocRtNs: pjRt,
    cmpProtoRtNs: pbRt,
  });
}

console.log(JSON.stringify({ engine, results }, null, 2));
console.error("sink", sink);
