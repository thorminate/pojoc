mod decode;
mod encode;
mod seek;
mod stream;
mod structs;
pub mod typescript;

use crate::core::types::{
    CodegenContext, ResolvedTypeRef, TypeId, WireSize, is_bulk_castable_scalar, is_primitive, normalize_type, type_info,
};
use crate::schema::ir::ir_types::{
    DefaultValue, FieldIR, ResolvedSchema, ResolvedType, ResolvedUnion, latest_by_name, type_reaches_intern_table, width_max_value,
};
use crate::schema::ir::layout::{FixedWidths, Tail, tail_value_type};
use crate::schema::ir::lineage::FieldLineage;
use heck::ToSnakeCase;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

pub mod writer;
use writer::{CodeWriter, VersionBodies, version_pattern};

pub(super) struct Gen<'a> {
    pub(super) schema: &'a ResolvedSchema,
    pub(super) ctx: &'a CodegenContext,
    pub(super) w: CodeWriter,
}

impl ResolvedType {
    fn codec_layouts(&self) -> impl Iterator<Item = (&'static str, &[FieldIR], Option<Tail>)> {
        std::iter::once(("", self.fields.as_slice(), None))
            .chain(self.bounded.iter().map(|b| ("_bounded", b.fields.as_slice(), Some(b.tail))))
    }
}

impl<'a> Gen<'a> {
    pub(super) fn new(schema: &'a ResolvedSchema, ctx: &'a CodegenContext, indent: usize) -> Self {
        Self { schema, ctx, w: CodeWriter { buf: String::new(), indent } }
    }
    pub(super) fn sub(&self) -> Self {
        Self::new(self.schema, self.ctx, self.w.indent + 1)
    }
    pub(super) fn line(&mut self, s: &str) {
        self.w.lines(s);
    }
    pub(super) fn blank(&mut self) {
        self.w.blank();
    }
    pub(super) fn indent(&mut self) {
        self.w.indent();
    }
    pub(super) fn dedent(&mut self) {
        self.w.dedent();
    }
    pub(super) fn sc(&mut self, head: impl fmt::Display, f: impl FnOnce(&mut Self)) {
        self.sc_end(head, "}", f);
    }
    pub(super) fn sc_end(&mut self, head: impl fmt::Display, close: &str, f: impl FnOnce(&mut Self)) {
        self.w.ln(format_args!("{head}"));
        self.w.indent();
        f(self);
        self.w.dedent();
        self.w.line(close);
    }
    pub(super) fn latest_field(&self, name: &str) -> &'a FieldIR {
        self.schema.versions.last().unwrap().fields.iter().find(|f| f.name == name).unwrap()
    }
    pub(super) fn emit_constraint_guard(&mut self, f: &FieldIR, acc: &str) {
        let (ty, optional) = f.ty.split_optional();
        if let ResolvedTypeRef::Constrained { inner, min, max } = ty {
            self.emit_bound(inner, if optional { "__cval" } else { acc }, optional, optional.then_some(acc), &f.name, (*min, *max));
        }
    }
    pub(super) fn emit_union_constraint_guard(&mut self, payload: &ResolvedTypeRef, acc: &str, vname: &str) {
        if let ResolvedTypeRef::Constrained { inner, min, max } = payload {
            self.emit_bound(inner, acc, true, None, vname, (*min, *max));
        }
    }
    fn emit_bound(
        &mut self,
        inner: &ResolvedTypeRef,
        acc: &str,
        is_ref: bool,
        opt: Option<&str>,
        field: &str,
        bounds: (Option<f64>, Option<f64>),
    ) {
        let is_cnt = matches!(inner, ResolvedTypeRef::Array(_) | ResolvedTypeRef::DeltaArray(_) | ResolvedTypeRef::Map(..))
            || matches!(inner, ResolvedTypeRef::Scalar(id) if normalize_type(&id.name) == "string");
        let val = if is_cnt {
            format!("({acc}.len() as f64)")
        } else if is_ref {
            format!("(*{acc} as f64)")
        } else {
            format!("({acc} as f64)")
        };
        if let Some(stmt) = constraint_guard_expr(&val, field, bounds.0, bounds.1, opt) {
            self.line(&stmt);
        }
    }
}

macro_rules! ln { ($g:expr, $($arg:tt)*) => { $g.w.ln(format_args!($($arg)*)) }; }
pub(super) use ln;

