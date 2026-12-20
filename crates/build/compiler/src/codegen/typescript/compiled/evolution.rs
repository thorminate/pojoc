use super::super::literals::{data_key, emit_byte_array, string_literal};
use super::super::plan::{FieldPlan, TsDefault, WireType, js_float, js_option_usize};
use super::{Op, Program, call, literal};
use std::collections::BTreeMap;
use std::fmt::Write;

impl Program<'_> {
    pub(super) fn defaults_layout(&mut self, layout: usize, read_input: bool) -> String {
        let scope = self.layouts[layout].scope;
        let (id, build) = self.reserve(Op::Default, scope, format!("layout:{layout}:{read_input}"));
        let f = format!("__create{id}");
        if build {
            let fields = self.layouts[layout].fields;
            let args = if read_input { "value: Obj" } else { "" };
            let mut out = format!("function {f}({args}): Obj {{\n");
            if fields.is_empty() {
                out.push_str("  return {};\n");
            } else {
                for (i, field) in fields.iter().enumerate() {
                    let default = self.default_expr(scope, &field.ty, &field.default);
                    if !read_input {
                        let line = format!("  const v{i} = {default};");
                        if line.chars().count() <= 80 {
                            writeln!(out, "{line}").unwrap();
                        } else {
                            writeln!(out, "  const v{i} =\n    {default};").unwrap();
                        }
                        continue;
                    }
                    let key = literal(field);
                    let conditional =
                        format!("Object.hasOwn(value, {key}) ? value[{key}] : {default};");
                    let line = format!("  const v{i} = {conditional}");
                    if line.chars().count() <= 80 {
                        writeln!(out, "{line}").unwrap();
                    } else {
                        writeln!(out, "  const v{i} = Object.hasOwn(value, {key})\n    ? value[{key}]\n    : {default};").unwrap();
                    }
                }
                return_fields(&mut out, fields);
            }
            out.push_str("}\n");
            self.functions[id] = out;
        }
        f
    }

    pub(super) fn default_expr(
        &mut self,
        scope: usize,
        ty: &WireType,
        supplied: &TsDefault,
    ) -> String {
        match ty {
            WireType::Primitive(primitive) => primitive_default(primitive, supplied),
            WireType::Optional(_) if matches!(supplied, TsDefault::Null) => "null".into(),
            WireType::Optional(inner)
            | WireType::Constraint { inner, .. }
            | WireType::Boxed(inner) => self.default_expr(scope, inner, supplied),
            WireType::Enum { .. } | WireType::VFloat { .. } => numeric(supplied),
            WireType::Record { current, .. } => {
                let create = self.defaults_layout(self.record_id(scope, current), false);
                format!("{create}()")
            }
            WireType::Import { alias, version } => {
                let (scope, _) = self.imported(scope, alias, *version);
                let create = self.defaults_layout(self.roots[&(scope, self.latest(scope))], false);
                format!("{create}()")
            }
            WireType::Bytes(width)
            | WireType::Bits {
                current_width: width,
                ..
            } if !matches!(supplied, TsDefault::Bytes(_) | TsDefault::Integer(_)) => {
                format!("new Uint8Array({width})")
            }
            _ => format!("{}()", self.default_factory(scope, ty, supplied)),
        }
    }

    fn default_factory(&mut self, scope: usize, ty: &WireType, supplied: &TsDefault) -> String {
        let (id, build) = self.reserve(Op::Default, scope, format!("type:{ty:?}:{supplied:?}"));
        let f = format!("__default{id}");
        if !build {
            return f;
        }
        let mut out = format!("function {f}(): unknown {{\n");
        match ty {
            WireType::Bytes(width)
            | WireType::Bits {
                current_width: width,
                ..
            } => {
                if let TsDefault::Bytes(bytes) = supplied {
                    self.use_symbol("resized");
                    out.push_str("  const bytes = Uint8Array.from(");
                    emit_byte_array(&mut out, bytes, 2);
                    writeln!(out, ");\n  return resized(bytes, {width});").unwrap();
                } else {
                    self.use_symbol("unsignedBytes");
                    writeln!(
                        out,
                        "  return unsignedBytes({}n, {width});",
                        numeric(supplied)
                    )
                    .unwrap();
                }
            }
            WireType::Union {
                current_variants, ..
            } => {
                if let Some(first) = current_variants.first() {
                    let kind = string_literal(&first.name);
                    let value = self.default_expr(scope, &first.payload, &TsDefault::Null);
                    writeln!(out, "  return {{ kind: {kind}, value: {value} }};").unwrap();
                } else {
                    out.push_str("  return { kind: \"Unknown\", discriminant: 0, data: new Uint8Array() };\n");
                }
            }
            WireType::Tuple(items) => {
                let supplied_items = match supplied {
                    TsDefault::Items(items) => items.as_slice(),
                    _ => &[],
                };
                let values: Vec<_> = items
                    .iter()
                    .enumerate()
                    .map(|(i, ty)| {
                        let item_default = supplied_items.get(i).unwrap_or(&TsDefault::Null);
                        self.default_expr(scope, ty, item_default)
                    })
                    .collect();
                let line = format!("  return [{}];", values.join(", "));
                if line.len() <= 80 {
                    writeln!(out, "{line}").unwrap();
                } else {
                    out.push_str("  return [\n");
                    for value in values {
                        writeln!(out, "    {value},").unwrap();
                    }
                    out.push_str("  ];\n");
                }
            }
            WireType::Array { item, count } | WireType::Delta { item, count } => {
                self.default_array(&mut out, scope, item, *count, supplied);
            }
            WireType::Map { key, value, count } => {
                self.default_map(&mut out, scope, key, value, *count, supplied);
            }
            _ => unreachable!("unhandled TypeScript default for {ty:?}"),
        }
        out.push_str("}\n");
        self.functions[id] = out;
        f
    }

    fn default_array(
        &mut self,
        out: &mut String,
        scope: usize,
        item_ty: &WireType,
        fixed_count: Option<usize>,
        supplied: &TsDefault,
    ) {
        let (items, repeat): (&[TsDefault], &TsDefault) = match supplied {
            TsDefault::Items(items) => (items.as_slice(), &TsDefault::Null),
            TsDefault::Repeat(inner) => (&[], inner.as_ref()),
            _ => (&[], &TsDefault::Null),
        };
        let count = fixed_count.unwrap_or(items.len());
        let packed = super::values::typed_array(item_ty);
        if count == 0 {
            if let Some(ctor) = packed {
                writeln!(out, "  return new {ctor}(0);").unwrap();
            } else {
                out.push_str("  return [];\n");
            }
            return;
        }
        if items.is_empty() {
            let value = self.default_expr(scope, item_ty, repeat);
            self.use_symbol("arrayDefault");
            writeln!(out, "  const items = arrayDefault({count}, () => {value});").unwrap();
        } else {
            let values: Vec<_> = items
                .iter()
                .take(count)
                .map(|item| self.default_expr(scope, item_ty, item))
                .collect();
            let line = format!("  const items = [{}];", values.join(", "));
            if line.chars().count() <= 80 {
                writeln!(out, "{line}").unwrap();
            } else {
                out.push_str("  const items = [\n");
                for value in values {
                    writeln!(out, "    {value},").unwrap();
                }
                out.push_str("  ];\n");
            }
            if count > items.len() {
                let value = self.default_expr(scope, item_ty, &TsDefault::Null);
                writeln!(out, "  while (items.length < {count}) items.push({value});").unwrap();
            }
        }
        if packed.is_some() {
            self.use_symbol("typedValues");
            let primitive = item_ty.as_primitive().unwrap();
            writeln!(out, "  return typedValues(\"{primitive}\", items);").unwrap();
        } else {
            out.push_str("  return items;\n");
        }
    }

    fn default_map(
        &mut self,
        out: &mut String,
        scope: usize,
        key_ty: &WireType,
        value_ty: &WireType,
        fixed: Option<usize>,
        supplied: &TsDefault,
    ) {
        let pairs = match supplied {
            TsDefault::Pairs(pairs) => pairs.as_slice(),
            _ => &[],
        };
        if pairs.is_empty() && fixed.is_none() {
            out.push_str("  return new Map();\n");
            return;
        }
        if pairs.is_empty() {
            out.push_str("  const pairs: [unknown, unknown][] = [];\n");
        } else {
            out.push_str("  const pairs: [unknown, unknown][] = [\n");
            for (k, v) in pairs.iter().take(fixed.unwrap_or(pairs.len())) {
                let key = self.default_expr(scope, key_ty, k);
                let value = self.default_expr(scope, value_ty, v);
                writeln!(out, "    [{key}, {value}],").unwrap();
            }
            out.push_str("  ];\n");
        }
        if let Some(count) = fixed {
            if count > pairs.len() {
                let key = self.default_expr(scope, key_ty, &TsDefault::Null);
                let value = self.default_expr(scope, value_ty, &TsDefault::Null);
                writeln!(
                    out,
                    "  while (pairs.length < {count}) pairs.push([{key}, {value}]);"
                )
                .unwrap();
            }
            out.push_str("  return pairs;\n");
        } else {
            out.push_str("  return new Map(pairs);\n");
        }
    }

    pub(super) fn project_layout(&mut self, from: usize, to: usize, down: bool) -> String {
        let scope = self.layouts[to].scope;
        let (id, build) = self.reserve(Op::Project, scope, format!("{from}:{to}:{down}"));
        let f = format!("__convert{id}");
        if !build {
            return f;
        }
        let source = self.layouts[from].fields;
        let target = self.layouts[to].fields;
        let previous: BTreeMap<_, _> = source.iter().map(|field| (field.id, field)).collect();
        let mut out = format!("function {f}(value: Obj): Obj {{\n");
        if down {
            for field in source {
                let key = literal(field);
                self.validate(&mut out, 2, &field.ty, &format!("value[{key}]"), &key);
            }
        }
        for (i, field) in target.iter().enumerate() {
            let ty = &field.ty;
            let old = previous.get(&field.id);
            let default = if down {
                &TsDefault::Null
            } else {
                &field.default
            };
            let expr = if let Some(old) = old {
                let ret = if down { field.cast } else { old.cast };
                let lazy = if down { old.lazy } else { field.lazy };
                let prior = format!("value[{}]", literal(old));
                if ret && lazy {
                    self.default_expr(scope, ty, &TsDefault::Null)
                } else if ret || old.ty != *ty {
                    let adapt = self.adapt(scope, &old.ty, ty, down);
                    format!("{adapt}({prior})")
                } else {
                    prior
                }
            } else {
                self.default_expr(scope, ty, default)
            };
            writeln!(out, "  const v{i} = {expr};").unwrap();
            if !down {
                self.validate(&mut out, 2, ty, &format!("v{i}"), &literal(field));
            }
        }
        if target.is_empty() {
            out.push_str("  return {};\n");
        } else {
            return_fields(&mut out, target);
        }
        out.push_str("}\n");
        self.functions[id] = out;
        f
    }

    pub(super) fn adapt(
        &mut self,
        scope: usize,
        from: &WireType,
        to: &WireType,
        down: bool,
    ) -> String {
        let (id, build) = self.reserve(Op::Adapt, scope, format!("{down}:{from:?}:{to:?}"));
        let f = format!("__adapt{id}");
        if !build {
            return f;
        }
        let mut out = format!("function {f}(value: unknown): unknown {{\n");
        let default = self.default_expr(scope, to, &TsDefault::Null);
        writeln!(out, "  if (value == null) return {default};").unwrap();
        self.adapt_value(&mut out, scope, from, to);
        out.push_str("}\n");
        self.functions[id] = out;
        f
    }

    fn adapt_value(&mut self, out: &mut String, scope: usize, from: &WireType, to: &WireType) {
        let from = from.unwrap_wrappers();
        let to = to.unwrap_wrappers();
        match (from, to) {
            (WireType::Primitive(from_p), WireType::Primitive(to_p)) if from_p != to_p => {
                self.use_symbol("castScalar");
                let float = matches!(*from_p, "f32" | "f64");
                writeln!(out, "  return castScalar(value, {float}, \"{to_p}\");").unwrap();
            }
            (WireType::Bits { .. }, WireType::Primitive(to_p)) => {
                self.imports.extend(["bytesAsInt", "castScalar"]);
                writeln!(
                    out,
                    "  return castScalar(bytesAsInt(value as Uint8Array), false, \"{to_p}\");"
                )
                .unwrap();
            }
            (WireType::Primitive(_), WireType::Bits { current_width, .. }) => {
                self.use_symbol("unsignedBytes");
                writeln!(
                    out,
                    "  return unsignedBytes(BigInt(value as number | bigint), {current_width});"
                )
                .unwrap();
            }
            (WireType::Primitive(_), _) | (_, WireType::Primitive(_)) => {
                out.push_str("  return value;\n");
            }
            (
                _,
                WireType::Bytes(width)
                | WireType::Bits {
                    current_width: width,
                    ..
                },
            ) => {
                self.use_symbol("resized");
                writeln!(out, "  return resized(value as Uint8Array, {width});").unwrap();
            }
            (_, WireType::Array { item, count } | WireType::Delta { item, count }) => {
                self.use_symbol("adaptArray");
                let default = self.default_expr(scope, item, &TsDefault::Null);
                let count = js_option_usize(*count);
                let factory = format!("() => {default}");
                if super::values::typed_array(item).is_some() {
                    self.use_symbol("typedValues");
                    call(
                        out,
                        2,
                        "const items = ",
                        "adaptArray",
                        &["value", &count, &factory],
                        ";",
                    );
                    let primitive = item.as_primitive().unwrap();
                    writeln!(out, "  return typedValues(\"{primitive}\", items);").unwrap();
                } else {
                    call(
                        out,
                        2,
                        "return ",
                        "adaptArray",
                        &["value", &count, &factory],
                        ";",
                    );
                }
            }
            (WireType::Array { .. }, WireType::Map { .. }) => {
                self.use_symbol("sequence");
                out.push_str("  const items = sequence(value);\n  return new Map(\n    Array.from({ length: items.length }, (_, i) => [i, items[i]] as const),\n  );\n");
            }
            (
                _,
                WireType::Map {
                    key,
                    value,
                    count: Some(count),
                },
            ) => {
                let key = self.default_expr(scope, key, &TsDefault::Null);
                let item = self.default_expr(scope, value, &TsDefault::Null);
                self.use_symbol("adaptMap");
                let pair = format!("() => [{key}, {item}]");
                call(
                    out,
                    2,
                    "return ",
                    "adaptMap",
                    &["value", &count.to_string(), "true", &pair],
                    ";",
                );
            }
            _ => {
                out.push_str("  return value;\n");
            }
        }
    }
}

