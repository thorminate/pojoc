use super::{Gen, bulk_tail_elem, ln, lt_tag, optional_count, sorted_by_id, sorted_latest, tail_empty_size, version_uses_intern};
use crate::core::types::*;
use crate::schema::ir::ir_types::*;
use crate::schema::ir::layout::{Tail, is_string, tail_value_type};
use crate::schema::ir::lineage::*;
use heck::ToSnakeCase;
use std::collections::HashMap;

fn deref_if_copy(ty: &ResolvedTypeRef, var: &str) -> String {
    match ty {
        ResolvedTypeRef::Scalar(id) if is_primitive(&id.name) && normalize_type(&id.name) != "string" => format!("*{var}"),
        ResolvedTypeRef::VFloat { .. } => format!("*{var}"),
        ResolvedTypeRef::Constrained { inner, .. } => deref_if_copy(inner, var),
        _ => var.into(),
    }
}
fn ref_arg(acc: &str, is_ref: bool) -> String {
    if is_ref { acc.into() } else { format!("&{acc}") }
}
fn unwrap_boxed(inner: &ResolvedTypeRef, acc: &str, is_ref: bool) -> (String, bool) {
    let r = ref_arg(acc, is_ref);
    let d = deref_if_copy(inner, &r);
    let still = d == r;
    (d, still)
}
fn intern_write_param(lt: &str, interning: bool) -> &'static str {
    if !interning {
        ""
    } else if lt.is_empty() {
        ", __interner: &mut InternBuilder<'_>"
    } else {
        ", __interner: &mut InternBuilder<'buf>"
    }
}
fn fmt_scaled_len(acc: &str, w: usize) -> String {
    if w == 1 { format!("{acc}.len()") } else { format!("{acc}.len() * {w}") }
}

#[derive(Clone, Copy)]
struct MappedField<'a> {
    source_ty: &'a ResolvedTypeRef,
    target: Option<&'a FieldIR>,
}