pub(crate) fn wire_fixed_size(ty: &ResolvedTypeRef) -> Option<usize> {
    match type_info(ty).wire_size {
        WireSize::Fixed(n) => Some(n),
        WireSize::Variable => None,
    }
}
pub(crate) fn sorted_by_id<T>(map: &HashMap<TypeId, T>) -> Vec<(&TypeId, &T)> {
    let mut out: Vec<_> = map.iter().collect();
    out.sort_by_key(|(id, _)| (id.name.as_str(), id.version));
    out
}
pub(crate) fn sorted_latest<T>(map: &HashMap<TypeId, T>) -> Vec<(String, i128, &T)> {
    let mut out: Vec<_> = latest_by_name(map).into_iter().map(|(n, (v, t))| (n, v, t)).collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}
pub(crate) fn optional_count<'a>(tys: impl Iterator<Item = &'a ResolvedTypeRef>) -> usize {
    tys.filter(|t| matches!(t, ResolvedTypeRef::Optional(_))).count()
}
pub(crate) fn presence_bit(bit: usize) -> String {
    format!("(__header[{}] & (1 << {})) != 0", bit / 8, bit % 8)
}
pub(crate) fn checked_advance_stmt(base: &str, bytes: usize, err: &str) -> String {
    format!(
        "{{ let __end = {base}.checked_add({bytes}).ok_or(Error::{err})?; if __end > __buf.len() {{ return Err(Error::{err}); }} *__pos = __end; }}"
    )
}
pub(crate) fn lt_params(borrows: bool) -> (&'static str, &'static str) {
    if borrows { ("<'buf>", "&'buf [u8]") } else { ("", "&[u8]") }
}
pub(crate) fn lt_tag(borrows: bool) -> &'static str {
    if borrows { "<'buf>" } else { "" }
}
pub(crate) fn is_fixed_wire_field(fl: &FieldLineage) -> bool {
    crate::schema::ir::lineage::is_fixed_wire_type(&fl.source_ty, fl.lazy)
}
pub(crate) fn wire_rank(fl: &FieldLineage) -> u8 {
    if is_fixed_wire_field(fl) {
        0
    } else if fl.seekable {
        1
    } else {
        2
    }
}
pub(crate) fn reaches_intern(schema: &ResolvedSchema, ty: &ResolvedTypeRef) -> bool {
    type_reaches_intern_table(&schema.types, &schema.unions, ty, &mut HashSet::new())
}
pub(crate) fn version_uses_intern(schema: &ResolvedSchema, fields: &[FieldLineage]) -> bool {
    let mut vis = HashSet::new();
    fields.iter().any(|f| type_reaches_intern_table(&schema.types, &schema.unions, &f.source_ty, &mut vis))
}
pub(super) fn bulk_tail_elem(ty: &ResolvedTypeRef) -> Option<&ResolvedTypeRef> {
    let ResolvedTypeRef::Array(item) = tail_value_type(ty) else { unreachable!() };
    matches!(item.as_ref(), ResolvedTypeRef::Scalar(id) if is_bulk_castable_scalar(&id.name)).then_some(item.as_ref())
}
pub(super) fn tail_empty_size(tail: Tail) -> usize {
    match tail {
        Tail::String | Tail::FixedItems(_) => 0,
        Tail::Strings(None) => 1,
        Tail::Strings(Some(n)) => n.saturating_sub(1),
    }
}
pub(super) fn constraint_guard_expr(val: &str, field: &str, min: Option<f64>, max: Option<f64>, opt: Option<&str>) -> Option<String> {
    let conds: Vec<_> = [min.map(|m| format!("{val} < {m}f64")), max.map(|m| format!("{val} > {m}f64"))].into_iter().flatten().collect();
    if conds.is_empty() {
        return None;
    }
    let fmt_o = |o: Option<f64>| o.map_or_else(|| "None".into(), |m| format!("Some({m}f64)"));
    let cond = conds.join(" || ");
    let guard = opt.map_or(cond.clone(), |o| format!("{o}.as_ref().is_some_and(|__cval| {cond})"));
    Some(format!(
        "if {guard} {{ return Err(Error::ConstraintViolation {{ field: {field:?}, min: {}, max: {} }}); }}",
        fmt_o(min),
        fmt_o(max)
    ))
}

#[derive(Clone, Copy, Debug)]
pub struct RustOptions {
    pub emit_serde: bool,
}
#[allow(clippy::derivable_impls)]
impl Default for RustOptions {
    fn default() -> Self {
        Self { emit_serde: cfg!(feature = "serde") }
    }
}

