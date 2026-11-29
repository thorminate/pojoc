use super::super::literals::data_key;
use super::super::readers::fixed_scalar;
use super::records::{Field, bitmap, members};
use super::{Op, Program, call, cast, literal, name};
use serde_json::Value;
use std::fmt::Write;

pub(super) struct Access<'a> {
    pub(super) fields: Vec<Field<'a>>,
    pub(super) offsets: Vec<usize>,
    pub(super) width: usize,
}

impl<'a> Access<'a> {
    pub(super) fn new(fields: &'a [serde_json::Value]) -> Self {
        let fields = members(fields);
        let mut width = 0;
        let offsets = fields
            .iter()
            .map_while(|f| {
                if f.bit.is_some() {
                    return None;
                }
                let (_, size) = fixed_scalar(f.ty)?;
                let offset = width;
                width += size;
                Some(offset)
            })
            .collect();
        Self {
            fields,
            offsets,
            width,
        }
    }
}

impl Program<'_> {
    pub(super) fn emit_access(
        &mut self,
        out: &mut String,
        layout: usize,
        intern: bool,
        compact: bool,
    ) {
        self.imports.extend(["invalid", "type FieldScan"]);
        let fields = self.layouts[layout].fields;
        let has_proto_field = fields.iter().any(|field| name(field) == "__proto__");
        if has_proto_field {
            self.use_symbol("setField");
        }
        let access = Access::new(fields);
        self.access_layout(layout);

        out.push_str("\n// Partial field access.\n");
        out.push_str("\nfunction __name(index: number): string {\n  switch (index) {\n");
        for (i, field) in fields.iter().enumerate() {
            writeln!(out, "    case {i}:\n      return {};", literal(field)).unwrap();
        }
        out.push_str(
            "    default:\n      return invalid(\"Invalid Pojoc field index\");\n  }\n}\n",
        );

        out.push_str("\nfunction __field(key: string): number {\n  switch (key) {\n");
        for (i, field) in fields.iter().enumerate() {
            writeln!(out, "    case {}:\n      return {i};", literal(field)).unwrap();
        }
        out.push_str("    default:\n      return invalid(`Unknown Pojoc field ${key}`);\n  }\n}\n");

        let versions: Vec<_> = self
            .roots
            .iter()
            .filter_map(|(&(s, version), &old)| {
                (s == self.layouts[layout].scope && old != layout).then_some((version, old))
            })
            .collect();
        let has_history = !versions.is_empty();
        // Keep per-field slots small and use them only when every field's
        // position is known without scanning a table or preceding tail.
        let direct = !intern
            && !has_history
            && (1..=2).contains(&fields.len())
            && fields.len() - access.offsets.len() <= 1;
        if !direct {
            out.push_str("\nfunction __view(r: Envelope) {\n");
            if has_history {
                out.push_str("  if (r.version !== version) {\n    switch (r.version) {\n");
                for (version, old) in versions {
                    let view = self.historical_view(old, layout, version);
                    writeln!(out, "      case {version}n:\n        return {view}(r);").unwrap();
                }
                out.push_str("    }\n  }\n");
            }
            self.write_field_view(out, layout, &access, intern, "return ");
            out.push_str("}\n");
        }

        self.emit_view_class(out, layout, &access, direct);
        out.push_str(
            r#"
export function open(input: Input, offset = 0): Readonly<__Current> {
  const r = __openFrame(input, offset);
  return new __View(r) as unknown as Readonly<__Current>;
}
"#,
        );
        self.emit_select(out, layout, &access, intern, has_history, has_proto_field);
        self.emit_seek(out, layout, intern, compact);
        self.emit_row_access(out, layout, &access, intern);
    }

    fn emit_select(
        &mut self,
        out: &mut String,
        layout: usize,
        access: &Access,
        intern: bool,
        has_history: bool,
        has_proto_field: bool,
    ) {
        out.push_str(
            r#"
export function select<K extends keyof __Current & string>(keys: readonly K[]) {
  const selected: number[] = [];
  for (const key of new Set(keys)) selected.push(__field(key));
  if (selected.length > 1) selected.sort((a, b) => a - b);
  if (selected.length === 0) {
    return function projectFields(
      input: Input,
      offset = 0,
    ): Pick<__Current, K> {
      __openFrame(input, offset);
      return {} as Pick<__Current, K>;
    };
  }
  return function projectFields(input: Input, offset = 0): Pick<__Current, K> {
    const r = __openFrame(input, offset);
    const result: Obj = {};
"#,
        );
        if has_history {
            out.push_str(
                "    if (r.version !== version) {\n      const read = __view(r);\n      for (const index of selected) {\n",
            );
            if has_proto_field {
                out.push_str("        setField(result, __name(index), read(index));\n");
            } else {
                out.push_str("        result[__name(index)] = read(index);\n");
            }
            out.push_str("      }\n      return result as Pick<__Current, K>;\n    }\n");
        }
        let table = if intern {
            // Use the same lazy table representation as fieldView.
            self.imports.insert("readTableOffsets");
            "readTableOffsets(r)"
        } else {
            self.use_symbol("emptyTable")
        };
        self.use_symbol("startFields");
        let width = access.width;
        let fixed = access.offsets.len();
        call(
            out,
            4,
            "const scan = ",
            "startFields",
            &[
                "r",
                table,
                &bitmap(&access.fields).to_string(),
                &width.to_string(),
            ],
            ";",
        );
        if fixed == 1 && access.fields.len() <= 2 {
            // The only possible tail starts immediately after the fixed field.
            writeln!(
                out,
                "    for (const index of selected) {{\n      const key = __name(index);\n      r.pos = scan.start + (index === 0 ? 0 : {width});"
            )
            .unwrap();
        } else {
            let offset = if fixed == 1 {
                "index === 0 ? 0 : -1".to_owned()
            } else {
                self.access_offset(layout, access);
                format!("__offset{layout}(index)")
            };
            self.access_skip(layout, access);
            // The sorted, deduplicated selection only visits each tail field once.
            writeln!(
                out,
                "    let nextTail = {fixed};\n    for (const index of selected) {{\n      const key = __name(index);\n      const fixed = {offset};\n      if (fixed >= 0) r.pos = scan.start + fixed;\n      else {{\n        if (nextTail === {fixed}) r.pos = scan.start + {width};\n        for (; nextTail < index; nextTail++) __skipField{layout}(scan, nextTail);\n        nextTail = index + 1;\n      }}"
            )
            .unwrap();
        }
        if has_proto_field {
            writeln!(
                out,
                "      setField(result, key, __get{layout}(scan, index));"
            )
            .unwrap();
        } else {
            writeln!(out, "      result[key] = __get{layout}(scan, index);").unwrap();
        }
        out.push_str(
            r#"    }
    return result as Pick<__Current, K>;
  };
}
"#,
        );
    }

    fn emit_view_class(&mut self, out: &mut String, layout: usize, access: &Access, direct: bool) {
        if direct {
            self.use_symbol("emptyTable");
            out.push_str("\nconst __unset = Symbol();\n\nclass __View {\n");
            for i in 0..access.fields.len() {
                writeln!(out, "  #value{i}: unknown = __unset;").unwrap();
            }
            out.push_str(
                "  #frame: Envelope;\n  #scan: FieldScan | undefined;\n\n  constructor(r: Envelope) {\n    this.#frame = r;\n  }\n\n  #read(index: number, offset: number): unknown {\n    const r = this.#frame;\n    let scan = this.#scan;\n    if (scan === undefined) {\n      const header = r.pos;\n",
            );
            writeln!(
                out,
                "      const start = header + {};",
                bitmap(&access.fields)
            )
            .unwrap();
            writeln!(
                out,
                "      if (start + {} > r.end) invalid(\"Unexpected end of Pojoc payload\");",
                access.width
            )
            .unwrap();
            out.push_str(
                "      scan = this.#scan = { r, header, start, table: emptyTable };\n    }\n    r.pos = scan.start + offset;\n",
            );
            writeln!(out, "    return __get{layout}(scan, index);\n  }}").unwrap();
        } else {
            out.push_str("\nclass __View {\n  #read: (index: number) => unknown;\n\n  constructor(r: Envelope) {\n    this.#read = __view(r);\n  }\n");
        }
        for (i, field) in access.fields.iter().enumerate() {
            let key = if name(field.spec) == "constructor" {
                r#"["constructor"]"#.to_owned()
            } else {
                data_key(name(field.spec))
            };
            writeln!(out, "\n  get {key}() {{").unwrap();
            if direct {
                let offset = access.offsets.get(i).copied().unwrap_or(access.width);
                writeln!(
                    out,
                    "    const value = this.#value{i};\n    return value === __unset ? (this.#value{i} = this.#read({i}, {offset})) : value;"
                )
                .unwrap();
            } else {
                writeln!(out, "    return this.#read({i});").unwrap();
            }
            out.push_str("  }\n");
        }
        out.push_str("}\n");
    }

    fn write_field_view(
        &mut self,
        out: &mut String,
        layout: usize,
        access: &Access<'_>,
        intern: bool,
        prefix: &str,
    ) {
        self.use_symbol("fieldView");
        self.access_offset(layout, access);
        self.access_skip(layout, access);
        call(
            out,
            2,
            prefix,
            "fieldView",
            &[
                "r",
                if intern { "true" } else { "false" },
                &bitmap(&access.fields).to_string(),
                &access.width.to_string(),
                &access.offsets.len().to_string(),
                &format!("__offset{layout}"),
                &format!("__skipField{layout}"),
                &format!("__get{layout}"),
            ],
            ";",
        );
    }

    fn historical_view(&mut self, wire: usize, current: usize, version: u64) -> String {
        let scope = self.layouts[wire].scope;
        let (id, _) = self.reserve(Op::Read, scope, format!("view:{wire}"));
        let name = format!("__view{id}");
        let mut out = format!("function {name}(r: Cursor) {{\n");
        let source = self.layouts[wire].fields;
        let current = self.layouts[current].fields;
        let access = Access::new(source);
        if current.iter().any(|field| {
            source
                .iter()
                .any(|old| old["id"] == field["id"] && !(cast(old) && field["lazy"] == true))
        }) {
            self.access_layout(wire);
            let intern = self.root(scope, version)["intern"] == true;
            self.write_field_view(&mut out, wire, &access, intern, "const read = ");
        }
        self.use_symbol("cacheFields");
        out.push_str("  return cacheFields((index) => {\n    switch (index) {\n");
        for (index, target) in current.iter().enumerate() {
            writeln!(out, "      case {index}: {{").unwrap();
            let ty = &target["ty"];
            let value = match source
                .iter()
                .enumerate()
                .find(|(_, old)| old["id"] == target["id"])
            {
                Some((_, old)) if cast(old) && target["lazy"] == true => {
                    self.default_expr(scope, ty, &Value::Null)
                }
                Some((offset, old)) if old["ty"] != *ty || cast(old) => {
                    let convert = self.adapt(scope, &old["ty"], ty, false);
                    format!("{convert}(read({offset}))")
                }
                Some((offset, _)) => format!("read({offset})"),
                None => self.default_expr(scope, ty, &target["default"]),
            };
            if self.has_validation(ty) {
                writeln!(out, "        const value = {value};").unwrap();
                self.validate(&mut out, 8, ty, "value", &literal(target));
                out.push_str("        return value;\n");
            } else {
                writeln!(out, "        return {value};").unwrap();
            }
            out.push_str("      }\n");
        }
        out.push_str("    }\n    return invalid(\"Invalid Pojoc field index\");\n  });\n}\n");
        self.functions[id] = out;
        name
    }

    pub(super) fn access_offset(&mut self, layout: usize, access: &Access) {
        let scope = self.layouts[layout].scope;
        let (id, build) = self.reserve(Op::Read, scope, format!("offset:{layout}"));
        if !build {
            return;
        }
        let mut out = format!("function __offset{layout}(index: number): number {{\n");
        if !access.offsets.is_empty() {
            out.push_str("  switch (index) {\n");
            for (i, offset) in access.offsets.iter().enumerate() {
                writeln!(out, "    case {i}:\n      return {offset};").unwrap();
            }
            out.push_str("  }\n");
        }
        out.push_str("  return -1;\n}\n");
        self.functions[id] = out;
    }

    pub(super) fn access_skip(&mut self, layout: usize, access: &Access) {
        let scope = self.layouts[layout].scope;
        let (id, build) = self.reserve(Op::Skip, scope, format!("access:{layout}"));
        if !build {
            return;
        }
        let mut out =
            format!("function __skipField{layout}(scan: FieldScan, index: number): void {{");
        // Callers skip fields strictly before the selected field.
        let fixed = access.offsets.len();
        let last = access.fields.len().saturating_sub(1);
        if fixed < last {
            let tail = &access.fields[fixed..last];
            out.push('\n');
            let bindings = if tail.iter().any(|field| field.bit.is_some()) {
                "r, header"
            } else {
                "r"
            };
            writeln!(out, "  const {{ {bindings} }} = scan;\n  switch (index) {{").unwrap();
            for (offset, field) in tail.iter().enumerate() {
                let i = fixed + offset;
                writeln!(out, "    case {i}:").unwrap();
                self.skip_member(&mut out, 6, scope, field, true);
                out.push_str("      return;\n");
            }
            out.push_str("  }\n");
        }
        out.push_str("}\n");
        self.functions[id] = out;
    }

    fn access_layout(&mut self, layout: usize) {
        let scope = self.layouts[layout].scope;
        let (id, build) = self.reserve(Op::Read, scope, format!("access:{layout}"));
        if !build {
            return;
        }
        let access = Access::new(self.layouts[layout].fields);
        let mut out =
            format!("function __get{layout}(scan: FieldScan, index: number): unknown {{\n");
        if !access.fields.is_empty() {
            // Keep the shared reader when inlining would duplicate the byte read.
            let inline_u32 = access
                .fields
                .iter()
                .filter(|field| field.ty == "u32")
                .count()
                == 1;
            let mut bindings = vec!["r"];
            if access.fields.iter().any(|field| {
                !(inline_u32 && field.ty == "u32")
                    && self.member_read_args(field, true).contains(&"table")
            }) {
                bindings.push("table");
            }
            if access.fields.iter().any(|field| field.bit.is_some()) {
                bindings.push("header");
            }
            writeln!(
                out,
                "  const {{ {} }} = scan;\n  switch (index) {{",
                bindings.join(", ")
            )
            .unwrap();
            for (i, field) in access.fields.iter().enumerate() {
                let check = field.spec["tail"].is_null() && self.has_validation(field.ty);
                let direct_u32 = inline_u32 && field.ty == "u32";
                if check || direct_u32 {
                    writeln!(out, "    case {i}: {{").unwrap();
                } else {
                    writeln!(out, "    case {i}:").unwrap();
                }
                if let Some(bit) = field.bit {
                    self.use_symbol("hasField");
                    writeln!(out, "      if (!hasField(r, header, {bit})) return null;").unwrap();
                }
                if direct_u32 {
                    self.use_symbol("takeBytes");
                    out.push_str("      const p0 = takeBytes(r, 4);\n");
                    let mut read = String::new();
                    self.emit_fixed(&mut read, field.ty, 0, 0, 0);
                    for line in read.lines() {
                        writeln!(out, "    {line}").unwrap();
                    }
                    out.push_str("      return v0;\n    }\n");
                    continue;
                }
                let (read, args) = self.member_reader(scope, field, true, cast(field.spec));
                let prefix = if check { "const value = " } else { "return " };
                call(&mut out, 6, prefix, &read, args, ";");
                if check {
                    self.validate(&mut out, 6, field.ty, "value", &literal(field.spec));
                    out.push_str("      return value;\n    }\n");
                }
            }
            out.push_str("  }\n");
        }
        out.push_str("  return invalid(\"Invalid Pojoc field index\");\n}\n");
        self.functions[id] = out;
    }
}
