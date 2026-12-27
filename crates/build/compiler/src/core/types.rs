use heck::ToSnakeCase;
use std::collections::HashSet;

mod primitive;
pub(crate) use primitive::primitive_info;

#[derive(Debug, Clone)]
pub struct CodegenContext {
    pub borrows_input: HashSet<String>,
    pub fallible_encode: HashSet<String>,
    pub record_intern: HashSet<TypeId>,
    pub union_read_intern: HashSet<TypeId>,
    pub union_write_intern: HashSet<TypeId>,
    pub emit_serde: bool,
}

#[allow(clippy::derivable_impls)]
impl Default for CodegenContext {
    fn default() -> Self {
        Self {
            borrows_input: HashSet::new(),
            fallible_encode: HashSet::new(),
            record_intern: HashSet::new(),
            union_read_intern: HashSet::new(),
            union_write_intern: HashSet::new(),
            emit_serde: cfg!(feature = "serde"),
        }
    }
}

impl CodegenContext {
    pub fn borrows_input(&self, name: &str) -> bool {
        self.borrows_input.contains(name)
    }
    pub fn fallible_encode(&self, name: &str) -> bool {
        self.fallible_encode.contains(name)
    }
    pub fn record_uses_intern(&self, id: &TypeId) -> bool {
        self.record_intern.contains(id)
    }
    pub fn union_read_uses_intern(&self, id: &TypeId) -> bool {
        self.union_read_intern.contains(id)
    }
    pub fn union_write_uses_intern(&self, id: &TypeId) -> bool {
        self.union_write_intern.contains(id)
    }
    pub fn type_info(&self, ty: &ResolvedTypeRef) -> TypeInfo {
        type_info_with(ty, &self.borrows_input)
    }
}