pub fn generate(schema: &ResolvedSchema) -> String {
    generate_with_options(schema, RustOptions::default())
}
pub fn generate_with_options(schema: &ResolvedSchema, options: RustOptions) -> String {
    generate_module(schema, true, options)
}

fn generate_module(schema: &ResolvedSchema, export_pluck: bool, options: RustOptions) -> String {
    let latest_unions = latest_by_name(&schema.unions.unions);
    let ctx = CodegenContext {
        borrows_input: compute_lifetime_infected(schema),
        fallible_encode: compute_constraint_infected(schema),
        record_intern: schema
            .types
            .types
            .keys()
            .filter(|id| reaches_intern(schema, &ResolvedTypeRef::Scalar((*id).clone())))
            .cloned()
            .collect(),
        union_read_intern: schema
            .unions
            .unions
            .iter()
            .filter(|(_, r)| r.variants.iter().any(|v| reaches_intern(schema, &v.payload)))
            .map(|(id, _)| id.clone())
            .collect(),
        union_write_intern: schema
            .unions
            .unions
            .iter()
            .filter(|(id, r)| {
                let max = width_max_value(r.discriminant_width());
                latest_unions[&id.name].1.variants.iter().filter(|v| v.discriminant <= max).any(|v| reaches_intern(schema, &v.payload))
            })
            .map(|(id, _)| id.clone())
            .collect(),
        emit_serde: options.emit_serde,
    };
    let mut g = Gen::new(schema, &ctx, 0);
    g.line("// @generated â€” do not edit\n// generated by pojoc\n\npub mod runtime { pub use pojoc::*; }\nuse runtime::*;");
    if options.emit_serde {
        g.line("// Requires `serde` with its `derive` feature and `pojoc` with its `serde` feature.");
    }
    g.blank();
    let mut aliases: Vec<_> = schema.imports.keys().collect();
    aliases.sort();
    for alias in aliases {
        let body = generate_module(&schema.imports[alias], false, options);
        g.sc(format_args!("pub mod {} {{", alias.to_snake_case()), |g| {
            for l in body.lines() {
                g.line(l);
            }
        });
        g.blank();
    }
    g.emit_enums();
    g.emit_structs();
    g.emit_bitsets();
    g.emit_unions();
    let decoders = g.emit_decode_functions(!export_pluck);
    g.emit_seek_functions(export_pluck);
    g.emit_dispatcher(&decoders);
    g.blank();
    g.emit_serve();
    g.blank();
    g.emit_size_hint_helpers();
    g.emit_size_hint_vn_functions();
    g.emit_encode_helpers();
    g.emit_encode_vn_functions(!export_pluck);
    g.w.finish()
}

pub(crate) fn fixed_payload_sizes(schema: &ResolvedSchema) -> BTreeMap<i128, u32> {
    let mut widths = FixedWidths { records: &schema.types.types, cached_records: Default::default() };
    schema
        .lineage
        .versions
        .iter()
        .filter_map(|v| {
            let sz = v.fields.iter().try_fold(0u32, |a, f| (!f.lazy).then(|| a.checked_add(widths.of(&f.source_ty)?)).flatten())?;
            Some((v.version, sz))
        })
        .collect()
}

pub(crate) fn version_bytes(mut v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while v >= 128 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
    out
}

