use super::decode::{emit_field_type_skip, emit_optional_header_read, emit_type_field_read};
use super::seek::{
    bounded_seek_lifetime, emit_bare_interned_read, emit_prologue, raw_seek_type, seek_type_alias,
};
use super::writer::{CodeWriter, VersionBodies, version_pattern};
use super::{emit_constraint_guard, version_uses_intern, wire_fixed_size};
use crate::core::types::{CodegenContext, ResolvedTypeRef, TypeId};
use crate::schema::ir::ir_types::{FieldIR, ResolvedSchema, ResolvedType, latest_by_name};
use crate::schema::ir::lineage::{FieldLineage, FieldMapping, VersionLineage};
use std::collections::{HashMap, HashSet};

type NamedTypes<'a> = HashMap<String, (i128, &'a ResolvedType)>;

struct Selector<'a> {
    field: &'a FieldIR,
    reader: String,
    children: Vec<Selector<'a>>,
}

// Only direct, required local struct fields are containers. A leaf may have
// any seekable type. This also keeps recursive boxed edges out of the tree.
fn container(field: &FieldIR) -> Option<&TypeId> {
    match &field.ty {
        ResolvedTypeRef::Scalar(id) if !field.lazy => Some(id),
        _ => None,
    }
}

fn children<'a>(
    field: &'a FieldIR,
    latest: &NamedTypes<'a>,
    ancestors: &mut HashSet<&'a str>,
    next: &mut usize,
) -> Vec<Selector<'a>> {
    let Some(id) = container(field) else {
        return Vec::new();
    };
    let Some((_, shape)) = latest.get(&id.name) else {
        return Vec::new();
    };
    if !ancestors.insert(&id.name) {
        return Vec::new();
    }
    let children = shape
        .fields
        .iter()
        .filter(|field| field.seekable)
        .map(|field| {
            let reader = format!("__pluck_path_{next}");
            *next += 1;
            Selector {
                field,
                reader,
                children: children(field, latest, ancestors, next),
            }
        })
        .collect();
    ancestors.remove(id.name.as_str());
    children
}

pub(super) fn emit_paths(
    schema: &ResolvedSchema,
    targets: &[&FieldIR],
    ctx: &CodegenContext,
    w: &mut CodeWriter,
) -> bool {
    let latest = latest_by_name(&schema.types.types);
    let mut next = 0;
    let mut ancestors = HashSet::new();
    let roots: Vec<_> = targets
        .iter()
        .map(|field| Selector {
            field,
            reader: format!("__seek_bounded_{}", field.name),
            children: children(field, &latest, &mut ancestors, &mut next),
        })
        .collect();
    if next == 0 {
        return false;
    }

    fn emit_readers<'a>(
        node: &Selector<'a>,
        path: &mut Vec<&'a FieldIR>,
        schema: &ResolvedSchema,
        latest: &NamedTypes<'_>,
        ctx: &CodegenContext,
        w: &mut CodeWriter,
    ) {
        path.push(node.field);
        if path.len() > 1 {
            emit_reader(schema, latest, path, &node.reader, ctx, w);
        }
        for child in &node.children {
            emit_readers(child, path, schema, latest, ctx, w);
        }
        path.pop();
    }

    let mut path = Vec::new();
    for root in &roots {
        emit_readers(root, &mut path, schema, &latest, ctx, w);
    }
    w.line("#[doc(hidden)]");
    w.line("#[allow(unused_imports)]");
    w.line("pub mod __pluck_paths {");
    w.indent();
    for root in &roots {
        emit_path_module(root, 2, w);
    }
    w.dedent();
    w.line("}");
    w.blank();
    true
}

fn emit_path_module(node: &Selector<'_>, depth: usize, w: &mut CodeWriter) {
    w.line(&format!("pub mod {} {{", node.field.name));
    w.indent();
    w.line(&format!(
        "pub use {}{} as read;",
        "super::".repeat(depth),
        node.reader
    ));
    for child in &node.children {
        emit_path_module(child, depth + 1, w);
    }
    w.dedent();
    w.line("}");
}

