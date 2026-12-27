use super::super::literals::emit_record;
use super::super::plan::{FieldPlan, WireType};
use super::{Op, Program, call, literal, put};
use crate::core::types::{WireSize, primitive_info};
use std::fmt::Write;

pub(super) struct Field<'a> {
    pub(super) spec: &'a FieldPlan,
    pub(super) ty: &'a WireType,
    pub(super) bit: Option<usize>,
}

pub(super) fn fixed_scalar(ty: &WireType) -> Option<(&'static str, usize)> {
    let info = primitive_info(ty.as_primitive()?)?;
    match info.wire_size {
        WireSize::Fixed(w) => Some((info.typescript_reader?, w)),
        WireSize::Variable => None,
    }
}

fn uses_data_view(ty: &WireType) -> bool {
    matches!(ty.as_primitive(), Some("u64" | "i64" | "f32" | "f64"))
}

fn emit_fixed_read_with_view(out: &mut String, ty: &WireType, index: usize, start: usize, offset: usize, view: Option<&str>) {
    let (acc, _) = fixed_scalar(ty).unwrap();
    let pos = |o: usize| {
        if o == 0 { format!("p{start}") } else { format!("p{start} + {o}") }
    };
    let b = |i| format!("r.data[{}]!", pos(offset + i));
    let b0 = b(0);
    match ty.as_primitive().unwrap() {
        "u8" => put!(out, "  const v{index} = {b0};"),
        "i8" => put!(out, "  const v{index} = ({b0} << 24) >> 24;"),
        "bool" => put!(out, "  const v{index} = {b0} !== 0;"),
        "u16" => put!(out, "  const v{index} = {b0} | ({} << 8);", b(1)),
        "i16" => put!(out, "  const v{index} = (({b0} | ({} << 8)) << 16) >> 16;", b(1)),
        "i32" | "u32" => {
            let (open, pad, close) = if ty.is_primitive("u32") { ("(", "  ", ") >>>\n    0;") } else { ("", "", ";") };
            put!(
                out,
                "  const v{index} =\n    {open}{b0} |\n    {pad}({} << 8) |\n    {pad}({} << 16) |\n    {pad}({} << 24){close}",
                b(1),
                b(2),
                b(3)
            );
        }
        _ => put!(out, "  const v{index} = {}.{acc}({}, true);", view.unwrap_or("cursorView(r)"), pos(offset)),
    }
}

pub(super) fn members(fields: &[FieldPlan]) -> Vec<Field<'_>> {
    let mut bits = 0;
    fields
        .iter()
        .map(|spec| match &spec.ty {
            WireType::Optional(inner) => {
                let b = bits;
                bits += 1;
                Field { spec, ty: inner, bit: Some(b) }
            }
            ty => Field { spec, ty, bit: None },
        })
        .collect()
}

