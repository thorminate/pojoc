use crate::schema::ir::layout::Tail;
use std::collections::BTreeMap;

pub(super) struct SchemaPlan {
    pub(super) latest: u64,
    pub(super) roots: BTreeMap<u64, RootPlan>,
    pub(super) records: BTreeMap<String, Vec<FieldPlan>>,
    pub(super) bounded: BTreeMap<String, Vec<FieldPlan>>,
    pub(super) imports: BTreeMap<String, usize>,
}

pub(super) struct RootPlan {
    pub(super) fields: Vec<FieldPlan>,
    pub(super) intern: bool,
    pub(super) fixed_size: Option<u64>,
    pub(super) initial_capacity: Option<u32>,
}

pub(super) struct FieldPlan {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) ty: WireType,
    pub(super) default: TsDefault,
    pub(super) seek: bool,
    pub(super) lazy: bool,
    pub(super) cast: bool,
    pub(super) tail: Option<Tail>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct UnionVariantPlan {
    pub(super) discriminant: u64,
    pub(super) name: String,
    pub(super) payload: WireType,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum WireType {
    Primitive(&'static str),
    Record {
        wire: String,
        current: String,
    },
    Enum {
        width: u8,
        valid: Vec<u32>,
        max: u32,
    },
    Bits {
        wire_width: usize,
        current_width: usize,
    },
    Union {
        width: u8,
        wire_variants: Vec<UnionVariantPlan>,
        current_variants: Vec<UnionVariantPlan>,
    },
    Array {
        item: Box<WireType>,
        count: Option<usize>,
    },
    Delta {
        item: Box<WireType>,
        count: Option<usize>,
    },
    Bytes(usize),
    Map {
        key: Box<WireType>,
        value: Box<WireType>,
        count: Option<usize>,
    },
    Tuple(Vec<WireType>),
    VFloat {
        min: f64,
        step: f64,
        width: usize,
    },
    Optional(Box<WireType>),
    Boxed(Box<WireType>),
    Constraint {
        inner: Box<WireType>,
        min: Option<f64>,
        max: Option<f64>,
    },
    Import {
        alias: String,
        version: u64,
    },
}

impl WireType {
    pub(super) fn as_primitive(&self) -> Option<&'static str> {
        match self {
            Self::Primitive(name) => Some(name),
            _ => None,
        }
    }

    pub(super) fn is_primitive(&self, name: &str) -> bool {
        matches!(self, Self::Primitive(p) if *p == name)
    }

    pub(super) fn is_optional(&self) -> bool {
        matches!(self, Self::Optional(_))
    }

    pub(super) fn unwrap_constraints(&self) -> &Self {
        let mut ty = self;
        while let Self::Constraint { inner, .. } = ty {
            ty = inner;
        }
        ty
    }

    pub(super) fn unwrap_wrappers(&self) -> &Self {
        let mut ty = self;
        while let Self::Optional(inner) | Self::Boxed(inner) | Self::Constraint { inner, .. } = ty {
            ty = inner;
        }
        ty
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum TsDefault {
    Null,
    Bool(bool),
    Integer(i128),
    Float(f64),
    Str(String),
    Items(Vec<TsDefault>),
    Pairs(Vec<(TsDefault, TsDefault)>),
    Bytes(Vec<u8>),
    Repeat(Box<TsDefault>),
}

pub(super) fn js_float(value: f64) -> String {
    format!("{value:?}").replace("e+", "e")
}

pub(super) fn js_option_usize(value: Option<usize>) -> String {
    match value {
        Some(n) => n.to_string(),
        None => "null".to_owned(),
    }
}

pub(super) fn js_option_f64(value: Option<f64>) -> String {
    match value {
        Some(n) => js_float(n),
        None => "null".to_owned(),
    }
}
