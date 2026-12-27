use super::decode::get_field_default_expr;
use super::{
    Gen, VersionBodies, checked_advance_stmt, field_is_lifetime_infected, is_fixed_wire_field, ln, optional_count, reaches_intern,
    version_pattern, version_uses_intern, wire_fixed_size, wire_rank,
};
use crate::core::types::{ResolvedTypeRef, TypeId, is_bulk_castable_scalar, type_info};
use crate::schema::ir::ir_types::{FieldIR, ResolvedType, latest_by_name};
use crate::schema::ir::lineage::{FieldLineage, FieldMapping, VersionLineage};
use heck::{ToSnakeCase, ToUpperCamelCase};
use std::collections::{HashMap, HashSet};

fn lineage_for<'a>(vl: &'a VersionLineage, target: &str) -> Option<&'a FieldLineage> {
    vl.fields.iter().find(|fl| fl.target_name() == Some(target))
}
fn seek_type_alias(t: &FieldIR) -> Option<String> {
    let mut n = 0;
    t.ty.for_each_node(&mut |_| n += 1);
    (n >= 5).then(|| format!("__Seek{}Field{}", t.name.to_upper_camel_case(), t.id.0))
}
fn bounded_seek_lt(ret: &str) -> (&'static str, &'static str) {
    if ret.contains("'buf") { ("<'buf>", "'buf") } else { ("", "'_") }
}
fn can_read_interned(fl: &FieldLineage) -> bool {
    matches!(fl.source_ty, ResolvedTypeRef::Interned(_)) && matches!(fl.mapping, FieldMapping::PassThrough { .. })
}
fn blast_split(vl: &VersionLineage) -> (&[FieldLineage], &[FieldLineage]) {
    vl.fields.split_at(vl.fields.partition_point(is_fixed_wire_field))
}
fn fixed_total(blast: &[FieldLineage]) -> usize {
    blast.iter().map(|f| wire_fixed_size(&f.source_ty).unwrap_or(0)).sum()
}
fn bit_lit(b: usize) -> String {
    if b == 0 { "1u128".into() } else { format!("(1u128 << {b})") }
}
fn bit_test(i: usize) -> String {
    format!("M{} & {} != 0", i / 128, bit_lit(i % 128))
}

// Each const mask word covers 128 fields. Stop once no later field is requested.
fn no_bit_test(indices: &[usize]) -> String {
    let mut groups = std::collections::BTreeMap::<_, Vec<_>>::new();
    for i in indices {
        groups.entry(i / 128).or_default().push(bit_lit(i % 128));
    }
    groups
        .into_iter()
        .map(|(word, bits)| {
            let mask = if bits.len() == 1 { bits[0].clone() } else { format!("({})", bits.join(" | ")) };
            format!("M{word} & {mask} == 0")
        })
        .collect::<Vec<_>>()
        .join(" && ")
}
fn container(f: &FieldIR) -> Option<&TypeId> {
    match &f.ty {
        ResolvedTypeRef::Scalar(id) if !f.lazy => Some(id),
        _ => None,
    }
}
fn same_seek_type(a: &ResolvedTypeRef, b: &ResolvedTypeRef) -> bool {
    match (a, b) {
        (ResolvedTypeRef::Scalar(x), ResolvedTypeRef::Scalar(y)) => x.name == y.name,
        (ResolvedTypeRef::Optional(x), ResolvedTypeRef::Optional(y)) | (ResolvedTypeRef::Interned(x), ResolvedTypeRef::Interned(y)) => {
            same_seek_type(x, y)
        }
        _ => a == b,
    }
}

type NamedTypes<'a> = HashMap<String, (i128, &'a ResolvedType)>;
struct Selector<'a> {
    field: &'a FieldIR,
    reader: String,
    children: Vec<Selector<'a>>,
}
struct Hop<'a> {
    owner: &'a str,
    fields: &'a [FieldIR],
    field: &'a FieldIR,
}
struct ReadPlan<'a> {
    prefix: &'a [FieldLineage],
    hops: Vec<Hop<'a>>,
    needs_table: bool,
}

