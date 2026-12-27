use super::lineage::SchemaLineage;
use crate::core::types::*;
use crate::schema::error::SchemaWarning;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FieldId(pub u64);

#[derive(Debug, Default)]
pub struct TypeRegistry {
    pub types: HashMap<TypeId, ResolvedType>,
}

pub fn latest_by_name<V>(items: &HashMap<TypeId, V>) -> HashMap<String, (i128, &V)> {
    let mut latest: HashMap<String, (i128, &V)> = HashMap::new();
    for (id, value) in items {
        let e = latest.entry(id.name.clone()).or_insert((id.version, value));
        if id.version > e.0 {
            *e = (id.version, value);
        }
    }
    latest
}

pub(crate) fn latest_at<'a, V>(items: &'a HashMap<TypeId, V>, name: &str, max_version: i128) -> Option<(&'a TypeId, &'a V)> {
    items.iter().filter(|(id, _)| id.name == name && id.version <= max_version).max_by_key(|(id, _)| id.version)
}

pub fn width_max_value(width: u8) -> u64 {
    (1u128 << (width as u32 * 8)) as u64 - 1
}

pub fn type_reaches_intern_table(
    types: &TypeRegistry,
    unions: &UnionRegistry,
    ty: &ResolvedTypeRef,
    visited: &mut HashSet<TypeId>,
) -> bool {
    let here = match ty {
        ResolvedTypeRef::Interned(_) => true,
        ResolvedTypeRef::Scalar(id) if !is_primitive(&id.name) => {
            visited.insert(id.clone())
                && types.types.get(id).is_some_and(|r| r.fields.iter().any(|f| type_reaches_intern_table(types, unions, &f.ty, visited)))
        }
        ResolvedTypeRef::Union(id) => {
            if !visited.insert(id.clone()) {
                return false;
            }
            let Some(pinned) = unions.unions.get(id) else {
                return false;
            };
            let Some((_, latest)) = unions.unions.iter().filter(|(k, _)| k.name == id.name).max_by_key(|(k, _)| k.version) else {
                return false;
            };
            let max_val = width_max_value(pinned.discriminant_width());
            latest
                .variants
                .iter()
                .filter(|v| v.discriminant <= max_val)
                .any(|v| type_reaches_intern_table(types, unions, &v.payload, visited))
        }
        _ => false,
    };
    here || ty.children().any(|c| type_reaches_intern_table(types, unions, c, visited))
}

#[derive(Debug, Clone)]
pub struct FieldIR {
    pub id: FieldId,
    pub wire_name: String,
    pub name: String,
    pub ty: ResolvedTypeRef,
    pub default: Option<DefaultValue>,
    pub lazy: bool,
    pub seekable: bool,
    pub doc: Vec<String>,
}

impl FieldIR {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: FieldId,
        wire_name: String,
        name: String,
        ty: ResolvedTypeRef,
        default: Option<DefaultValue>,
        lazy: bool,
        seekable: bool,
        doc: Vec<String>,
    ) -> Self {
        Self { id, wire_name, name, ty, default, lazy, seekable, doc }
    }
}

