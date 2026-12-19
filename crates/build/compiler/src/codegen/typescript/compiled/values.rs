use super::super::literals::string_literal;
use super::super::plan::{UnionVariantPlan, WireType, js_float, js_option_f64, js_option_usize};
use super::super::readers::fixed_scalar;
use super::super::writers::scalar_writer;
use super::{Op, Program, call};
use crate::core::types::primitive_info;
use crate::schema::ir::layout::Tail;
use std::collections::BTreeSet;
use std::fmt::Write;

pub(super) fn typed_array(ty: &WireType) -> Option<&'static str> {
    primitive_info(ty.as_primitive()?)?.typescript_array
}

fn scalar_reader(ty: &WireType) -> Option<&'static str> {
    match ty.as_primitive()? {
        "string" => Some("readString"),
        "varint32" => Some("readVarint32"),
        "varint64" => Some("readVarint"),
        "intern" => Some("readIntern"),
        _ => None,
    }
}

impl Program<'_> {
    pub(super) fn reader(&mut self, scope: usize, ty: &WireType, historical: bool) -> String {
        if let Some(read) = scalar_reader(ty) {
            return self.use_symbol(read).into();
        }
        if let WireType::Record { wire, current } = ty {
            return self.read_record(scope, wire, current, false);
        }
        self.read_op(scope, ty, historical)
    }

    pub(super) fn read_args(&self, ty: &WireType) -> &'static [&'static str] {
        match ty.as_primitive() {
            Some("string" | "varint32" | "varint64") => &["r"],
            _ => &["r", "table"],
        }
    }

    fn read_op(&mut self, scope: usize, ty: &WireType, historical: bool) -> String {
        if let WireType::Record { wire, current } = ty {
            return self.read_record(scope, wire, current, false);
        }
        let (id, build) = self.reserve(Op::Read, scope, format!("value:{historical}:{ty:?}"));
        let f = format!("__read{id}");
        if !build {
            return f;
        }
        let mut out = format!("function {f}(r: Cursor, table: ReadTable): unknown {{\n");
        match ty {
            WireType::Primitive(primitive) => {
                self.use_symbol("readScalar");
                writeln!(out, "  return readScalar(r, \"{primitive}\", table);").unwrap();
            }
            WireType::Bytes(width) => {
                self.use_symbol("readBytes");
                writeln!(out, "  return readBytes(r, {width});").unwrap();
            }
            WireType::Bits {
                wire_width,
                current_width,
            } => {
                self.use_symbol("readBytes");
                self.use_symbol("resized");
                writeln!(
                    out,
                    "  return resized(readBytes(r, {wire_width}), {current_width});"
                )
                .unwrap();
            }
            WireType::Enum { width, valid, .. } => {
                self.use_symbol("readUint");
                let valid = self.enum_check(scope, valid);
                writeln!(out, "  const value = readUint(r, {width});").unwrap();
                writeln!(
                    out,
                    "  if (!{valid}(value)) invalid(\"Invalid Pojoc enum discriminant\");"
                )
                .unwrap();
                out.push_str("  return value;\n");
            }
            WireType::Union {
                width,
                wire_variants,
                ..
            } => self.read_union(&mut out, scope, *width, wire_variants),
            WireType::Import { alias, version } => {
                let (scope, version) = self.imported(scope, alias, *version);
                let read = self.read_root(scope, version, false);
                writeln!(out, "  return {read}(r);").unwrap();
            }
            WireType::Optional(inner) => {
                self.use_symbol("readByte");
                let read = self.reader(scope, inner, historical);
                writeln!(
                    out,
                    "  return readByte(r) ? {read}({}) : null;",
                    self.read_args(inner).join(", ")
                )
                .unwrap();
            }
            WireType::Constraint { inner, .. } | WireType::Boxed(inner) => {
                let read = self.reader(scope, inner, historical);
                call(&mut out, 2, "return ", &read, self.read_args(inner), ";");
            }
            WireType::VFloat { min, step, width } => {
                self.use_symbol("readUint");
                writeln!(
                    out,
                    "  return Math.fround({} + readUint(r, {width}) * {});",
                    js_float(*min),
                    js_float(*step)
                )
                .unwrap();
            }
            WireType::Tuple(items) => {
                if items.is_empty() {
                    out.push_str("  return [];\n");
                } else {
                    let values: Vec<_> = items
                        .iter()
                        .map(|item| {
                            let read = self.reader(scope, item, false);
                            format!("{read}({})", self.read_args(item).join(", "))
                        })
                        .collect();
                    let inline = format!("  return [{}];", values.join(", "));
                    if inline.len() <= 80 {
                        writeln!(out, "{inline}").unwrap();
                    } else {
                        out.push_str("  return [\n");
                        for value in values {
                            writeln!(out, "    {value},").unwrap();
                        }
                        out.push_str("  ];\n");
                    }
                }
            }
            WireType::Delta { item, count } => {
                self.use_symbol("decodeDelta");
                let count = self.array_count(*count);
                let primitive = item.as_primitive().unwrap();
                writeln!(out, "  return decodeDelta(r, \"{primitive}\", {count});").unwrap();
            }
            WireType::Array { item, count } => {
                let count = self.array_count(*count);
                self.read_array(&mut out, scope, item, &count);
            }
            WireType::Map { key, value, count } => {
                self.use_symbol("readPairs");
                let key = self.read_op(scope, key, false);
                let item = self.read_op(scope, value, false);
                let count = js_option_usize(*count);
                call(
                    &mut out,
                    2,
                    "return ",
                    "readPairs",
                    &["r", &count, "table", &key, &item],
                    ";",
                );
            }
            WireType::Record { .. } => unreachable!(),
        }
        out.push_str("}\n");
        self.functions[id] = out;
        f
    }

    pub(super) fn array_count(&mut self, size: Option<usize>) -> String {
        match size {
            None => {
                let read = self.use_symbol("readLength");
                format!("{read}(r)")
            }
            Some(size) => size.to_string(),
        }
    }

    fn read_array(&mut self, out: &mut String, scope: usize, item: &WireType, count: &str) {
        if let Some(ctor) = typed_array(item) {
            self.use_symbol("readPacked");
            call(out, 2, "return ", "readPacked", &["r", ctor, count], ";");
        } else if item.is_primitive("varint32") {
            self.use_symbol("readVarint32Array");
            call(out, 2, "return ", "readVarint32Array", &["r", count], ";");
        } else if let WireType::Record { wire, current } = item
            && wire == current
            && let record = self.record_id(scope, wire)
            && let Some(width) = self.fixed_layout(record)
        {
            let read = self.read_fixed_layout(record);
            self.use_symbol("readFixedRecords");
            call(
                out,
                2,
                "return ",
                "readFixedRecords",
                &["r", count, &width.to_string(), &read],
                ";",
            );
        } else {
            let read = self.read_op(scope, item, false);
            self.use_symbol("readItems");
            call(
                out,
                2,
                "return ",
                "readItems",
                &["r", count, "table", &read],
                ";",
            );
        }
    }

    fn enum_check(&mut self, scope: usize, items: &[u32]) -> String {
        let (id, build) = self.reserve(Op::Read, scope, format!("enum:{items:?}"));
        let f = format!("__enum{id}");
        if build {
            self.use_symbol("invalid");
            let mut values = items.iter().copied().collect::<BTreeSet<_>>();
            values.insert(0);
            let last = *values.last().unwrap();
            let mut out = format!("function {f}(value: number): boolean {{\n");
            if last as usize == values.len() - 1 {
                writeln!(
                    out,
                    "  return Number.isInteger(value) && value >= 0 && value <= {last};"
                )
                .unwrap();
            } else {
                out.push_str("  switch (value) {\n");
                for value in values {
                    writeln!(out, "    case {value}:").unwrap();
                }
                out.push_str("      return true;\n    default:\n      return false;\n  }\n");
            }
            out.push_str("}\n");
            self.functions[id] = out;
        }
        f
    }

    fn read_union(
        &mut self,
        out: &mut String,
        scope: usize,
        width: u8,
        variants: &[UnionVariantPlan],
    ) {
        self.imports
            .extend(["readBytes", "readUint", "readVariant"]);
        writeln!(out, "  const discriminant = readUint(r, {width});").unwrap();
        let read = self.use_symbol("readLength");
        writeln!(out, "  const size = {read}(r);\n  switch (discriminant) {{").unwrap();
        for variant in variants {
            let kind = string_literal(&variant.name);
            let reader = self.variant_reader(scope, &variant.payload, &kind);
            writeln!(out, "    case {}:", variant.discriminant).unwrap();
            call(
                out,
                6,
                "return ",
                "readVariant",
                &["r", "size", "table", &kind, &reader],
                ";",
            );
        }
        out.push_str("    default:\n      return { kind: \"Unknown\", discriminant, data: readBytes(r, size) };\n  }\n");
    }

    fn variant_reader(&mut self, scope: usize, ty: &WireType, kind: &str) -> String {
        let inner = ty.unwrap_constraints();
        if let WireType::Record { wire, current } = inner {
            return self.read_record(scope, wire, current, true);
        }
        if inner.is_primitive("string") {
            return self.tail_reader(scope, ty, Tail::String, kind);
        }
        if !self.has_validation(ty) {
            return self.read_op(scope, ty, false);
        }
        let (id, build) = self.reserve(Op::Read, scope, format!("variant:{kind}:{ty:?}"));
        let f = format!("__read{id}");
        if build {
            let read = self.reader(scope, ty, false);
            let args = self.read_args(ty);
            let mut out = format!("function {f}(r: Cursor, table: ReadTable): unknown {{\n");
            call(&mut out, 2, "const value = ", &read, args, ";");
            self.validate(&mut out, 2, ty, "value", kind);
            out.push_str("  return value;\n}\n");
            self.functions[id] = out;
        }
        f
    }

    pub(super) fn has_validation(&self, mut ty: &WireType) -> bool {
        while let WireType::Optional(inner) = ty {
            ty = inner;
        }
        matches!(ty, WireType::Constraint { .. })
    }

    pub(super) fn validate(
        &mut self,
        out: &mut String,
        indent: usize,
        mut ty: &WireType,
        value: &str,
        field: &str,
    ) {
        if !self.has_validation(ty) {
            return;
        }
        let mut indent = indent;
        if ty.is_optional() {
            writeln!(out, "{:indent$}if ({value} != null)", "").unwrap();
            indent += 2;
            while let WireType::Optional(inner) = ty {
                ty = inner;
            }
        }
        let WireType::Constraint { min, max, .. } = ty else {
            unreachable!();
        };
        self.use_symbol("validateRange");
        let min = js_option_f64(*min);
        let max = js_option_f64(*max);
        call(
            out,
            indent,
            "",
            "validateRange",
            &[value, &min, &max, field],
            ";",
        );
    }

    pub(super) fn write_value(
        &mut self,
        out: &mut String,
        indent: usize,
        scope: usize,
        ty: &WireType,
        value: &str,
        historical: bool,
    ) {
        if let Some(primitive) = ty.as_primitive() {
            let write = self.use_symbol(scalar_writer(primitive).unwrap());
            let args = if primitive == "intern" {
                &["w", value, "table"][..]
            } else {
                &["w", value][..]
            };
            call(out, indent, "", write, args, ";");
        } else if let WireType::Record { wire, current } = ty {
            self.use_symbol("object");
            let write = self.write_record(scope, wire, current, false);
            call(
                out,
                indent,
                "",
                &write,
                &["w", &format!("object({value})"), "table"],
                ";",
            );
        } else {
            let write = self.write_op(scope, ty, historical);
            call(out, indent, "", &write, &["w", value, "table"], ";");
        }
    }

    fn write_op(&mut self, scope: usize, ty: &WireType, historical: bool) -> String {
        let (id, build) = self.reserve(Op::Write, scope, format!("value:{historical}:{ty:?}"));
        let f = format!("__write{id}");
        if !build {
            return f;
        }
        self.imports.extend(["type WriteCursor", "type WriteTable"]);
        let mut out =
            format!("function {f}(w: WriteCursor, value: unknown, table: WriteTable): void {{\n");
        match ty {
            WireType::Primitive(_) | WireType::Record { .. } => {
                self.write_value(&mut out, 2, scope, ty, "value", historical);
            }
            WireType::Bytes(width) => {
                self.use_symbol("writeFixedBytes");
                let width = width.to_string();
                call(
                    &mut out,
                    2,
                    "",
                    "writeFixedBytes",
                    &["w", "value", &width],
                    ";",
                );
            }
            WireType::Bits {
                wire_width,
                current_width,
            } => {
                self.use_symbol("writeFixedBytes");
                let width = wire_width.to_string();
                let bitset = current_width.to_string();
                call(
                    &mut out,
                    2,
                    "",
                    "writeFixedBytes",
                    &["w", "value", &width, &bitset],
                    ";",
                );
            }
            WireType::Enum { width, valid, max } => {
                self.use_symbol("writeUint");
                let valid = self.enum_check(scope, valid);
                writeln!(out, "  if (typeof value !== \"number\" || !{valid}(value))\n    invalid(\"Invalid enum value\");").unwrap();
                writeln!(out, "  writeUint(w, {width}, value <= {max} ? value : 0);").unwrap();
            }
            WireType::Union {
                width,
                current_variants,
                ..
            } => self.write_union(&mut out, scope, *width, current_variants),
            WireType::Import { alias, version } => {
                let (scope, version) = self.imported(scope, alias, *version);
                let write = self.write_root(scope, version, true);
                writeln!(out, "  {write}(w, value);").unwrap();
            }
            WireType::Optional(inner) => {
                self.use_symbol("writeByte");
                out.push_str("  writeByte(w, value == null ? 0 : 1);\n  if (value != null) {\n");
                self.write_value(&mut out, 4, scope, inner, "value", historical);
                out.push_str("  }\n");
            }
            WireType::Constraint { inner, .. } | WireType::Boxed(inner) => {
                self.write_value(&mut out, 2, scope, inner, "value", historical);
            }
            WireType::VFloat { min, step, width } => {
                self.use_symbol("writeVFloat");
                call(
                    &mut out,
                    2,
                    "",
                    "writeVFloat",
                    &[
                        "w",
                        "value",
                        &width.to_string(),
                        &js_float(*min),
                        &js_float(*step),
                    ],
                    ";",
                );
            }
            WireType::Tuple(items) => {
                self.imports.extend(["invalid", "sequence"]);
                out.push_str("  const items = sequence(value);\n");
                writeln!(
                    out,
                    "  if (items.length !== {}) invalid(\"Invalid Pojoc tuple length\");",
                    items.len()
                )
                .unwrap();
                if !self.write_fixed_span(
                    &mut out,
                    items
                        .iter()
                        .enumerate()
                        .map(|(i, item)| (item, format!("items[{i}]"))),
                ) {
                    for (i, item) in items.iter().enumerate() {
                        self.write_value(&mut out, 2, scope, item, &format!("items[{i}]"), false);
                    }
                }
            }
            WireType::Array { .. } | WireType::Delta { .. } => {
                self.write_array(&mut out, scope, ty, false);
            }
            WireType::Map { key, value, count } => {
                self.use_symbol("writePairs");
                let key = self.write_op(scope, key, false);
                let item = self.write_op(scope, value, false);
                let count = js_option_usize(*count);
                call(
                    &mut out,
                    2,
                    "",
                    "writePairs",
                    &["w", "value", "table", &count, &key, &item],
                    ";",
                );
            }
        }
        out.push_str("}\n");
        self.functions[id] = out;
        f
    }

    fn write_union(
        &mut self,
        out: &mut String,
        scope: usize,
        width: u8,
        variants: &[UnionVariantPlan],
    ) {
        self.imports.extend(["invalid", "object", "writeVariant"]);
        let width = width.to_string();
        out.push_str(
            "  const item = object(value);\n  switch (item.kind) {\n    case \"Unknown\":\n",
        );
        call(
            out,
            6,
            "return ",
            "writeVariant",
            &["w", "item.data", "table", &width, "item.discriminant"],
            ";",
        );
        for var in variants {
            let kind = string_literal(&var.name);
            let write = self.variant_writer(scope, &var.payload);
            writeln!(out, "    case {kind}:").unwrap();
            self.validate(out, 6, &var.payload, "item.value", &kind);
            call(
                out,
                6,
                "return ",
                "writeVariant",
                &[
                    "w",
                    "item.value",
                    "table",
                    &width,
                    &var.discriminant.to_string(),
                    &write,
                ],
                ";",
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
        let (id, build) = self.reserve(Op::Write, scope, format!("variant:{layout}"));
        let f = format!("__write{id}");
        if build {
            let write = self.write_record(scope, wire, current, true);
            self.use_symbol("object");
            self.functions[id] = format!(
                "function {f}(w: WriteCursor, value: unknown, table: WriteTable): void {{\n  {write}(w, object(value), table);\n}}\n"
            );
        }
        f
    }

    fn read_record(
        &mut self,
        scope: usize,
        wire_key: &str,
        current_key: &str,
        bounded: bool,
    ) -> String {
        let wire = self.wire_record_id(scope, wire_key, bounded);
        let current = self.record_id(scope, current_key);
        if wire_key == current_key {
            return self.read_layout(wire, false, bounded);
        }
        let (id, build) = self.reserve(Op::Read, scope, format!("record:{wire}:{bounded}"));
        let f = format!("__read{id}");
        if build {
            let read = self.read_layout(wire, true, bounded);
            let convert = self.project_layout(wire, current, false);
            self.functions[id] = format!(
                "function {f}(r: Cursor, table: ReadTable): Obj {{\n  return {convert}({read}(r, table));\n}}\n"
            );
        }
        f
    }

    fn write_record(
        &mut self,
        scope: usize,
        wire_key: &str,
        current_key: &str,
        bounded: bool,
    ) -> String {
        let wire = self.wire_record_id(scope, wire_key, bounded);
        let current = self.record_id(scope, current_key);
        if wire_key == current_key {
            return self.write_layout(wire, false, bounded);
        }
        let (id, build) = self.reserve(Op::Write, scope, format!("record:{wire}:{bounded}"));
        let f = format!("__write{id}");
        if build {
            let write = self.write_layout(wire, true, bounded);
            let convert = self.project_layout(current, wire, true);
            self.functions[id] = format!(
                "function {f}(w: WriteCursor, value: Obj, table: WriteTable): void {{\n  {write}(w, {convert}(value), table);\n}}\n"
            );
        }
        f
    }

    pub(super) fn tail_reader(
        &mut self,
        scope: usize,
        ty: &WireType,
        tail: Tail,
        label: &str,
    ) -> String {
        let constraint = match ty {
            WireType::Constraint { min, max, .. } => Some((*min, *max)),
            _ => None,
        };
        if tail == Tail::String && constraint.is_none() {
            return self.use_symbol("readTailString").into();
        }
        let key = if constraint.is_some() { label } else { "" };
        let (id, build) = self.reserve(Op::Read, scope, format!("tail:{ty:?}:{tail:?}:{key}"));
        let f = format!("__read{id}");
        if build {
            let mut out = format!("function {f}(r: Cursor): unknown {{\n");
            let count = match tail {
                Tail::String => "r.end - r.pos".to_owned(),
                Tail::Strings(limit) => {
                    let count = self.use_symbol("tailStringsCount");
                    format!("{count}(r, {})", js_option_usize(limit))
                }
                Tail::FixedItems(width) => {
                    let count = self.use_symbol("tailArrayCount");
                    format!("{count}(r, {width})")
                }
            };
            let count = if let Some((min, max)) = constraint {
                self.use_symbol("validateRange");
                writeln!(out, "  const count = {count};").unwrap();
                call(
                    &mut out,
                    2,
                    "",
                    "validateRange",
                    &["count", &js_option_f64(min), &js_option_f64(max), label],
                    ";",
                );
                "count"
            } else {
                &count
            };
            match tail {
                Tail::String => {
                    let read = self.use_symbol("readTailString");
                    writeln!(out, "  return {read}(r);").unwrap();
                }
                Tail::Strings(_) => {
                    let read = self.use_symbol("readTailStrings");
                    call(&mut out, 2, "return ", read, &["r", count], ";");
                }
                Tail::FixedItems(_) => {
                    let WireType::Array { item, .. } = ty.unwrap_constraints() else {
                        unreachable!("fixedItems tail must wrap an array");
                    };
                    // Only the general object-array reader needs a table.
                    // Positive fixed-width elements cannot contain an intern index.
                    if typed_array(item).is_none()
                        && !matches!(
                            item.as_ref(),
                            WireType::Record { wire, current }
                                if wire == current
                                    && self.fixed_layout(self.record_id(scope, wire)).is_some()
                        )
                    {
                        self.use_symbol("emptyTable");
                        out.push_str("  const table = emptyTable;\n");
                    }
                    self.read_array(&mut out, scope, item, count);
                }
            }
            out.push_str("}\n");
            self.functions[id] = out;
        }
        f
    }

    pub(super) fn skip_tail(&mut self, tail: Tail) -> String {
        match tail {
            Tail::String => "r.pos = r.end;".into(),
            Tail::Strings(limit) => {
                let skip = self.use_symbol("skipTailStrings");
                format!("{skip}(r, {});", js_option_usize(limit))
            }
            Tail::FixedItems(width) => {
                let count = self.use_symbol("tailArrayCount");
                let take = self.use_symbol("takeBytes");
                format!("{take}(r, {count}(r, {width}) * {width});")
            }
        }
    }

    pub(super) fn write_tail(
        &mut self,
        out: &mut String,
        indent: usize,
        scope: usize,
        ty: &WireType,
        tail: Tail,
        value: &str,
    ) {
        match tail {
            Tail::String => {
                let write = self.use_symbol("writeTailString");
                call(out, indent, "", write, &["w", value], ";");
            }
            Tail::Strings(limit) => {
                let write = self.use_symbol("writeTailStrings");
                call(
                    out,
                    indent,
                    "",
                    write,
                    &["w", value, &js_option_usize(limit)],
                    ";",
                );
            }
            Tail::FixedItems(_) => {
                let ty = ty.unwrap_constraints();
                let (id, build) = self.reserve(Op::Write, scope, format!("tail:{ty:?}"));
                let f = format!("__write{id}");
                if build {
                    let mut out = format!(
                        "function {f}(w: WriteCursor, value: unknown, table: WriteTable): void {{\n"
                    );
                    self.write_array(&mut out, scope, ty, true);
                    out.push_str("}\n");
                    self.functions[id] = out;
                }
                call(out, indent, "", &f, &["w", value, "table"], ";");
            }
        }
    }

    fn write_array(&mut self, out: &mut String, scope: usize, ty: &WireType, omit_count: bool) {
        let (is_delta, item, count) = match ty {
            WireType::Array { item, count } => (false, item.as_ref(), *count),
            WireType::Delta { item, count } => (true, item.as_ref(), *count),
            _ => unreachable!("write_array called on {ty:?}"),
        };
        if omit_count {
            self.use_symbol("sequence");
            out.push_str("  const items = sequence(value);\n");
        } else {
            self.use_symbol("arrayItems");
            writeln!(
                out,
                "  const items = arrayItems(w, value, {});",
                js_option_usize(count)
            )
            .unwrap();
        }
        if is_delta {
            self.use_symbol("encodeDelta");
            let primitive = item.as_primitive().unwrap();
            writeln!(out, "  encodeDelta(w, \"{primitive}\", items);").unwrap();
        } else if item.is_primitive("varint32") {
            self.use_symbol("writeVarint32Array");
            out.push_str("  writeVarint32Array(w, items);\n");
        } else {
            if let Some(ctor) = typed_array(item) {
                self.use_symbol("writePacked");
                writeln!(out, "  if (writePacked(w, value, {ctor})) return;").unwrap();
            }
            out.push_str("  for (let i = 0; i < items.length; i++) {\n");
            self.write_value(out, 4, scope, item, "items[i]", false);
            out.push_str("  }\n");
        }
    }

    pub(super) fn skip_statement(
        &mut self,
        scope: usize,
        ty: &WireType,
        historical: bool,
    ) -> String {
        if let Some((_, width)) = fixed_scalar(ty) {
            self.use_symbol("takeBytes");
            return format!("takeBytes(r, {width});");
        }
        match ty.as_primitive() {
            Some("string") => {
                self.use_symbol("takeBytes");
                let read = self.use_symbol("readLength");
                return format!("takeBytes(r, {read}(r));");
            }
            Some("intern") => {
                let read = self.use_symbol("readLength");
                return format!("{read}(r);");
            }
            Some("varint32" | "varint64") => {
                let name = self.use_symbol(scalar_reader(ty).unwrap());
                return format!("{name}(r);");
            }
            _ => {}
        }
        match ty {
            WireType::Bytes(width)
            | WireType::Bits {
                wire_width: width, ..
            }
            | WireType::VFloat { width, .. } => {
                self.use_symbol("takeBytes");
                format!("takeBytes(r, {width});")
            }
            WireType::Enum { width, .. } => {
                self.use_symbol("takeBytes");
                format!("takeBytes(r, {width});")
            }
            WireType::Boxed(inner) | WireType::Constraint { inner, .. } => {
                self.skip_statement(scope, inner, historical)
            }
            WireType::Record { wire, .. } => {
                let skip = self.skip_layout(self.record_id(scope, wire));
                format!("{skip}(r);")
            }
            WireType::Import { alias, version } => {
                let (scope, version) = self.imported(scope, alias, *version);
                let skip = self.skip_root(scope, version);
                format!("{skip}(r);")
            }
            _ => {
                let skip = self.skip_op(scope, ty, historical);
                format!("{skip}(r);")
            }
        }
    }

    fn skip_op(&mut self, scope: usize, ty: &WireType, historical: bool) -> String {
        let (id, build) = self.reserve(Op::Skip, scope, format!("value:{historical}:{ty:?}"));
        let f = format!("__skip{id}");
        if !build {
            return f;
        }
        let mut out = format!("function {f}(r: Cursor): void {{\n");
        match ty {
            WireType::Optional(inner) => {
                self.use_symbol("readByte");
                let skip = self.skip_statement(scope, inner, historical);
                writeln!(out, "  if (readByte(r)) {skip}").unwrap();
            }
            WireType::Union { width, .. } => {
                self.use_symbol("takeBytes");
                let read = self.use_symbol("readLength");
                writeln!(out, "  takeBytes(r, {width});\n  takeBytes(r, {read}(r));").unwrap();
            }
            WireType::Tuple(items) => {
                for item in items {
                    let skip = self.skip_statement(scope, item, false);
                    writeln!(out, "  {skip}").unwrap();
                }
            }
            WireType::Delta { count, .. } => {
                self.use_symbol("skipDelta");
                let count = self.array_count(*count);
                writeln!(out, "  skipDelta(r, {count});").unwrap();
            }
            WireType::Array { item, count } => {
                self.skip_collection(&mut out, scope, item, None, *count);
            }
            WireType::Map { key, value, count } => {
                self.skip_collection(&mut out, scope, key, Some(value), *count);
            }
            _ => unreachable!("unhandled TypeScript skip for {ty:?}"),
        }
        out.push_str("}\n");
        self.functions[id] = out;
        f
    }

    fn skip_collection(
        &mut self,
        out: &mut String,
        scope: usize,
        item: &WireType,
        map_value: Option<&WireType>,
        count: Option<usize>,
    ) {
        let count = self.array_count(count);
        if map_value.is_none()
            && let Some(ctor) = typed_array(item)
        {
            self.use_symbol("takeBytes");
            writeln!(out, "  takeBytes(r, {count} * {ctor}.BYTES_PER_ELEMENT);").unwrap();
            return;
        }
        self.use_symbol("limitCollection");
        writeln!(out, "  const count = {count};\n  limitCollection(count);").unwrap();
        if map_value.is_none()
            && let WireType::Record { wire, .. } = item
            && let Some(width) = self.fixed_layout(self.record_id(scope, wire))
        {
            self.use_symbol("takeBytes");
            writeln!(out, "  takeBytes(r, count * {width});").unwrap();
            return;
        }
        out.push_str("  for (let i = 0; i < count; i++) {\n");
        let skip = self.skip_statement(scope, item, false);
        writeln!(out, "    {skip}").unwrap();
        if let Some(value) = map_value {
            let skip = self.skip_statement(scope, value, false);
            writeln!(out, "    {skip}").unwrap();
        }
        out.push_str("  }\n");
    }
}
