use super::literals::{PRINT_WIDTH, string_literal};
use super::plan::{FieldPlan, RootPlan, WireType};
use super::readers::record_array;
use crate::core::types::primitive_info;
use crate::schema::ir::layout::Tail;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

pub(super) fn wire_version(version: u64) -> String {
    if version < 128 {
        version.to_string()
    } else {
        format!("__wireVersion{version}")
    }
}

pub(super) enum CompiledWriter<'a> {
    Varints {
        fields: &'a [FieldPlan],
        write: &'static str,
    },
    Rows {
        name: &'a str,
        fields: &'a [FieldPlan],
        folded: bool,
        bun: bool,
    },
}

pub(super) fn scalar_writer(kind: &str) -> Option<&'static str> {
    if kind == "intern" {
        Some("writeIntern")
    } else {
        primitive_info(kind).map(|info| info.typescript_writer)
    }
}

pub(super) fn profile_scalar_writer(bun: bool, writer: &'static str) -> &'static str {
    match (bun, writer) {
        (true, "writeVarint32Value") => "writeVarint32ValueBun",
        (true, "writeString") => "writeStringBun",
        _ => writer,
    }
}

fn scalar_kind(field: &FieldPlan) -> Option<&'static str> {
    match &field.ty {
        WireType::Optional(inner) => inner.as_primitive(),
        ty => ty.as_primitive(),
    }
}

fn scalar_fields(fields: &[FieldPlan]) -> bool {
    fields
        .iter()
        .all(|field| !field.cast && scalar_kind(field).and_then(scalar_writer).is_some())
}

impl<'a> CompiledWriter<'a> {
    pub(super) fn new(
        root: &'a RootPlan,
        records: &'a BTreeMap<String, Vec<FieldPlan>>,
        version: u64,
        profile: &str,
    ) -> Option<Self> {
        let fields = root.fields.as_slice();
        if fields.is_empty() {
            return None;
        }
        if version < 128
            && fields.len() <= 51
            && fields
                .iter()
                .all(|f| !f.cast && f.ty.is_primitive("varint32"))
        {
            let write = if profile == "node" {
                "writeVarint32Unrolled"
            } else {
                "writeVarint32"
            };
            return Some(Self::Varints { fields, write });
        }
        let (name, record) = record_array(fields)?;
        let folded = matches!(fields[0].tail, Some(Tail::FixedItems(_)));
        let fields = records.get(record)?.as_slice();
        scalar_fields(fields).then_some(Self::Rows {
            name,
            fields,
            folded,
            bun: profile == "bun",
        })
    }

    pub(super) fn imports(&self) -> BTreeSet<&'static str> {
        let (fields, bun) = match self {
            Self::Varints { write, .. } => {
                return [
                    "checkedVarint32",
                    "object",
                    "varint32Size",
                    "writeU32At",
                    *write,
                ]
                .into();
            }
            Self::Rows { fields, bun, .. } => (*fields, *bun),
        };
        let mut imports = BTreeSet::from([
            "encodeCompiledPayload",
            "object",
            "sequence",
            "type WriteCursor",
            "type WriteTable",
        ]);
        if matches!(self, Self::Rows { folded: false, .. }) {
            imports.insert("writeLength");
        }
        if fields.iter().any(|field| field.ty.is_optional()) {
            imports.insert("takeWrite");
        }
        imports.extend(fields.iter().map(|field| {
            profile_scalar_writer(bun, scalar_writer(scalar_kind(field).unwrap()).unwrap())
        }));
        imports
    }

    pub(super) fn emit(&self, out: &mut String, version: u64, intern: bool) {
        out.push_str("\n// Current-version encoder.\n");
        match self {
            Self::Varints { fields, write } => {
                emit_varints(out, fields, version, write);
                return;
            }
            Self::Rows {
                name,
                fields,
                folded,
                bun,
            } => {
                emit_scalars(out, "__writeRow", fields, *bun);
                emit_writer_signature(out, "__writePayload");
                let name = string_literal(name);
                writeln!(out, "  const rows = sequence(value[{name}]);").unwrap();
                if !folded {
                    out.push_str("  writeLength(w, rows.length);\n");
                }
                out.push_str(concat!(
                    "  for (let i = 0; i < rows.length; i++) __writeRow(w, object(rows[i]), table);\n",
                    "}\n",
                ));
            }
        }
        let version = wire_version(version);
        out.push_str("export function encode(value: __Current): Uint8Array<ArrayBuffer> {\n");
        let statement =
            format!("  return encodeCompiledPayload(value, {version}, {intern}, __writePayload);");
        if statement.len() <= PRINT_WIDTH {
            writeln!(out, "{statement}").unwrap();
        } else {
            writeln!(out, "  return encodeCompiledPayload(\n    value,\n    {version},\n    {intern},\n    __writePayload,\n  );").unwrap();
        }
        out.push_str("}\n");
    }
}

