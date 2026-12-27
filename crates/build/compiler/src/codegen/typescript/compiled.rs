use super::RuntimeProfile;
use super::literals::{PRINT_WIDTH, string_literal};
use super::plan::{FieldPlan, RootPlan, SchemaPlan};
use crate::schema::ir::layout::Tail;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

mod access;
mod evolution;
mod records;
mod seek;
mod values;

macro_rules! put {
    ($out:expr, $($arg:tt)*) => { writeln!($out, $($arg)*).unwrap() };
}
macro_rules! call {
    ($out:expr, $ind:expr, $head:expr; $($arg:expr),* $(,)?) => {
        crate::codegen::typescript::compiled::emit_call($out, $ind, &$head, &[$(&$arg.to_string()),*])
    };
}
use {call, put};

fn emit_call(out: &mut String, indent: usize, head: &str, args: &[&str]) {
    let line = format!("{:indent$}{head}({});", "", args.join(", "));
    if line.chars().count() <= PRINT_WIDTH {
        put!(out, "{line}");
    } else {
        put!(out, "{:indent$}{head}(", "");
        for arg in args {
            put!(out, "{:w$}{arg},", "", w = indent + 2);
        }
        put!(out, "{:indent$});", "");
    }
}

fn wire_version(version: u64) -> String {
    if version < 128 { version.to_string() } else { format!("__wireVersion{version}") }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Op {
    Read,
    Write,
    Skip,
    Default,
    Adapt,
    Project,
}

struct Layout<'a> {
    scope: usize,
    fields: &'a [FieldPlan],
    checks: bool,
    root: bool,
}