struct Hop<'a> {
    owner: &'a str,
    fields: &'a [FieldIR],
    field: &'a FieldIR,
}

struct ReadPlan<'a> {
    prefix: Vec<&'a FieldLineage>,
    hops: Vec<Hop<'a>>,
    needs_table: bool,
}

fn direct_plan<'a>(
    schema: &'a ResolvedSchema,
    latest: &NamedTypes<'a>,
    version: &'a VersionLineage,
    path: &[&'a FieldIR],
    ctx: &CodegenContext,
) -> Option<ReadPlan<'a>> {
    let ordered = &version.fields;
    let root_index = ordered
        .iter()
        .position(|field| field.field_id == path[0].id)?;
    let (prefix, root) = ordered.split_at(root_index);
    let root = &root[0];
    if root.lazy {
        return None;
    }

    let latest_id = container(path[0])?;
    let (shape, cast_reader) = match &root.mapping {
        FieldMapping::PassThrough { .. } => (
            schema.types.types.get(latest_id)?,
            latest_id.version != latest.get(&latest_id.name)?.0,
        ),
        FieldMapping::Cast {
            from: ResolvedTypeRef::Scalar(from),
            to: ResolvedTypeRef::Scalar(to),
            ..
        } if from.name == to.name && to == latest_id && to.version == latest.get(&to.name)?.0 => {
            (schema.types.types.get(from)?, true)
        }
        _ => return None,
    };
    let mut fields = shape.fields.as_slice();
    let mut owner = latest_id.name.as_str();
    let mut cast_reader = cast_reader;
    let mut hops = Vec::with_capacity(path.len() - 1);
    for (index, target) in path.iter().enumerate().skip(1) {
        // Historical struct casts bind fields by ID, including renamed fields.
        // A missing field or a changed value type is handled by the decoder.
        let field = fields.iter().find(|field| field.id == target.id)?;
        if field.lazy != target.lazy
            || (cast_reader
                && (field.lazy
                    || (index + 1 == path.len() && !same_seek_type(&field.ty, &target.ty))))
        {
            return None;
        }
        hops.push(Hop {
            owner,
            fields,
            field,
        });
        if index + 1 < path.len() {
            let id = container(field)?;
            let target_id = container(target)?;
            if id.name != target_id.name {
                return None;
            }
            fields = schema.types.types.get(id)?.fields.as_slice();
            owner = id.name.as_str();
            cast_reader = id != target_id;
        }
    }
    let leaf = hops.last()?;
    let needs_table = leaf.field.ty.any_node(&mut |ty| match ty {
        ResolvedTypeRef::Interned(_) => true,
        ResolvedTypeRef::Scalar(id) => ctx.record_uses_intern(id),
        ResolvedTypeRef::Union(id) => ctx.union_read_uses_intern(id),
        _ => false,
    });
    if needs_table && !version_uses_intern(schema, &version.fields) {
        return None;
    }
    Some(ReadPlan {
        prefix: prefix.iter().collect(),
        hops,
        needs_table,
    })
}

fn same_seek_type(source: &ResolvedTypeRef, target: &ResolvedTypeRef) -> bool {
    match (source, target) {
        (ResolvedTypeRef::Scalar(source), ResolvedTypeRef::Scalar(target)) => {
            source.name == target.name
        }
        (ResolvedTypeRef::Optional(source), ResolvedTypeRef::Optional(target))
        | (ResolvedTypeRef::Interned(source), ResolvedTypeRef::Interned(target)) => {
            same_seek_type(source, target)
        }
        _ => source == target,
    }
}