#[derive(Debug, Clone)]
pub struct EnumVariant {
    pub name: String,
    pub wire_value: u32,
    pub doc: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ResolvedEnum {
    pub variants: Vec<EnumVariant>,
    pub doc: Vec<String>,
}

impl ResolvedEnum {
    pub fn wire_value(&self, name: &str) -> Option<u32> {
        self.variants.iter().find(|v| v.name == name).map(|v| v.wire_value)
    }
    pub fn byte_width(&self) -> u8 {
        discriminant_byte_width(self.variants.len())
    }
}

#[derive(Debug, Default)]
pub struct EnumRegistry {
    pub enums: HashMap<TypeId, ResolvedEnum>,
}

#[derive(Debug, Clone)]
pub struct BitsetVariant {
    pub name: String,
    pub doc: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ResolvedBitset {
    pub variants: Vec<BitsetVariant>,
    pub doc: Vec<String>,
}

impl ResolvedBitset {
    pub fn byte_width(&self) -> usize {
        self.variants.len().div_ceil(8)
    }
}

#[derive(Debug, Default)]
pub struct BitsetRegistry {
    pub bitsets: HashMap<TypeId, ResolvedBitset>,
}

#[derive(Debug, Clone)]
pub struct UnionVariant {
    pub name: String,
    pub payload: ResolvedTypeRef,
    pub discriminant: u64,
    pub doc: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ResolvedUnion {
    pub variants: Vec<UnionVariant>,
    pub doc: Vec<String>,
}

impl ResolvedUnion {
    pub fn discriminant_width(&self) -> u8 {
        discriminant_byte_width(self.variants.len())
    }
}

fn discriminant_byte_width(count: usize) -> u8 {
    if count <= 256 {
        1
    } else if count <= 65536 {
        2
    } else {
        4
    }
}

#[derive(Debug, Default)]
pub struct UnionRegistry {
    pub unions: HashMap<TypeId, ResolvedUnion>,
}

#[derive(Debug)]
pub struct ResolvedType {
    pub fields: Vec<FieldIR>,
    pub(crate) bounded: Option<BoundedRecordLayout>,
    pub(crate) ancestor: Option<TypeId>,
    pub const_fields: Vec<ResolvedConst>,
    pub doc: Vec<String>,
}

#[derive(Debug)]
pub(crate) struct BoundedRecordLayout {
    pub fields: Vec<FieldIR>,
    pub tail: super::layout::Tail,
}

#[derive(Debug, Clone)]
pub struct ResolvedConst {
    pub name: String,
    pub rust_type: &'static str,
    pub value: DefaultValue,
    pub doc: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedVersion {
    pub version: i128,
    pub fields: Vec<FieldIR>,
    pub const_fields: Vec<ResolvedConst>,
}

#[derive(Debug)]
pub struct ResolvedSchema {
    pub name_hint: String,
    pub versions: Vec<ResolvedVersion>,
    pub types: TypeRegistry,
    pub enums: EnumRegistry,
    pub unions: UnionRegistry,
    pub bitsets: BitsetRegistry,
    pub lineage: SchemaLineage,
    pub imports: HashMap<String, Arc<ResolvedSchema>>,
    pub doc: Vec<String>,
    pub warnings: Vec<SchemaWarning>,
    pub source_path: Option<PathBuf>,
}

impl ResolvedSchema {
    pub fn warnings_recursive<'a>(&'a self, root: &'a Path) -> Vec<(&'a SchemaWarning, &'a Path)> {
        fn visit<'a>(
            s: &'a ResolvedSchema,
            path: &'a Path,
            seen: &mut HashSet<*const ResolvedSchema>,
            out: &mut Vec<(&'a SchemaWarning, &'a Path)>,
        ) {
            if !seen.insert(s) {
                return;
            }
            out.extend(s.warnings.iter().map(|w| (w, path)));
            for imp in s.imports.values() {
                visit(imp, imp.source_path.as_deref().unwrap_or(path), seen, out);
            }
        }
        let mut out = Vec::new();
        visit(self, root, &mut HashSet::new(), &mut out);
        out
    }
}

#[derive(Debug, Clone)]
pub enum DefaultValue {
    None,
    Bool(bool),
    Int(i128),
    Float(f64),
    Str(String),
    Array(Vec<DefaultValue>),
    Map(Vec<(DefaultValue, DefaultValue)>),
    Struct,
    FixedBytes(Vec<u8>),
    Tuple(Vec<DefaultValue>),
    EnumVariant { ty_name: String, variant: String },
    BitsetLiteral { ty_name: String, kvs: Vec<(String, bool)> },
    Repeat(Box<DefaultValue>),
}

pub type VersionContext = ResolvedVersion;

#[derive(Debug, Clone)]
pub enum TypeIR {
    U32,
    I32,
    F32,
    String,
    Array(Box<TypeIR>),
    Struct(TypeId),
}

impl TypeRegistry {
    pub fn latest_before(&self, name: &str, before_version: i128) -> Option<&ResolvedType> {
        latest_at(&self.types, name, before_version.checked_sub(1)?).map(|(_, ty)| ty)
    }
}

impl EnumRegistry {
    pub fn latest_before(&self, name: &str, before_version: i128) -> Option<(&TypeId, &ResolvedEnum)> {
        latest_at(&self.enums, name, before_version.checked_sub(1)?)
    }
}

impl UnionRegistry {
    pub fn latest_before(&self, name: &str, before_version: i128) -> Option<(&TypeId, &ResolvedUnion)> {
        latest_at(&self.unions, name, before_version.checked_sub(1)?)
    }
}