impl Gen<'_> {
    fn emit_dispatcher(&mut self, decoders: &[Vec<i128>]) {
        let (name, latest) = (&self.schema.name_hint, self.schema.lineage.latest_version);
        let (needs_lt, fallible) = (self.ctx.borrows_input(name), self.ctx.fallible_encode(name));
        let fixed_sizes = fixed_payload_sizes(self.schema);
        let interned: HashSet<_> =
            self.schema.lineage.versions.iter().filter(|v| version_uses_intern(self.schema, &v.fields)).map(|v| v.version).collect();
        let needs_patch = |v| !fixed_sizes.contains_key(&v) && !interned.contains(&v);
        let has_dyn = self.schema.lineage.versions.iter().any(|v| needs_patch(v.version));
        let (q, ref_lt, ret) =
            (if fallible { "?" } else { "" }, if needs_lt { "<'_>" } else { "" }, if fallible { " -> PojocResult<()>" } else { "" });
        let versions: Vec<_> = self.schema.lineage.versions.iter().map(|v| v.version.to_string()).collect();

        self.sc("fn fixed_payload_size(version: u64) -> PojocResult<Option<u32>> {\n    match version {", |g| {
            g.indent();
            for (v, sz) in &fixed_sizes {
                ln!(g, "{v} => Ok(Some({sz})),");
            }
            let dv: Vec<_> = g.schema.lineage.versions.iter().map(|v| v.version).filter(|v| !fixed_sizes.contains_key(v)).collect();
            if !dv.is_empty() {
                ln!(g, "{} => Ok(None),", version_pattern(&dv));
            }
            g.line("v => Err(Error::UnsupportedVersion(v)),");
            g.dedent();
            g.line("}");
        });
        ln!(
            self,
            "\npub fn open_envelope<'buf>(buf: &'buf [u8], pos: &mut usize) -> PojocResult<Envelope<'buf>> {{ read_envelope(buf, pos, fixed_payload_size) }}\n\npub fn decode(buf: &[u8]) -> PojocResult<{name}{ref_lt}> {{ let mut pos = 0; let e = open_envelope(buf, &mut pos)?; decode_payload(e.version, e.payload) }}\n"
        );
        self.sc(format_args!("pub fn decode_payload(version: u64, payload: &[u8]) -> PojocResult<{name}{ref_lt}> {{"), |g| {
            g.sc_end("let mut pos = 0;\nlet value = match version {", "}?;", |g| {
                for vs in decoders {
                    ln!(g, "{} => decode_v{}(payload, &mut pos),", version_pattern(vs), vs[0]);
                }
                g.line("v => Err(Error::UnsupportedVersion(v)),");
            });
            g.line("if pos != payload.len() { return Err(Error::InvalidLength); }\nOk(value)");
        });
        self.blank();
        self.sc(format_args!("pub fn encode(buf: &mut Vec<u8>, value: &{name}{ref_lt}){ret} {{"), |g| {
            if let Some(&sz) = fixed_sizes.get(&latest) { g.emit_fixed_envelope(latest, sz, q, fallible); }
            else if interned.contains(&latest) { ln!(g, "encode_interned_v{latest}(buf, value, &{:?}){q};", version_bytes(latest as u64)); }
            else {
                ln!(g, "let len_pos = write_envelope_header_with_hint(buf, &{:?}, size_hint_v{latest}(value));\nlet payload_start = buf.len();\nencode_v{latest}(buf, value){q};\nlet payload_len = buf.len() - payload_start;\npatch_envelope_length(buf, len_pos, payload_len);", version_bytes(latest as u64));
            }
            if fallible { g.line("Ok(())"); }
        });
        self.blank();
        self.sc(format_args!("pub fn encode_for_version(buf: &mut Vec<u8>, value: &{name}{ref_lt}, version: u64) -> PojocResult<()> {{"), |g| {
            let head = if has_dyn { "let (hint, wire_version): (usize, &[u8]) = match version {" } else { "match version {" };
            g.sc_end(head, if has_dyn { "};" } else { "}" }, |g| {
                for vl in &g.schema.lineage.versions {
                    let v = vl.version;
                    if !needs_patch(v) {
                        g.sc(format_args!("{v} => {{"), |g| {
                            if v == latest { ln!(g, "encode(buf, value){q};"); }
                            else if let Some(&sz) = fixed_sizes.get(&v) { g.emit_fixed_envelope(v, sz, q, true); }
                            else { ln!(g, "encode_interned_v{v}(buf, value, &{:?}){q};", version_bytes(v as u64)); }
                            g.line(if has_dyn { "return Ok(());" } else { "Ok(())" });
                        });
                    } else { ln!(g, "{v} => (size_hint_v{v}(value), &{:?}),", version_bytes(v as u64)); }
                }
                g.line(if has_dyn { "v => return Err(Error::UnsupportedVersion(v))," } else { "v => Err(Error::UnsupportedVersion(v))," });
            });
            if has_dyn {
                g.sc("let len_pos = write_envelope_header_with_hint(buf, wire_version, hint);\nlet payload_start = buf.len();\nmatch version {", |g| {
                    for vl in &g.schema.lineage.versions { if needs_patch(vl.version) { ln!(g, "{0} => encode_v{0}(buf, value){q},", vl.version); } }
                    g.line("_ => unreachable!(),");
                });
                g.line("let payload_len = buf.len() - payload_start;\npatch_envelope_length(buf, len_pos, payload_len);\nOk(())");
            }
        });
        let enc_arms: String = versions.iter().map(|v| format!("{v} => encode_v{v}(buf, value){q}, ")).collect();
        let sz_arms: String = versions.iter().map(|v| format!("{v} => Ok(size_hint_v{v}(value)), ")).collect();
        let lt = lt_tag(needs_lt);
        ln!(
            self,
            "\npub fn supported_versions() -> &'static [u64] {{ &[{}] }}\n\npub fn encode_payload_for_version(buf: &mut Vec<u8>, value: &{name}{ref_lt}, version: u64) -> PojocResult<()> {{\n    match version {{ {enc_arms}v => return Err(Error::UnsupportedVersion(v)) }}\n    Ok(())\n}}\n\npub fn payload_size_hint(value: &{name}{ref_lt}, version: u64) -> PojocResult<usize> {{\n    match version {{ {sz_arms}v => Err(Error::UnsupportedVersion(v)) }}\n}}\n\n#[doc(hidden)]\npub mod __pojoc_payload {{\n    pub type Value<'buf> = super::{name}{lt};\n    #[allow(dead_code)]\n    pub trait Reply {{ fn envelope(&self) -> super::Envelope<'_>; }}\n}}",
            versions.join(", ")
        );
    }

    fn emit_fixed_envelope(&mut self, version: i128, size: u32, q: &str, fallible: bool) {
        let hdr = version_bytes(version as u64);
        ln!(
            self,
            "buf.reserve({size}usize.saturating_add({}));\nbuf.extend_from_slice(&{hdr:?});\nlet payload_start = buf.len();\nencode_v{version}(buf, value){q};",
            hdr.len()
        );
        if fallible {
            ln!(
                self,
                "if buf.len() - payload_start != {size} {{ buf.truncate(payload_start - {}); return Err(Error::InvalidLength); }}",
                hdr.len()
            );
        } else {
            ln!(self, "assert_eq!(buf.len() - payload_start, {size}, \"Unexpected Pojoc fixed payload length\");");
        }
    }
}