fn emit_varints(out: &mut String, fields: &[FieldPlan], version: u64, write: &str) {
    out.push_str(
        "export function encode(value: __Current): Uint8Array<ArrayBuffer> {\n  const fields = object(value);\n",
    );
    for (i, field) in fields.iter().enumerate() {
        let name = string_literal(&field.name);
        writeln!(out, "  const v{i} = checkedVarint32(fields[{name}]);").unwrap();
    }
    let binding = if fields.len() == 1 { "const" } else { "let" };
    writeln!(out, "  {binding} length = varint32Size(v0);").unwrap();
    for i in 1..fields.len() {
        writeln!(out, "  length += varint32Size(v{i});").unwrap();
    }
    writeln!(out, "  const bytes = new Uint8Array(5 + length);\n  bytes[0] = {version};\n  writeU32At(bytes, 1, length);").unwrap();
    let payload_start = 5;
    if fields.len() > 1 {
        let binding = if fields.len() == 2 { "const" } else { "let" };
        writeln!(
            out,
            "  {binding} pos = {write}(bytes, {payload_start}, v0);"
        )
        .unwrap();
        for i in 1..fields.len() - 1 {
            writeln!(out, "  pos = {write}(bytes, pos, v{i});").unwrap();
        }
        writeln!(out, "  {write}(bytes, pos, v{});", fields.len() - 1).unwrap();
    } else {
        writeln!(out, "  {write}(bytes, {payload_start}, v0);").unwrap();
    }
    out.push_str("  return bytes;\n}\n");
}

fn emit_writer_signature(out: &mut String, name: &str) {
    writeln!(
        out,
        "function {name}(\n  w: WriteCursor,\n  value: Record<string, unknown>,\n  table: WriteTable,\n): void {{"
    ).unwrap();
}

fn emit_scalars(out: &mut String, name: &str, fields: &[FieldPlan], bun: bool) {
    emit_writer_signature(out, name);
    let header = fields
        .iter()
        .filter(|field| field.ty.is_optional())
        .count()
        .div_ceil(8);
    if header > 0 {
        writeln!(out, "  const header = takeWrite(w, {header});").unwrap();
    }
    let mut bit = 0;
    for (i, field) in fields.iter().enumerate() {
        let name = string_literal(&field.name);
        let is_optional = field.ty.is_optional();
        let kind = scalar_kind(field).unwrap();
        let write = profile_scalar_writer(bun, scalar_writer(kind).unwrap());
        let table = if kind == "intern" { ", table" } else { "" };
        writeln!(out, "  const v{i} = value[{name}];").unwrap();
        if is_optional {
            writeln!(out, "  if (v{i} != null) {{\n    w.data[header + {}]! |= {};\n    {write}(w, v{i}{table});\n  }}", bit / 8, 1u8 << (bit % 8)).unwrap();
            bit += 1;
        } else {
            writeln!(out, "  {write}(w, v{i}{table});").unwrap();
        }
    }
    out.push_str("}\n");
}