fn numeric(value: &TsDefault) -> String {
    match value {
        TsDefault::Integer(n) => n.to_string(),
        TsDefault::Float(f) => js_float(*f),
        TsDefault::Bytes(src) => {
            let mut bytes = [0u8; 16];
            for (to, byte) in bytes.iter_mut().zip(src) {
                *to = *byte;
            }
            u128::from_le_bytes(bytes).to_string()
        }
        TsDefault::Null => "0".to_owned(),
        TsDefault::Bool(b) => b.to_string(),
        _ => "0".to_owned(),
    }
}

fn primitive_default(ty: &str, supplied: &TsDefault) -> String {
    match ty {
        "string" | "intern" => match supplied {
            TsDefault::Str(s) => string_literal(s),
            _ => string_literal(""),
        },
        "bool" => match supplied {
            TsDefault::Bool(b) => b.to_string(),
            _ => "false".to_owned(),
        },
        "u64" | "i64" | "varint64" => format!("{}n", numeric(supplied)),
        "f32" if !matches!(supplied, TsDefault::Null) => {
            format!("Math.fround({})", numeric(supplied))
        }
        _ => numeric(supplied),
    }
}

fn return_fields(out: &mut String, fields: &[FieldPlan]) {
    out.push_str("  return {\n");
    for (i, field) in fields.iter().enumerate() {
        writeln!(out, "    {}: v{i},", data_key(&field.name)).unwrap();
    }
    out.push_str("  };\n");
}