struct Program<'a> {
    plans: &'a [SchemaPlan],
    profile: RuntimeProfile,
    layouts: Vec<Layout<'a>>,
    roots: BTreeMap<(usize, u64), usize>,
    records: BTreeMap<(usize, &'a str), usize>,
    bounded_records: BTreeMap<(usize, &'a str), usize>,
    ops: BTreeMap<(Op, usize, String), usize>,
    functions: Vec<String>,
    imports: BTreeSet<&'static str>,
}

impl<'a> Program<'a> {
    fn new(plans: &'a [SchemaPlan], profile: RuntimeProfile) -> Self {
        let mut p = Self {
            plans,
            profile,
            layouts: Vec::new(),
            roots: BTreeMap::new(),
            records: BTreeMap::new(),
            bounded_records: BTreeMap::new(),
            ops: BTreeMap::new(),
            functions: Vec::new(),
            imports: BTreeSet::new(),
        };
        for (scope, plan) in plans.iter().enumerate() {
            for (&ver, root) in &plan.roots {
                p.roots.insert((scope, ver), p.layouts.len());
                p.layouts.push(Layout { scope, fields: &root.fields, checks: ver == plan.latest, root: true });
            }
            for (entries, map) in [(&plan.records, &mut p.records), (&plan.bounded, &mut p.bounded_records)] {
                for (key, fields) in entries {
                    map.insert((scope, key.as_str()), p.layouts.len());
                    p.layouts.push(Layout { scope, fields, checks: true, root: false });
                }
            }
        }
        p
    }

    fn use_symbol(&mut self, name: &'static str) -> &'static str {
        let name = match (self.profile, name) {
            (RuntimeProfile::Bun, "readVarint32") => "readVarint32Bun",
            (RuntimeProfile::Bun, "readLength") => "readLengthBun",
            (RuntimeProfile::Bun, "readString") => "readStringBun",
            (RuntimeProfile::Bun, "readTailString") => "readTailStringBun",
            (RuntimeProfile::Bun, "readTailStrings") => "readTailStringsBun",
            _ => name,
        };
        self.imports.insert(name);
        name
    }

    fn reserve(&mut self, op: Op, scope: usize, key: String) -> (usize, bool) {
        let next = self.functions.len();
        let id = self.ops.entry((op, scope, key)).or_insert(next);
        if *id == next {
            self.functions.push(String::new());
            (next, true)
        } else {
            (*id, false)
        }
    }

    fn define(&mut self, op: Op, scope: usize, key: String, prefix: &str, sig: &str, body: impl FnOnce(&mut Self, &mut String)) -> String {
        let (id, build) = self.reserve(op, scope, key);
        let name = format!("{prefix}{id}");
        if build {
            let mut out = format!("function {name}{sig} {{\n");
            body(self, &mut out);
            out.push_str("}\n");
            self.functions[id] = out;
        }
        name
    }

    fn record_id(&self, scope: usize, key: &str) -> usize {
        self.records[&(scope, key)]
    }
    fn wire_record_id(&self, scope: usize, wire: &str, bounded: bool) -> usize {
        bounded.then(|| self.bounded_records.get(&(scope, wire)).copied()).flatten().unwrap_or(self.records[&(scope, wire)])
    }
    fn imported(&self, scope: usize, alias: &str, version: u64) -> (usize, u64) {
        (self.plans[scope].imports[alias], version)
    }
    fn latest(&self, scope: usize) -> u64 {
        self.plans[scope].latest
    }
    fn root(&self, scope: usize, version: u64) -> &'a RootPlan {
        &self.plans[scope].roots[&version]
    }
}

fn literal(field: &FieldPlan) -> String {
    string_literal(&field.name)
}

fn emit_varint_encoder(out: &mut String, fields: &[FieldPlan], version: u64, imports: &mut BTreeSet<&'static str>) {
    imports.extend(["checkedVarint32", "object", "varint32Size", "writeU32At", "writeVarint32Unrolled"]);
    out.push_str("\n// Current-version encoder.\nexport function encode(value: __Current): Uint8Array<ArrayBuffer> {\n  const fields = object(value);\n");
    for (i, f) in fields.iter().enumerate() {
        put!(out, "  const v{i} = checkedVarint32(fields[{}]);", literal(f));
    }
    put!(out, "  {} length = varint32Size(v0);", if fields.len() == 1 { "const" } else { "let" });
    for i in 1..fields.len() {
        put!(out, "  length += varint32Size(v{i});");
    }
    put!(out, "  const bytes = new Uint8Array(5 + length);\n  bytes[0] = {version};\n  writeU32At(bytes, 1, length);");
    if fields.len() == 1 {
        out.push_str("  writeVarint32Unrolled(bytes, 5, v0);\n");
    } else {
        put!(out, "  {} pos = writeVarint32Unrolled(bytes, 5, v0);", if fields.len() == 2 { "const" } else { "let" });
        for i in 1..fields.len() - 1 {
            put!(out, "  pos = writeVarint32Unrolled(bytes, pos, v{i});");
        }
        put!(out, "  writeVarint32Unrolled(bytes, pos, v{});", fields.len() - 1);
    }
    out.push_str("  return bytes;\n}\n");
}

pub(super) fn emit(out: &mut String, plans: &[SchemaPlan], root: usize, profile: RuntimeProfile, compact: bool) -> BTreeSet<&'static str> {
    let mut p = Program::new(plans, profile);
    let current = p.latest(root);
    let (root_id, root_plan) = (p.roots[&(root, current)], p.root(root, current));
    let fs = root_plan.fields.as_slice();
    let varints = (profile != RuntimeProfile::Portable
        && root_plan.fixed_size.is_none()
        && current < 128
        && !fs.is_empty()
        && fs.len() <= 51
        && fs.iter().all(|f| !f.cast && f.ty.is_primitive("varint32")))
    .then_some(fs);

    out.push_str("\n// Codec entry points.\n");
    if let Some(fields) = varints {
        emit_varint_encoder(out, fields, current, &mut p.imports);
    }
    p.emit_exports(out, root, current, varints.is_some());
    p.emit_access(out, root_id, root_plan.intern, compact);
    out.push_str("\n// Generated wire layouts and version conversions.\n");
    for f in p.functions {
        out.push('\n');
        out.push_str(&f);
    }
    p.imports
}

