use super::super::literals::{emit_bracket_list, emit_byte_array, emit_record, string_literal};
use super::super::plan::{TsDefault, WireType, js_float, js_option_usize};
use super::values::{int_meta, typed_array};
use super::{Op, Program, call, literal, put};
use std::collections::BTreeMap;
use std::fmt::Write;

impl Program<'_> {
    pub(super) fn defaults_layout(&mut self, layout: usize, read_input: bool) -> String {
        let (scope, fields) = (self.layouts[layout].scope, self.layouts[layout].fields);
        let sig = if read_input { "(value: Obj): Obj" } else { "(): Obj" };
        self.define(Op::Default, scope, format!("layout:{layout}:{read_input}"), "__create", sig, |p, out| {
            for (i, f) in fields.iter().enumerate() {
                let def = p.default_expr(scope, &f.ty, &f.default);
                if !read_input {
                    let line = format!("  const v{i} = {def};");
                    if line.chars().count() <= 80 {
                        put!(out, "{line}");
                    } else {
                        put!(out, "  const v{i} =\n    {def};");
                    }
                    continue;
                }
                let key = literal(f);
                let line = format!("  const v{i} = Object.hasOwn(value, {key}) ? value[{key}] : {def};");
                if line.chars().count() <= 80 {
                    put!(out, "{line}");
                } else {
                    put!(out, "  const v{i} = Object.hasOwn(value, {key})\n    ? value[{key}]\n    : {def};");
                }
            }
            emit_record(out, fields);
        })
    }

    pub(super) fn default_expr(&mut self, scope: usize, ty: &WireType, supplied: &TsDefault) -> String {
        match ty {
            WireType::Primitive(p) => primitive_default(p, supplied),
            WireType::Optional(_) if matches!(supplied, TsDefault::Null) => "null".into(),
            WireType::Optional(i) | WireType::Constraint { inner: i, .. } | WireType::Boxed(i) => self.default_expr(scope, i, supplied),
            WireType::Enum { .. } | WireType::VFloat { .. } => numeric(supplied),
            WireType::Record { current, .. } => format!("{}()", self.defaults_layout(self.record_id(scope, current), false)),
            WireType::Import { alias, version } => {
                let (s, _) = self.imported(scope, alias, *version);
                format!("{}()", self.defaults_layout(self.roots[&(s, self.latest(s))], false))
            }
            WireType::Bytes(w) | WireType::Bits { current_width: w, .. }
                if !matches!(supplied, TsDefault::Bytes(_) | TsDefault::Integer(_)) =>
            {
                format!("new Uint8Array({w})")
            }
            _ => format!("{}()", self.default_factory(scope, ty, supplied)),
        }
    }

    fn default_factory(&mut self, scope: usize, ty: &WireType, supplied: &TsDefault) -> String {
        self.define(Op::Default, scope, format!("type:{ty:?}:{supplied:?}"), "__default", "(): unknown", |p, out| match ty {
            WireType::Bytes(w) | WireType::Bits { current_width: w, .. } => {
                if let TsDefault::Bytes(bytes) = supplied {
                    p.use_symbol("resized");
                    out.push_str("  const bytes = Uint8Array.from(");
                    emit_byte_array(out, bytes, 2);
                    put!(out, ");\n  return resized(bytes, {w});");
                } else {
                    p.use_symbol("unsignedBytes");
                    put!(out, "  return unsignedBytes({}n, {w});", numeric(supplied));
                }
            }
            WireType::Union { current_variants, .. } => {
                if let Some(first) = current_variants.first() {
                    let val = p.default_expr(scope, &first.payload, &TsDefault::Null);
                    put!(out, "  return {{ kind: {}, value: {val} }};", string_literal(&first.name));
                } else {
                    out.push_str("  return { kind: \"Unknown\", discriminant: 0, data: new Uint8Array() };\n");
                }
            }
            WireType::Tuple(items) => {
                let sup = match supplied {
                    TsDefault::Items(v) => v.as_slice(),
                    _ => &[],
                };
                let vals: Vec<_> =
                    items.iter().enumerate().map(|(i, t)| p.default_expr(scope, t, sup.get(i).unwrap_or(&TsDefault::Null))).collect();
                emit_bracket_list(out, 2, "return ", &vals, ";");
            }
            WireType::Array { item, count } | WireType::Delta { item, count } => p.default_array(out, scope, item, *count, supplied),
            WireType::Map { key, value, count } => p.default_map(out, scope, key, value, *count, supplied),
            _ => unreachable!(),
        })
    }

    fn default_array(&mut self, out: &mut String, scope: usize, item: &WireType, fixed: Option<usize>, supplied: &TsDefault) {
        let (items, repeat) = match supplied {
            TsDefault::Items(v) => (v.as_slice(), &TsDefault::Null),
            TsDefault::Repeat(r) => (&[][..], r.as_ref()),
            _ => (&[][..], &TsDefault::Null),
        };
        let count = fixed.unwrap_or(items.len());
        let packed = typed_array(item);
        if count == 0 {
            return match packed {
                Some(c) => put!(out, "  return new {c}(0);"),
                None => out.push_str("  return [];\n"),
            };
        }
        if items.is_empty() {
            let val = self.default_expr(scope, item, repeat);
            self.use_symbol("arrayDefault");
            put!(out, "  const items = arrayDefault({count}, () => {val});");
        } else {
            let vals: Vec<_> = items.iter().take(count).map(|it| self.default_expr(scope, item, it)).collect();
            emit_bracket_list(out, 2, "const items = ", &vals, ";");
            if count > items.len() {
                let val = self.default_expr(scope, item, &TsDefault::Null);
                put!(out, "  while (items.length < {count}) items.push({val});");
            }
        }
        if let Some(ctor) = packed {
            let elem = if matches!(item.as_primitive(), Some("u64" | "i64")) { "bigint[]" } else { "number[]" };
            put!(out, "  return {ctor}.from(items as {elem});");
        } else {
            out.push_str("  return items;\n");
        }
    }

    fn default_map(&mut self, out: &mut String, scope: usize, kty: &WireType, vty: &WireType, fixed: Option<usize>, supplied: &TsDefault) {
        let pairs = match supplied {
            TsDefault::Pairs(p) => p.as_slice(),
            _ => &[],
        };
        if pairs.is_empty() && fixed.is_none() {
            return out.push_str("  return new Map();\n");
        }
        if pairs.is_empty() {
            out.push_str("  const pairs: [unknown, unknown][] = [];\n");
        } else {
            out.push_str("  const pairs: [unknown, unknown][] = [\n");
            for (k, v) in pairs.iter().take(fixed.unwrap_or(pairs.len())) {
                put!(out, "    [{}, {}],", self.default_expr(scope, kty, k), self.default_expr(scope, vty, v));
            }
            out.push_str("  ];\n");
        }
        if let Some(count) = fixed {
            if count > pairs.len() {
                put!(
                    out,
                    "  while (pairs.length < {count}) pairs.push([{}, {}]);",
                    self.default_expr(scope, kty, &TsDefault::Null),
                    self.default_expr(scope, vty, &TsDefault::Null)
                );
            }
            out.push_str("  return pairs;\n");
        } else {
            out.push_str("  return new Map(pairs);\n");
        }
    }

    pub(super) fn project_layout(&mut self, from: usize, to: usize, down: bool) -> String {
        let (scope, source, target) = (self.layouts[to].scope, self.layouts[from].fields, self.layouts[to].fields);
        self.define(Op::Project, scope, format!("{from}:{to}:{down}"), "__convert", "(value: Obj): Obj", |p, out| {
            let prev: BTreeMap<_, _> = source.iter().map(|f| (f.id, f)).collect();
            if down {
                for f in source {
                    let k = literal(f);
                    p.validate(out, 2, &f.ty, &format!("value[{k}]"), &k);
                }
            }
            for (i, f) in target.iter().enumerate() {
                let expr = match prev.get(&f.id) {
                    Some(old) => {
                        let (ret, lazy) = if down { (f.cast, old.lazy) } else { (old.cast, f.lazy) };
                        let prior = format!("value[{}]", literal(old));
                        if ret && lazy {
                            p.default_expr(scope, &f.ty, &TsDefault::Null)
                        } else if ret || old.ty != f.ty {
                            format!("{}({prior})", p.adapt(scope, &old.ty, &f.ty, down))
                        } else {
                            prior
                        }
                    }
                    None => p.default_expr(scope, &f.ty, if down { &TsDefault::Null } else { &f.default }),
                };
                put!(out, "  const v{i} = {expr};");
                if !down {
                    p.validate(out, 2, &f.ty, &format!("v{i}"), &literal(f));
                }
            }
            emit_record(out, target);
        })
    }

    pub(super) fn adapt(&mut self, scope: usize, from: &WireType, to: &WireType, down: bool) -> String {
        self.define(Op::Adapt, scope, format!("{down}:{from:?}:{to:?}"), "__adapt", "(value: unknown): unknown", |p, out| {
            put!(out, "  if (value == null) return {};", p.default_expr(scope, to, &TsDefault::Null));
            p.adapt_value(out, scope, from, to);
        })
    }

    fn emit_cast(&mut self, out: &mut String, expr: &str, from_float: bool, to_p: &str) {
        match to_p {
            "bool" => put!(out, "  return Boolean({expr});"),
            "f32" => put!(out, "  return Math.fround(Number({expr}));"),
            "f64" => put!(out, "  return Number({expr});"),
            _ => {
                if let Some((bits, signed)) = int_meta(to_p) {
                    self.use_symbol("castInteger");
                    call!(out, 2, "return castInteger"; expr, from_float, bits, signed);
                } else {
                    put!(out, "  return {expr};");
                }
            }
        }
    }

    fn adapt_value(&mut self, out: &mut String, scope: usize, from: &WireType, to: &WireType) {
        match (from.unwrap_wrappers(), to.unwrap_wrappers()) {
            (WireType::Primitive(fp), WireType::Primitive(tp)) if fp != tp => {
                self.emit_cast(out, "value", matches!(*fp, "f32" | "f64"), tp)
            }
            (WireType::Bits { .. }, WireType::Primitive(tp)) => {
                self.use_symbol("bytesAsInt");
                self.emit_cast(out, "bytesAsInt(value as Uint8Array)", false, tp);
            }
            (WireType::Primitive(_), WireType::Bits { current_width, .. }) => {
                self.use_symbol("unsignedBytes");
                put!(out, "  return unsignedBytes(BigInt(value as number | bigint), {current_width});");
            }
            (WireType::Primitive(_), _) | (_, WireType::Primitive(_)) => out.push_str("  return value;\n"),
            (_, WireType::Bytes(w) | WireType::Bits { current_width: w, .. }) => {
                self.use_symbol("resized");
                put!(out, "  return resized(value as Uint8Array, {w});");
            }
            (_, WireType::Array { item, count } | WireType::Delta { item, count }) => {
                self.use_symbol("adaptArray");
                let def = format!("() => {}", self.default_expr(scope, item, &TsDefault::Null));
                if let Some(ctor) = typed_array(item) {
                    call!(out, 2, "const items = adaptArray"; "value", js_option_usize(*count), def);
                    let elem = if matches!(item.as_primitive(), Some("u64" | "i64")) { "bigint[]" } else { "number[]" };
                    put!(out, "  return {ctor}.from(items as {elem});");
                } else {
                    call!(out, 2, "return adaptArray"; "value", js_option_usize(*count), def);
                }
            }
            (WireType::Array { .. }, WireType::Map { .. }) => {
                self.use_symbol("sequence");
                out.push_str("  const items = sequence(value);\n  return new Map(\n    Array.from({ length: items.length }, (_, i) => [i, items[i]] as const),\n  );\n");
            }
            (_, WireType::Map { key, value, count: Some(count) }) => {
                let pair = format!(
                    "() => [{}, {}]",
                    self.default_expr(scope, key, &TsDefault::Null),
                    self.default_expr(scope, value, &TsDefault::Null)
                );
                self.use_symbol("resizeMap");
                call!(out, 2, "return resizeMap"; "value", count, pair);
            }
            _ => out.push_str("  return value;\n"),
        }
    }
}

fn numeric(v: &TsDefault) -> String {
    match v {
        TsDefault::Integer(n) => n.to_string(),
        TsDefault::Float(f) => js_float(*f),
        TsDefault::Bytes(src) => {
            let mut b = [0u8; 16];
            b[..src.len().min(16)].copy_from_slice(&src[..src.len().min(16)]);
            u128::from_le_bytes(b).to_string()
        }
        TsDefault::Bool(b) => b.to_string(),
        _ => "0".into(),
    }
}

fn primitive_default(ty: &str, supplied: &TsDefault) -> String {
    match ty {
        "string" | "intern" => string_literal(match supplied {
            TsDefault::Str(s) => s,
            _ => "",
        }),
        "bool" => match supplied {
            TsDefault::Bool(b) => b.to_string(),
            _ => "false".into(),
        },
        "u64" | "i64" | "varint64" => format!("{}n", numeric(supplied)),
        "f32" if !matches!(supplied, TsDefault::Null) => {
            format!("Math.fround({})", numeric(supplied))
        }
        _ => numeric(supplied),
    }
}