pub(crate) fn record_codec_name(id: &TypeId) -> String {
    format!("{}_v{}", id.name.to_snake_case(), id.version)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TypeId {
    pub name: String,
    pub version: i128,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VFloatBacking {
    U16,
    U32,
}

impl VFloatBacking {
    const fn meta(self) -> (&'static str, usize, &'static str, &'static str) {
        match self {
            Self::U16 => ("u16", 2, "read_u16", "write_u16"),
            Self::U32 => ("u32", 4, "read_u32", "write_u32"),
        }
    }
    pub fn rust_int_type(&self) -> &'static str {
        self.meta().0
    }
    pub fn wire_size(&self) -> usize {
        self.meta().1
    }
    pub fn read_fn(&self) -> &'static str {
        self.meta().2
    }
    pub fn write_fn(&self) -> &'static str {
        self.meta().3
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedTypeRef {
    Scalar(TypeId),
    Enum(TypeId, u8),
    Bitset(TypeId, usize),
    Union(TypeId),
    Array(Box<ResolvedTypeRef>),
    FixedArray(Box<ResolvedTypeRef>, usize),
    DeltaArray(Box<ResolvedTypeRef>),
    FixedDeltaArray(Box<ResolvedTypeRef>, usize),
    FixedString(usize),
    Map(Box<ResolvedTypeRef>, Box<ResolvedTypeRef>),
    FixedMap(Box<ResolvedTypeRef>, Box<ResolvedTypeRef>, usize),
    Tuple(Vec<ResolvedTypeRef>),
    VFloat { min: f64, max: f64, step: f64, backing: VFloatBacking },
    Optional(Box<ResolvedTypeRef>),
    Boxed(Box<ResolvedTypeRef>),
    Constrained { inner: Box<ResolvedTypeRef>, min: Option<f64>, max: Option<f64> },
    Interned(Box<ResolvedTypeRef>),
    ImportedSchema { alias: String, root_name: String, version: i128 },
}

impl ResolvedTypeRef {
    pub(crate) fn split_optional(&self) -> (&Self, bool) {
        match self {
            Self::Optional(inner) => (inner, true),
            _ => (self, false),
        }
    }

    pub fn children(&self) -> impl Iterator<Item = &ResolvedTypeRef> {
        use ResolvedTypeRef::*;
        let (pair, list): ([Option<&Self>; 2], &[Self]) = match self {
            Array(i)
            | FixedArray(i, _)
            | DeltaArray(i)
            | FixedDeltaArray(i, _)
            | Optional(i)
            | Boxed(i)
            | Constrained { inner: i, .. }
            | Interned(i) => ([Some(i), None], &[]),
            Map(k, v) | FixedMap(k, v, _) => ([Some(k), Some(v)], &[]),
            Tuple(els) => ([None, None], els.as_slice()),
            _ => ([None, None], &[]),
        };
        pair.into_iter().flatten().chain(list.iter())
    }
    pub fn any_node(&self, f: &mut impl FnMut(&Self) -> bool) -> bool {
        f(self) || self.children().any(|c| c.any_node(f))
    }
    pub fn for_each_node(&self, f: &mut impl FnMut(&Self)) {
        f(self);
        for c in self.children() {
            c.for_each_node(f);
        }
    }
    pub fn type_id(&self) -> Option<&TypeId> {
        use ResolvedTypeRef::*;
        match self {
            Scalar(id) | Enum(id, _) | Union(id) | Bitset(id, _) => Some(id),
            Array(t)
            | FixedArray(t, _)
            | DeltaArray(t)
            | FixedDeltaArray(t, _)
            | Map(_, t)
            | FixedMap(_, t, _)
            | Optional(t)
            | Boxed(t)
            | Constrained { inner: t, .. }
            | Interned(t) => t.type_id(),
            _ => None,
        }
    }
}

pub fn normalize_type(name: &str) -> &str {
    match name {
        "byte" | "uchar" => "u8",
        "ushort" => "u16",
        "uint" => "u32",
        "ulong" => "u64",
        "char" => "i8",
        "short" => "i16",
        "int" => "i32",
        "long" => "i64",
        "float" => "f32",
        "double" => "f64",
        "boolean" => "bool",
        "str" => "string",
        o => o,
    }
}
pub fn is_bulk_castable_scalar(name: &str) -> bool {
    let n = normalize_type(name);
    n != "bool" && primitive_info(n).is_some_and(|p| matches!(p.wire_size, WireSize::Fixed(_)))
}
pub fn is_primitive(name: &str) -> bool {
    primitive_info(name).is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireSize {
    Fixed(usize),
    Variable,
}

pub struct TypeInfo {
    pub wire_size: WireSize,
    pub rust_type: String,
    pub skip_stmt: String,
    pub read_fn: String,
    pub write_fn: String,
    pub default_expr: String,
    pub size_fn: Option<String>,
}

impl TypeInfo {
    fn new(
        ws: WireSize,
        rt: impl Into<String>,
        sk: impl Into<String>,
        r: impl Into<String>,
        w: impl Into<String>,
        d: impl Into<String>,
    ) -> Self {
        Self {
            wire_size: ws,
            rust_type: rt.into(),
            skip_stmt: sk.into(),
            read_fn: r.into(),
            write_fn: w.into(),
            default_expr: d.into(),
            size_fn: None,
        }
    }
    pub fn size_expr(&self, is_ref: bool, acc: &str) -> String {
        match self.wire_size {
            WireSize::Fixed(n) => n.to_string(),
            WireSize::Variable if self.rust_type == "PojocString" || self.rust_type == "&'buf str" => {
                format!("varint_size({acc}.len()) + {acc}.len()")
            }
            WireSize::Variable if self.size_fn.is_some() => {
                format!("{}({}{acc} as usize)", self.size_fn.as_deref().unwrap(), if is_ref { "*" } else { "" })
            }
            WireSize::Variable => format!(
                "size_hint_{}({}{acc})",
                self.rust_type.split('<').next().unwrap_or(&self.rust_type).to_snake_case(),
                if is_ref { "" } else { "&" }
            ),
        }
    }
}

pub(crate) fn width_prim_names(w: u8) -> (&'static str, &'static str, &'static str) {
    match w {
        1 => ("u8", "read_u8", "write_u8"),
        2 => ("u16", "read_u16", "write_u16"),
        _ => ("u32", "read_u32", "write_u32"),
    }
}
fn maybe_borrowed(name: &str, borrows: &HashSet<String>) -> String {
    if borrows.contains(name) { format!("{name}<'buf>") } else { name.into() }
}
fn advance_stmt(n: usize, err: &str) -> String {
    format!(
        "{{ let __end = __pos.checked_add({n}).ok_or(Error::{err})?; if __end > __buf.len() {{ return Err(Error::{err}); }} *__pos = __end; }}"
    )
}

pub fn type_info(ty: &ResolvedTypeRef) -> TypeInfo {
    type_info_with(ty, &HashSet::new())
}

pub fn type_info_with(ty: &ResolvedTypeRef, borrows: &HashSet<String>) -> TypeInfo {
    use ResolvedTypeRef::*;
    use WireSize::{Fixed, Variable};
    match ty {
        Scalar(id) if is_primitive(&id.name) => scalar_info(&id.name, borrows),
        Scalar(id) => {
            let mut info = scalar_info(&id.name, borrows);
            let sfx = format!("_v{}", id.version);
            info.read_fn.push_str(&sfx);
            info.write_fn.push_str(&sfx);
            info.skip_stmt = format!("skip_{}(__buf, __pos)?;", record_codec_name(id));
            info
        }
        Enum(id, w) => {
            let (_, r, wf) = width_prim_names(*w);
            TypeInfo::new(Fixed(*w as usize), &id.name, format!("let _ = {r}(__buf, __pos)?;"), r, wf, format!("{}::default()", id.name))
        }
        Union(id) => {
            let l = record_codec_name(id);
            TypeInfo::new(
                Variable,
                maybe_borrowed(&id.name, borrows),
                format!("skip_{l}(__buf, __pos)?;"),
                format!("read_{l}"),
                format!("write_{l}"),
                "Default::default()",
            )
        }
        Bitset(id, w) => {
            let l = record_codec_name(id);
            let sk = if *w == 0 { String::new() } else { advance_stmt(*w, "UnexpectedEof") };
            TypeInfo::new(Fixed(*w), &id.name, sk, format!("read_{l}"), format!("write_{l}"), format!("{}::default()", id.name))
        }
        FixedString(n) => TypeInfo::new(
            Fixed(*n),
            format!("[u8; {n}]"),
            advance_stmt(*n, "InvalidLength"),
            format!("read_fixed_bytes::<{n}>"),
            format!("write_fixed_bytes::<{n}>"),
            format!("[0u8; {n}]"),
        ),
        FixedArray(inner, n) => {
            let i = type_info_with(inner, borrows);
            let ws = match i.wire_size {
                Fixed(s) => Fixed(s * n),
                Variable => Variable,
            };
            TypeInfo::new(
                ws,
                format!("[{}; {n}]", i.rust_type),
                format!("for _ in 0..{n} {{ {} }}", i.skip_stmt),
                format!("read_fixed_array::<{n}>"),
                format!("write_fixed_array::<{n}>"),
                "std::array::from_fn(|_| Default::default())",
            )
        }
        Array(inner) => {
            let i = type_info_with(inner, borrows);
            let sk = if let Scalar(id) = inner.as_ref()
                && is_bulk_castable_scalar(&id.name)
                && let Fixed(w) = i.wire_size
            {
                let (d, m) = if w > 1 { (format!(" / {w}"), format!(" * {w}")) } else { (String::new(), String::new()) };
                format!(
                    "{{ let __n = read_array_len(__buf, __pos)?; let __available = __buf.len().saturating_sub(*__pos){d}; *__pos += __n.min(__available){m}; if __n > __available {{ return Err(Error::UnexpectedEof); }} }}"
                )
            } else {
                format!("{{ let __n = read_array_len(__buf, __pos)?; for _ in 0..__n {{ {} }} }}", i.skip_stmt)
            };
            TypeInfo::new(Variable, format!("PojocVec<{}>", i.rust_type), sk, "read_array", "write_array", "PojocVec::new()")
        }
        DeltaArray(inner) => {
            let t = type_info_with(inner, borrows).rust_type;
            TypeInfo::new(
                Variable,
                format!("PojocVec<{t}>"),
                format!("skip_delta_array::<{t}>(__buf, __pos)?;"),
                format!("read_delta_array::<{t}>"),
                format!("write_delta_array::<{t}>"),
                "PojocVec::new()",
            )
        }
        FixedDeltaArray(inner, n) => {
            let t = type_info_with(inner, borrows).rust_type;
            TypeInfo::new(
                Variable,
                format!("[{t}; {n}]"),
                format!("skip_fixed_delta_array::<{t}, {n}>(__buf, __pos)?;"),
                format!("read_fixed_delta_array::<{t}, {n}>"),
                format!("write_fixed_delta_array::<{t}, {n}>"),
                "std::array::from_fn(|_| Default::default())",
            )
        }
        Map(k, v) => {
            let (ki, vi) = (type_info_with(k, borrows), type_info_with(v, borrows));
            TypeInfo::new(
                Variable,
                format!("PojocMap<{}, {}>", ki.rust_type, vi.rust_type),
                format!("{{ let __n = read_array_len(__buf, __pos)?; for _ in 0..__n {{ {} {} }} }}", ki.skip_stmt, vi.skip_stmt),
                "/* inline */",
                "/* inline */",
                "PojocMap::default()",
            )
        }
        FixedMap(k, v, n) => {
            let (ki, vi) = (type_info_with(k, borrows), type_info_with(v, borrows));
            let ws = match (ki.wire_size, vi.wire_size) {
                (Fixed(ks), Fixed(vs)) => ks.checked_add(vs).and_then(|w| w.checked_mul(*n)).map_or(Variable, Fixed),
                _ => Variable,
            };
            TypeInfo::new(
                ws,
                format!("PojocFixedMap<{}, {}, {n}>", ki.rust_type, vi.rust_type),
                format!("for _ in 0..{n} {{ {} {} }}", ki.skip_stmt, vi.skip_stmt),
                format!("read_fixed_map::<{n}>"),
                format!("write_fixed_map::<{n}>"),
                "Default::default()",
            )
        }
        Tuple(els) => {
            let infos: Vec<_> = els.iter().map(|e| type_info_with(e, borrows)).collect();
            let ws = els
                .iter()
                .zip(&infos)
                .try_fold(0usize, |a, (e, i)| match i.wire_size {
                    Fixed(n) if !contains_fixed_map(e) => Some(a + n),
                    _ => None,
                })
                .map_or(Variable, Fixed);
            let j = |f: fn(&TypeInfo) -> &str, sep: &str| infos.iter().map(f).collect::<Vec<_>>().join(sep);
            TypeInfo::new(
                ws,
                format!("({})", j(|i| &i.rust_type, ", ")),
                j(|i| &i.skip_stmt, " "),
                "read_tuple",
                "write_tuple",
                format!("({})", j(|i| &i.default_expr, ", ")),
            )
        }
        VFloat { min, backing, .. } => TypeInfo::new(
            Fixed(backing.wire_size()),
            "f32",
            format!("let _ = {}(__buf, __pos)?;", backing.read_fn()),
            backing.read_fn(),
            backing.write_fn(),
            format!("{}f32", *min as f32),
        ),
        Optional(inner) => {
            let i = type_info_with(inner, borrows);
            TypeInfo::new(
                Variable,
                format!("Option<{}>", i.rust_type),
                format!("if read_u8(__buf, __pos)? != 0 {{ {} }}", strip_braces(&i.skip_stmt)),
                "/* inline */",
                "/* inline */",
                "None",
            )
        }
        Boxed(inner) => {
            let i = type_info_with(inner, borrows);
            let def =
                if i.default_expr.ends_with("::default()") { "Box::default()".into() } else { format!("Box::new({})", i.default_expr) };
            TypeInfo::new(i.wire_size, format!("Box<{}>", i.rust_type), i.skip_stmt, "/* inline */", "/* inline */", def)
        }
        Constrained { inner, .. } => type_info_with(inner, borrows),
        Interned(inner) => {
            let i = type_info_with(inner, borrows);
            TypeInfo::new(Variable, i.rust_type, "skip_varint64(__buf, __pos)?;", "/* inline */", "/* inline */", i.default_expr)
        }
        ImportedSchema { alias, root_name, version } => {
            let m = alias.to_snake_case();
            let q = format!("{m}::{root_name}");
            TypeInfo::new(
                Variable,
                maybe_borrowed(&q, borrows),
                format!("{m}::skip_inline_v{version}(__buf, __pos)?;"),
                format!("{m}::decode_inline_v{version}"),
                format!("{m}::encode_inline_v{version}"),
                format!("{q}::default()"),
            )
        }
    }
}

fn scalar_info(name: &str, borrows: &HashSet<String>) -> TypeInfo {
    let n = normalize_type(name);
    if let Some(p) = primitive_info(n) {
        let r = format!("read_{n}");
        let sk = match p.wire_size {
            WireSize::Fixed(_) => format!("let _ = {r}(__buf, __pos)?;"),
            WireSize::Variable => format!("skip_{n}(__buf, __pos)?;"),
        };
        let mut info = TypeInfo::new(p.wire_size, p.rust_type, sk, r, format!("write_{n}"), p.rust_default);
        info.size_fn = matches!(n, "varint32" | "varint64").then(|| "varint_size".into());
        return info;
    }
    let l = name.to_snake_case();
    TypeInfo::new(
        WireSize::Variable,
        maybe_borrowed(name, borrows),
        format!("skip_{l}(__buf, __pos)?;"),
        format!("read_{l}"),
        format!("write_{l}"),
        "Default::default()",
    )
}

fn strip_braces(s: &str) -> &str {
    let s = s.trim();
    if let Some(i) = s.strip_prefix('{').and_then(|s| s.strip_suffix('}'))
        && i.chars().try_fold(0i32, |d, c| match c {
            '{' => Some(d + 1),
            '}' if d > 0 => Some(d - 1),
            '}' => None,
            _ => Some(d),
        }) == Some(0)
    {
        return i.trim();
    }
    s
}

pub fn contains_fixed_map(ty: &ResolvedTypeRef) -> bool {
    match ty {
        ResolvedTypeRef::FixedMap(..) | ResolvedTypeRef::Boxed(..) => true,
        ResolvedTypeRef::FixedArray(i, _) | ResolvedTypeRef::Constrained { inner: i, .. } => contains_fixed_map(i),
        ResolvedTypeRef::Tuple(els) => els.iter().any(contains_fixed_map),
        _ => false,
    }
}
pub fn contains_enum_under_closure(ty: &ResolvedTypeRef) -> bool {
    fn go(t: &ResolvedTypeRef, c: bool) -> bool {
        match t {
            ResolvedTypeRef::Enum(..) => c,
            ResolvedTypeRef::FixedArray(i, _) => go(i, true),
            ResolvedTypeRef::Tuple(els) => els.iter().any(|e| go(e, c)),
            ResolvedTypeRef::Constrained { inner: i, .. } => go(i, c),
            _ => false,
        }
    }
    go(ty, false)
}
pub fn contains_interned(ty: &ResolvedTypeRef) -> bool {
    ty.any_node(&mut |t| matches!(t, ResolvedTypeRef::Interned(_)))
}
pub fn is_delta_eligible(ty: &ResolvedTypeRef) -> bool {
    matches!(ty, ResolvedTypeRef::Scalar(id) if is_delta_eligible_str(normalize_type(&id.name)))
}
pub fn is_delta_eligible_str(s: &str) -> bool {
    matches!(s, "u8" | "u16" | "u32" | "u64" | "i8" | "i16" | "i32" | "i64")
}
