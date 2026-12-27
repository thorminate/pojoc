use super::super::literals::{emit_bracket_list, string_literal};
use super::super::plan::{UnionVariantPlan, WireType, js_float, js_option_f64, js_option_usize};
use super::records::fixed_scalar;
use super::{Op, Program, call, emit_call, put};
use crate::core::types::primitive_info;
use crate::schema::ir::layout::Tail;
use std::collections::BTreeSet;
use std::fmt::Write;

pub(super) fn typed_array(ty: &WireType) -> Option<&'static str> {
    primitive_info(ty.as_primitive()?)?.typescript_array
}

pub(super) fn int_meta(name: &str) -> Option<(u8, bool)> {
    Some(match name {
        "u8" => (8, false),
        "i8" => (8, true),
        "u16" => (16, false),
        "i16" => (16, true),
        "u32" | "varint32" => (32, false),
        "i32" => (32, true),
        "u64" | "varint64" => (64, false),
        "i64" => (64, true),
        _ => return None,
    })
}

fn scalar_reader(ty: &WireType) -> Option<&'static str> {
    match ty.as_primitive()? {
        "intern" => Some("readIntern"),
        kind => Some(primitive_info(kind)?.typescript_read_fn),
    }
}

fn scalar_writer(kind: &str) -> Option<&'static str> {
    if kind == "intern" { Some("writeIntern") } else { primitive_info(kind).map(|i| i.typescript_writer) }
}