pub(crate) fn bitset_literal_bytes(ty_name: &str, kvs: &[(String, bool)], schema: &ResolvedSchema) -> Option<Vec<u8>> {
    let (_, bs) = schema.bitsets.bitsets.iter().filter(|(id, _)| id.name == ty_name).max_by_key(|(id, _)| id.version)?;
    let mut bytes = vec![0u8; bs.byte_width()];
    for (flag, val) in kvs {
        if *val && let Some(i) = bs.variants.iter().position(|v| v.name == *flag) {
            bytes[i / 8] |= 1 << (i % 8);
        }
    }
    Some(bytes)
}

pub(crate) fn fmt_hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("0x{b:02x}")).collect::<Vec<_>>().join(", ")
}

fn emit_default(default: &DefaultValue, schema: &ResolvedSchema) -> String {
    match default {
        DefaultValue::None => "None".into(),
        DefaultValue::Bool(b) => b.to_string(),
        DefaultValue::Int(i) => i.to_string(),
        DefaultValue::Float(f) if f.fract() == 0.0 => format!("{f:.1}"),
        DefaultValue::Float(f) => f.to_string(),
        DefaultValue::Str(s) => format!("{s:?}"),
        DefaultValue::Array(els) if els.is_empty() => "PojocVec::new()".into(),
        DefaultValue::Array(els) => format!(
            "{{ let mut __v = PojocVec::new(); {} __v }}",
            els.iter().map(|e| format!("__v.push({});", emit_default(e, schema))).collect::<Vec<_>>().join(" ")
        ),
        DefaultValue::Repeat(_) => unreachable!(),
        DefaultValue::Map(ps) if ps.is_empty() => "PojocMap::default()".into(),
        DefaultValue::Map(ps) => format!(
            "{{ let mut __m = PojocMap::default(); {} __m }}",
            ps.iter()
                .map(|(k, v)| format!("__m.insert({}, {});", emit_default(k, schema), emit_default(v, schema)))
                .collect::<Vec<_>>()
                .join(" ")
        ),
        DefaultValue::Struct => "Default::default()".into(),
        DefaultValue::FixedBytes(b) if b.iter().all(|x| x.is_ascii_graphic() || *x == b' ') => {
            format!("*b{:?}", std::str::from_utf8(b).unwrap())
        }
        DefaultValue::FixedBytes(b) => format!("[{}]", b.iter().map(|x| format!("0x{x:02x}u8")).collect::<Vec<_>>().join(", ")),
        DefaultValue::Tuple(els) => format!("({})", els.iter().map(|e| emit_default(e, schema)).collect::<Vec<_>>().join(", ")),
        DefaultValue::EnumVariant { ty_name, variant } => format!("{ty_name}::{variant}"),
        DefaultValue::BitsetLiteral { ty_name, kvs } => bitset_literal_bytes(ty_name, kvs, schema)
            .map_or_else(|| format!("{ty_name}::default()"), |b| format!("{ty_name}([{}])", fmt_hex_bytes(&b))),
    }
}

