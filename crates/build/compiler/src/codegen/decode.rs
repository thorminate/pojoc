use super::{
    Gen, VersionBodies, bitset_literal_bytes, bulk_tail_elem, checked_advance_stmt, constraint_guard_expr, emit_default,
    is_fixed_wire_field, ln, lt_params, optional_count, presence_bit, sorted_by_id, sorted_latest, version_uses_intern, wire_fixed_size,
};
use crate::core::types::*;
use crate::schema::ir::ir_types::*;
use crate::schema::ir::layout::{Tail, is_string, tail_value_type};
use crate::schema::ir::lineage::*;
use heck::ToSnakeCase;
use std::collections::{HashMap, HashSet};

pub(crate) fn lazy_field_helper_name(type_name: &str, field_name: &str) -> String {
    format!("read_{}_{field_name}_lazy", type_name.to_snake_case())
}

pub(crate) fn emit_skip_stmt(ty: &ResolvedTypeRef) -> Option<String> {
    let info = type_info(ty);
    if let WireSize::Fixed(n) = info.wire_size
        && n > 0
    {
        return Some(checked_advance_stmt("__pos", n, "UnexpectedEof"));
    }
    if matches!(
        ty,
        ResolvedTypeRef::FixedArray(_, 0)
            | ResolvedTypeRef::FixedMap(_, _, 0)
            | ResolvedTypeRef::FixedDeltaArray(_, 0)
            | ResolvedTypeRef::FixedString(0)
    ) {
        return None;
    }
    Some(info.skip_stmt)
}

fn adapt_tail_value(mut val: String, mut tty: &ResolvedTypeRef, kind: Tail) -> String {
    let mut boxes = 0;
    while let ResolvedTypeRef::Boxed(i) = tty {
        boxes += 1;
        tty = i;
    }
    if matches!(kind, Tail::Strings(Some(_))) && matches!(tty, ResolvedTypeRef::Map(..)) {
        val = format!("({val}).into_iter().enumerate().map(|(i, v)| (i as i32, v)).collect()");
    }
    for _ in 0..boxes {
        val = format!("Box::new({val})");
    }
    val
}

pub(crate) fn get_field_default_expr(default_val: Option<&DefaultValue>, ty: &ResolvedTypeRef, schema: &ResolvedSchema) -> String {
    match default_val {
        Some(DefaultValue::None) if matches!(ty, ResolvedTypeRef::Optional(_)) => "None".into(),
        Some(DefaultValue::None) | None => type_info(ty).default_expr,
        Some(DefaultValue::Map(ps)) if matches!(ty, ResolvedTypeRef::FixedMap(..)) => {
            let ResolvedTypeRef::FixedMap(_, _, n) = ty else { unreachable!() };
            if ps.is_empty() {
                return "{ PojocFixedMap::with_capacity(0) }".into();
            }
            let pushes: String =
                ps.iter().map(|(k, v)| format!("__m.push(({}, {})); ", emit_default(k, schema), emit_default(v, schema))).collect();
            let fill = n.saturating_sub(ps.len());
            let pad = if fill > 0 {
                format!("for _ in 0..{fill} {{ __m.push((Default::default(), Default::default())); }} ")
            } else {
                String::new()
            };
            format!("{{ let mut __m = PojocFixedMap::with_capacity({n}); {pushes}{pad}__m }}")
        }
        Some(DefaultValue::BitsetLiteral { ty_name, kvs }) if matches!(ty, ResolvedTypeRef::Scalar(t) if is_primitive(&t.name)) => {
            let val = bitset_literal_bytes(ty_name, kvs, schema)
                .map_or(0u64, |bs| bs.into_iter().take(8).enumerate().fold(0u64, |a, (i, b)| a | ((b as u64) << (i * 8))));
            format!("{val}{}", type_info(ty).rust_type)
        }
        Some(DefaultValue::Array(els)) => match ty {
            ResolvedTypeRef::FixedArray(_, n) | ResolvedTypeRef::FixedDeltaArray(_, n) => {
                let mut ps: Vec<_> = els.iter().take(*n).map(|e| emit_default(e, schema)).collect();
                ps.resize(*n, "Default::default()".into());
                format!("[{}]", ps.join(", "))
            }
            _ if els.is_empty() => type_info(ty).default_expr,
            _ => emit_default(default_val.unwrap(), schema),
        },
        Some(DefaultValue::Map(ps)) if ps.is_empty() => type_info(ty).default_expr,
        Some(o) => emit_default(o, schema),
    }
}