fn emit_reader(
    schema: &ResolvedSchema,
    latest: &NamedTypes<'_>,
    path: &[&FieldIR],
    reader: &str,
    ctx: &CodegenContext,
    w: &mut CodeWriter,
) {
    let leaf = path.last().unwrap();
    let ty = raw_seek_type(leaf, ctx);
    let ret = if seek_type_alias(leaf).is_some() {
        let alias = format!(
            "__PluckPath{}Value",
            reader.trim_start_matches("__pluck_path_")
        );
        let lifetime = if ty.contains("'buf") { "<'buf>" } else { "" };
        w.line("#[doc(hidden)]");
        w.line(&format!("pub type {alias}{lifetime} = {ty};"));
        format!("{alias}{lifetime}")
    } else {
        ty
    };
    let (generics, envelope_lt) = bounded_seek_lifetime(&ret);
    w.line("#[doc(hidden)]");
    w.line("#[allow(dead_code)]");
    w.line(&format!(
        "pub fn {reader}{generics}(envelope: &Envelope<{envelope_lt}>) -> PojocResult<{ret}> {{"
    ));
    w.indent();
    w.line("let __buf = envelope.payload;");
    w.line("match envelope.version {");
    w.indent();

    let projection = path
        .iter()
        .map(|field| field.name.as_str())
        .collect::<Vec<_>>()
        .join(".");
    let mut readers = VersionBodies::default();
    for version in &schema.lineage.versions {
        let mut body = CodeWriter::default();
        body.indent = w.indent + 1;
        if let Some(plan) = direct_plan(schema, latest, version, path, ctx) {
            emit_read_plan(schema, version, &plan, leaf, ctx, &mut body);
        } else {
            body.line(&format!(
                "Ok(decode_payload(envelope.version, __buf)?.{projection})"
            ));
        }
        readers.insert(version.version, body);
    }
    for (body, versions) in readers.into_groups() {
        w.line(&format!("{} => {{", version_pattern(&versions)));
        w.append(&body);
        w.line("},");
    }
    w.line("version => Err(Error::UnsupportedVersion(version)),");
    w.dedent();
    w.line("}");
    w.dedent();
    w.line("}");
    w.blank();
}

fn emit_read_plan(
    schema: &ResolvedSchema,
    version: &VersionLineage,
    plan: &ReadPlan<'_>,
    leaf: &FieldIR,
    ctx: &CodegenContext,
    w: &mut CodeWriter,
) {
    w.line("let __start = 0;");
    let bare_intern = matches!(leaf.ty, ResolvedTypeRef::Interned(_));
    emit_prologue(schema, version, plan.needs_table, bare_intern, w);
    emit_prefix(plan.prefix.iter().map(|field| &field.source_ty), w);
    for (index, hop) in plan.hops.iter().enumerate() {
        let optional_count = hop
            .fields
            .iter()
            .filter(|field| matches!(field.ty, ResolvedTypeRef::Optional(_)))
            .count();
        emit_optional_header_read(optional_count, w);
        let mut optional_counter = emit_prefix(
            hop.fields
                .iter()
                .take_while(|field| field.id != hop.field.id)
                .map(|field| &field.ty),
            w,
        );
        if index + 1 == plan.hops.len() {
            if bare_intern {
                emit_bare_interned_read(&hop.field.name, w);
            } else {
                emit_type_field_read(hop.owner, hop.field, &mut optional_counter, ctx, w);
            }
            emit_constraint_guard(leaf, &hop.field.name, w);
            w.line(&format!("Ok({})", hop.field.name));
        }
    }
}

fn emit_prefix<'a>(
    fields: impl Iterator<Item = &'a ResolvedTypeRef> + Clone,
    w: &mut CodeWriter,
) -> usize {
    let fixed = fields
        .clone()
        .try_fold(0usize, |bytes, ty| bytes.checked_add(wire_fixed_size(ty)?));
    if let Some(bytes) = fixed {
        if bytes > 0 {
            w.line(&format!(
                "let __end = __pos.checked_add({bytes}).ok_or(Error::UnexpectedEof)?;"
            ));
            w.line("if __end > __buf.len() { return Err(Error::UnexpectedEof); }");
            w.line("*__pos = __end;");
        }
        return 0;
    }
    let mut optional_counter = 0;
    for ty in fields {
        emit_field_type_skip(ty, &mut optional_counter, w);
    }
    optional_counter
}
