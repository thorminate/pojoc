use super::ir_types::*;
use super::layout::{FixedWidths, Tail, select_tail};
use crate::core::types::*;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone)]
pub enum FieldMapping {
    PassThrough { target_name: String },
    Cast { target_name: String, from: ResolvedTypeRef, to: ResolvedTypeRef },
    Discard,
}

#[derive(Debug, Clone)]
pub struct FieldLineage {
    pub field_id: FieldId,
    pub source_name: String,
    pub source_ty: ResolvedTypeRef,
    pub mapping: FieldMapping,
    pub lazy: bool,
    pub seekable: bool,
}

impl FieldLineage {
    pub(crate) fn target_name(&self) -> Option<&str> {
        match &self.mapping {
            FieldMapping::PassThrough { target_name } | FieldMapping::Cast { target_name, .. } => Some(target_name),
            FieldMapping::Discard => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct MissingField {
    pub field_id: FieldId,
    pub target_name: String,
    pub ty: ResolvedTypeRef,
    pub default: Option<DefaultValue>,
    pub lazy: bool,
}

#[derive(Debug)]
pub struct VersionLineage {
    pub version: i128,
    pub fields: Vec<FieldLineage>,
    pub missing: Vec<MissingField>,
    pub(crate) tail: Option<Tail>,
}

impl VersionLineage {
    pub(crate) fn tail_for(&self, field: FieldId) -> Option<Tail> {
        self.tail.filter(|_| self.fields.last().is_some_and(|f| f.field_id == field))
    }
}

#[derive(Debug)]
pub struct SchemaLineage {
    pub latest_version: i128,
    pub versions: Vec<VersionLineage>,
}

impl SchemaLineage {
    pub fn build(schema: &ResolvedSchema) -> Self {
        Self::build_from(&schema.versions, &mut FixedWidths { records: &schema.types.types, cached_records: Default::default() })
    }

    pub(crate) fn build_from(versions: &[ResolvedVersion], widths: &mut FixedWidths<'_>) -> Self {
        let latest = versions.last().expect("schema must have at least one version");
        let mut previous = None;
        let versions = versions
            .iter()
            .map(|ver| {
                let layout = build_version_lineage(ver, latest, previous, widths);
                previous = layout.tail.map(|_| layout.fields.last().unwrap().field_id);
                layout
            })
            .collect();
        Self { latest_version: latest.version, versions }
    }
}

fn build_version_lineage(
    ver: &ResolvedVersion,
    latest: &ResolvedVersion,
    previous: Option<FieldId>,
    widths: &mut FixedWidths<'_>,
) -> VersionLineage {
    let latest_by_id: HashMap<_, _> = latest.fields.iter().map(|f| (f.id, f)).collect();
    let ver_ids: HashSet<_> = ver.fields.iter().map(|f| f.id).collect();
    let mut sources: Vec<_> = ver.fields.iter().collect();
    sources.sort_by(|a, b| wire_key(a).cmp(&wire_key(b)));
    let tail = select_tail(&sources, previous, widths).map(|(index, kind)| {
        let field = sources.remove(index);
        sources.push(field);
        kind
    });
    let fields = sources
        .into_iter()
        .map(|src| {
            let mapping = match latest_by_id.get(&src.id) {
                None => FieldMapping::Discard,
                Some(dst) if src.ty == dst.ty => FieldMapping::PassThrough { target_name: dst.name.clone() },
                Some(dst) => FieldMapping::Cast { target_name: dst.name.clone(), from: src.ty.clone(), to: dst.ty.clone() },
            };
            FieldLineage {
                field_id: src.id,
                source_name: src.name.clone(),
                source_ty: src.ty.clone(),
                mapping,
                lazy: src.lazy,
                seekable: src.seekable,
            }
        })
        .collect();
    let missing = latest
        .fields
        .iter()
        .filter(|f| !ver_ids.contains(&f.id))
        .map(|f| MissingField { field_id: f.id, target_name: f.name.clone(), ty: f.ty.clone(), default: f.default.clone(), lazy: f.lazy })
        .collect();
    VersionLineage { version: ver.version, fields, missing, tail }
}

pub(crate) fn is_fixed_wire_type(ty: &ResolvedTypeRef, lazy: bool) -> bool {
    !lazy && matches!(type_info(ty).wire_size, WireSize::Fixed(_)) && !contains_fixed_map(ty) && !contains_enum_under_closure(ty)
}

fn wire_key(f: &FieldIR) -> (u8, &str, u64) {
    let rank = if is_fixed_wire_type(&f.ty, f.lazy) {
        0
    } else if f.seekable {
        1
    } else {
        2
    };
    (rank, &f.wire_name, f.id.0)
}

pub(super) fn sort_wire_fields(fields: &mut [FieldIR]) {
    fields.sort_by(|a, b| wire_key(a).cmp(&wire_key(b)));
}