impl<'a> Gen<'a> {
    fn version_fields(&self, vl: &'a VersionLineage) -> Vec<MappedField<'a>> {
        vl.fields
            .iter()
            .map(|fl| MappedField { source_ty: &fl.source_ty, target: fl.target_name().map(|n| self.latest_field(n)) })
            .collect()
    }

    pub(super) fn emit_encode_helpers(&mut self) {
        self.emit_bitset_writers();
        self.emit_type_writers();
        self.emit_union_writers();
    }

    pub(super) fn emit_encode_vn_functions(&mut self, imported: bool) {
        let lt = lt_tag(self.ctx.borrows_input(&self.schema.name_hint));
        for vl in &self.schema.lineage.versions {
            self.emit_encode_vn_fn(vl, lt, "", vl.tail);
            if imported {
                self.emit_encode_vn_fn(vl, lt, "inline_", None);
            }
            self.blank();
        }
    }

    pub(super) fn emit_size_hint_helpers(&mut self) {
        self.emit_type_size_hints();
        self.emit_union_size_hints();
    }

    pub(super) fn emit_size_hint_vn_functions(&mut self) {
        let lt = lt_tag(self.ctx.borrows_input(&self.schema.name_hint));
        for vl in &self.schema.lineage.versions {
            self.emit_size_hint_vn_fn(vl, lt);
            self.blank();
        }
    }

    fn emit_tail_write(&mut self, ty: &ResolvedTypeRef, tail: Tail, value: &str) {
        match tail {
            Tail::String => ln!(self, "__buf.extend_from_slice({value}.as_bytes());"),
            Tail::Strings(n) => {
                if n.is_none() {
                    ln!(self, "write_array_len(__buf, {value}.len());");
                }
                ln!(self, "write_tail_strings(__buf, &{value}[..]);");
            }
            Tail::FixedItems(_) if bulk_tail_elem(ty).is_some() => ln!(self, "write_tail_pod_array(__buf, {value}.as_slice());"),
            Tail::FixedItems(_) => {
                let ResolvedTypeRef::Array(item) = tail_value_type(ty) else { unreachable!() };
                self.sc(format_args!("for __item in {value}.iter() {{"), |g| {
                    g.emit_write_expr(item, &deref_if_copy(item, "__item"), false, true)
                });
            }
        }
    }

    fn emit_tail_empty(&mut self, tail: Tail) {
        match tail_empty_size(tail) {
            0 => {}
            1 => self.line("__buf.push(0);"),
            b => ln!(self, "__buf.resize(__buf.len() + {b}, 0);"),
        }
    }

    fn emit_enum_write(&mut self, id: &TypeId, width: u8, acc: &str, vn: bool) {
        let (ri, _, wp) = width_prim_names(width);
        if vn && self.schema.enums.enums.keys().filter(|k| k.name == id.name).map(|k| k.version).max() != Some(id.version) {
            let max = self.schema.enums.enums.get(id).and_then(|e| e.variants.iter().map(|v| v.wire_value).max()).unwrap_or(0);
            ln!(self, "{{ let __disc = {acc} as u32; {wp}(__buf, if __disc <= {max} {{ __disc as {ri} }} else {{ 0{ri} }}); }}");
            return;
        }
        ln!(self, "{wp}(__buf, {acc} as {ri});");
    }

    fn emit_union_writers(&mut self) {
        let latest_map = latest_by_name(&self.schema.unions.unions);
        for (id, r) in sorted_by_id(&self.schema.unions.unions) {
            let (name, (_, latest)) = (&id.name, latest_map[&id.name]);
            let (width, (ri, _, wp)) = (r.discriminant_width(), width_prim_names(r.discriminant_width()));
            let (max_val, lt) = (width_max_value(width), lt_tag(self.ctx.borrows_input(name)));
            let ex = intern_write_param(lt, self.ctx.union_write_uses_intern(id));
            self.sc(format_args!("#[allow(dead_code)]\nfn write_{}{lt}(__buf: &mut Vec<u8>, __value: &{name}{lt}{ex}) -> PojocResult<()> {{\n    match __value {{", record_codec_name(id)), |g| {
                g.indent();
                for v in &latest.variants {
                    if v.discriminant > max_val { ln!(g, "{name}::{}(_) => return Err(Error::DiscriminantOverflow),", v.name); continue; }
                    g.sc(format_args!("{name}::{}(__payload) => {{", v.name), |g| {
                        g.emit_union_constraint_guard(&v.payload, "__payload", &v.name);
                        ln!(g, "{wp}(__buf, {}{ri});", v.discriminant);
                        if is_string(tail_value_type(&v.payload)) {
                            g.line("write_varint32(__buf, u32::try_from(__payload.len()).map_err(|_| Error::InvalidLength)?);\n__buf.extend_from_slice(__payload.as_bytes());");
                        } else {
                            g.line("let mut __tmp = Vec::new();");
                            match &v.payload {
                                ResolvedTypeRef::Scalar(pid) if !is_primitive(&pid.name) => {
                                    let q = if g.ctx.fallible_encode(&pid.name) { "?" } else { "" };
                                    let ex = if g.ctx.record_uses_intern(pid) { ", __interner" } else { "" };
                                    let suf = if g.schema.types.types.get(pid).is_some_and(|r| r.bounded.is_some()) { "_bounded" } else { "" };
                                    ln!(g, "write_{}{suf}(&mut __tmp, __payload{ex}){q};", record_codec_name(pid));
                                }
                                p => g.sc("{ let __buf = &mut __tmp;", |g| g.emit_write_expr(p, &deref_if_copy(p, "__payload"), false, true)),
                            }
                            g.line("write_varint32(__buf, u32::try_from(__tmp.len()).map_err(|_| Error::InvalidLength)?);\n__buf.extend_from_slice(&__tmp);");
                        }
                    });
                }
                let unk_disc = if width < latest.discriminant_width() {
                    format!("if *discriminant > {max_val} {{ return Err(Error::DiscriminantOverflow); }} {wp}(__buf, *discriminant as {ri});")
                } else { format!("{wp}(__buf, *discriminant);") };
                ln!(g, "{name}::Unknown {{ discriminant, data }} => {{ {unk_disc} write_varint32(__buf, u32::try_from(data.len()).map_err(|_| Error::InvalidLength)?); __buf.extend_from_slice(data); }}");
                g.dedent();
                g.line("}\nOk(())");
            });
            self.blank();
        }
    }

    fn emit_bitset_writers(&mut self) {
        let latest = latest_by_name(&self.schema.bitsets.bitsets);
        for (id, bs) in sorted_by_id(&self.schema.bitsets.bitsets) {
            let (width, lw) = (bs.byte_width(), latest[&id.name].1.byte_width());
            let body = if width == lw {
                "write_fixed_bytes(__buf, &__value.0);".into()
            } else if width < lw {
                format!("__buf.extend_from_slice(&__value.0[..{width}]);")
            } else {
                format!("let mut flags = [0u8; {width}]; flags[..{lw}].copy_from_slice(&__value.0); write_fixed_bytes(__buf, &flags);")
            };
            ln!(self, "#[allow(dead_code)]\nfn write_{}(__buf: &mut Vec<u8>, __value: &{}) {{ {body} }}\n", record_codec_name(id), id.name);
        }
    }

    fn emit_mapped_fields(&mut self, items: &[MappedField<'_>], tail: Option<Tail>, vn: bool) {
        let opt: Vec<_> = items.iter().filter(|m| matches!(m.source_ty, ResolvedTypeRef::Optional(_))).collect();
        if !opt.is_empty() {
            ln!(self, "let mut __header = [0u8; {}];", opt.len().div_ceil(8));
            for (bit, m) in opt.iter().enumerate() {
                let Some(dst) = m.target else { continue };
                let val = format!("__value.{}", dst.name);
                let cond = if dst.lazy && dst.ty == *m.source_ty {
                    format!("match &{val} {{ LazyView::Raw {{ buf, .. }} => !buf.is_empty(), LazyView::Owned(v) => v.is_some() }}")
                } else if dst.lazy {
                    continue;
                } else if matches!(dst.ty, ResolvedTypeRef::Optional(_)) {
                    format!("{val}.is_some()")
                } else {
                    ln!(self, "__header[{}] |= 1 << {};", bit / 8, bit % 8);
                    continue;
                };
                ln!(self, "if {cond} {{ __header[{}] |= 1 << {}; }}", bit / 8, bit % 8);
            }
            self.line("write_fixed_bytes(__buf, &__header);");
        }
        for (i, m) in items.iter().enumerate() {
            if let Some(kind) = tail.filter(|_| i + 1 == items.len()) {
                self.emit_versioned_tail_write(m.source_ty, m.target, kind);
                continue;
            }
            let (src_ty, src_opt) = m.source_ty.split_optional();
            let def = |g: &mut Self| {
                if !src_opt {
                    g.emit_vn_default_write(src_ty);
                }
            };
            let Some(dst) = m.target else {
                def(self);
                continue;
            };
            if dst.lazy {
                if dst.ty == *m.source_ty {
                    self.emit_lazy_op(&dst.name, &dst.ty, true);
                } else {
                    def(self);
                }
                continue;
            }
            let (dst_ty, dst_opt) = dst.ty.split_optional();
            let acc = format!("__value.{}", dst.name);
            let write_body = |a: &str, is_ref: bool, g: &mut Self| {
                if src_ty == dst_ty {
                    g.emit_write_expr(src_ty, a, vn, is_ref);
                } else {
                    g.emit_vn_cast_value(src_ty, dst_ty, a, is_ref);
                }
            };
            if dst_opt {
                ln!(self, "if let Some(__item) = &{acc} {{");
                self.indent();
                write_body(&deref_if_copy(dst_ty, "__item"), true, self);
                self.dedent();
                if !src_opt {
                    self.line("} else {");
                    self.indent();
                    def(self);
                    self.dedent();
                }
                self.line("}");
            } else {
                write_body(&acc, false, self);
            }
        }
    }

    fn emit_type_writers(&mut self) {
        let latest = latest_by_name(&self.schema.types.types);
        for (id, r) in sorted_by_id(&self.schema.types.types) {
            let (_, target) = latest[&id.name];
            let name = &id.name;
            for (suffix, fields, tail) in r.codec_layouts() {
                let (buf, val) = if r.fields.is_empty() { ("_buf", "_value") } else { ("__buf", "__value") };
                let (lt, fallible) = (lt_tag(self.ctx.borrows_input(name)), self.ctx.fallible_encode(name));
                let ret = if fallible { " -> PojocResult<()>" } else { "" };
                let ex = intern_write_param(lt, self.ctx.record_uses_intern(id));
                let by_id: HashMap<_, _> = target.fields.iter().map(|f| (f.id, f)).collect();
                let mapped: Vec<_> = fields.iter().map(|f| MappedField { source_ty: &f.ty, target: by_id.get(&f.id).copied() }).collect();
                self.sc(
                    format_args!(
                        "#[allow(dead_code)]\nfn write_{}{suffix}{lt}({buf}: &mut Vec<u8>, {val}: &{name}{lt}{ex}){ret} {{",
                        record_codec_name(id)
                    ),
                    |g| {
                        if fallible && val == "__value" {
                            for f in &target.fields {
                                g.emit_constraint_guard(f, &format!("{val}.{}", f.name));
                            }
                        }
                        g.emit_mapped_fields(&mapped, tail, !std::ptr::eq(r, target));
                        if fallible {
                            g.line("Ok(())");
                        }
                    },
                );
                self.blank();
            }
        }
    }

    pub(super) fn emit_write_expr(&mut self, ty: &ResolvedTypeRef, acc: &str, vn: bool, is_ref: bool) {
        use ResolvedTypeRef::*;
        let info = self.ctx.type_info(ty);
        match ty {
            Scalar(id) if is_primitive(&id.name) => ln!(self, "{}(__buf, {acc});", info.write_fn),
            Enum(id, width) => self.emit_enum_write(id, *width, acc, vn),
            Union(id) => ln!(
                self,
                "write_{}(__buf, {}{})?;",
                record_codec_name(id),
                ref_arg(acc, is_ref),
                if self.ctx.union_write_uses_intern(id) { ", __interner" } else { "" }
            ),
            Bitset(..) | FixedString(_) => ln!(self, "{}(__buf, {});", info.write_fn, ref_arg(acc, is_ref)),
            Scalar(id) => ln!(
                self,
                "{}(__buf, {}{}){};",
                info.write_fn,
                ref_arg(acc, is_ref),
                if self.ctx.record_uses_intern(id) { ", __interner" } else { "" },
                if self.ctx.fallible_encode(&id.name) { "?" } else { "" }
            ),
            Array(inner) | FixedArray(inner, _) => {
                let fixed = matches!(ty, FixedArray(..));
                if matches!(inner.as_ref(), Scalar(id) if is_bulk_castable_scalar(&id.name)) {
                    if fixed {
                        ln!(self, "write_fixed_pod_array(__buf, {});", ref_arg(acc, is_ref));
                    } else {
                        ln!(self, "write_pod_array(__buf, {acc}.as_slice());");
                    }
                    return;
                }
                if !fixed {
                    ln!(self, "write_array_len(__buf, {acc}.len());");
                }
                self.sc(format_args!("for __item in {acc}.iter() {{"), |g| {
                    g.emit_write_expr(inner, &deref_if_copy(inner, "__item"), vn, true)
                });
            }
            DeltaArray(_) => ln!(self, "write_delta_array(__buf, {acc}.as_slice());"),
            FixedDeltaArray(..) => ln!(self, "write_fixed_delta_array(__buf, &{acc}[..]);"),
            Map(k, v) | FixedMap(k, v, _) => {
                let iter = match ty {
                    FixedMap(_, _, n) => {
                        ln!(self, "assert_eq!({acc}.inner.len(), {n}, \"FixedMap length mismatch\");");
                        format!("{acc}.inner.iter()")
                    }
                    _ => {
                        ln!(self, "write_array_len(__buf, {acc}.len());");
                        format!("{acc}.iter()")
                    }
                };
                self.sc(format_args!("for (__k, __v) in {iter} {{"), |g| {
                    g.emit_write_expr(k, &deref_if_copy(k, "__k"), vn, true);
                    g.emit_write_expr(v, &deref_if_copy(v, "__v"), vn, true);
                });
            }
            Tuple(els) => {
                for (i, e) in els.iter().enumerate() {
                    self.emit_write_expr(e, &format!("{acc}.{i}"), vn, false);
                }
            }
            VFloat { min, step, backing, .. } => {
                ln!(self, "{}(__buf, (({acc} as f64 - {min}f64) / {step}f64).round() as {});", info.write_fn, backing.rust_int_type())
            }
            Optional(inner) => self.sc(format_args!("match &{acc} {{\n    Some(__val) => {{ write_u8(__buf, 1);"), |g| {
                g.indent();
                g.emit_write_expr(inner, &deref_if_copy(inner, "__val"), vn, true);
                g.dedent();
                g.line("}\nNone => write_u8(__buf, 0),");
            }),
            Boxed(inner) => {
                let (a, sr) = unwrap_boxed(inner, acc, is_ref);
                self.emit_write_expr(inner, &a, vn, sr);
            }
            Constrained { inner, .. } => self.emit_write_expr(inner, acc, vn, is_ref),
            Interned(_) => ln!(self, "write_varint64(__buf, __interner.intern({acc}) as u64);"),
            ImportedSchema { alias, root_name, .. } => ln!(
                self,
                "{}(__buf, {}){};",
                info.write_fn,
                ref_arg(acc, is_ref),
                if self.ctx.fallible_encode(&format!("{}::{root_name}", alias.to_snake_case())) { "?" } else { "" }
            ),
        }
    }

    fn emit_encode_vn_fn(&mut self, vl: &'a VersionLineage, lt: &str, prefix: &str, tail: Option<Tail>) {
        let (name, v, fallible) = (&self.schema.name_hint, vl.version, self.ctx.fallible_encode(&self.schema.name_hint));
        let (ret, interning, params) = (
            if fallible { " -> PojocResult<()>" } else { "" },
            version_uses_intern(self.schema, &vl.fields),
            format!("__buf: &mut Vec<u8>, __value: &{name}{lt}"),
        );
        let head = if interning {
            let generics = if lt.is_empty() { "<const VERSION_LEN: usize>" } else { "<'buf, const VERSION_LEN: usize>" };
            ln!(self, "pub fn encode_{prefix}v{v}{lt}({params}){ret} {{ encode_{prefix}interned_v{v}(__buf, __value, &[]) }}\n");
            format!("fn encode_{prefix}interned_v{v}{generics}({params}, __version: &[u8; VERSION_LEN]){ret} {{")
        } else {
            format!("pub fn encode_{prefix}v{v}{lt}({params}){ret} {{")
        };
        let mapped = self.version_fields(vl);
        self.sc(head, |g| {
            if fallible { for f in &g.schema.versions.last().unwrap().fields { g.emit_constraint_guard(f, &format!("__value.{}", f.name)); } }
            if interning {
                g.line("let mut __interner_owned = InternBuilder::new();\nlet __interner = &mut __interner_owned;\nlet mut __scratch: Vec<u8> = Vec::new();");
                g.sc("{ let __buf = &mut __scratch;", |g| g.emit_mapped_fields(&mapped, tail, true));
                g.line("write_interned_payload(__buf, __version, &__interner_owned.finish_table(), &__scratch);");
            } else { g.emit_mapped_fields(&mapped, tail, true); }
            if fallible { g.line("Ok(())"); }
        });
    }

    fn emit_versioned_tail_write(&mut self, source: &ResolvedTypeRef, target: Option<&FieldIR>, kind: Tail) {
        let opt = matches!(source, ResolvedTypeRef::Optional(_));
        let Some(target) = target else {
            if !opt {
                self.emit_tail_empty(kind);
            }
            return;
        };
        let emit_val = |v: &str, g: &mut Self| {
            if let Tail::Strings(Some(n)) = kind
                && matches!(tail_value_type(&target.ty), ResolvedTypeRef::Map(..))
            {
                ln!(g, "let __items: [&str; {n}] = std::array::from_fn(|i| {v}.get(&(i as i32)).copied().unwrap_or_default());");
                g.emit_tail_write(source, kind, "__items");
            } else {
                g.emit_tail_write(source, kind, v);
            }
        };
        let emit_owned = |val: &str, g: &mut Self| {
            if matches!(target.ty, ResolvedTypeRef::Optional(_)) {
                ln!(g, "if let Some(__item) = &{val} {{");
                g.indent();
                emit_val("__item", g);
                g.dedent();
                if !opt && tail_empty_size(kind) != 0 {
                    g.line("} else {");
                    g.indent();
                    g.emit_tail_empty(kind);
                    g.dedent();
                }
                g.line("}");
            } else {
                emit_val(val, g);
            }
        };
        let val = format!("__value.{}", target.name);
        if !target.lazy {
            emit_owned(&val, self);
            return;
        }
        if *source != target.ty {
            if !opt {
                self.emit_tail_empty(kind);
            }
            return;
        }
        self.sc(format_args!("match &{val} {{"), |g| {
            g.sc("LazyView::Raw { buf, .. } => {", |g| {
                let raw = |g: &mut Self| match kind {
                    Tail::String | Tail::FixedItems(_) => g.line("let mut __start = 0; if read_array_len(buf, &mut __start).is_ok() { __buf.extend_from_slice(&buf[__start..]); }"),
                    Tail::Strings(_) => {
                        ln!(g, "let mut __pos = &mut 0;\nlet __value = {{ let __buf = buf; (|| -> PojocResult<_> {{ Ok({}) }})() }};\nif let Ok(__items) = __value {{", g.read_expr(tail_value_type(source), false));
                        g.indent(); g.emit_tail_write(source, kind, "__items"); g.dedent();
                        g.line("} else {"); g.indent(); g.emit_tail_empty(kind); g.dedent(); g.line("}");
                    }
                };
                if opt { g.sc("if !buf.is_empty() {", raw); } else { raw(g); }
            });
            g.sc("LazyView::Owned(__owned) => {", |g| emit_owned("__owned", g));
        });
    }

    fn emit_vn_cast_value(&mut self, from: &ResolvedTypeRef, to: &ResolvedTypeRef, acc: &str, is_ref: bool) {
        use ResolvedTypeRef::*;
        match (from, to) {
            (Scalar(f), Scalar(t)) if is_primitive(&f.name) && is_primitive(&t.name) => {
                let (fn_, tn) = (normalize_type(&f.name), normalize_type(&t.name));
                if fn_ == tn || fn_ == "string" || tn == "string" {
                    self.emit_write_expr(from, acc, true, is_ref);
                } else {
                    let fi = type_info(from);
                    ln!(self, "{}(__buf, {acc} as {});", fi.write_fn, fi.rust_type);
                }
            }
            (Enum(id, width), Enum(..)) => self.emit_enum_write(id, *width, acc, true),
            (FixedString(fn_), FixedString(tn)) => ln!(
                self,
                "{{ let mut __tmp = [0u8; {fn_}]; __tmp[..{0}].copy_from_slice(&{acc}[..{0}]); write_fixed_bytes::<{fn_}>(__buf, &__tmp); }}",
                (*fn_).min(*tn)
            ),
            (FixedArray(elem, fn_), Map(..)) => {
                self.sc(format_args!("for __i in 0i32..{fn_}i32 {{\n    if let Some(__v) = {acc}.get(&__i) {{"), |g| {
                    g.indent();
                    g.emit_write_expr(elem, &deref_if_copy(elem, "__v"), false, true);
                    g.dedent();
                    g.line("} else {");
                    g.indent();
                    g.emit_vn_default_write(elem);
                    g.dedent();
                    g.line("}");
                })
            }
            (FixedArray(elem, fn_), FixedArray(_, tn)) => {
                let sl = if fn_ <= tn { format!("{acc}[..{fn_}]") } else { acc.into() };
                self.sc(format_args!("for __item in {sl}.iter() {{"), |g| {
                    g.emit_write_expr(elem, &deref_if_copy(elem, "__item"), false, true)
                });
                if fn_ > tn {
                    self.sc(format_args!("for _ in {tn}..{fn_} {{"), |g| g.emit_vn_default_write(elem));
                }
            }
            (FixedDeltaArray(elem, fn_), FixedDeltaArray(_, tn)) => {
                if fn_ <= tn {
                    ln!(self, "write_fixed_delta_array(__buf, &{acc}[..{fn_}]);");
                } else {
                    let info = type_info(elem);
                    ln!(
                        self,
                        "{{ let mut __tmp: [{}; {fn_}] = [{}; {fn_}]; __tmp[..{tn}].copy_from_slice(&{acc}[..]); write_fixed_delta_array(__buf, &__tmp[..]); }}",
                        info.rust_type,
                        info.default_expr
                    );
                }
            }
            (FixedMap(fk, fv, fn_), FixedMap(..)) => {
                self.sc(format_args!("for __i in 0usize..{fn_} {{\n    if let Some((__k, __v)) = {acc}.inner.get(__i) {{"), |g| {
                    g.indent();
                    g.emit_write_expr(fk, &deref_if_copy(fk, "__k"), false, true);
                    g.emit_write_expr(fv, &deref_if_copy(fv, "__v"), false, true);
                    g.dedent();
                    g.line("} else {");
                    g.indent();
                    g.emit_vn_default_write(fk);
                    g.emit_vn_default_write(fv);
                    g.dedent();
                    g.line("}");
                })
            }
            (Bitset(_, width), Scalar(_)) => match *width {
                0 => {}
                1 | 2 | 4 => {
                    let (rt, _, wf) = width_prim_names(*width as u8);
                    ln!(self, "{wf}(__buf, {acc} as {rt});");
                }
                n => {
                    let wb = n.min(16).next_power_of_two();
                    ln!(
                        self,
                        "{{ let packed = ({acc} as u{1}).to_le_bytes(); let mut flags = [0u8; {n}]; flags[..{0}].copy_from_slice(&packed[..{0}]); write_fixed_bytes(__buf, &flags); }}",
                        n.min(wb),
                        wb * 8
                    );
                }
            },
            (Scalar(f), Bitset(_, width)) if is_primitive(&f.name) => match *width {
                1 => ln!(self, "write_u8(__buf, {acc}.0[0]);"),
                2 => ln!(self, "write_u16(__buf, u16::from_le_bytes([{acc}.0[0], {acc}.0[1]]));"),
                _ => ln!(self, "write_u32(__buf, u32::from_le_bytes([{acc}.0[0], {acc}.0[1], {acc}.0[2], {acc}.0[3]]));"),
            },
            (f, Optional(ti)) => self.sc(format_args!("match &{acc} {{"), |g| {
                g.sc("Some(__val) => {", |g| g.emit_vn_cast_value(f, ti, &deref_if_copy(ti, "__val"), true));
                g.sc("None => {", |g| g.emit_vn_default_write(f));
            }),
            (Boxed(fi), Boxed(ti)) => {
                let (a, sr) = unwrap_boxed(ti, acc, is_ref);
                self.emit_vn_cast_value(fi, ti, &a, sr);
            }
            (f, Boxed(ti)) => {
                let (a, sr) = unwrap_boxed(ti, acc, is_ref);
                self.emit_vn_cast_value(f, ti, &a, sr);
            }
            (Boxed(fi), t) => self.emit_vn_cast_value(fi, t, acc, is_ref),
            _ => self.emit_write_expr(from, acc, true, is_ref),
        }
    }

    fn emit_vn_default_write(&mut self, ty: &ResolvedTypeRef) {
        use ResolvedTypeRef::*;
        let info = type_info(ty);
        match ty {
            Scalar(id) if is_primitive(&id.name) => ln!(self, "{}(__buf, {});", info.write_fn, info.default_expr),
            Scalar(id) => self.sc("{", |g| {
                if let Some(h) = g.schema.types.types.get(id) {
                    let hb = optional_count(h.fields.iter().map(|f| &f.ty)).div_ceil(8);
                    if hb > 0 {
                        ln!(g, "write_fixed_bytes(__buf, &[0u8; {hb}]);");
                    }
                    for f in &h.fields {
                        if !matches!(f.ty, Optional(_)) {
                            g.emit_vn_default_write(&f.ty);
                        }
                    }
                } else {
                    ln!(g, "write_{}(__buf, &{}::default());", record_codec_name(id), id.name);
                }
            }),
            Enum(_, width) => {
                let (rt, _, wf) = width_prim_names(*width);
                ln!(self, "{wf}(__buf, 0{rt});");
            }
            Union(id) => {
                let (rt, _, wf) = width_prim_names(self.schema.unions.unions.get(id).map_or(1, ResolvedUnion::discriminant_width));
                ln!(self, "{wf}(__buf, 0{rt});\nwrite_varint32(__buf, 0u32);");
            }
            Bitset(id, _) => ln!(self, "write_{}(__buf, &{}::default());", record_codec_name(id), id.name),
            Array(_) | Map(..) => self.line("write_array_len(__buf, 0);"),
            DeltaArray(_) => self.line("write_varint32(__buf, 0u32);"),
            FixedArray(_, 0) | FixedMap(_, _, 0) | Optional(_) => {}
            FixedArray(i, n) => self.sc(format_args!("for _ in 0..{n} {{"), |g| g.emit_vn_default_write(i)),
            FixedDeltaArray(i, n) => ln!(self, "write_fixed_delta_array(__buf, &[{}::default(); {n}][..]);", type_info(i).rust_type),
            FixedString(n) => ln!(self, "write_fixed_bytes::<{n}>(__buf, &[0u8; {n}]);"),
            FixedMap(k, v, n) => self.sc(format_args!("for _ in 0..{n} {{"), |g| {
                g.emit_vn_default_write(k);
                g.emit_vn_default_write(v);
            }),
            Tuple(els) => {
                for e in els {
                    self.emit_vn_default_write(e);
                }
            }
            VFloat { backing, .. } => ln!(self, "{}(__buf, 0{});", backing.write_fn(), backing.rust_int_type()),
            Boxed(i) | Constrained { inner: i, .. } => self.emit_vn_default_write(i),
            Interned(_) => self.line("write_varint64(__buf, __interner.intern(\"\") as u64);"),
            ImportedSchema { alias, root_name, .. } => {
                ln!(self, "{}(__buf, &{}::{root_name}::default());", info.write_fn, alias.to_snake_case())
            }
        }
    }

    fn emit_type_size_hints(&mut self) {
        for (name, _, r) in sorted_latest(&self.schema.types.types) {
            let lt = lt_tag(self.ctx.borrows_input(&name));
            let val = if r.fields.is_empty() { "_value" } else { "__value" };
            self.sc(format_args!("#[allow(dead_code)]\nfn size_hint_{}{lt}({val}: &{name}{lt}) -> usize {{", name.to_snake_case()), |g| {
                g.emit_size_fields(r.fields.iter().map(|f| MappedField { source_ty: &f.ty, target: Some(f) }));
            });
            self.blank();
        }
    }

    fn emit_union_size_hints(&mut self) {
        let latest_map = latest_by_name(&self.schema.unions.unions);
        for (id, r) in sorted_by_id(&self.schema.unions.unions) {
            let (name, (_, latest)) = (&id.name, latest_map[&id.name]);
            let (width, lt) = (r.discriminant_width(), lt_tag(self.ctx.borrows_input(name)));
            let max_val = width_max_value(width);
            self.sc(
                format_args!(
                    "#[allow(dead_code)]\nfn size_hint_{}{lt}(__value: &{name}{lt}) -> usize {{\n    match __value {{",
                    record_codec_name(id)
                ),
                |g| {
                    g.indent();
                    for v in &latest.variants {
                        if v.discriminant > max_val {
                            ln!(g, "{name}::{}(_) => 0,", v.name);
                            continue;
                        }
                        g.sc(format_args!("{name}::{}(__p) => {{", v.name), |g| {
                            match &v.payload {
                                ResolvedTypeRef::Scalar(pid) if !is_primitive(&pid.name) => {
                                    ln!(g, "let __plen = size_hint_{}(__p);", pid.name.to_snake_case())
                                }
                                p => {
                                    g.line("let mut size = 0usize;");
                                    g.emit_size_expr(p, "__p", true);
                                    g.line("let __plen = size;");
                                }
                            }
                            ln!(g, "{width} + varint_size(__plen) + __plen");
                        });
                    }
                    let unk = format!("{width} + varint_size(data.len()) + data.len()");
                    if width < latest.discriminant_width() {
                        ln!(g, "{name}::Unknown {{ discriminant, data }} => if *discriminant > {max_val} {{ 0 }} else {{ {unk} }},");
                    } else {
                        ln!(g, "{name}::Unknown {{ data, .. }} => {unk},");
                    }
                    g.dedent();
                    g.line("}");
                },
            );
            self.blank();
        }
    }

    fn emit_size_expr(&mut self, ty: &ResolvedTypeRef, acc: &str, is_ref: bool) {
        use ResolvedTypeRef::*;
        let info = type_info(ty);
        match ty {
            Scalar(_) | VFloat { .. } => ln!(self, "size += {};", info.size_expr(is_ref, acc)),
            Enum(_, width) => ln!(self, "size += {width};"),
            Bitset(_, width) | FixedString(width) => ln!(self, "size += {width};"),
            Union(id) => ln!(self, "size += size_hint_{}({});", record_codec_name(id), ref_arg(acc, is_ref)),
            Array(i) => {
                if matches!(i.as_ref(), Scalar(id) if is_bulk_castable_scalar(&id.name))
                    && let WireSize::Fixed(es) = type_info(i).wire_size
                {
                    ln!(self, "size += varint_size({acc}.len()) + {};", fmt_scaled_len(acc, es));
                    return;
                }
                ln!(self, "size += varint_size({acc}.len());");
                self.sc(format_args!("for __item in {acc}.iter() {{"), |g| g.emit_size_expr(i, "__item", true));
            }
            FixedArray(_, 0) => {}
            FixedArray(i, n) => match type_info(i).wire_size {
                WireSize::Fixed(es) => {
                    if *n * es > 0 {
                        ln!(self, "size += {};", n * es);
                    }
                }
                WireSize::Variable => self.sc(format_args!("for __item in {acc}.iter() {{"), |g| g.emit_size_expr(i, "__item", true)),
            },
            DeltaArray(_) => ln!(self, "size += delta_array_size_hint({acc}.as_slice());"),
            FixedDeltaArray(..) => ln!(self, "size += fixed_delta_array_size_hint(&{acc}[..]);"),
            Map(k, v) => match (type_info(k).wire_size, type_info(v).wire_size) {
                (WireSize::Fixed(ks), WireSize::Fixed(vs)) => ln!(self, "size += {};", fmt_scaled_len(acc, ks + vs)),
                (WireSize::Fixed(ks), WireSize::Variable) => {
                    ln!(self, "size += {};", fmt_scaled_len(acc, ks));
                    self.sc(format_args!("for __v in {acc}.values() {{"), |g| g.emit_size_expr(v, "__v", true));
                }
                (WireSize::Variable, WireSize::Fixed(vs)) => {
                    ln!(self, "size += {};", fmt_scaled_len(acc, vs));
                    self.sc(format_args!("for __k in {acc}.keys() {{"), |g| g.emit_size_expr(k, "__k", true));
                }
                (WireSize::Variable, WireSize::Variable) => self.sc(format_args!("for (__k, __v) in {acc}.iter() {{"), |g| {
                    g.emit_size_expr(k, "__k", true);
                    g.emit_size_expr(v, "__v", true);
                }),
            },
            FixedMap(k, v, n) => {
                let (ki, vi) = (type_info(k), type_info(v));
                match (ki.wire_size, vi.wire_size) {
                    (WireSize::Fixed(ks), WireSize::Fixed(vs)) => if *n * (ks + vs) > 0 { ln!(self, "size += {};", n * (ks + vs)); },
                    _ => self.sc(format_args!("for __i in 0..{n} {{\n    let __default: ({}, {}) = Default::default();\n    let (__k, __v) = {acc}.inner.get(__i).unwrap_or(&__default);", ki.rust_type, vi.rust_type), |g| {
                        g.emit_size_expr(k, "__k", true);
                        g.emit_size_expr(v, "__v", true);
                    }),
                }
            }
            Tuple(els) => {
                for (i, e) in els.iter().enumerate() {
                    self.emit_size_expr(e, &format!("{acc}.{i}"), false);
                }
            }
            Optional(i) => {
                self.sc(format_args!("size += 1;\nif let Some(__val) = {acc}.as_ref() {{"), |g| g.emit_size_expr(i, "__val", true))
            }
            Boxed(i) => {
                let (a, sr) = unwrap_boxed(i, acc, is_ref);
                self.emit_size_expr(i, &a, sr);
            }
            Constrained { inner: i, .. } => self.emit_size_expr(i, acc, is_ref),
            Interned(_) => self.line("size += 10;"),
            ImportedSchema { alias, version, .. } => {
                ln!(self, "size += {}::size_hint_v{version}({});", alias.to_snake_case(), ref_arg(acc, is_ref))
            }
        }
    }

    fn emit_size_hint_vn_fn(&mut self, vl: &'a VersionLineage, lt: &str) {
        self.sc(format_args!("pub fn size_hint_v{}{lt}(__value: &{}{lt}) -> usize {{", vl.version, self.schema.name_hint), |g| {
            g.emit_size_fields(g.version_fields(vl).into_iter());
        });
    }

    fn emit_size_fields<'b>(&mut self, fields: impl ExactSizeIterator<Item = MappedField<'b>> + Clone) {
        if fields.len() == 0 {
            self.line("0usize");
            return;
        }
        ln!(self, "let mut size = {}usize;", optional_count(fields.clone().map(|f| f.source_ty)).div_ceil(8));
        for MappedField { source_ty, target } in fields {
            let (src, optional) = source_ty.split_optional();
            let Some(dst) = target.filter(|f| !f.lazy || f.ty == *source_ty) else {
                if !optional {
                    self.emit_default_size(src);
                }
                continue;
            };
            if dst.lazy {
                self.emit_lazy_op(&dst.name, source_ty, false);
                continue;
            }
            let (ty, is_opt) = dst.ty.split_optional();
            let acc = format!("__value.{}", dst.name);
            let emit = |g: &mut Self, var: &str| {
                if src == ty {
                    g.emit_size_expr(src, var, is_opt);
                } else {
                    g.emit_vn_cast_size_hint(src, ty, var, is_opt);
                }
            };
            if is_opt {
                self.sc(format_args!("if let Some(__val) = &{acc} {{"), |g| emit(g, "__val"));
            } else {
                emit(self, &acc);
            }
        }
        self.line("size");
    }

    fn emit_vn_cast_size_hint(&mut self, from: &ResolvedTypeRef, to: &ResolvedTypeRef, acc: &str, is_ref: bool) {
        use ResolvedTypeRef::*;
        match (from, to) {
            (FixedArray(elem, n), FixedArray(..) | Map(..)) => match type_info(elem).wire_size {
                WireSize::Fixed(s) => {
                    if *n * s > 0 {
                        ln!(self, "size += {};", n * s);
                    }
                }
                WireSize::Variable if matches!(to, Map(..)) => {
                    self.sc(format_args!("for __i in 0i32..{n}i32 {{\n    if let Some(__v) = {acc}.get(&__i) {{"), |g| {
                        g.indent();
                        g.emit_size_expr(elem, "__v", true);
                        g.dedent();
                        g.line("} else {");
                        g.indent();
                        g.emit_default_size(elem);
                        g.dedent();
                        g.line("}");
                    })
                }
                WireSize::Variable => self.emit_size_expr(from, acc, is_ref),
            },
            (FixedDeltaArray(_, n), FixedDeltaArray(_, m)) => {
                let len = n.min(m);
                ln!(self, "size += fixed_delta_array_size_hint(&{acc}[..{len}]);");
                if n > m {
                    ln!(self, "size += {};", n - m);
                }
            }
            _ => self.emit_size_expr(from, acc, is_ref),
        }
    }

    fn emit_default_size(&mut self, ty: &ResolvedTypeRef) {
        let n = self.default_size(ty);
        if n != 0 {
            ln!(self, "size += {n};");
        }
    }

    // Fold repeated defaults once, even for large fixed arrays and maps.
    fn default_size(&self, ty: &ResolvedTypeRef) -> usize {
        use ResolvedTypeRef::*;
        if let WireSize::Fixed(n) = type_info(ty).wire_size {
            return n;
        }
        match ty {
            Scalar(id) if !is_primitive(&id.name) => self.schema.types.types.get(id).map_or(0, |h| {
                let header = optional_count(h.fields.iter().map(|f| &f.ty)).div_ceil(8);
                header + h.fields.iter().filter(|f| !matches!(f.ty, Optional(_))).map(|f| self.default_size(&f.ty)).sum::<usize>()
            }),
            Scalar(_) | Array(_) | Map(..) | DeltaArray(_) => 1,
            Union(id) => usize::from(self.schema.unions.unions.get(id).map_or(1, ResolvedUnion::discriminant_width)) + 1,
            FixedArray(i, n) => n * self.default_size(i),
            FixedDeltaArray(_, n) => *n,
            FixedMap(k, v, n) => n * (self.default_size(k) + self.default_size(v)),
            Tuple(els) => els.iter().map(|e| self.default_size(e)).sum(),
            Boxed(i) | Constrained { inner: i, .. } => self.default_size(i),
            Interned(_) => 10,
            _ => 0,
        }
    }

    fn emit_lazy_op(&mut self, field_name: &str, wire_ty: &ResolvedTypeRef, is_write: bool) {
        let (inner_ty, is_opt) = wire_ty.split_optional();
        self.sc(format_args!("match &__value.{field_name} {{"), |g| {
            if is_write {
                g.line("LazyView::Raw { buf, .. } if !buf.is_empty() => __buf.extend_from_slice(buf),");
                if is_opt {
                    g.line("LazyView::Raw { .. } => {}");
                } else {
                    g.sc("LazyView::Raw { .. } => {", |g| g.emit_vn_default_write(wire_ty));
                }
            } else if is_opt {
                g.line("LazyView::Raw { buf, .. } => size += buf.len(),");
            } else {
                g.line("LazyView::Raw { buf, .. } if !buf.is_empty() => size += buf.len(),\nLazyView::Raw { .. } => size += 16,");
            }
            g.sc("LazyView::Owned(__val) => {", |g| {
                let emit_i = |var: &str, deref: &str, g: &mut Self| match (is_write, inner_ty) {
                    (true, ResolvedTypeRef::DeltaArray(_)) => ln!(g, "write_delta_array(__buf, {deref});"),
                    (true, ResolvedTypeRef::FixedDeltaArray(..)) => ln!(g, "write_fixed_delta_array(__buf, {deref});"),
                    (true, _) => g.emit_write_expr(inner_ty, &deref_if_copy(inner_ty, var), false, true),
                    (false, ResolvedTypeRef::DeltaArray(_)) => ln!(g, "size += delta_array_size_hint({deref});"),
                    (false, ResolvedTypeRef::FixedDeltaArray(..)) => ln!(g, "size += fixed_delta_array_size_hint({deref});"),
                    (false, _) => g.emit_size_expr(inner_ty, var, true),
                };
                if is_opt {
                    g.sc("if let Some(__inner) = __val {", |g| emit_i("__inner", "__inner", g));
                } else {
                    emit_i("__val", "&**__val", g);
                }
            });
        });
    }
}