impl Gen<'_> {
    pub(super) fn emit_decode_functions(&mut self, imported: bool) -> Vec<Vec<i128>> {
        self.emit_type_readers();
        for (n, _, r) in sorted_latest(&self.schema.types.types) {
            self.emit_lazy_helpers_for(&n, &r.fields);
        }
        self.emit_type_skippers();
        self.emit_bitset_readers();
        self.emit_union_readers();
        self.emit_union_skippers();
        self.emit_lazy_helpers_for(&self.schema.name_hint, &self.schema.versions.last().unwrap().fields);

        for v in &self.schema.lineage.versions {
            self.emit_skip_vn_fn(v, "", v.tail);
            if imported {
                self.emit_skip_vn_fn(v, "inline_", None);
                let mut sub = self.sub();
                sub.emit_decode_body(v, None);
                self.emit_decode_fn(v.version, "inline_", &sub.w.finish());
            }
        }
        let mut decoders = VersionBodies::default();
        for v in &self.schema.lineage.versions {
            let mut sub = self.sub();
            sub.emit_decode_body(v, v.tail);
            decoders.insert(v.version, sub);
        }
        decoders
            .into_groups()
            .into_iter()
            .map(|(body, vs)| {
                let first = vs[0];
                self.emit_decode_fn(first, "", &body);
                for v in &vs[1..] {
                    ln!(self, "#[allow(unused_imports)]\npub use self::decode_v{first} as decode_v{v};");
                }
                self.blank();
                vs
            })
            .collect()
    }

    pub(super) fn tail_read_expr(&self, ty: &ResolvedTypeRef, tail: Tail, field: &str) -> String {
        let bounded = ty.split_optional().0;
        let (min, max) = match bounded {
            ResolvedTypeRef::Constrained { min, max, .. } => (*min, *max),
            _ => (None, None),
        };
        let constrained = min.is_some() || max.is_some();
        let guard = |c: &str| constraint_guard_expr(&format!("({c} as f64)"), field, min, max, None).unwrap_or_default();
        match tail {
            Tail::String if constrained => format!(
                "{{ let __bytes = __buf.len().checked_sub(*__pos).ok_or(Error::UnexpectedEof)?; {} read_tail_string(__buf, __pos)? }}",
                guard("__bytes")
            ),
            Tail::String => "read_tail_string(__buf, __pos)?".into(),
            Tail::Strings(None) if constrained => format!(
                "{{ let __count = tail_strings_count(__buf, __pos, None)?; {} read_tail_strings_count(__buf, __pos, __count)? }}",
                guard("__count")
            ),
            Tail::Strings(None) => "read_tail_strings(__buf, __pos)?".into(),
            Tail::Strings(Some(n)) => format!("{{ {} read_fixed_tail_strings::<{n}>(__buf, __pos)? }}", guard(&n.to_string())),
            Tail::FixedItems(w) => {
                let g = guard("__n");
                if let Some(item) = bulk_tail_elem(ty) {
                    let t = type_info(item).rust_type;
                    return if !constrained {
                        format!("read_tail_pod_array::<{t}>(__buf, __pos)?")
                    } else {
                        format!(
                            "{{ let __n = tail_array_count(__buf, *__pos, {w})?; {g} read_pod_array_count::<{t}>(__buf, __pos, __n)? }}"
                        )
                    };
                }
                let ResolvedTypeRef::Array(item) = tail_value_type(ty) else { unreachable!() };
                format!(
                    "{{ let __n = tail_array_count(__buf, *__pos, {w})?; {g} check_object_count(__n)?; let mut __items = PojocVec::new(); for _ in 0..__n {{ __items.push({}); }} __items }}",
                    self.read_expr(item, false)
                )
            }
        }
    }

    pub(super) fn emit_tail_skip(&mut self, tail: Tail) {
        match tail {
            Tail::String => self.line("*__pos = __buf.len();"),
            Tail::FixedItems(w) => ln!(self, "tail_array_count(__buf, *__pos, {w})?;\n*__pos = __buf.len();"),
            Tail::Strings(n) => ln!(self, "skip_tail_strings(__buf, __pos, {n:?})?;"),
        }
    }

    fn emit_type_readers(&mut self) {
        let latest = latest_by_name(&self.schema.types.types);
        for (id, r) in sorted_by_id(&self.schema.types.types) {
            let (_, target) = latest[&id.name];
            let name = &id.name;
            for (suffix, fields, tail) in r.codec_layouts() {
                let (lt, buf_ty) = lt_params(self.ctx.borrows_input(name));
                let ex = if !self.ctx.record_uses_intern(id) {
                    ""
                } else if lt.is_empty() {
                    ", __table: &[&str]"
                } else {
                    ", __table: &[&'buf str]"
                };
                self.sc(
                    format_args!(
                        "#[allow(dead_code)]\nfn read_{}{suffix}{lt}(__buf: {buf_ty}, __pos: &mut usize{ex}) -> PojocResult<{name}{lt}> {{",
                        record_codec_name(id)
                    ),
                    |g| {
                        g.emit_struct_body(name, fields, target, tail);
                    },
                );
                self.blank();
            }
        }
    }

    fn emit_lazy_field_read(
        &mut self,
        owner: &str,
        fname: &str,
        full_ty: &ResolvedTypeRef,
        skip_ty: &ResolvedTypeRef,
        present: Option<&str>,
    ) {
        let helper = lazy_field_helper_name(owner, fname);
        ln!(self, "let __{fname}_start = *__pos;");
        if let Some(p) = present {
            if let Some(stmt) = emit_skip_stmt(skip_ty) {
                ln!(self, "if {p} {{ {stmt} }}");
            }
            ln!(
                self,
                "let {fname} = if {p} {{ LazyView::new(&__buf[__{fname}_start..*__pos], {helper}) }} else {{ LazyView::Owned({}) }};",
                type_info(full_ty).default_expr
            );
        } else {
            if let Some(stmt) = emit_skip_stmt(skip_ty) {
                self.line(&stmt);
            }
            ln!(self, "let {fname} = LazyView::new(&__buf[__{fname}_start..*__pos], {helper});");
        }
    }

    fn emit_type_skippers(&mut self) {
        for (id, r) in sorted_by_id(&self.schema.types.types) {
            self.sc(
                format_args!(
                    "#[allow(dead_code)]\nfn skip_{}(__buf: &[u8], __pos: &mut usize) -> PojocResult<()> {{",
                    record_codec_name(id)
                ),
                |g| {
                    g.emit_optional_header_read(optional_count(r.fields.iter().map(|f| &f.ty)));
                    let mut bit = 0;
                    for f in &r.fields {
                        g.emit_field_type_skip(&f.ty, &mut bit);
                    }
                    g.line("Ok(())");
                },
            );
            self.blank();
        }
    }

    fn emit_union_readers(&mut self) {
        let latest_map = latest_by_name(&self.schema.unions.unions);
        for (id, r) in sorted_by_id(&self.schema.unions.unions) {
            let (name, (_, latest)) = (&id.name, latest_map[&id.name]);
            let (lt, buf_ty) = lt_params(self.ctx.borrows_input(name));
            let ex = if self.ctx.union_read_uses_intern(id) { ", __table: &[&'buf str]" } else { "" };
            let (_, rp, _) = width_prim_names(r.discriminant_width());
            let (unk_int, _, _) = width_prim_names(latest.discriminant_width());
            self.sc(format_args!("#[allow(dead_code)]\nfn read_{}{lt}(__buf: {buf_ty}, __pos: &mut usize{ex}) -> PojocResult<{name}{lt}> {{", record_codec_name(id)), |g| {
                ln!(g, "let __disc = {rp}(__buf, __pos)? as u64;\nlet __len = read_varint32(__buf, __pos)? as usize;\nlet __ps = *__pos;\nlet __pe = __ps.checked_add(__len).ok_or(Error::InvalidLength)?;\nif __pe > __buf.len() {{ return Err(Error::InvalidLength); }}\nlet __buf = &__buf[..__pe];");
                g.sc_end("let __result = match __disc {", "};", |g| {
                    for v in &r.variants {
                        let expr = if is_string(tail_value_type(&v.payload)) { g.tail_read_expr(&v.payload, Tail::String, &v.name) }
                            else if let ResolvedTypeRef::Scalar(rec) = &v.payload && g.schema.types.types.get(rec).is_some_and(|r| r.bounded.is_some()) {
                                format!("read_{}_bounded(__buf, __pos{})?", record_codec_name(rec), if g.ctx.record_uses_intern(rec) { ", __table" } else { "" })
                            } else { g.read_expr(&v.payload, false) };
                        let cur = &latest.variants.iter().find(|lv| lv.discriminant == v.discriminant).unwrap().name;
                        ln!(g, "{} => {name}::{cur}({expr}),", v.discriminant);
                    }
                    ln!(g, "other => {{ let data = __buf[__ps..__pe].to_vec(); *__pos = __pe; {name}::Unknown {{ discriminant: other as {unk_int}, data }} }}");
                });
                g.line("if *__pos != __pe { return Err(Error::InvalidLength); }\nOk(__result)");
            });
            self.blank();
        }
    }

    fn emit_union_skippers(&mut self) {
        for (id, r) in sorted_by_id(&self.schema.unions.unions) {
            let (_, rp, _) = width_prim_names(r.discriminant_width());
            ln!(
                self,
                "#[allow(dead_code)]\nfn skip_{}(__buf: &[u8], __pos: &mut usize) -> PojocResult<()> {{\n    let _ = {rp}(__buf, __pos)?;\n    let __len = read_varint32(__buf, __pos)? as usize;\n    let __end = __pos.checked_add(__len).ok_or(Error::InvalidLength)?;\n    if __end > __buf.len() {{ return Err(Error::InvalidLength); }}\n    *__pos = __end;\n    Ok(())\n}}\n",
                record_codec_name(id)
            );
        }
    }

    fn emit_bitset_readers(&mut self) {
        let latest = latest_by_name(&self.schema.bitsets.bitsets);
        for (id, bs) in sorted_by_id(&self.schema.bitsets.bitsets) {
            let (name, width, lw) = (&id.name, bs.byte_width(), latest[&id.name].1.byte_width());
            let base = format!("read_{}", record_codec_name(id));
            let conv = if width == lw {
                "bytes".into()
            } else {
                format!("{{ let mut flags = [0; {lw}]; flags[..{0}].copy_from_slice(&bytes[..{0}]); flags }}", width.min(lw))
            };
            ln!(
                self,
                "#[allow(dead_code)]\nfn {base}(__buf: &[u8], __pos: &mut usize) -> PojocResult<{name}> {{ let bytes = read_fixed_bytes::<{width}>(__buf, __pos)?; Ok({name}({conv})) }}\n#[allow(dead_code)]\nunsafe fn {base}_unchecked(__buf: &[u8], __pos: &mut usize) -> {name} {{ let bytes = unsafe {{ read_fixed_bytes_unchecked::<{width}>(__buf, __pos) }}; {name}({conv}) }}\n"
            );
        }
    }

    fn emit_decode_fn(&mut self, v: i128, prefix: &str, body: &str) {
        let name = &self.schema.name_hint;
        let (lt, buf_ty) = lt_params(self.ctx.borrows_input(name));
        ln!(self, "pub fn decode_{prefix}v{v}{lt}(__buf: {buf_ty}, __pos: &mut usize) -> PojocResult<{name}{lt}> {{");
        self.w.append(body);
        self.line("}");
    }

    fn emit_decode_body(&mut self, vl: &VersionLineage, tail: Option<Tail>) {
        if version_uses_intern(self.schema, &vl.fields) {
            self.line("let __table_owned = read_intern_table(__buf, __pos)?;\nlet __table = __table_owned.as_slice();");
        }
        self.emit_optional_header_read(optional_count(vl.fields.iter().map(|f| &f.source_ty)));
        let (blast, rest) = vl.fields.split_at(vl.fields.partition_point(is_fixed_wire_field));
        let total: usize = blast.iter().map(|f| wire_fixed_size(&f.source_ty).unwrap_or(0)).sum();
        if total > 0 {
            ln!(
                self,
                "let __fixed_end = __pos.checked_add({total}).ok_or(Error::UnexpectedEof)?;\nif __fixed_end > __buf.len() {{ return Err(Error::UnexpectedEof); }}"
            );
        }
        for fl in blast {
            self.emit_fixed_field_read(fl);
        }
        let mut opt_idx = 0;
        for fl in rest {
            self.emit_root_field(fl, tail.and_then(|_| vl.tail_for(fl.field_id)), &mut opt_idx);
        }
        for mf in &vl.missing {
            let expr = if mf.lazy {
                format!("LazyView::Owned({})", type_info(&mf.ty).default_expr)
            } else {
                get_field_default_expr(mf.default.as_ref(), &mf.ty, self.schema)
            };
            ln!(self, "let {} = {expr};", mf.target_name);
        }
        let latest = self.schema.versions.last().unwrap();
        for f in &latest.fields {
            self.emit_constraint_guard(f, &f.name);
        }
        let init = latest.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", ");
        ln!(self, "Ok({} {{ {init} }})", self.schema.name_hint);
    }

    pub(super) fn emit_root_field(&mut self, field: &FieldLineage, tail: Option<Tail>, bit: &mut usize) {
        let target = field.target_name().map(|name| self.latest_field(name));
        self.emit_field(&self.schema.name_hint, &field.source_name, &field.source_ty, target, tail, bit);
    }

    // Decode roots, nested records and partial reads with the same presence and
    // conversion rules. Only the source consumes a bit, even on a type change.
    pub(super) fn emit_field(
        &mut self,
        owner: &str,
        name: &str,
        source: &ResolvedTypeRef,
        target: Option<&FieldIR>,
        tail: Option<Tail>,
        bit: &mut usize,
    ) {
        let Some(dst) = target else {
            if tail.is_none()
                && let ResolvedTypeRef::Array(item) = source
                && let WireSize::Fixed(width) = type_info(item).wire_size
            {
                ln!(
                    self,
                    "{{ let __n = read_array_len(__buf, __pos)?; let __b = __n.checked_mul({width}).ok_or(Error::InvalidLength)?; let __e = __pos.checked_add(__b).ok_or(Error::UnexpectedEof)?; if __e > __buf.len() {{ return Err(Error::UnexpectedEof); }} *__pos = __e; }}"
                );
            } else {
                self.emit_field_type_skip_mode(source, tail, bit);
            }
            return;
        };
        if dst.lazy && source != &dst.ty {
            self.emit_field_type_skip_mode(source, tail, bit);
            ln!(self, "let {} = LazyView::Owned({});", dst.name, type_info(&dst.ty).default_expr);
            return;
        }
        let (src, optional) = source.split_optional();
        let present = optional.then(|| {
            let test = presence_bit(*bit);
            *bit += 1;
            test
        });
        if dst.lazy && tail.is_none() {
            return self.emit_lazy_field_read(owner, &dst.name, &dst.ty, src, present.as_deref());
        }
        let (to, wrap) = dst.ty.split_optional();
        let mut value = if let Some(kind) = tail {
            adapt_tail_value(self.tail_read_expr(src, kind, name), to, kind)
        } else if src == to {
            self.read_expr(src, false)
        } else {
            self.cast_value_expr(src, to)
        };
        if wrap {
            value = format!("Some({value})");
        }
        if let Some(test) = present {
            let absent = if wrap { "None".into() } else { type_info(to).default_expr };
            value = format!("if {test} {{ {value} }} else {{ {absent} }}");
        }
        if dst.lazy {
            value = format!("LazyView::Owned({value})");
        }
        ln!(self, "let {} = {value};", dst.name);
    }

    pub(super) fn read_expr(&self, ty: &ResolvedTypeRef, unchecked: bool) -> String {
        use ResolvedTypeRef::*;
        let info = self.ctx.type_info(ty);
        if unchecked {
            return match ty {
                Scalar(_) | Bitset(..) => format!("unsafe {{ {}_unchecked(__buf, __pos) }}", info.read_fn),
                Enum(id, w) => format!(
                    "{{ let __raw = unsafe {{ {}_unchecked(__buf, __pos) }} as u32; {}::try_from(__raw).map_err(|_| Error::InvalidEnumVariant)? }}",
                    width_prim_names(*w).1,
                    id.name
                ),
                FixedString(0) | FixedArray(_, 0) => "[]".into(),
                FixedString(n) => format!("unsafe {{ read_fixed_bytes_unchecked::<{n}>(__buf, __pos) }}"),
                VFloat { min, step, backing, .. } => {
                    format!("((unsafe {{ {}_unchecked(__buf, __pos) }} as f64) * {step}f64 + {min}f64) as f32", backing.read_fn())
                }
                FixedArray(i, n) => {
                    if matches!(i.as_ref(), Scalar(id) if is_bulk_castable_scalar(&id.name)) {
                        format!("unsafe {{ read_fixed_pod_array_unchecked::<{}, {n}>(__buf, __pos) }}", type_info(i).rust_type)
                    } else {
                        format!("std::array::from_fn(|_| {})", self.read_expr(i, true))
                    }
                }
                Tuple(els) => {
                    let ps: Vec<_> = els.iter().map(|e| self.read_expr(e, true)).collect();
                    if ps.len() == 1 { format!("({},)", ps[0]) } else { format!("({})", ps.join(", ")) }
                }
                Constrained { inner: i, .. } => self.read_expr(i, true),
                _ => unreachable!(),
            };
        }
        match ty {
            Scalar(id) => format!("{}(__buf, __pos{})?", info.read_fn, if self.ctx.record_uses_intern(id) { ", __table" } else { "" }),
            Union(id) => format!("{}(__buf, __pos{})?", info.read_fn, if self.ctx.union_read_uses_intern(id) { ", __table" } else { "" }),
            Enum(id, w) => format!(
                "{{ let __raw = {}(__buf, __pos)? as u32; {}::try_from(__raw).map_err(|_| Error::InvalidEnumVariant)? }}",
                width_prim_names(*w).1,
                id.name
            ),
            FixedString(0) => "&[]".into(),
            FixedArray(_, 0) | FixedDeltaArray(_, 0) => "[]".into(),
            Bitset(..) | FixedString(_) | DeltaArray(_) | FixedDeltaArray(..) | ImportedSchema { .. } => {
                format!("{}(__buf, __pos)?", info.read_fn)
            }
            Array(i) => {
                if matches!(i.as_ref(), Scalar(id) if is_bulk_castable_scalar(&id.name)) {
                    format!("read_pod_array::<{}>(__buf, __pos)?", self.ctx.type_info(i).rust_type)
                } else {
                    format!(
                        "{{ let (__n, __cap) = read_collection_len(__buf, __pos, {})?; let mut __v = PojocVec::with_capacity(__cap); for _ in 0..__n {{ __v.push({}); }} __v }}",
                        wire_fixed_size(i).unwrap_or(0),
                        self.read_expr(i, false)
                    )
                }
            }
            FixedArray(i, n) => {
                if matches!(i.as_ref(), Scalar(id) if is_bulk_castable_scalar(&id.name)) {
                    format!("read_fixed_pod_array::<{}, {n}>(__buf, __pos)?", self.ctx.type_info(i).rust_type)
                } else {
                    let ii = type_info(i);
                    let init = if matches!(ii.wire_size, WireSize::Fixed(_)) {
                        format!("[{}; {n}]", ii.default_expr)
                    } else {
                        "std::array::from_fn(|_| Default::default())".into()
                    };
                    format!(
                        "{{ let mut __arr: [_; {n}] = {init}; for __s in __arr.iter_mut() {{ *__s = {}; }} __arr }}",
                        self.read_expr(i, false)
                    )
                }
            }
            Map(k, v) => format!(
                "{{ let (__n, __cap) = read_collection_len(__buf, __pos, {})?; let mut __m = PojocMap::with_capacity_and_hasher(__cap, Default::default()); for _ in 0..__n {{ let __k = {}; let __v = {}; __m.insert(__k, __v); }} __m }}",
                wire_fixed_size(k).unwrap_or(0).saturating_add(wire_fixed_size(v).unwrap_or(0)),
                self.read_expr(k, false),
                self.read_expr(v, false)
            ),
            FixedMap(_, _, 0) => "{ PojocFixedMap::with_capacity(0) }".into(),
            FixedMap(k, v, n) => format!(
                "{{ let mut __m = PojocFixedMap::with_capacity({n}); for _ in 0..{n} {{ let __k = {}; let __v = {}; __m.push((__k, __v)); }} __m }}",
                self.read_expr(k, false),
                self.read_expr(v, false)
            ),
            Tuple(els) => format!("({})", els.iter().map(|e| self.read_expr(e, false)).collect::<Vec<_>>().join(", ")),
            VFloat { min, step, backing, .. } => format!("(({}(__buf, __pos)? as f64) * {step}f64 + {min}f64) as f32", backing.read_fn()),
            Optional(i) => format!("if read_u8(__buf, __pos)? != 0 {{ Some({}) }} else {{ None }}", self.read_expr(i, false)),
            Boxed(i) => format!("Box::new({})", self.read_expr(i, false)),
            Constrained { inner: i, .. } => self.read_expr(i, false),
            Interned(_) => "read_interned_string_ref(__table, __buf, __pos)?".into(),
        }
    }

    pub(super) fn emit_fixed_field_read(&mut self, fl: &FieldLineage) {
        match &fl.mapping {
            FieldMapping::Discard => {
                if let Some(s) = wire_fixed_size(&fl.source_ty)
                    && s > 0
                {
                    ln!(self, "*__pos += {s};");
                }
            }
            FieldMapping::PassThrough { target_name } if !self.latest_field(target_name).lazy => {
                ln!(self, "let {target_name}: {} = {};", type_info(&fl.source_ty).rust_type, self.read_expr(&fl.source_ty, true))
            }
            _ => self.emit_root_field(fl, None, &mut 0),
        }
    }

    pub(super) fn emit_optional_header_read(&mut self, opt_count: usize) {
        let b = opt_count.div_ceil(8);
        if b > 0 {
            ln!(self, "let __header = read_fixed_bytes::<{b}>(__buf, __pos)?;");
        }
    }

    fn cast_value_expr(&self, from: &ResolvedTypeRef, to: &ResolvedTypeRef) -> String {
        use ResolvedTypeRef::*;
        match (from, to) {
            (Scalar(f), Scalar(t)) if is_primitive(&f.name) && is_primitive(&t.name) => {
                let r = format!("{}(__buf, __pos)?", self.ctx.type_info(from).read_fn);
                if f.name == t.name { r } else { format!("{r} as {}", self.ctx.type_info(to).rust_type) }
            }
            (FixedString(fn_), FixedString(tn)) => format!(
                "{{ let __src = read_fixed_bytes::<{fn_}>(__buf, __pos)?; let mut __dst = [0u8; {tn}]; __dst[..{0}].copy_from_slice(&__src[..{0}]); __dst }}",
                (*fn_).min(*tn)
            ),
            (FixedMap(fk, fv, fn_), FixedMap(tk, tv, tn)) => {
                if *tn == 0 && *fn_ == 0 {
                    return "{ PojocFixedMap::with_capacity(0) }".into();
                }
                let push = if fn_ <= tn { "__m.push((__k, __v));" } else { "if __i < __cap { __m.push((__k, __v)); }" };
                let pad = if fn_ < tn {
                    format!(" for _ in {fn_}..{tn} {{ __m.push(({}, {})); }}", type_info(tk).default_expr, type_info(tv).default_expr)
                } else {
                    String::new()
                };
                format!(
                    "{{ let __cap = {tn}; let mut __m = PojocFixedMap::with_capacity(__cap); for __i in 0..{fn_} {{ let __k = {}; let __v = {}; {push} }}{pad} __m }}",
                    self.read_expr(fk, false),
                    self.read_expr(fv, false)
                )
            }
            (FixedArray(elem, n), Map(_, v)) => format!(
                "{{ let mut __m = PojocMap::with_capacity_and_hasher({n}, Default::default()); for __i in 0i32..{n} {{ let __v: {} = {}; __m.insert(__i, __v); }} __m }}",
                self.ctx.type_info(v).rust_type,
                self.read_expr(elem, false)
            ),
            (Bitset(_, w), Scalar(t)) if is_primitive(&t.name) => {
                let rt = type_info(to).rust_type;
                match *w {
                    0 => format!("0u8 as {rt}"),
                    1 | 2 | 4 => format!("{}(__buf, __pos)? as {rt}", width_prim_names(*w as u8).1),
                    n => format!(
                        "{{ let b = read_fixed_bytes::<{n}>(__buf, __pos)?; let mut p = [0u8; 16]; p[..{0}].copy_from_slice(&b[..{0}]); u128::from_le_bytes(p) as {rt} }}",
                        n.min(16)
                    ),
                }
            }
            (FixedDeltaArray(fe, fn_), FixedDeltaArray(_, tn)) => {
                let (fi, c) = (type_info(fe), (*fn_).min(*tn));
                format!(
                    "{{ let __s = read_fixed_delta_array::<{}, {fn_}>(__buf, __pos)?; let mut __d = [{}; {tn}]; __d[..{c}].copy_from_slice(&__s[..{c}]); __d }}",
                    fi.rust_type, fi.default_expr
                )
            }
            (f, Optional(ti)) if !matches!(f, Optional(_)) => format!("Some({})", self.cast_value_expr(f, ti)),
            (Boxed(fi), Boxed(ti)) => format!("Box::new({})", self.cast_value_expr(fi, ti)),
            (fi, Boxed(ti)) => format!("Box::new({})", self.cast_value_expr(fi, ti)),
            (Boxed(fi), t) => self.cast_value_expr(fi, t),
            _ => self.read_expr(from, false),
        }
    }

    fn emit_struct_body(&mut self, name: &str, source: &[FieldIR], target: &ResolvedType, tail: Option<Tail>) {
        let target_fields: HashMap<_, _> = target.fields.iter().map(|f| (f.id, f)).collect();
        self.emit_optional_header_read(optional_count(source.iter().map(|f| &f.ty)));
        let mut bit = 0;
        for (i, field) in source.iter().enumerate() {
            let mode = tail.filter(|_| i + 1 == source.len());
            self.emit_field(name, &field.name, &field.ty, target_fields.get(&field.id).copied(), mode, &mut bit);
        }
        for dst in &target.fields {
            if !source.iter().any(|s| s.id == dst.id) {
                let def = get_field_default_expr(dst.default.as_ref(), &dst.ty, self.schema);
                ln!(self, "let {} = {};", dst.name, if dst.lazy { format!("LazyView::Owned({def})") } else { def });
            }
            self.emit_constraint_guard(dst, &dst.name);
        }
        let init = target.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", ");
        ln!(self, "Ok({name} {{ {init} }})");
    }

    fn emit_lazy_helpers_for(&mut self, type_name: &str, fields: &[FieldIR]) {
        let mut emitted = HashSet::new();
        for f in fields.iter().filter(|f| f.lazy) {
            let helper = lazy_field_helper_name(type_name, &f.name);
            if !emitted.insert(helper.clone()) {
                continue;
            }
            let rt = self.ctx.type_info(&f.ty).rust_type;
            let (lt, buf_ty) = lt_params(rt.contains("'buf"));
            let body = if let ResolvedTypeRef::Optional(i) = &f.ty {
                format!("Ok(Some({}))", self.read_expr(i, false))
            } else {
                let b = self.read_expr(&f.ty, false);
                b.strip_suffix('?').map_or_else(|| format!("Ok({b})"), |s| s.trim_end().into())
            };
            ln!(self, "#[allow(dead_code)]\nfn {helper}{lt}(__buf: {buf_ty}, __pos: &mut usize) -> PojocResult<{rt}> {{ {body} }}\n");
        }
    }

    fn emit_skip_vn_fn(&mut self, vl: &VersionLineage, prefix: &str, tail: Option<Tail>) {
        self.sc(
            format_args!("#[allow(dead_code)]\npub fn skip_{prefix}v{}(__buf: &[u8], __pos: &mut usize) -> PojocResult<()> {{", vl.version),
            |g| {
                if version_uses_intern(g.schema, &vl.fields) {
                    g.line("skip_intern_table(__buf, __pos)?;");
                }
                g.emit_optional_header_read(optional_count(vl.fields.iter().map(|f| &f.source_ty)));
                let (blast, rest) = vl.fields.split_at(vl.fields.partition_point(is_fixed_wire_field));
                let total: usize = blast.iter().map(|f| wire_fixed_size(&f.source_ty).unwrap_or(0)).sum();
                if total > 0 {
                    g.line(&checked_advance_stmt("__pos", total, "UnexpectedEof"));
                }
                let mut bit = 0;
                for fl in rest {
                    g.emit_field_type_skip_mode(&fl.source_ty, tail.filter(|_| vl.tail_for(fl.field_id).is_some()), &mut bit);
                }
                g.line("Ok(())");
            },
        );
    }

    pub(super) fn emit_field_type_skip(&mut self, ty: &ResolvedTypeRef, opt_idx: &mut usize) {
        self.emit_field_type_skip_mode(ty, None, opt_idx);
    }

    fn emit_field_type_skip_mode(&mut self, ty: &ResolvedTypeRef, mode: Option<Tail>, opt_idx: &mut usize) {
        let skip = |ty, g: &mut Self| {
            if let Some(m) = mode {
                g.emit_tail_skip(m);
            } else if let Some(s) = emit_skip_stmt(ty) {
                g.line(&s);
            }
        };
        if let ResolvedTypeRef::Optional(inner) = ty {
            let pres = presence_bit(*opt_idx);
            *opt_idx += 1;
            if mode.is_some() || emit_skip_stmt(inner).is_some() {
                self.sc(format_args!("if {pres} {{"), |g| skip(inner, g));
            }
        } else {
            skip(ty, self);
        }
    }
}
