use crate::schema::ir::ir_types::DefaultValue;
use crate::schema::span::Span;

pub type DefaultValueAst = DefaultValue;

#[derive(Debug)]
pub struct SchemaAst {
    pub name: String,
    pub imports: Vec<ImportDeclAst>,
    pub versions: Vec<VersionAst>,
    pub doc: Vec<String>,
    pub span: Span,
    pub line: u32,
}

#[derive(Debug)]
pub struct VersionAst {
    pub version: i128,
    pub blocks: Vec<VersionBlockAst>,
    pub span: Span,
    pub line: u32,
}

#[derive(Debug)]
pub enum VersionBlockAst {
    EnumDef(EnumDefAst),
    UnionDef(UnionDefAst),
    TypeDef(TypeDefAst),
    Fields(FieldsAst),
    Diff(Vec<DiffAst>),
    BitsetDef(BitsetDefAst),
}

impl VersionBlockAst {
    pub(crate) fn decl_header(&self) -> Option<(&str, &'static str, Span, u32)> {
        match self {
            Self::TypeDef(d) => Some((&d.name, "type", d.span, d.line)),
            Self::EnumDef(d) => {
                let (n, s, l) = d.header();
                Some((n, "enum", s, l))
            }
            Self::UnionDef(d) => {
                let (n, s, l) = d.header();
                Some((n, "union", s, l))
            }
            Self::BitsetDef(d) => {
                let (n, s, l) = d.header();
                Some((n, "bitset", s, l))
            }
            Self::Fields(_) | Self::Diff(_) => None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum GenericArgAst {
    Type(TypeAst),
    Wildcard,
}

#[derive(Debug, Clone)]
pub struct ExtendsAst {
    pub name: String,
    pub version: i128,
    pub args: Vec<GenericArgAst>,
    pub span: Span,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub struct TypeDefAst {
    pub name: String,
    pub params: Vec<String>,
    pub extends: Option<ExtendsAst>,
    pub body: TypeBody,
    pub doc: Vec<String>,
    pub span: Span,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub enum TypeBody {
    Fields(FieldsAst),
    Diff(Vec<DiffAst>),
}

#[derive(Debug, Clone)]
pub struct VariantNode {
    pub name: String,
    pub doc: Vec<String>,
    pub span: Span,
    pub line: u32,
}

pub type EnumVariantNode = VariantNode;
pub type BitsetVariantNode = VariantNode;

macro_rules! versioned_def {
    ($(#[$meta:meta])* $name:ident, $var:ty, $op:ty) => {
        $(#[$meta])*
        pub enum $name {
            Definition {
                name: String,
                variants: Vec<$var>,
                doc: Vec<String>,
                span: Span,
                line: u32,
            },
            Extension {
                name: String,
                base: ExtendsAst,
                ops: Vec<$op>,
                doc: Vec<String>,
                span: Span,
                line: u32,
            },
        }
        impl $name {
            pub fn name(&self) -> &str {
                self.header().0
            }
            pub(crate) fn header(&self) -> (&str, Span, u32) {
                match self {
                    Self::Definition { name, span, line, .. }
                    | Self::Extension { name, span, line, .. } => (name, *span, *line),
                }
            }
        }
    };
}

versioned_def!(
    #[derive(Debug)]
    EnumDefAst,
    VariantNode,
    EnumVariantOpAst
);
versioned_def!(
    #[derive(Debug)]
    BitsetDefAst,
    VariantNode,
    BitsetOpAst
);
versioned_def!(
    #[derive(Debug, Clone)]
    UnionDefAst,
    UnionVariantAst,
    UnionVariantOpAst
);

#[derive(Debug, Clone)]
pub enum EnumVariantOpAst {
    Add { name: String, doc: Vec<String>, span: Span, line: u32 },
    Rename { from: String, to: String, span: Span, line: u32 },
}

#[derive(Debug)]
pub enum BitsetOpAst {
    Add { name: String, doc: Vec<String>, span: Span, line: u32 },
    Remove { name: String, span: Span, line: u32 },
}

#[derive(Debug, Clone)]
pub struct UnionVariantAst {
    pub name: String,
    pub payload_ty: TypeAst,
    pub doc: Vec<String>,
    pub span: Span,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub enum UnionVariantOpAst {
    Add { name: String, payload_ty: TypeAst, doc: Vec<String>, span: Span, line: u32 },
    Rename { from: String, to: String, span: Span, line: u32 },
}

#[derive(Debug, Clone)]
pub struct FieldsAst {
    pub fields: Vec<FieldAst>,
    pub const_fields: Vec<ConstFieldAst>,
}

#[derive(Debug, Clone)]
pub struct FieldAst {
    pub name: String,
    pub ty: TypeAst,
    pub default: Option<DefaultValue>,
    pub lazy: bool,
    pub seekable: bool,
    pub doc: Vec<String>,
    pub span: Span,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub struct ConstFieldAst {
    pub name: String,
    pub ty: TypeAst,
    pub value: DefaultValue,
    pub doc: Vec<String>,
    pub span: Span,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub struct ImportDeclAst {
    pub path: String,
    pub alias: String,
    pub span: Span,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub enum TypeAst {
    Named(String),
    Generic(String, Vec<TypeAst>, Option<String>),
    Optional(Box<TypeAst>),
    Array(Box<TypeAst>),
    FixedArray(Box<TypeAst>, usize),
    DeltaArray(Box<TypeAst>),
    FixedDeltaArray(Box<TypeAst>, usize),
    FixedString(usize),
    Map(Box<TypeAst>, Box<TypeAst>),
    FixedMap(Box<TypeAst>, Box<TypeAst>, usize),
    Tuple(Vec<TypeAst>),
    VFloat { min: f64, max: f64, step: f64 },
    Constrained { inner: Box<TypeAst>, min: Option<f64>, max: Option<f64> },
    Interned(Box<TypeAst>),
    Imported { alias: String, version: i128 },
    Wildcard,
}

#[derive(Debug, Clone)]
pub enum DiffAst {
    Add { field: FieldAst },
    AddConst { field: ConstFieldAst },
    Remove { name: String, span: Span, line: u32 },
    Rename { from: String, to: String, span: Span, line: u32 },
    UpdateType { name: String, ty: TypeAst, lazy: bool, seekable: bool, span: Span, line: u32 },
    Transform { from: String, to: String, ty: Option<TypeAst>, lazy: bool, seekable: bool, span: Span, line: u32 },
    UpdateConst { name: String, ty: TypeAst, value: DefaultValue, span: Span, line: u32 },
    TransformConst { from: String, to: String, ty: TypeAst, value: DefaultValue, span: Span, line: u32 },
}

impl DiffAst {
    pub(crate) fn target_name(&self) -> &str {
        match self {
            Self::Add { field } => &field.name,
            Self::AddConst { field } => &field.name,
            Self::Remove { name, .. } | Self::UpdateType { name, .. } | Self::UpdateConst { name, .. } => name,
            Self::Rename { from, .. } | Self::Transform { from, .. } | Self::TransformConst { from, .. } => from,
        }
    }
}