fn nested_children<'a>(f: &'a FieldIR, latest: &NamedTypes<'a>, anc: &mut HashSet<&'a str>, next: &mut usize) -> Vec<Selector<'a>> {
    let Some(id) = container(f) else { return Vec::new() };
    let Some((_, shape)) = latest.get(&id.name) else { return Vec::new() };
    if !anc.insert(&id.name) {
        return Vec::new();
    }
    let out = shape
        .fields
        .iter()
        .filter(|f| f.seekable)
        .map(|f| {
            let reader = format!("__pluck_path_{next}");
            *next += 1;
            Selector { field: f, reader, children: nested_children(f, latest, anc, next) }
        })
        .collect();
    anc.remove(id.name.as_str());
    out
}

impl Gen<'_> {
    fn raw_seek_type(&self, t: &FieldIR) -> String {
        let ty = self.ctx.type_info(&t.ty).rust_type;
        if t.lazy { format!("LazyView<'buf, {ty}>") } else { ty }
    }
    fn rust_type_of(&self, t: &FieldIR) -> String {
        let ty = self.raw_seek_type(t);
        match seek_type_alias(t) {
            Some(a) if ty.contains("'buf") => format!("{a}<'buf>"),
            Some(a) => a,
            None => ty,
        }
    }
    fn seek_return_type(&self, t: &FieldIR) -> String {
        let ty = self.rust_type_of(t);
        if t.lazy || field_is_lifetime_infected(&t.ty, t.lazy, &self.ctx.borrows_input) { ty.replace("'buf", "'_") } else { ty }
    }
    fn targets_lt(&self, targets: &[&FieldIR]) -> (&'static str, &'static str) {
        if targets.iter().any(|t| t.lazy || field_is_lifetime_infected(&t.ty, t.lazy, &self.ctx.borrows_input)) {
            ("<'buf>", "<'_>")
        } else {
            ("", "")
        }
    }
    fn missing_default(&self, vl: &VersionLineage, t: &FieldIR) -> String {
        let mf = vl.missing.iter().find(|m| m.target_name == t.name);
        if mf.map_or(t.lazy, |m| m.lazy) {
            format!("LazyView::Owned({})", type_info(&t.ty).default_expr)
        } else {
            get_field_default_expr(mf.and_then(|m| m.default.as_ref()).or(t.default.as_ref()), &t.ty, self.schema)
        }
    }

    pub(super) fn emit_seek_functions(&mut self, export_pluck: bool) {
        let targets: Vec<_> = self.schema.versions.last().map(|v| v.fields.iter().filter(|f| f.seekable).collect()).unwrap_or_default();
        if targets.is_empty() {
            return;
        }
        for t in &targets {
            if let Some(alias) = seek_type_alias(t) {
                let ty = self.raw_seek_type(t);
                ln!(self, "#[doc(hidden)]\npub type {alias}{} = {ty};\n", if ty.contains("'buf") { "<'buf>" } else { "" });
            }
        }
        for t in &targets {
            for vl in &self.schema.lineage.versions {
                self.emit_seek_vn_field(vl, t);
                self.blank();
            }
            self.emit_seek_dispatcher(t);
            self.blank();
        }
        self.emit_seek_all(&targets);
        if export_pluck {
            self.emit_seek_subset(&targets);
        }
    }

    fn emit_prologue(&mut self, vl: &VersionLineage, needs_table: bool, fast: bool) {
        self.line("let mut __cursor = __start;\nlet __pos = &mut __cursor;");
        if version_uses_intern(self.schema, &vl.fields) {
            if fast {
                self.line("let __table_start = *__pos;\nskip_intern_table(__buf, __pos)?;");
            } else if needs_table {
                self.line("let __table_owned = read_intern_table(__buf, __pos)?;\nlet __table = __table_owned.as_slice();");
            } else {
                self.line("skip_intern_table(__buf, __pos)?;");
            }
        }
        self.emit_optional_header_read(optional_count(vl.fields.iter().map(|f| &f.source_ty)));
    }

    fn emit_intern_prologue(&mut self, vl: &VersionLineage, present: &[&FieldLineage]) -> bool {
        let users: Vec<_> = present.iter().copied().filter(|fl| reaches_intern(self.schema, &fl.source_ty)).collect();
        let (needs, fast) = (!users.is_empty(), !users.is_empty() && users.iter().all(|fl| can_read_interned(fl)));
        self.emit_prologue(vl, needs, fast);
        fast
    }

    fn emit_blast_read_at(&mut self, base: &str, offset: usize, size: usize, fl: &FieldLineage) {
        let seek = if base == "__pos" {
            if offset > 0 { format!("\n*__pos += {offset};") } else { String::new() }
        } else if offset == 0 {
            "\n*__pos = __blast_start;".into()
        } else {
            format!("\n*__pos = __blast_start + {offset};")
        };
        ln!(
            self,
            "let __end = {base}.checked_add({}).ok_or(Error::UnexpectedEof)?;\nif __end > __buf.len() {{ return Err(Error::UnexpectedEof); }}{seek}",
            offset + size
        );
        self.emit_fixed_field_read(fl);
    }

    fn emit_tail_target_read(&mut self, vl: &VersionLineage, fl: &FieldLineage, fast: bool, opt_idx: &mut usize, bump_opt: bool) {
        if fast && can_read_interned(fl) {
            ln!(self, "let {} = read_interned_string_at(__buf, __table_start, read_array_len(__buf, __pos)?)?;", fl.target_name().unwrap());
        } else {
            let mut bit = *opt_idx;
            self.emit_root_field(fl, vl.tail_for(fl.field_id), &mut bit);
            if bump_opt {
                *opt_idx = bit;
            }
        }
    }

    fn emit_seek_vn_field(&mut self, vl: &VersionLineage, t: &FieldIR) {
        let (name, ret) = (&t.name, self.seek_return_type(t));
        let Some(fl) = lineage_for(vl, name) else {
            ln!(
                self,
                "#[allow(dead_code)]\npub fn seek_v{}_{name}(_buf: &[u8], _start: usize) -> PojocResult<{ret}> {{\n    Ok({})\n}}",
                vl.version,
                self.missing_default(vl, t)
            );
            return;
        };
        self.sc(
            format_args!("#[allow(dead_code)]\npub fn seek_v{}_{name}(__buf: &[u8], __start: usize) -> PojocResult<{ret}> {{", vl.version),
            |g| {
                let fast = g.emit_intern_prologue(vl, &[fl]);
                let (blast, rest) = blast_split(vl);
                if wire_rank(fl) == 0 {
                    let off: usize =
                        blast.iter().take_while(|f| f.field_id != fl.field_id).map(|f| wire_fixed_size(&f.source_ty).unwrap_or(0)).sum();
                    g.emit_blast_read_at("__pos", off, wire_fixed_size(&fl.source_ty).unwrap_or(0), fl);
                } else {
                    let total = fixed_total(blast);
                    if total > 0 {
                        g.line(&checked_advance_stmt("__pos", total, "UnexpectedEof"));
                    }
                    let mut opt_idx = 0;
                    for f in rest.iter().take_while(|f| f.field_id != fl.field_id) {
                        g.emit_field_type_skip(&f.source_ty, &mut opt_idx);
                    }
                    g.emit_tail_target_read(vl, fl, fast, &mut opt_idx, false);
                }
                g.emit_constraint_guard(t, name);
                ln!(g, "Ok({name})");
            },
        );
    }

    fn emit_seek_dispatcher(&mut self, t: &FieldIR) {
        let (name, ret, full) = (&t.name, self.seek_return_type(t), self.rust_type_of(t));
        let (generics, elt) = bounded_seek_lt(&full);
        let arms: String =
            self.schema.lineage.versions.iter().map(|vl| format!("{0} => seek_v{0}_{name}(e.payload, 0), ", vl.version)).collect();
        ln!(
            self,
            "#[allow(dead_code)]\npub fn seek_{name}(buf: &[u8]) -> PojocResult<{ret}> {{ let envelope = open_envelope(buf, &mut 0)?; __seek_bounded_{name}(&envelope) }}\n#[doc(hidden)]\npub fn __seek_bounded_{name}{generics}(e: &Envelope<{elt}>) -> PojocResult<{full}> {{ match e.version {{ {arms}v => Err(Error::UnsupportedVersion(v)) }} }}"
        );
    }

    fn emit_seek_all(&mut self, targets: &[&FieldIR]) {
        let (sname, (slt, rlt)) = (format!("{}Seek", self.schema.name_hint), self.targets_lt(targets));
        let flds: String = targets.iter().map(|t| format!("pub {}: {}, ", t.name, self.rust_type_of(t))).collect();
        ln!(self, "#[derive(Debug, Clone)]\npub struct {sname}{slt} {{ {flds}}}\n");
        for vl in &self.schema.lineage.versions {
            self.sc(
                format_args!(
                    "#[allow(dead_code)]\npub fn seek_all_v{}(__buf: &[u8], __start: usize) -> PojocResult<{sname}{rlt}> {{",
                    vl.version
                ),
                |g| {
                    g.emit_multi_seek_body(vl, targets, Some(&sname));
                },
            );
            self.blank();
        }
        let arms: String =
            self.schema.lineage.versions.iter().map(|vl| format!("{0} => seek_all_v{0}(e.payload, 0), ", vl.version)).collect();
        ln!(
            self,
            "#[allow(dead_code)]\npub fn seek_all(buf: &[u8]) -> PojocResult<{sname}{rlt}> {{ let e = open_envelope(buf, &mut 0)?; match e.version {{ {arms}v => Err(Error::UnsupportedVersion(v)) }} }}"
        );
    }

    fn emit_seek_subset(&mut self, targets: &[&FieldIR]) {
        let (slt, rlt) = self.targets_lt(targets);
        let has_nested = self.emit_nested_paths(targets);
        let words = targets.len().div_ceil(128);
        let params = (0..words).map(|i| format!("const M{i}: u128")).collect::<Vec<_>>().join(", ");
        let args = (0..words).map(|i| format!("M{i}")).collect::<Vec<_>>().join(", ");
        let flds: String = targets.iter().map(|t| format!("pub {}: Option<{}>, ", t.name, self.rust_type_of(t))).collect();
        ln!(
            self,
            "\n#[doc(hidden)]\n#[derive(Debug, Clone)]\npub struct __PluckOut{slt} {{ {flds}}}\n\n#[doc(hidden)] #[allow(non_upper_case_globals, dead_code)]\npub mod __pluck_mask {{"
        );
        self.indent();
        for (i, t) in targets.iter().enumerate() {
            ln!(self, "pub const {}: usize = {i};", t.name);
        }
        self.line("pub const fn w(word: usize, idx: usize) -> u128 { if idx / 128 == word { 1u128 << (idx % 128) } else { 0 } }");
        self.dedent();
        self.line("}\n");

        let (mut bodies, mut legacy) = (VersionBodies::default(), false);
        for vl in &self.schema.lineage.versions {
            let mut sub = self.sub();
            legacy |= sub.emit_multi_seek_body(vl, targets, None);
            bodies.insert(vl.version, sub);
        }
        let groups = bodies.into_groups();
        if legacy {
            self.line("#[derive(Clone, Copy)] enum __LegacySkip { String, Array(usize) }\nfn __skip_legacy_fields(__buf: &[u8], __pos: &mut usize, ops: &[__LegacySkip]) -> PojocResult<()> {\n    for &op in ops {\n        let bytes = match op { __LegacySkip::String => read_array_len(__buf, __pos)?, __LegacySkip::Array(s) => read_array_len(__buf, __pos)?.checked_mul(s).ok_or(Error::InvalidLength)? };\n        let end = __pos.checked_add(bytes).ok_or(Error::UnexpectedEof)?;\n        if end > __buf.len() { return Err(Error::UnexpectedEof); }\n        *__pos = end;\n    }\n    Ok(())\n}\n");
        }
        for (body, vs) in &groups {
            let first = vs[0];
            ln!(
                self,
                "#[doc(hidden)]\n#[allow(dead_code)]\npub fn __pluck_v{first}<{params}>(__buf: &[u8], __start: usize) -> PojocResult<__PluckOut{rlt}> {{"
            );
            self.w.append(body);
            self.line("}");
            for v in &vs[1..] {
                ln!(self, "#[doc(hidden)]\n#[allow(unused_imports)]\npub use self::__pluck_v{first} as __pluck_v{v};");
            }
        }
        self.sc(format_args!("#[doc(hidden)]\npub fn __pluck<{params}>(envelope: Envelope<'_>) -> PojocResult<__PluckOut{rlt}> {{"), |g| {
            g.sc("match envelope.version {", |g| {
                for (_, vs) in groups {
                    ln!(g, "{} => __pluck_v{}::<{args}>(envelope.payload, 0),", version_pattern(&vs), vs[0]);
                }
                g.line("v => Err(Error::UnsupportedVersion(v)),");
            });
        });

        let mask = |many| {
            (0..words)
                .map(|k| {
                    let bit = format!("$m::__pluck_mask::w({k}, $m::__pluck_mask::$f)");
                    if many { format!("{{ 0u128 $(| {bit})+ }}") } else { format!("{{ {bit} }}") }
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let name = self.schema.name_hint.to_snake_case();
        self.sc(
            format_args!("/// Read seekable fields from an envelope or typed pRPC reply.\n#[macro_export]\nmacro_rules! pluck_{name} {{"),
            |g| {
                for (input, open) in [
                    (
                        "reply: $reply:expr",
                        "::core::result::Result::<_, $m::runtime::Error>::Ok($m::__pojoc_payload::Reply::envelope($reply))",
                    ),
                    ("$buf:expr", "$m::open_envelope($buf, &mut 0)"),
                ] {
                    let mut arm = |pattern: &str, body: &str| ln!(g, "($m:ident, {input}, {pattern} $(,)?) => {{{{ {open}.{body} }}}};");
                    arm("$f:ident", &format!("and_then($m::__pluck::<{}>).map(|__r| __r.$f.unwrap())", mask(false)));
                    arm("$($f:ident),+", &format!("and_then($m::__pluck::<{}>).map(|__r| ($(__r.$f.unwrap(),)+))", mask(true)));
                    if has_nested {
                        arm("$f:ident $(.$tail:ident)+", "and_then(|__frame| $m::__pluck_paths::$f$(::$tail)+::read(&__frame))");
                        arm(
                            "$($f:ident $(.$tail:ident)*),+",
                            "and_then(|__frame| ::core::result::Result::Ok(($($m::__pluck_paths::$f$(::$tail)*::read(&__frame)?,)+)))",
                        );
                    }
                }
            },
        );
    }

    fn emit_multi_seek_body(&mut self, vl: &VersionLineage, targets: &[&FieldIR], sname: Option<&str>) -> bool {
        let masked = sname.is_none();
        let idx_of = |n: &str| targets.iter().position(|t| t.name == n).unwrap();
        if masked {
            for t in targets {
                ln!(self, "let mut __out_{} = None;", t.name);
            }
        }
        let present: Vec<_> = targets.iter().filter_map(|&t| lineage_for(vl, &t.name).map(|fl| (t, fl))).collect();
        let fast = self.emit_intern_prologue(vl, &present.iter().map(|&(_, fl)| fl).collect::<Vec<_>>());
        let (blast, rest) = blast_split(vl);
        let blast_ids: HashSet<_> = present.iter().filter(|(_, fl)| wire_rank(fl) == 0).map(|(_, fl)| fl.field_id).collect();
        let tail_ids: HashSet<_> = present.iter().filter(|(_, fl)| wire_rank(fl) != 0).map(|(_, fl)| fl.field_id).collect();

        if !blast_ids.is_empty() {
            self.line("let __blast_start = *__pos;");
        }
        let mut off = 0;
        for fl in blast {
            let sz = wire_fixed_size(&fl.source_ty).unwrap_or(0);
            if blast_ids.contains(&fl.field_id) {
                let &(t, _) = present.iter().find(|(_, f)| f.field_id == fl.field_id).unwrap();
                let body = |g: &mut Self| {
                    g.emit_blast_read_at("__blast_start", off, sz, fl);
                    if masked {
                        g.emit_constraint_guard(t, &t.name);
                        ln!(g, "__out_{0} = Some({0});", t.name);
                    }
                };
                if masked {
                    self.sc(format_args!("if {} {{", bit_test(idx_of(&t.name))), body);
                } else {
                    body(self);
                }
            }
            off += sz;
        }

        let tail_bits: Vec<_> =
            rest.iter().filter(|fl| tail_ids.contains(&fl.field_id)).filter_map(|fl| fl.target_name().map(&idx_of)).collect();
        let total = fixed_total(blast);
        let base = if blast_ids.is_empty() { "__pos" } else { "__blast_start" };
        if masked && !tail_bits.is_empty() {
            ln!(self, "'tail: {{\n    if {} {{ break 'tail; }}", no_bit_test(&tail_bits));
            self.indent();
        }
        if total > 0 && (!masked || !tail_bits.is_empty()) {
            self.line(&checked_advance_stmt(base, total, "UnexpectedEof"));
        }

        let last_needed = rest.iter().rposition(|fl| tail_ids.contains(&fl.field_id)).map_or(0, |i| i + 1);
        let (mut opt_idx, mut skip_until, mut legacy) = (0, 0, false);
        let hist = masked && self.schema.versions.last().is_some_and(|l| vl.version != l.version);
        for (i, fl) in rest.iter().take(last_needed).enumerate() {
            if i < skip_until {
                continue;
            }
            if tail_ids.contains(&fl.field_id) {
                if !masked {
                    self.emit_tail_target_read(vl, fl, fast, &mut opt_idx, true);
                    continue;
                }
                let name = fl.target_name().unwrap();
                let t = targets.iter().find(|t| t.name == name).unwrap();
                ln!(self, "if {} {{", bit_test(idx_of(name)));
                self.indent();
                self.emit_tail_target_read(vl, fl, fast, &mut opt_idx, false);
                self.emit_constraint_guard(t, name);
                ln!(self, "__out_{name} = Some({name});");
                self.dedent();
                if vl.tail_for(fl.field_id).is_none() {
                    self.line("} else {");
                    self.indent();
                    let mut tmp = opt_idx;
                    self.emit_field_type_skip(&fl.source_ty, &mut tmp);
                    self.dedent();
                }
                self.line("}");
                if matches!(fl.source_ty, ResolvedTypeRef::Optional(_)) {
                    opt_idx += 1;
                }
                let rem: Vec<_> =
                    rest[i + 1..].iter().filter(|f| tail_ids.contains(&f.field_id)).filter_map(|f| f.target_name().map(&idx_of)).collect();
                if !rem.is_empty() {
                    ln!(self, "if {} {{ break 'tail; }}", no_bit_test(&rem));
                }
            } else {
                if hist {
                    let ops: Vec<_> = rest[i..last_needed].iter().take_while(|f| !tail_ids.contains(&f.field_id)).map_while(|f| match &f.source_ty {
                        ResolvedTypeRef::Scalar(id) if id.name == "string" => Some("__LegacySkip::String".into()),
                        ResolvedTypeRef::Array(inner) if matches!(inner.as_ref(), ResolvedTypeRef::Scalar(id) if is_bulk_castable_scalar(&id.name)) => Some(format!("__LegacySkip::Array({})", wire_fixed_size(inner)?)),
                        _ => None,
                    }).collect();
                    if ops.len() >= 3 {
                        ln!(self, "__skip_legacy_fields(__buf, __pos, &[{}])?;", ops.join(", "));
                        skip_until = i + ops.len();
                        legacy = true;
                        continue;
                    }
                }
                self.emit_field_type_skip(&fl.source_ty, &mut opt_idx);
            }
        }
        if masked && !tail_bits.is_empty() {
            self.dedent();
            self.line("}");
        }
        for t in targets {
            if lineage_for(vl, &t.name).is_some() {
                continue;
            }
            let expr = self.missing_default(vl, t);
            if masked {
                ln!(self, "if {} {{ __out_{} = Some({expr}); }}", bit_test(idx_of(&t.name)), t.name);
            } else {
                ln!(self, "let {} = {expr};", t.name);
            }
        }
        if let Some(sn) = sname {
            for t in targets {
                self.emit_constraint_guard(t, &t.name);
            }
            ln!(self, "Ok({sn} {{ {} }})", targets.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(", "));
        } else {
            ln!(self, "Ok(__PluckOut {{ {} }})", targets.iter().map(|t| format!("{0}: __out_{0}", t.name)).collect::<Vec<_>>().join(", "));
        }
        legacy
    }

    fn emit_nested_paths(&mut self, targets: &[&FieldIR]) -> bool {
        let latest = latest_by_name(&self.schema.types.types);
        let (mut next, mut anc) = (0, HashSet::new());
        let roots: Vec<_> = targets
            .iter()
            .map(|f| Selector {
                field: f,
                reader: format!("__seek_bounded_{}", f.name),
                children: nested_children(f, &latest, &mut anc, &mut next),
            })
            .collect();
        if next == 0 {
            return false;
        }
        fn walk<'a>(n: &Selector<'a>, path: &mut Vec<&'a FieldIR>, l: &NamedTypes<'_>, g: &mut Gen<'_>) {
            path.push(n.field);
            if path.len() > 1 {
                g.emit_nested_reader(l, path, &n.reader);
            }
            for ch in &n.children {
                walk(ch, path, l, g);
            }
            path.pop();
        }
        fn emit_mod(n: &Selector<'_>, depth: usize, g: &mut Gen<'_>) {
            g.sc(format_args!("pub mod {} {{", n.field.name), |g| {
                ln!(g, "pub use {}{} as read;", "super::".repeat(depth), n.reader);
                for c in &n.children {
                    emit_mod(c, depth + 1, g);
                }
            });
        }
        let mut path = Vec::new();
        for r in &roots {
            walk(r, &mut path, &latest, self);
        }
        self.sc("#[doc(hidden)] #[allow(unused_imports)]\npub mod __pluck_paths {", |g| {
            for r in &roots {
                emit_mod(r, 2, g);
            }
        });
        self.blank();
        true
    }

    fn direct_plan<'a>(&'a self, latest: &NamedTypes<'a>, v: &'a VersionLineage, path: &[&'a FieldIR]) -> Option<ReadPlan<'a>> {
        let idx = v.fields.iter().position(|f| f.field_id == path[0].id)?;
        let (prefix, rest) = v.fields.split_at(idx);
        if rest[0].lazy {
            return None;
        }
        let lid = container(path[0])?;
        let (shape, mut cast) = match &rest[0].mapping {
            FieldMapping::PassThrough { .. } => (self.schema.types.types.get(lid)?, lid.version != latest.get(&lid.name)?.0),
            FieldMapping::Cast { from: ResolvedTypeRef::Scalar(f), to: ResolvedTypeRef::Scalar(t), .. }
                if f.name == t.name && t == lid && t.version == latest.get(&t.name)?.0 =>
            {
                (self.schema.types.types.get(f)?, true)
            }
            _ => return None,
        };
        let (mut fields, mut owner, mut hops) = (shape.fields.as_slice(), lid.name.as_str(), Vec::with_capacity(path.len() - 1));
        for (i, target) in path.iter().enumerate().skip(1) {
            let field = fields.iter().find(|f| f.id == target.id)?;
            if field.lazy != target.lazy || (cast && (field.lazy || (i + 1 == path.len() && !same_seek_type(&field.ty, &target.ty)))) {
                return None;
            }
            hops.push(Hop { owner, fields, field });
            if i + 1 < path.len() {
                let (id, tid) = (container(field)?, container(target)?);
                if id.name != tid.name {
                    return None;
                }
                (fields, owner, cast) = (self.schema.types.types.get(id)?.fields.as_slice(), id.name.as_str(), id != tid);
            }
        }
        let needs_table = hops.last()?.field.ty.any_node(&mut |ty| match ty {
            ResolvedTypeRef::Interned(_) => true,
            ResolvedTypeRef::Scalar(id) => self.ctx.record_uses_intern(id),
            ResolvedTypeRef::Union(id) => self.ctx.union_read_uses_intern(id),
            _ => false,
        });
        (!needs_table || version_uses_intern(self.schema, &v.fields)).then_some(ReadPlan { prefix, hops, needs_table })
    }

    fn emit_nested_reader(&mut self, latest: &NamedTypes<'_>, path: &[&FieldIR], reader: &str) {
        let (leaf, ty) = (path.last().unwrap(), self.raw_seek_type(path.last().unwrap()));
        let ret = if seek_type_alias(leaf).is_some() {
            let (alias, lt) = (
                format!("__PluckPath{}Value", reader.trim_start_matches("__pluck_path_")),
                if ty.contains("'buf") { "<'buf>" } else { "" },
            );
            ln!(self, "#[doc(hidden)]\npub type {alias}{lt} = {ty};");
            format!("{alias}{lt}")
        } else {
            ty
        };
        let ((generics, elt), proj) = (bounded_seek_lt(&ret), path.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join("."));
        self.sc(format_args!("#[doc(hidden)] #[allow(dead_code)]\npub fn {reader}{generics}(envelope: &Envelope<{elt}>) -> PojocResult<{ret}> {{\n    let __buf = envelope.payload;\n    match envelope.version {{"), |g| {
            g.indent();
            let mut bodies = VersionBodies::default();
            for v in &g.schema.lineage.versions {
                let mut sub = g.sub();
                if let Some(plan) = g.direct_plan(latest, v, path) {
                    sub.line("let __start = 0;");
                    let bare = matches!(leaf.ty, ResolvedTypeRef::Interned(_));
                    sub.emit_prologue(v, plan.needs_table, bare);
                    sub.emit_prefix(plan.prefix.iter().map(|f| &f.source_ty));
                    for (i, hop) in plan.hops.iter().enumerate() {
                        sub.emit_optional_header_read(optional_count(hop.fields.iter().map(|f| &f.ty)));
                        let mut bit = sub.emit_prefix(hop.fields.iter().take_while(|f| f.id != hop.field.id).map(|f| &f.ty));
                        if i + 1 == plan.hops.len() {
                            if bare { ln!(sub, "let {} = read_interned_string_at(__buf, __table_start, read_array_len(__buf, __pos)?)?;", hop.field.name); }
                            else { sub.emit_field(hop.owner, &hop.field.name, &hop.field.ty, Some(hop.field), None, &mut bit); }
                            sub.emit_constraint_guard(leaf, &hop.field.name);
                            ln!(sub, "Ok({})", hop.field.name);
                        }
                    }
                } else { ln!(sub, "Ok(decode_payload(envelope.version, __buf)?.{proj})"); }
                bodies.insert(v.version, sub);
            }
            for (body, vs) in bodies.into_groups() { ln!(g, "{} => {{", version_pattern(&vs)); g.w.append(&body); g.line("},"); }
            g.line("version => Err(Error::UnsupportedVersion(version)),");
            g.dedent();
            g.line("}");
        });
        self.blank();
    }

    fn emit_prefix<'a>(&mut self, fields: impl Iterator<Item = &'a ResolvedTypeRef> + Clone) -> usize {
        if let Some(bytes) = fields.clone().try_fold(0usize, |a, ty| a.checked_add(wire_fixed_size(ty)?)) {
            if bytes > 0 {
                self.line(&checked_advance_stmt("__pos", bytes, "UnexpectedEof"));
            }
            return 0;
        }
        let mut bit = 0;
        for ty in fields {
            self.emit_field_type_skip(ty, &mut bit);
        }
        bit
    }
}