impl Program<'_> {
    fn read_root(&mut self, scope: usize, version: u64, bounded: bool) -> String {
        let layout = self.roots[&(scope, version)];
        self.define(Op::Read, scope, format!("root:{version}:{bounded}"), "__read", "(r: Cursor): Obj", |p, out| {
            let read = p.read_layout(layout, false, bounded);
            let table =
                if p.root(scope, version).intern { format!("{}(r)", p.use_symbol("readTable")) } else { p.use_symbol("emptyTable").into() };
            let latest = p.latest(scope);
            if version == latest {
                call!(out, 2, format!("return {read}"); "r", table);
            } else {
                call!(out, 2, format!("const value = {read}"); "r", table);
                let proj = p.project_layout(layout, p.roots[&(scope, latest)], false);
                call!(out, 2, format!("return {proj}"); "value");
            }
        })
    }

    fn write_root(&mut self, scope: usize, version: u64, payload: bool) -> String {
        let layout = self.roots[&(scope, version)];
        let sig = if payload { "(w: WriteCursor, value: unknown): void" } else { "(value: unknown): Uint8Array<ArrayBuffer>" };
        self.define(Op::Write, scope, format!("root:{version}:{payload}"), "__write", sig, |p, out| {
            let intern = p.root(scope, version).intern;
            let writer = p.write_layout(layout, false, !payload);
            p.use_symbol("object");
            let val = if version == p.latest(scope) {
                "object(value)"
            } else {
                let proj = p.project_layout(p.roots[&(scope, p.latest(scope))], layout, true);
                call!(out, 2, format!("const wire = {proj}"); "object(value)");
                "wire"
            };
            if payload {
                let w = p.use_symbol("writePayloadWithTable");
                call!(out, 2, w; "w", val, intern, writer);
            } else {
                p.emit_frame_write(out, scope, version, val, &writer);
            }
        })
    }

    fn emit_frame_write(&mut self, out: &mut String, scope: usize, version: u64, value: &str, writer: &str) {
        let root = self.root(scope, version);
        if let Some(psz) = root.fixed_size {
            let enc = self.use_symbol("encodeFixedPayload");
            let sz = psz + super::super::version_bytes(version).len() as u64;
            call!(out, 2, format!("return {enc}"); value, format!("__wireHeader{version}"), sz, writer);
        } else {
            let (enc, ver, intern) = (self.use_symbol("encodePayload"), wire_version(version), root.intern.to_string());
            let cap = root.initial_capacity.map(|s| s.to_string());
            let mut args = vec![value, &ver, &intern, writer];
            args.extend(cap.as_deref());
            emit_call(out, 2, &format!("return {enc}"), &args);
        }
    }

    fn skip_root(&mut self, scope: usize, version: u64) -> String {
        self.define(Op::Skip, scope, format!("root:{version}"), "__skip", "(r: Cursor): void", |p, out| {
            if p.root(scope, version).intern {
                put!(out, "  {}(r);", p.use_symbol("skipTable"));
            }
            put!(out, "  {}(r);", p.skip_layout(p.roots[&(scope, version)]));
        })
    }

    fn emit_exports(&mut self, out: &mut String, scope: usize, current: u64, compiled: bool) {
        self.imports.extend([
            "finishDecode",
            "object",
            "type Cursor",
            "type Envelope",
            "type Input",
            "type Obj",
            "type ReadTable",
            "type Version",
            "unsupported",
            "versionNumber",
        ]);
        let versions: Vec<_> = self.roots.keys().filter_map(|&(s, v)| (s == scope && v != current).then_some(v)).collect();
        let all_v = || std::iter::once(current).chain(versions.iter().copied());
        put!(out, "\nexport const version = {current}n;");
        for v in all_v() {
            if self.root(scope, v).fixed_size.is_some() {
                let bs: Vec<_> = super::super::version_bytes(v).iter().map(u8::to_string).collect();
                let refs: Vec<_> = bs.iter().map(String::as_str).collect();
                emit_call(out, 0, &format!("const __wireHeader{v} = Uint8Array.of"), &refs);
            } else if v >= 128 {
                put!(out, "const {} = {:?} as const;", wire_version(v), super::super::version_bytes(v));
            }
        }
        let opt_u64 = |v: Option<u64>| v.map_or_else(|| "undefined".into(), |s| s.to_string());
        let fixed_size = self.root(scope, current).fixed_size;
        out.push_str("\nfunction __fixedSize(value: bigint): number | undefined {\n  switch (value) {\n");
        for v in all_v() {
            put!(out, "    case {v}n:\n      return {};", opt_u64(self.root(scope, v).fixed_size));
        }
        out.push_str("    default:\n      return unsupported(value);\n  }\n}\n");

        let short = if current < 128 {
            current as i32
        } else if current < 16_384 {
            let b = super::super::version_bytes(current);
            u16::from_le_bytes([b[0], b[1]]) as i32
        } else {
            -1
        };
        let open = self.use_symbol("openSchemaEnvelope");
        out.push_str("\nfunction __openFrame(input: Input, offset = 0): Envelope {\n");
        call!(out, 2, format!("return {open}"); "input", "offset", "version", short, opt_u64(fixed_size), "__fixedSize");
        out.push_str("}\n");

        let read = self.read_root(scope, current, true);
        put!(out, "\nfunction __decodeFrame(r: Envelope): __Current {{\n  if (r.version === version) return finishDecode(r, {read}(r));");
        if versions.is_empty() {
            out.push_str("  return unsupported(r.version);\n}\n");
        } else {
            out.push_str("  switch (r.version) {\n");
            for &v in &versions {
                let r = self.read_root(scope, v, true);
                put!(out, "    case {v}n:\n      return finishDecode(r, {r}(r));");
            }
            out.push_str("    default:\n      return unsupported(r.version);\n  }\n}\n");
        }

        if !compiled {
            let write = self.write_layout(self.roots[&(scope, current)], false, true);
            out.push_str("\nexport function encode(value: __Current): Uint8Array<ArrayBuffer> {\n");
            self.emit_frame_write(out, scope, current, "value", &write);
            out.push_str("}\n");
        }

        const MAX_SAFE: u64 = (1 << 53) - 1;
        let cur_match =
            if current <= MAX_SAFE { format!("selected === version || selected === {current}") } else { "selected === version".into() };
        let line = format!("  if ({cur_match}) return encode(value);");
        put!(
            out,
            "\nexport function encodeForVersion(\n  value: __Current,\n  target: Version,\n): Uint8Array<ArrayBuffer> {{\n  const selected =\n    typeof target === \"number\" || typeof target === \"bigint\"\n      ? target\n      : versionNumber(target);\n{}",
            if line.len() <= PRINT_WIDTH { line } else { format!("  if ({cur_match})\n    return encode(value);") }
        );
        if versions.is_empty() {
            out.push_str("  return unsupported(versionNumber(selected));\n}\n");
        } else {
            out.push_str("  switch (selected) {\n");
            for &v in &versions {
                let w = self.write_root(scope, v, false);
                if v <= MAX_SAFE {
                    put!(out, "    case {v}:");
                }
                put!(out, "    case {v}n:\n      return {w}(value);");
            }
            out.push_str("    default:\n      return unsupported(versionNumber(selected));\n  }\n}\n");
        }

        out.push_str("\nexport function encodePayloadForVersion(\n  value: __Current,\n  target: Version,\n): Uint8Array<ArrayBuffer> {\n  const selected = versionNumber(target);\n  switch (selected) {\n");
        for v in all_v() {
            let (root, layout) = (self.root(scope, v), self.roots[&(scope, v)]);
            let input = if v == current {
                "object(value)".into()
            } else {
                format!("{}(object(value))", self.project_layout(self.roots[&(scope, current)], layout, true))
            };
            put!(out, "    case {v}n:");
            if let [field] = root.fields.as_slice()
                && !root.intern
                && field.ty.is_primitive("string")
                && field.tail == Some(Tail::String)
            {
                let enc = self.use_symbol("encodeTailString");
                call!(out, 6, format!("return {enc}"); format!("{input}[{}]", literal(field)));
                continue;
            }
            let (enc, writer, intern) = (self.use_symbol("encodePayload"), self.write_layout(layout, false, true), root.intern.to_string());
            let cap = root.fixed_size.or_else(|| root.initial_capacity.map(u64::from)).map(|s| s.to_string());
            let mut args = vec![input.as_str(), "undefined", &intern, &writer];
            args.extend(cap.as_deref());
            emit_call(out, 6, &format!("return {enc}"), &args);
        }
        let create = self.defaults_layout(self.roots[&(scope, current)], true);
        put!(
            out,
            "    default:\n      return unsupported(selected);\n  }}\n}}\n\nexport function decodePayloadForVersion(\n  input: Input,\n  target: Version,\n): __Current {{\n  const data = input instanceof Uint8Array ? input : new Uint8Array(input);\n  return __decodeFrame({{\n    data,\n    view: undefined,\n    pos: 0,\n    end: data.length,\n    version: versionNumber(target),\n  }});\n}}\n\nexport function create(value: Partial<__Current> = {{}}): __Current {{\n  return {create}(object(value)) as unknown as __Current;\n}}\n\nexport function decode(input: Input): __Current {{"
        );
        if current < 128 {
            out.push_str("  const data = input instanceof Uint8Array ? input : new Uint8Array(input);\n");
            if let Some(size) = fixed_size {
                put!(out, "  if (data[0] === {current}) {{\n    const pos = 1;\n    const end = pos + {size};");
            } else {
                put!(
                    out,
                    "  if (data[0] === {current} && data.length >= 5) {{\n    const pos = 5;\n    const size =\n      (data[1]! | (data[2]! << 8) | (data[3]! << 16) | (data[4]! << 24)) >>> 0;\n    const end = pos + size;"
                );
            }
            put!(
                out,
                "    if (end <= data.length) {{\n      const r = {{ data, view: undefined, pos, end, version }};\n      return finishDecode(r, {read}(r));\n    }}\n  }}\n  return __decodeFrame(__openFrame(data));"
            );
        } else {
            out.push_str("  return __decodeFrame(__openFrame(input));\n");
        }
        out.push_str("}\n\nexport function decodeFrom(input: Input, offset = 0) {\n  const r = __openFrame(input, offset);\n  return { value: __decodeFrame(r), version: r.version, offset: r.end };\n}\n");
    }
}
