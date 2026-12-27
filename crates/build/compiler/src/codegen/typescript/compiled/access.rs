use super::super::literals::{data_key, emit_bracket_list, emit_type_union};
use super::super::plan::{FieldPlan, TsDefault, WireType};
use super::records::{Field, bitmap, fixed_scalar, members};
use super::{Op, Program, call, emit_call, literal, put};
use crate::schema::ir::layout::Tail;
use std::fmt::Write;

pub(super) struct Access<'a> {
    pub(super) fields: Vec<Field<'a>>,
    pub(super) offsets: Vec<usize>,
    pub(super) width: usize,
}

impl<'a> Access<'a> {
    pub(super) fn new(fields: &'a [FieldPlan]) -> Self {
        let fields = members(fields);
        let mut width = 0;
        let offsets = fields
            .iter()
            .map_while(|f| {
                if f.bit.is_some() {
                    return None;
                }
                let (_, size) = fixed_scalar(f.ty)?;
                let off = width;
                width += size;
                Some(off)
            })
            .collect();
        Self { fields, offsets, width }
    }
}

impl Program<'_> {
    pub(super) fn emit_access(&mut self, out: &mut String, layout: usize, intern: bool, compact: bool) {
        self.imports.extend(["invalid", "type FieldScan"]);
        let fields = self.layouts[layout].fields;
        let has_proto = fields.iter().any(|f| f.name == "__proto__");
        if has_proto {
            self.use_symbol("setField");
        }
        let access = Access::new(fields);
        self.access_layout(layout);

        out.push_str("\n// Partial field access.\n\n");
        let names: Vec<_> = fields.iter().map(literal).collect();
        emit_bracket_list(out, 0, "const __fields = ", &names, ";");

        let versions: Vec<_> = self
            .roots
            .iter()
            .filter_map(|(&(s, v), &old)| (s == self.layouts[layout].scope && old != layout).then_some((v, old)))
            .collect();
        let has_history = !versions.is_empty();
        let direct = !intern && !has_history && (1..=2).contains(&fields.len()) && fields.len() - access.offsets.len() <= 1;
        if !direct {
            out.push_str("\nfunction __view(r: Envelope) {\n");
            if has_history {
                out.push_str("  if (r.version !== version) {\n    switch (r.version) {\n");
                for (ver, old) in versions {
                    put!(out, "      case {ver}n:\n        return {}(r);", self.historical_view(old, layout, ver));
                }
                out.push_str("    }\n  }\n");
            }
            self.write_field_view(out, layout, &access, intern, "return ");
            out.push_str("}\n");
        }

        self.emit_view_class(out, layout, &access, direct);
        out.push_str("\nexport function open(input: Input, offset = 0): Readonly<__Current> {\n  const r = __openFrame(input, offset);\n  return new __View(r) as unknown as Readonly<__Current>;\n}\n");
        self.emit_select(out, layout, &access, intern, has_history, has_proto);
        self.emit_seek(out, layout, intern, compact);
        self.emit_row_access(out, layout, &access, intern);
    }

    fn emit_select(&mut self, out: &mut String, layout: usize, access: &Access, intern: bool, has_history: bool, has_proto: bool) {
        out.push_str("\nexport function select<K extends keyof __Current & string>(keys: readonly K[]) {\n  const selected: number[] = [];\n  for (const key of new Set(keys)) {\n    const index = __fields.indexOf(key);\n    if (index < 0) invalid(`Unknown Pojoc field ${key}`);\n    selected.push(index);\n  }\n  if (selected.length > 1) selected.sort((a, b) => a - b);\n  if (selected.length === 0) {\n    return function projectFields(\n      input: Input,\n      offset = 0,\n    ): Pick<__Current, K> {\n      __openFrame(input, offset);\n      return {} as Pick<__Current, K>;\n    };\n  }\n  return function projectFields(input: Input, offset = 0): Pick<__Current, K> {\n    const r = __openFrame(input, offset);\n    const result: Obj = {};\n");
        let assign = |k: &str, e: &str| {
            if has_proto { format!("setField(result, {k}, {e});") } else { format!("result[{k}] = {e};") }
        };
        if has_history {
            let stmt = assign("__fields[index]!", "read(index)");
            let line = format!("      for (const index of selected) {stmt}");
            put!(
                out,
                "    if (r.version !== version) {{\n      const read = __view(r);\n{}\n      return result as Pick<__Current, K>;\n    }}",
                if line.len() <= 80 { line } else { format!("      for (const index of selected)\n        {stmt}") }
            );
        }
        let table = if intern {
            self.imports.insert("readTableOffsets");
            "readTableOffsets(r)"
        } else {
            self.use_symbol("emptyTable")
        };
        self.use_symbol("startFields");
        let (width, fixed) = (access.width, access.offsets.len());
        call!(out, 4, "const scan = startFields"; "r", table, bitmap(&access.fields), width);
        if fixed == 1 && access.fields.len() <= 2 {
            put!(
                out,
                "    for (const index of selected) {{\n      const key = __fields[index]!;\n      r.pos = scan.start + (index === 0 ? 0 : {width});"
            );
        } else {
            self.access_offset(layout, access);
            self.access_skip(layout, access);
            put!(
                out,
                "    let nextTail = {fixed};\n    for (const index of selected) {{\n      const key = __fields[index]!;\n      const fixed = __offsets{layout}[index] ?? -1;\n      if (fixed >= 0) r.pos = scan.start + fixed;\n      else {{\n        if (nextTail === {fixed}) r.pos = scan.start + {width};\n        for (; nextTail < index; nextTail++) __skipField{layout}(scan, nextTail);\n        nextTail = index + 1;\n      }}"
            );
        }
        put!(
            out,
            "      {}\n    }}\n    return result as Pick<__Current, K>;\n  }};\n}}",
            assign("key", &format!("__get{layout}(scan, index)"))
        );
    }

    fn emit_view_class(&mut self, out: &mut String, layout: usize, access: &Access, direct: bool) {
        if direct {
            self.use_symbol("emptyTable");
            out.push_str("\nconst __unset = Symbol();\n\nclass __View {\n");
            for i in 0..access.fields.len() {
                put!(out, "  #value{i}: unknown = __unset;");
            }
            put!(
                out,
                "  #frame: Envelope;\n  #scan: FieldScan | undefined;\n\n  constructor(r: Envelope) {{\n    this.#frame = r;\n  }}\n\n  #read(index: number, offset: number): unknown {{\n    const r = this.#frame;\n    let scan = this.#scan;\n    if (scan === undefined) {{\n      const header = r.pos;\n      const start = header + {};\n      if (start + {} > r.end) invalid(\"Unexpected end of Pojoc payload\");\n      scan = this.#scan = {{ r, header, start, table: emptyTable }};\n    }}\n    r.pos = scan.start + offset;\n    return __get{layout}(scan, index);\n  }}",
                bitmap(&access.fields),
                access.width
            );
        } else {
            out.push_str("\nclass __View {\n  #read: (index: number) => unknown;\n\n  constructor(r: Envelope) {\n    this.#read = __view(r);\n  }\n");
        }
        for (i, field) in access.fields.iter().enumerate() {
            let key = if field.spec.name == "constructor" { r#"["constructor"]"#.into() } else { data_key(&field.spec.name) };
            put!(out, "\n  get {key}() {{");
            if direct {
                let off = access.offsets.get(i).copied().unwrap_or(access.width);
                put!(
                    out,
                    "    const value = this.#value{i};\n    return value === __unset ? (this.#value{i} = this.#read({i}, {off})) : value;"
                );
            } else {
                put!(out, "    return this.#read({i});");
            }
            out.push_str("  }\n");
        }
        out.push_str("}\n");
    }

    fn write_field_view(&mut self, out: &mut String, layout: usize, access: &Access<'_>, intern: bool, prefix: &str) {
        self.use_symbol("fieldView");
        self.access_offset(layout, access);
        self.access_skip(layout, access);
        call!(out, 2, format!("{prefix}fieldView"); "r", intern, bitmap(&access.fields), access.width, access.offsets.len(), format!("__offsets{layout}"), format!("__skipField{layout}"), format!("__get{layout}"));
    }

    fn historical_view(&mut self, wire: usize, current: usize, version: u64) -> String {
        let (scope, source, cur) = (self.layouts[wire].scope, self.layouts[wire].fields, self.layouts[current].fields);
        self.define(Op::Read, scope, format!("view:{wire}"), "__view", "(r: Cursor)", |p, out| {
            let access = Access::new(source);
            if cur.iter().any(|f| source.iter().any(|o| o.id == f.id && !(o.cast && f.lazy))) {
                p.access_layout(wire);
                let intern = p.root(scope, version).intern;
                p.write_field_view(out, wire, &access, intern, "const read = ");
            }
            p.use_symbol("cacheFields");
            out.push_str("  return cacheFields((index) => {\n    switch (index) {\n");
            for (i, target) in cur.iter().enumerate() {
                put!(out, "      case {i}: {{");
                let val = match source.iter().enumerate().find(|(_, o)| o.id == target.id) {
                    Some((_, o)) if o.cast && target.lazy => p.default_expr(scope, &target.ty, &TsDefault::Null),
                    Some((off, o)) if o.ty != target.ty || o.cast => {
                        format!("{}(read({off}))", p.adapt(scope, &o.ty, &target.ty, false))
                    }
                    Some((off, _)) => format!("read({off})"),
                    None => p.default_expr(scope, &target.ty, &target.default),
                };
                if p.has_validation(&target.ty) {
                    put!(out, "        const value = {val};");
                    p.validate(out, 8, &target.ty, "value", &literal(target));
                    out.push_str("        return value;\n      }\n");
                } else {
                    put!(out, "        return {val};\n      }}");
                }
            }
            out.push_str("    }\n    return invalid(\"Invalid Pojoc field index\");\n  });\n");
        })
    }

    fn access_offset(&mut self, layout: usize, access: &Access) {
        let (id, build) = self.reserve(Op::Read, self.layouts[layout].scope, format!("offset:{layout}"));
        if !build {
            return;
        }
        let mut out = String::new();
        let vals: Vec<_> = access.offsets.iter().map(usize::to_string).collect();
        emit_bracket_list(&mut out, 0, &format!("const __offsets{layout}: readonly number[] = "), &vals, ";");
        self.functions[id] = out;
    }

    fn access_skip(&mut self, layout: usize, access: &Access) {
        let scope = self.layouts[layout].scope;
        let (id, build) = self.reserve(Op::Skip, scope, format!("access:{layout}"));
        if !build {
            return;
        }
        let (fixed, last) = (access.offsets.len(), access.fields.len().saturating_sub(1));
        if fixed >= last {
            self.functions[id] = format!("function __skipField{layout}(scan: FieldScan, index: number): void {{}}\n");
            return;
        }
        let tail = &access.fields[fixed..last];
        let binds = if tail.iter().any(|f| f.bit.is_some()) { "r, header" } else { "r" };
        let mut out = format!(
            "function __skipField{layout}(scan: FieldScan, index: number): void {{\n  const {{ {binds} }} = scan;\n  switch (index) {{\n"
        );
        for (off, f) in tail.iter().enumerate() {
            put!(&mut out, "    case {}:", fixed + off);
            self.skip_member(&mut out, 6, scope, f, true);
            out.push_str("      return;\n");
        }
        out.push_str("  }\n}\n");
        self.functions[id] = out;
    }

    fn access_layout(&mut self, layout: usize) {
        let scope = self.layouts[layout].scope;
        let (id, build) = self.reserve(Op::Read, scope, format!("access:{layout}"));
        if !build {
            return;
        }
        let access = Access::new(self.layouts[layout].fields);
        let mut out = format!("function __get{layout}(scan: FieldScan, index: number): unknown {{\n");
        if !access.fields.is_empty() {
            let mut binds = vec!["r"];
            if access.fields.iter().any(|f| self.member_read_args(f, true).contains(&"table")) {
                binds.push("table");
            }
            if access.fields.iter().any(|f| f.bit.is_some()) {
                binds.push("header");
            }
            put!(&mut out, "  const {{ {} }} = scan;\n  switch (index) {{", binds.join(", "));
            for (i, f) in access.fields.iter().enumerate() {
                let check = f.spec.tail.is_none() && self.has_validation(f.ty);
                put!(&mut out, "    case {i}:{}", if check { " {" } else { "" });
                if let Some(bit) = f.bit {
                    self.use_symbol("hasField");
                    put!(&mut out, "      if (!hasField(r, header, {bit})) return null;");
                }
                let (read, args) = self.member_reader(scope, f, true, f.spec.cast);
                emit_call(&mut out, 6, &format!("{}{read}", if check { "const value = " } else { "return " }), args);
                if check {
                    self.validate(&mut out, 6, f.ty, "value", &literal(f.spec));
                    out.push_str("      return value;\n    }\n");
                }
            }
            out.push_str("  }\n");
        }
        out.push_str("  return invalid(\"Invalid Pojoc field index\");\n}\n");
        self.functions[id] = out;
    }

    fn emit_row_access(&mut self, out: &mut String, layout: usize, access: &Access<'_>, intern: bool) {
        let scope = self.layouts[layout].scope;
        let rows: Vec<_> = access
            .fields
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                if f.bit.is_some() || f.spec.cast {
                    return None;
                }
                let WireType::Array { item, count } = f.ty else {
                    return None;
                };
                let WireType::Record { wire, current } = item.as_ref() else {
                    return None;
                };
                if wire != current {
                    return None;
                }
                let rec = self.record_id(scope, current);
                Some((i, f, *count, rec, self.fixed_layout(rec)?))
            })
            .collect();
        if rows.is_empty() {
            return;
        }

        self.access_offset(layout, access);
        self.access_skip(layout, access);
        self.imports.extend([
            "fixedRecordView",
            "materializedRecordView",
            "seekField",
            "startFields",
            "type Envelope",
            "type FixedRecordView",
        ]);
        out.push('\n');
        let names: Vec<_> = rows.iter().map(|(_, f, ..)| literal(f.spec)).collect();
        emit_type_union(out, "__RowField", &names);
        out.push_str("\nexport function openRows<K extends __RowField>(\n  input: Input,\n  field: K,\n  offset = 0,\n): FixedRecordView<__Current[K][number]> {\n  return __openRows(__openFrame(input, offset), field) as FixedRecordView<\n    __Current[K][number]\n  >;\n}\n\nfunction __openRows(r: Envelope, field: __RowField) {\n  switch (field) {\n");
        let table = if intern { format!("{}(r)", self.use_symbol("readTableOffsets")) } else { self.use_symbol("emptyTable").into() };
        for (i, f, count, rec, width) in rows {
            let read = self.fixed_row_field(rec);
            put!(
                out,
                "    case {}: {{\n      if (r.version !== version) {{\n        return materializedRecordView(__decodeFrame(r)[field]);\n      }}",
                literal(f.spec)
            );
            call!(out, 6, "const scan = startFields"; "r", table, bitmap(&access.fields), access.width);
            call!(out, 6, "seekField"; "scan", i, access.offsets.len(), format!("__offsets{layout}"), format!("__skipField{layout}"));
            let rc = if matches!(f.spec.tail, Some(Tail::FixedItems(_))) {
                self.use_symbol("tailArrayCount");
                format!("tailArrayCount(r, {width})")
            } else {
                self.array_count(count)
            };
            call!(out, 6, "return fixedRecordView"; "r", rc, width, read);
            out.push_str("    }\n");
        }
        out.push_str("  }\n  return invalid(`Unknown fixed Pojoc row array ${field}`);\n}\n");
    }

    fn fixed_row_field(&mut self, layout: usize) -> String {
        let (scope, fields) = (self.layouts[layout].scope, self.layouts[layout].fields);
        self.define(
            Op::Read,
            scope,
            format!("row-field:{layout}"),
            "__rowField",
            "(r: Cursor, pos: number, key: PropertyKey): unknown",
            |p, out| {
                p.use_symbol("cursorView");
                out.push_str("  switch (key) {\n");
                let mut off = 0;
                for f in fields {
                    let (acc, w) = fixed_scalar(&f.ty).unwrap();
                    let pos = if off == 0 { "pos".into() } else { format!("pos + {off}") };
                    put!(
                        out,
                        "    case {}:\n      return cursorView(r).{acc}({pos}{}){};",
                        literal(f),
                        if w == 1 { "" } else { ", true" },
                        if f.ty.is_primitive("bool") { " !== 0" } else { "" }
                    );
                    off += w;
                }
                out.push_str("  }\n  return invalid(\"Unknown Pojoc row field\");\n");
            },
        )
    }
}