impl Program<'_> {
    pub(super) fn reader(&mut self, scope: usize, ty: &WireType, historical: bool) -> String {
        if let Some(read) = scalar_reader(ty) {
            return self.use_symbol(read).into();
        }
        if let WireType::Record { wire, current } = ty {
            return self.read_record(scope, wire, current, false);
        }
        self.define(Op::Read, scope, format!("value:{historical}:{ty:?}"), "__read", "(r: Cursor, table: ReadTable): unknown", |p, out| match ty {
            WireType::Bytes(w) => { p.use_symbol("readBytes"); put!(out, "  return readBytes(r, {w});"); }
            WireType::Bits { wire_width, current_width } => {
                p.use_symbol("readBytes");
                if wire_width == current_width { put!(out, "  return readBytes(r, {wire_width});"); }
                else { p.use_symbol("resized"); put!(out, "  return resized(readBytes(r, {wire_width}), {current_width});"); }
            }
            WireType::Enum { width, valid, .. } => {
                p.use_symbol("readUint");
                let v = p.enum_check(scope, valid);
                put!(out, "  const value = readUint(r, {width});\n  if (!{v}(value)) invalid(\"Invalid Pojoc enum discriminant\");\n  return value;");
            }
            WireType::Union { width, wire_variants, .. } => p.read_union(out, scope, *width, wire_variants),
            WireType::Import { alias, version } => {
                let (s, v) = p.imported(scope, alias, *version);
                put!(out, "  return {}(r);", p.read_root(s, v, false));
            }
            WireType::Optional(inner) => {
                p.use_symbol("readByte");
                let read = p.reader(scope, inner, historical);
                put!(out, "  return readByte(r) ? {read}({}) : null;", p.read_args(inner).join(", "));
            }
            WireType::Constraint { inner, .. } | WireType::Boxed(inner) => {
                let read = p.reader(scope, inner, historical);
                emit_call(out, 2, &format!("return {read}"), p.read_args(inner));
            }
            WireType::VFloat { min, step, width } => {
                p.use_symbol("readUint");
                put!(out, "  return Math.fround({} + readUint(r, {width}) * {});", js_float(*min), js_float(*step));
            }
            WireType::Tuple(items) => {
                if items.is_empty() { out.push_str("  return [];\n"); }
                else if items.len() >= 2 && items.iter().all(|i| fixed_scalar(i).is_some()) {
                    let w: usize = items.iter().map(|i| fixed_scalar(i).unwrap().1).sum();
                    p.use_symbol("takeBytes");
                    put!(out, "  const p0 = takeBytes(r, {w});");
                    p.emit_fixed_read_block(out, items, 0, "view");
                    let vars: Vec<_> = (0..items.len()).map(|i| format!("v{i}")).collect();
                    put!(out, "  return [{}];", vars.join(", "));
                } else {
                    let vals: Vec<_> = items.iter().map(|it| format!("{}({})", p.reader(scope, it, false), p.read_args(it).join(", "))).collect();
                    emit_bracket_list(out, 2, "return ", &vals, ";");
                }
            }
            WireType::Delta { item, count } => {
                let count = p.array_count(*count);
                let (bits, signed) = int_meta(item.as_primitive().unwrap()).unwrap();
                let func = p.use_symbol(if bits == 64 { "decodeDelta64" } else { "decodeDelta32" });
                call!(out, 2, format!("return {func}"); "r", count, typed_array(item).unwrap(), signed);
            }
            WireType::Array { item, count } => { let c = p.array_count(*count); p.read_array(out, scope, item, &c); }
            WireType::Map { key, value, count } => {
                p.use_symbol("limitCollection");
                let kcall = format!("{}({})", p.reader(scope, key, false), p.read_args(key).join(", "));
                let vcall = format!("{}({})", p.reader(scope, value, false), p.read_args(value).join(", "));
                if let Some(size) = count {
                    put!(out, "  limitCollection({size});\n  const pairs = new Array<[unknown, unknown]>({size});\n  for (let i = 0; i < {size}; i++) {{");
                    emit_bracket_list(out, 4, "pairs[i] = ", &[kcall, vcall], ";");
                    out.push_str("  }\n  return pairs;\n");
                } else {
                    let rl = p.use_symbol("readLength");
                    put!(out, "  const count = {rl}(r);\n  limitCollection(count);\n  const result = new Map<unknown, unknown>();\n  for (let i = 0; i < count; i++) {{");
                    call!(out, 4, "result.set"; kcall, vcall);
                    out.push_str("  }\n  return result;\n");
                }
            }
            WireType::Primitive(_) | WireType::Record { .. } => unreachable!(),
        })
    }

    pub(super) fn read_args(&self, ty: &WireType) -> &'static [&'static str] {
        match ty.as_primitive() {
            Some("intern") | None => &["r", "table"],
            Some(_) => &["r"],
        }
    }

    pub(super) fn array_count(&mut self, size: Option<usize>) -> String {
        size.map_or_else(|| format!("{}(r)", self.use_symbol("readLength")), |n| n.to_string())
    }

    // A nonempty layout lets the reader bound preallocation by remaining input.
    // Stop at named children to avoid recursing through boxed record cycles.
    fn has_min_wire_byte(&self, scope: usize, ty: &WireType) -> bool {
        use WireType::*;
        fn nonempty(ty: &WireType) -> bool {
            match ty {
                Bytes(n) | Bits { wire_width: n, .. } => *n > 0,
                Boxed(i) | Constraint { inner: i, .. } => nonempty(i),
                Array { item, count: Some(n) } | Delta { item, count: Some(n) } => *n > 0 && nonempty(item),
                Map { key, value, count: Some(n) } => *n > 0 && (nonempty(key) || nonempty(value)),
                Tuple(xs) => xs.iter().any(nonempty),
                Record { .. } | Import { .. } => false,
                _ => true,
            }
        }
        match ty {
            Record { wire, .. } => self.layouts[self.record_id(scope, wire)].fields.iter().any(|f| nonempty(&f.ty)),
            _ => nonempty(ty),
        }
    }

    fn read_array(&mut self, out: &mut String, scope: usize, item: &WireType, count: &str) {
        if let Some(ctor) = typed_array(item) {
            self.use_symbol("readPacked");
            return call!(out, 2, "return readPacked"; "r", ctor, count);
        }
        if item.is_primitive("varint32") {
            self.use_symbol("readVarint32Array");
            return call!(out, 2, "return readVarint32Array"; "r", count);
        }
        if count != "count" {
            put!(out, "  const count = {count};");
        }
        self.use_symbol("limitCollection");
        if let WireType::Record { wire, current } = item
            && wire == current
            && let Some(w) = self.fixed_layout(self.record_id(scope, wire))
        {
            let read = self.read_fixed_layout(self.record_id(scope, wire));
            self.use_symbol("takeBytes");
            return put!(
                out,
                "  limitCollection(count);\n  let pos = takeBytes(r, count * {w});\n  const rows = new Array(count);\n  for (let i = 0; i < count; i++, pos += {w}) rows[i] = {read}(r, pos);\n  return rows;"
            );
        }
        let (read, args) = (self.reader(scope, item, false), self.read_args(item).join(", "));
        out.push_str("  limitCollection(count);\n");
        if self.has_min_wire_byte(scope, item) {
            self.use_symbol("invalid");
            put!(
                out,
                "  if (count > r.end - r.pos) invalid(\"Unexpected end of Pojoc payload\");\n  const rows = new Array(count);\n  for (let i = 0; i < count; i++) rows[i] = {read}({args});\n  return rows;"
            );
        } else {
            put!(out, "  const rows: unknown[] = [];\n  for (let i = 0; i < count; i++) rows.push({read}({args}));\n  return rows;");
        }
    }

    fn enum_check(&mut self, scope: usize, items: &[u32]) -> String {
        self.define(Op::Read, scope, format!("enum:{items:?}"), "__enum", "(value: number): boolean", |p, out| {
            p.use_symbol("invalid");
            let mut vals: BTreeSet<_> = items.iter().copied().collect();
            vals.insert(0);
            let last = *vals.last().unwrap();
            if last as usize == vals.len() - 1 {
                put!(out, "  return Number.isInteger(value) && value >= 0 && value <= {last};");
            } else {
                out.push_str("  switch (value) {\n");
                for v in vals {
                    put!(out, "    case {v}:");
                }
                out.push_str("      return true;\n    default:\n      return false;\n  }\n");
            }
        })
    }

    fn read_union(&mut self, out: &mut String, scope: usize, width: u8, variants: &[UnionVariantPlan]) {
        self.imports.extend(["invalid", "readBytes", "readUint"]);
        let rl = self.use_symbol("readLength");
        put!(
            out,
            "  const discriminant = readUint(r, {width});\n  const size = {rl}(r);\n  if (size > r.end - r.pos) invalid(\"Unexpected end of Pojoc payload\");\n  const outerEnd = r.end;\n  r.end = r.pos + size;\n  let kind: string;\n  let value: unknown;\n  try {{\n    switch (discriminant) {{"
        );
        for v in variants {
            let kind = string_literal(&v.name);
            let (reader, args) = self.variant_reader(scope, &v.payload, &kind);
            put!(
                out,
                "      case {}:\n        kind = {kind};\n        value = {reader}({});\n        break;",
                v.discriminant,
                args.join(", ")
            );
        }
        out.push_str("      default:\n        return { kind: \"Unknown\", discriminant, data: readBytes(r, size) };\n    }\n    if (r.pos !== r.end) invalid(\"Invalid Pojoc union payload length\");\n    return { kind, value };\n  } finally {\n    r.end = outerEnd;\n  }\n");
    }

    fn variant_reader(&mut self, scope: usize, ty: &WireType, kind: &str) -> (String, &'static [&'static str]) {
        let inner = ty.unwrap_constraints();
        if let WireType::Record { wire, current } = inner {
            return (self.read_record(scope, wire, current, true), &["r", "table"]);
        }
        if inner.is_primitive("string") {
            return (self.tail_reader(scope, ty, Tail::String, kind), &["r"]);
        }
        if !self.has_validation(ty) {
            return (self.reader(scope, ty, false), self.read_args(ty));
        }
        let f =
            self.define(Op::Read, scope, format!("variant:{kind}:{ty:?}"), "__read", "(r: Cursor, table: ReadTable): unknown", |p, out| {
                let read = p.reader(scope, ty, false);
                emit_call(out, 2, &format!("const value = {read}"), p.read_args(ty));
                p.validate(out, 2, ty, "value", kind);
                out.push_str("  return value;\n");
            });
        (f, &["r", "table"])
    }

    pub(super) fn has_validation(&self, mut ty: &WireType) -> bool {
        while let WireType::Optional(i) = ty {
            ty = i;
        }
        matches!(ty, WireType::Constraint { .. })
    }

    pub(super) fn validate(&mut self, out: &mut String, mut ind: usize, mut ty: &WireType, value: &str, field: &str) {
        if !self.has_validation(ty) {
            return;
        }
        if ty.is_optional() {
            put!(out, "{:ind$}if ({value} != null)", "");
            ind += 2;
            while let WireType::Optional(i) = ty {
                ty = i;
            }
        }
        let WireType::Constraint { min, max, .. } = ty else { unreachable!() };
        self.use_symbol("validateRange");
        call!(out, ind, "validateRange"; value, js_option_f64(*min), js_option_f64(*max), field);
    }

    pub(super) fn write_value(&mut self, out: &mut String, ind: usize, scope: usize, ty: &WireType, value: &str, historical: bool) {
        if let Some(prim) = ty.as_primitive() {
            let w = self.use_symbol(scalar_writer(prim).unwrap());
            if prim == "intern" {
                call!(out, ind, w; "w", value, "table");
            } else {
                call!(out, ind, w; "w", value);
            }
        } else if let WireType::Record { wire, current } = ty {
            self.use_symbol("object");
            let w = self.write_record(scope, wire, current, false);
            call!(out, ind, w; "w", format!("object({value})"), "table");
        } else {
            let w = self.write_op(scope, ty, historical);
            call!(out, ind, w; "w", value, "table");
        }
    }

    fn write_op(&mut self, scope: usize, ty: &WireType, historical: bool) -> String {
        self.imports.extend(["type WriteCursor", "type WriteTable"]);
        self.define(Op::Write, scope, format!("value:{historical}:{ty:?}"), "__write", "(w: WriteCursor, value: unknown, table: WriteTable): void", |p, out| match ty {
            WireType::Primitive(_) | WireType::Record { .. } => p.write_value(out, 2, scope, ty, "value", historical),
            WireType::Bytes(w) => { p.use_symbol("writeFixedBytes"); call!(out, 2, "writeFixedBytes"; "w", "value", w); }
            WireType::Bits { wire_width, current_width } => { p.use_symbol("writeFixedBytes"); call!(out, 2, "writeFixedBytes"; "w", "value", wire_width, current_width); }
            WireType::Enum { width, valid, max } => {
                p.use_symbol("writeUint");
                let v = p.enum_check(scope, valid);
                put!(out, "  if (typeof value !== \"number\" || !{v}(value))\n    invalid(\"Invalid enum value\");\n  writeUint(w, {width}, value <= {max} ? value : 0);");
            }
            WireType::Union { width, current_variants, .. } => p.write_union(out, scope, *width, current_variants),
            WireType::Import { alias, version } => { let (s, v) = p.imported(scope, alias, *version); put!(out, "  {}(w, value);", p.write_root(s, v, true)); }
            WireType::Optional(inner) => {
                p.use_symbol("writeByte");
                out.push_str("  writeByte(w, value == null ? 0 : 1);\n  if (value != null) {\n");
                p.write_value(out, 4, scope, inner, "value", historical);
                out.push_str("  }\n");
            }
            WireType::Constraint { inner, .. } | WireType::Boxed(inner) => p.write_value(out, 2, scope, inner, "value", historical),
            WireType::VFloat { min, step, width } => { p.use_symbol("writeVFloat"); call!(out, 2, "writeVFloat"; "w", "value", width, js_float(*min), js_float(*step)); }
            WireType::Tuple(items) => {
                p.imports.extend(["invalid", "sequence"]);
                put!(out, "  const items = sequence(value);\n  if (items.length !== {}) invalid(\"Invalid Pojoc tuple length\");", items.len());
                if !p.write_fixed_span(out, items.iter().enumerate().map(|(i, it)| (it, format!("items[{i}]")))) {
                    for (i, it) in items.iter().enumerate() { p.write_value(out, 2, scope, it, &format!("items[{i}]"), false); }
                }
            }
            WireType::Array { .. } | WireType::Delta { .. } => p.write_array(out, scope, ty, false),
            WireType::Map { key, value, count } => {
                let (k, v) = if let Some(size) = count {
                    p.use_symbol("invalid");
                    put!(out, "  if (!Array.isArray(value) || value.length !== {size})\n    invalid(\"Invalid fixed map length\");\n  for (let i = 0; i < {size}; i++) {{\n    const entry = value[i] as [unknown, unknown];");
                    ("entry[0]", "entry[1]")
                } else {
                    p.use_symbol("writeLength");
                    out.push_str("  if (!(value instanceof Map)) throw new TypeError(\"Expected a Pojoc Map\");\n  writeLength(w, value.size);\n  for (const [k, v] of value) {\n");
                    ("k", "v")
                };
                p.write_value(out, 4, scope, key, k, false);
                p.write_value(out, 4, scope, value, v, false);
                out.push_str("  }\n");
            }
        })
    }

    fn write_union(&mut self, out: &mut String, scope: usize, width: u8, variants: &[UnionVariantPlan]) {
        self.imports.extend(["invalid", "object", "writeUnknownVariant"]);
        let max_disc = 1u64 << (width * 8);
        out.push_str("  const item = object(value);\n  switch (item.kind) {\n    case \"Unknown\":\n");
        call!(out, 6, "return writeUnknownVariant"; "w", "item.data", width, "item.discriminant");
        for var in variants {
            let kind = string_literal(&var.name);
            put!(out, "    case {kind}: {{");
            self.validate(out, 6, &var.payload, "item.value", &kind);
            if var.discriminant >= max_disc {
                out.push_str("      return invalid(\"Pojoc union discriminant overflow\");\n    }\n");
                continue;
            }
            self.imports.extend(["finishVariant", "takeWrite", "writeUint"]);
            let w = self.variant_writer(scope, &var.payload);
            let args = if var.payload.unwrap_constraints().is_primitive("string") { "w, item.value" } else { "w, item.value, table" };
            put!(
                out,
                "      writeUint(w, {width}, {});\n      const lengthPos = takeWrite(w, 1);\n      const start = w.pos;\n      {w}({args});\n      finishVariant(w, lengthPos, start);\n      return;\n    }}",
                var.discriminant
            );
        }
        out.push_str("    default:\n      return invalid(\"Invalid Pojoc union kind\");\n  }\n");
    }

    fn variant_writer(&mut self, scope: usize, ty: &WireType) -> String {
        let ty = ty.unwrap_constraints();
        if ty.is_primitive("string") {
            return self.use_symbol("writeTailString").into();
        }
        let WireType::Record { wire, current } = ty else {
            return self.write_op(scope, ty, false);
        };
        let layout = self.record_id(scope, wire);
        self.define(
            Op::Write,
            scope,
            format!("variant:{layout}"),
            "__write",
            "(w: WriteCursor, value: unknown, table: WriteTable): void",
            |p, out| {
                let w = p.write_record(scope, wire, current, true);
                p.use_symbol("object");
                put!(out, "  {w}(w, object(value), table);");
            },
        )
    }

    fn read_record(&mut self, scope: usize, wk: &str, ck: &str, bounded: bool) -> String {
        let (wire, cur) = (self.wire_record_id(scope, wk, bounded), self.record_id(scope, ck));
        if wk == ck {
            return self.read_layout(wire, false, bounded);
        }
        self.define(Op::Read, scope, format!("record:{wire}:{bounded}"), "__read", "(r: Cursor, table: ReadTable): Obj", |p, out| {
            let (read, conv) = (p.read_layout(wire, true, bounded), p.project_layout(wire, cur, false));
            put!(out, "  return {conv}({read}(r, table));");
        })
    }

    fn write_record(&mut self, scope: usize, wk: &str, ck: &str, bounded: bool) -> String {
        let (wire, cur) = (self.wire_record_id(scope, wk, bounded), self.record_id(scope, ck));
        if wk == ck {
            return self.write_layout(wire, false, bounded);
        }
        self.define(
            Op::Write,
            scope,
            format!("record:{wire}:{bounded}"),
            "__write",
            "(w: WriteCursor, value: Obj, table: WriteTable): void",
            |p, out| {
                let (write, conv) = (p.write_layout(wire, true, bounded), p.project_layout(cur, wire, true));
                put!(out, "  {write}(w, {conv}(value), table);");
            },
        )
    }

    pub(super) fn tail_reader(&mut self, scope: usize, ty: &WireType, tail: Tail, label: &str) -> String {
        let constraint = match ty {
            WireType::Constraint { min, max, .. } => Some((*min, *max)),
            _ => None,
        };
        if tail == Tail::String && constraint.is_none() {
            return self.use_symbol("readTailString").into();
        }
        let key = if constraint.is_some() { label } else { "" };
        self.define(Op::Read, scope, format!("tail:{ty:?}:{tail:?}:{key}"), "__read", "(r: Cursor): unknown", |p, out| {
            let cnt = match tail {
                Tail::String => "r.end - r.pos".into(),
                Tail::Strings(lim) => format!("{}(r, {})", p.use_symbol("tailStringsCount"), js_option_usize(lim)),
                Tail::FixedItems(w) => format!("{}(r, {w})", p.use_symbol("tailArrayCount")),
            };
            let cnt = if let Some((min, max)) = constraint {
                p.use_symbol("validateRange");
                put!(out, "  const count = {cnt};");
                call!(out, 2, "validateRange"; "count", js_option_f64(min), js_option_f64(max), label);
                "count"
            } else { &cnt };
            match tail {
                Tail::String => put!(out, "  return {}(r);", p.use_symbol("readTailString")),
                Tail::Strings(_) => { let r = p.use_symbol("readTailStrings"); call!(out, 2, format!("return {r}"); "r", cnt); }
                Tail::FixedItems(_) => {
                    let WireType::Array { item, .. } = ty.unwrap_constraints() else { unreachable!() };
                    if typed_array(item).is_none() && !matches!(item.as_ref(), WireType::Record { wire, current } if wire == current && p.fixed_layout(p.record_id(scope, wire)).is_some()) {
                        p.use_symbol("emptyTable");
                        out.push_str("  const table = emptyTable;\n");
                    }
                    p.read_array(out, scope, item, cnt);
                }
            }
        })
    }

    pub(super) fn skip_tail(&mut self, tail: Tail) -> String {
        match tail {
            Tail::String => "r.pos = r.end;".into(),
            Tail::Strings(lim) => format!("{}(r, {});", self.use_symbol("skipTailStrings"), js_option_usize(lim)),
            Tail::FixedItems(w) => format!("{}(r, {}(r, {w}) * {w});", self.use_symbol("takeBytes"), self.use_symbol("tailArrayCount")),
        }
    }

    pub(super) fn write_tail(&mut self, out: &mut String, ind: usize, scope: usize, ty: &WireType, tail: Tail, value: &str) {
        match tail {
            Tail::String => call!(out, ind, self.use_symbol("writeTailString"); "w", value),
            Tail::Strings(lim) => {
                call!(out, ind, self.use_symbol("writeTailStrings"); "w", value, js_option_usize(lim))
            }
            Tail::FixedItems(_) => {
                let ty = ty.unwrap_constraints();
                let f = self.define(
                    Op::Write,
                    scope,
                    format!("tail:{ty:?}"),
                    "__write",
                    "(w: WriteCursor, value: unknown, table: WriteTable): void",
                    |p, out| p.write_array(out, scope, ty, true),
                );
                call!(out, ind, f; "w", value, "table");
            }
        }
    }

    fn write_array(&mut self, out: &mut String, scope: usize, ty: &WireType, omit_count: bool) {
        let (is_delta, item, count) = match ty {
            WireType::Array { item, count } => (false, item.as_ref(), *count),
            WireType::Delta { item, count } => (true, item.as_ref(), *count),
            _ => unreachable!(),
        };
        if omit_count {
            self.use_symbol("sequence");
            out.push_str("  const items = sequence(value);\n");
        } else {
            self.use_symbol("arrayItems");
            put!(out, "  const items = arrayItems(w, value, {});", js_option_usize(count));
        }
        if is_delta {
            let (bits, signed) = int_meta(item.as_primitive().unwrap()).unwrap();
            if bits == 64 {
                self.use_symbol("encodeDelta64");
                call!(out, 2, "encodeDelta64"; "w", "items", signed);
            } else {
                self.use_symbol("encodeDelta32");
                call!(out, 2, "encodeDelta32"; "w", "items", typed_array(item).unwrap(), bits, signed);
            }
        } else if item.is_primitive("varint32") {
            self.use_symbol("writeVarint32Array");
            out.push_str("  writeVarint32Array(w, items);\n");
        } else {
            if let Some(ctor) = typed_array(item) {
                self.use_symbol("writePacked");
                put!(out, "  if (writePacked(w, value, {ctor})) return;");
            }
            out.push_str("  for (let i = 0; i < items.length; i++) {\n");
            self.write_value(out, 4, scope, item, "items[i]", false);
            out.push_str("  }\n");
        }
    }

    pub(super) fn skip_statement(&mut self, scope: usize, ty: &WireType, historical: bool) -> String {
        let fixed_w = fixed_scalar(ty).map(|(_, w)| w).or(match ty {
            WireType::Bytes(w) | WireType::Bits { wire_width: w, .. } | WireType::VFloat { width: w, .. } => Some(*w),
            WireType::Enum { width, .. } => Some(*width as usize),
            _ => None,
        });
        if let Some(w) = fixed_w {
            self.use_symbol("takeBytes");
            return format!("takeBytes(r, {w});");
        }
        match ty.as_primitive() {
            Some("string") => {
                self.use_symbol("takeBytes");
                return format!("takeBytes(r, {}(r));", self.use_symbol("readLength"));
            }
            Some("intern") => return format!("{}(r);", self.use_symbol("readLength")),
            Some("varint32" | "varint64") => {
                return format!("{}(r);", self.use_symbol(scalar_reader(ty).unwrap()));
            }
            _ => {}
        }
        match ty {
            WireType::Boxed(i) | WireType::Constraint { inner: i, .. } => self.skip_statement(scope, i, historical),
            WireType::Record { wire, .. } => {
                format!("{}(r);", self.skip_layout(self.record_id(scope, wire)))
            }
            WireType::Import { alias, version } => {
                let (s, v) = self.imported(scope, alias, *version);
                format!("{}(r);", self.skip_root(s, v))
            }
            _ => format!("{}(r);", self.skip_op(scope, ty, historical)),
        }
    }

    fn skip_op(&mut self, scope: usize, ty: &WireType, historical: bool) -> String {
        self.define(Op::Skip, scope, format!("value:{historical}:{ty:?}"), "__skip", "(r: Cursor): void", |p, out| match ty {
            WireType::Optional(i) => {
                p.use_symbol("readByte");
                put!(out, "  if (readByte(r)) {}", p.skip_statement(scope, i, historical));
            }
            WireType::Union { width, .. } => {
                p.use_symbol("takeBytes");
                let rl = p.use_symbol("readLength");
                put!(out, "  takeBytes(r, {width});\n  takeBytes(r, {rl}(r));");
            }
            WireType::Tuple(xs) => {
                for it in xs {
                    put!(out, "  {}", p.skip_statement(scope, it, false));
                }
            }
            WireType::Delta { count, .. } => {
                p.use_symbol("skipDelta");
                let c = p.array_count(*count);
                put!(out, "  skipDelta(r, {c});");
            }
            WireType::Array { item, count } => p.skip_collection(out, scope, item, None, *count),
            WireType::Map { key, value, count } => p.skip_collection(out, scope, key, Some(value), *count),
            _ => unreachable!(),
        })
    }

    fn skip_collection(&mut self, out: &mut String, scope: usize, item: &WireType, val: Option<&WireType>, count: Option<usize>) {
        let cnt = self.array_count(count);
        if val.is_none()
            && let Some(ctor) = typed_array(item)
        {
            self.use_symbol("takeBytes");
            return put!(out, "  takeBytes(r, {cnt} * {ctor}.BYTES_PER_ELEMENT);");
        }
        self.use_symbol("limitCollection");
        put!(out, "  const count = {cnt};\n  limitCollection(count);");
        if val.is_none()
            && let WireType::Record { wire, .. } = item
            && let Some(w) = self.fixed_layout(self.record_id(scope, wire))
        {
            self.use_symbol("takeBytes");
            return put!(out, "  takeBytes(r, count * {w});");
        }
        out.push_str("  for (let i = 0; i < count; i++) {\n");
        put!(out, "    {}", self.skip_statement(scope, item, false));
        if let Some(v) = val {
            put!(out, "    {}", self.skip_statement(scope, v, false));
        }
        out.push_str("  }\n");
    }
}