pub(super) fn bitmap(fields: &[Field<'_>]) -> usize {
    fields.iter().filter(|f| f.bit.is_some()).count().div_ceil(8)
}

fn layout_key(fields: &[FieldPlan], names: bool, bounded: bool) -> String {
    let mut key = String::new();
    for f in fields {
        if names {
            write!(key, "{:?}:", f.name).unwrap();
        }
        write!(key, "{:?}:{};", f.ty, f.cast).unwrap();
        if bounded && let Some(t) = f.tail {
            write!(key, "{t:?}").unwrap();
        }
    }
    key
}

fn inline_write_width(ty: &WireType) -> Option<(&'static str, usize)> {
    let kind = ty.as_primitive()?;
    if matches!(kind, "i64" | "u64") {
        return None;
    }
    Some((kind, fixed_scalar(ty)?.1))
}

impl Program<'_> {
    pub(super) fn fixed_layout(&self, layout: usize) -> Option<usize> {
        self.layouts[layout].fields.iter().map(|f| fixed_scalar(&f.ty).map(|(_, w)| w)).sum::<Option<usize>>().filter(|&w| w > 0)
    }

    pub(super) fn emit_fixed_read_block(&mut self, out: &mut String, tys: &[WireType], start: usize, view_name: &str) {
        let view = (tys.iter().filter(|t| uses_data_view(t)).count() >= 2).then(|| {
            self.use_symbol("cursorView");
            put!(out, "  const {view_name} = cursorView(r);");
            view_name
        });
        let mut off = 0;
        for (i, ty) in tys.iter().enumerate() {
            if view.is_none() && uses_data_view(ty) {
                self.use_symbol("cursorView");
            }
            emit_fixed_read_with_view(out, ty, start + i, start, off, view);
            off += fixed_scalar(ty).unwrap().1;
        }
    }

    pub(super) fn emit_fixed(&mut self, out: &mut String, ty: &WireType, i: usize, start: usize, off: usize) {
        if uses_data_view(ty) {
            self.use_symbol("cursorView");
        }
        emit_fixed_read_with_view(out, ty, i, start, off, None);
    }

    pub(super) fn read_fixed_layout(&mut self, layout: usize) -> String {
        let (scope, fields) = (self.layouts[layout].scope, self.layouts[layout].fields);
        self.define(
            Op::Read,
            scope,
            format!("fixed:{}", layout_key(fields, true, false)),
            "__read",
            "(r: Cursor, p0: number): Obj",
            |p, out| {
                let tys: Vec<_> = fields.iter().map(|f| f.ty.clone()).collect();
                p.emit_fixed_read_block(out, &tys, 0, "view");
                emit_record(out, fields);
            },
        )
    }

    pub(super) fn read_layout(&mut self, layout: usize, historical: bool, bounded: bool) -> String {
        let (scope, checks, fields) = (self.layouts[layout].scope, self.layouts[layout].checks && !historical, self.layouts[layout].fields);
        self.define(
            Op::Read,
            scope,
            format!("layout:{checks}:{}", layout_key(fields, true, bounded)),
            "__read",
            "(r: Cursor, table: ReadTable): Obj",
            |p, out| {
                if let Some(w) = p.fixed_layout(layout) {
                    p.use_symbol("takeBytes");
                    let read = p.read_fixed_layout(layout);
                    return put!(out, "  return {read}(r, takeBytes(r, {w}));");
                }
                let lfields = members(fields);
                let header = bitmap(&lfields);
                if header > 0 {
                    p.use_symbol("takeBytes");
                    put!(out, "  const header = takeBytes(r, {header});");
                }
                let mut idx = 0;
                while idx < fields.len() {
                    let run: Vec<_> = lfields[idx..]
                        .iter()
                        .take_while(|f| f.bit.is_none() && fixed_scalar(f.ty).is_some())
                        .map(|f| f.ty.clone())
                        .collect();
                    if !run.is_empty() {
                        let w: usize = run.iter().map(|t| fixed_scalar(t).unwrap().1).sum();
                        p.use_symbol("takeBytes");
                        put!(out, "  const p{idx} = takeBytes(r, {w});");
                        p.emit_fixed_read_block(out, &run, idx, &format!("view{idx}"));
                        idx += run.len();
                        continue;
                    }
                    let f = &lfields[idx];
                    let (read, args) = p.member_reader(scope, f, bounded, f.spec.cast);
                    let val = checks && (!bounded || f.spec.tail.is_none()) && p.has_validation(f.ty);
                    if let Some(bit) = f.bit {
                        let pos = if bit / 8 == 0 { "header".into() } else { format!("header + {}", bit / 8) };
                        let pres = format!("(r.data[{pos}]! & {}) !== 0", 1 << (bit % 8));
                        let expr = format!("{read}({})", args.join(", "));
                        let cond = format!("{pres} ? {expr} : null;");
                        let line = format!("  const v{idx} = {cond}");
                        if line.chars().count() <= 80 {
                            put!(out, "{line}");
                        } else if cond.chars().count() + 4 <= 80 {
                            put!(out, "  const v{idx} =\n    {cond}");
                        } else {
                            put!(out, "  const v{idx} =\n    {pres}\n      ? {expr}\n      : null;");
                        }
                        if val {
                            p.validate(out, 2, &fields[idx].ty, &format!("v{idx}"), &literal(f.spec));
                        }
                    } else {
                        super::emit_call(out, 2, &format!("const v{idx} = {read}"), args);
                        if val {
                            p.validate(out, 2, f.ty, &format!("v{idx}"), &literal(f.spec));
                        }
                    }
                    idx += 1;
                }
                emit_record(out, fields);
            },
        )
    }

    pub(super) fn write_layout(&mut self, layout: usize, historical: bool, bounded: bool) -> String {
        let (scope, checks, raw_fields) =
            (self.layouts[layout].scope, self.layouts[layout].checks && !historical, self.layouts[layout].fields);
        self.imports.extend(["type WriteCursor", "type WriteTable"]);
        let (id, build) = self.reserve(Op::Write, scope, format!("layout:{checks}:{}", layout_key(raw_fields, true, bounded)));
        let f = format!("__write{id}");
        if !build {
            return f;
        }
        let fields = members(raw_fields);
        if fields.is_empty() {
            self.functions[id] = format!("function {f}(w: WriteCursor, value: Obj, table: WriteTable): void {{}}\n");
            return f;
        }
        let mut out = format!("function {f}(w: WriteCursor, value: Obj, table: WriteTable): void {{\n");
        let header = bitmap(&fields);
        if header > 0 {
            self.use_symbol("takeWriteZero");
            put!(&mut out, "  const header = takeWriteZero(w, {header});");
        }
        let mut i = 0;
        while i < fields.len() {
            let run = fields[i..]
                .iter()
                .take_while(|f| f.bit.is_none() && !(bounded && f.spec.tail.is_some()) && inline_write_width(f.ty).is_some())
                .count();
            if run >= 2 {
                let batch: Vec<_> = fields[i..i + run]
                    .iter()
                    .map(|f| {
                        let (k, w) = inline_write_width(f.ty).unwrap();
                        (k, format!("value[{}]", literal(f.spec)), w)
                    })
                    .collect();
                self.emit_write_fixed_fields(&mut out, i, &batch);
                i += run;
                continue;
            }
            let field = &fields[i];
            let (v, key) = (format!("v{i}"), literal(field.spec));
            put!(&mut out, "  const {v} = value[{key}];");
            let ind = if let Some(bit) = field.bit {
                put!(&mut out, "  if ({v} != null) {{\n    w.data[header + {}]! |= {};", bit / 8, 1 << (bit % 8));
                4
            } else {
                2
            };
            if checks {
                self.validate(&mut out, ind, field.ty, &v, &key);
            }
            if bounded && let Some(tail) = field.spec.tail {
                self.write_tail(&mut out, ind, scope, field.ty, tail, &v);
            } else {
                self.write_value(&mut out, ind, scope, field.ty, &v, field.spec.cast);
            }
            if field.bit.is_some() {
                out.push_str("  }\n");
            }
            i += 1;
        }
        out.push_str("}\n");
        self.functions[id] = out;
        f
    }

    pub(super) fn write_fixed_span<'a>(&mut self, out: &mut String, fields: impl Iterator<Item = (&'a WireType, String)>) -> bool {
        let Some(items) = fields.map(|(ty, e)| inline_write_width(ty).map(|(k, w)| (k, e, w))).collect::<Option<Vec<_>>>() else {
            return false;
        };
        if items.len() < 2 {
            return false;
        }
        self.emit_write_fixed_fields(out, 0, &items);
        true
    }

    fn emit_write_fixed_fields(&mut self, out: &mut String, base: usize, fields: &[(&'static str, String, usize)]) {
        self.use_symbol("takeWrite");
        let suf = if base == 0 { String::new() } else { base.to_string() };
        let (sv, dv, vv) = (format!("start{suf}"), format!("data{suf}"), format!("view{suf}"));
        let width: usize = fields.iter().map(|(_, _, w)| w).sum();
        put!(out, "  const {sv} = takeWrite(w, {width});");
        if fields.iter().any(|(k, _, _)| !matches!(*k, "f32" | "f64")) {
            put!(out, "  const {dv} = w.data;");
        }
        if fields.iter().any(|(k, _, _)| matches!(*k, "f32" | "f64")) {
            self.use_symbol("writeView");
            put!(out, "  const {vv} = writeView(w);");
        }
        let mut off = 0;
        for (idx, &(kind, ref expr, w)) in fields.iter().enumerate() {
            let v = format!("v{}", base + idx);
            let pos = |o: usize| {
                if o == 0 { sv.clone() } else { format!("{sv} + {o}") }
            };
            put!(out, "  const {v} = {expr};");
            let emit_chk = |out: &mut String, ty: &str| {
                let s = format!("  if (typeof {v} !== \"{ty}\") throw new TypeError(\"Expected a Pojoc {ty}\");");
                if s.len() <= 80 {
                    put!(out, "{s}");
                } else {
                    put!(out, "  if (typeof {v} !== \"{ty}\")\n    throw new TypeError(\"Expected a Pojoc {ty}\");");
                }
            };
            match kind {
                "bool" => {
                    emit_chk(out, "boolean");
                    put!(out, "  {dv}[{}] = {v} ? 1 : 0;", pos(off));
                }
                "f32" | "f64" => {
                    emit_chk(out, "number");
                    let setter = if kind == "f32" { "setFloat32" } else { "setFloat64" };
                    call!(out, 2, format!("{vv}.{setter}"); pos(off), v, "true");
                }
                _ => {
                    self.use_symbol("invalid");
                    let cond = match kind {
                        "u8" => format!("({v} & 0xff) !== {v}"),
                        "i8" => format!("({v} << 24) >> 24 !== {v}"),
                        "u16" => format!("({v} & 0xffff) !== {v}"),
                        "i16" => format!("({v} << 16) >> 16 !== {v}"),
                        "u32" => format!("{v} >>> 0 !== {v}"),
                        _ => format!("({v} | 0) !== {v}"),
                    };
                    put!(out, "  if (typeof {v} !== \"number\" || {cond})\n    invalid(\"Integer out of range for {kind}\");");
                    match w {
                        1 => put!(out, "  {dv}[{}] = {v};", pos(off)),
                        2 => put!(out, "  {dv}[{}] = {v};\n  {dv}[{}] = {v} >>> 8;", pos(off), pos(off + 1)),
                        _ => {
                            self.use_symbol("writeU32At");
                            put!(out, "  writeU32At({dv}, {}, {v});", pos(off));
                        }
                    }
                }
            }
            off += w;
        }
    }

    pub(super) fn skip_layout(&mut self, layout: usize) -> String {
        let (scope, fields) = (self.layouts[layout].scope, self.layouts[layout].fields);
        let (id, build) = self.reserve(Op::Skip, scope, format!("layout:{}", layout_key(fields, false, false)));
        let f = format!("__skip{id}");
        if !build {
            return f;
        }
        if fields.is_empty() {
            self.functions[id] = format!("function {f}(r: Cursor): void {{}}\n");
            return f;
        }
        let mut out = format!("function {f}(r: Cursor): void {{\n");
        if let Some(w) = self.fixed_layout(layout) {
            self.use_symbol("takeBytes");
            put!(&mut out, "  takeBytes(r, {w});");
        } else {
            let lfields = members(fields);
            let h = bitmap(&lfields);
            if h > 0 {
                self.imports.extend(["hasField", "takeBytes"]);
                put!(&mut out, "  const header = takeBytes(r, {h});");
            }
            for field in &lfields {
                self.skip_member(&mut out, 2, scope, field, false);
            }
        }
        out.push_str("}\n");
        self.functions[id] = out;
        f
    }

    pub(super) fn member_read_args(&self, field: &Field<'_>, bounded: bool) -> &'static [&'static str] {
        if bounded && field.spec.tail.is_some() { &["r"] } else { self.read_args(field.ty) }
    }

    pub(super) fn member_reader(
        &mut self,
        scope: usize,
        field: &Field<'_>,
        bounded: bool,
        historical: bool,
    ) -> (String, &'static [&'static str]) {
        let read = if bounded && let Some(tail) = field.spec.tail {
            self.tail_reader(scope, field.ty, tail, &literal(field.spec))
        } else {
            self.reader(scope, field.ty, historical)
        };
        (read, self.member_read_args(field, bounded))
    }

    pub(super) fn skip_member(&mut self, out: &mut String, ind: usize, scope: usize, field: &Field<'_>, bounded: bool) {
        let skip = if bounded && let Some(tail) = field.spec.tail {
            self.skip_tail(tail)
        } else {
            self.skip_statement(scope, field.ty, field.spec.cast)
        };
        if let Some(bit) = field.bit {
            self.use_symbol("hasField");
            let line = format!("{:ind$}if (hasField(r, header, {bit})) {skip}", "");
            if line.len() <= 80 {
                put!(out, "{line}");
            } else {
                put!(out, "{:ind$}if (hasField(r, header, {bit}))\n  {:ind$}{skip}", "", "");
            }
        } else {
            put!(out, "{:ind$}{skip}", "");
        }
    }
}