pub(crate) fn field_carries_borrowed_string(ty: &ResolvedTypeRef) -> bool {
    ty.any_node(&mut |t| matches!(t, ResolvedTypeRef::Scalar(id) if normalize_type(&id.name) == "string"))
}
pub(crate) fn field_is_lifetime_infected(ty: &ResolvedTypeRef, lazy: bool, infected: &HashSet<String>) -> bool {
    lazy || field_carries_borrowed_string(ty) || refs_infected(ty, infected)
}

fn refs_infected(ty: &ResolvedTypeRef, infected: &HashSet<String>) -> bool {
    let mut hit = false;
    ty.for_each_node(&mut |t| match t {
        ResolvedTypeRef::Scalar(id) if !is_primitive(&id.name) => hit |= infected.contains(&id.name),
        ResolvedTypeRef::Union(id) => hit |= infected.contains(&id.name),
        ResolvedTypeRef::ImportedSchema { alias, root_name, .. } => {
            hit |= infected.contains(&format!("{}::{root_name}", alias.to_snake_case()))
        }
        _ => {}
    });
    hit
}

fn compute_infected(
    schema: &ResolvedSchema,
    all_vers: bool,
    recurse: fn(&ResolvedSchema) -> HashSet<String>,
    seed_f: fn(&FieldIR) -> bool,
    seed_u: fn(&ResolvedUnion) -> bool,
) -> HashSet<String> {
    let (lt, lu) = (latest_by_name(&schema.types.types), latest_by_name(&schema.unions.unions));
    let types: Vec<(&str, &ResolvedType)> = if all_vers {
        schema.types.types.iter().map(|(id, r)| (id.name.as_str(), r)).collect()
    } else {
        lt.iter().map(|(n, (_, r))| (n.as_str(), *r)).collect()
    };
    let mut inf: HashSet<String> = schema
        .imports
        .iter()
        .filter(|(_, imp)| recurse(imp).contains(imp.name_hint.as_str()))
        .map(|(a, imp)| format!("{}::{}", a.to_snake_case(), imp.name_hint))
        .collect();
    inf.extend(types.iter().filter(|(_, r)| r.fields.iter().any(seed_f)).map(|(n, _)| (*n).into()));
    inf.extend(lu.iter().filter(|(_, (_, r))| seed_u(r)).map(|(n, _)| n.clone()));
    if schema.versions.last().is_some_and(|v| v.fields.iter().any(seed_f)) {
        inf.insert(schema.name_hint.clone());
    }
    loop {
        let mut ch = false;
        for &(n, r) in &types {
            if !inf.contains(n) && r.fields.iter().any(|f| refs_infected(&f.ty, &inf)) {
                ch |= inf.insert(n.into());
            }
        }
        for (n, (_, r)) in &lu {
            if !inf.contains(n) && r.variants.iter().any(|v| refs_infected(&v.payload, &inf)) {
                ch |= inf.insert(n.clone());
            }
        }
        if !ch {
            break;
        }
    }
    if schema.versions.last().is_some_and(|v| v.fields.iter().any(|f| refs_infected(&f.ty, &inf))) {
        inf.insert(schema.name_hint.clone());
    }
    inf
}

fn compute_lifetime_infected(schema: &ResolvedSchema) -> HashSet<String> {
    compute_infected(
        schema,
        false,
        compute_lifetime_infected,
        |f| f.lazy || field_carries_borrowed_string(&f.ty),
        |u| u.variants.iter().any(|v| field_carries_borrowed_string(&v.payload)),
    )
}
fn field_is_constrained(ty: &ResolvedTypeRef) -> bool {
    match ty {
        ResolvedTypeRef::Constrained { .. } => true,
        ResolvedTypeRef::Optional(i) | ResolvedTypeRef::Boxed(i) => field_is_constrained(i),
        _ => false,
    }
}
fn compute_constraint_infected(schema: &ResolvedSchema) -> HashSet<String> {
    compute_infected(schema, true, compute_constraint_infected, |f| field_is_constrained(&f.ty), |_| true)
}
