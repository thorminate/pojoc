use super::decode::{get_field_default_expr, lazy_field_helper_name};
use super::{Gen, bitset_literal_bytes, fmt_hex_bytes, ln, lt_tag, sorted_latest};
use crate::core::types::{TypeId, type_info, width_prim_names};
use crate::schema::ir::ir_types::*;
use heck::{ToShoutySnakeCase, ToSnakeCase};

fn serde_sfx(emit: bool) -> &'static str {
    if emit { ", serde::Serialize, serde::Deserialize" } else { "" }
}

impl Gen<'_> {
    fn emit_doc(&mut self, doc: &[String]) {
        for l in doc {
            if l.is_empty() {
                self.line("///");
            } else {
                ln!(self, "/// {l}");
            }
        }
    }

    pub(super) fn emit_structs(&mut self) {
        for (n, _, r) in sorted_latest(&self.schema.types.types) {
            self.emit_named_struct(&n, &r.fields, &r.const_fields, &r.doc);
            self.blank();
        }
        let l = self.schema.versions.last().expect("no versions");
        self.emit_named_struct(&self.schema.name_hint, &l.fields, &l.const_fields, &self.schema.doc);
        self.blank();
    }

    pub(super) fn emit_enums(&mut self) {
        for (name, _, r) in sorted_latest(&self.schema.enums.enums) {
            let def = if r.variants.is_empty() { "" } else { ", Default" };
            self.emit_doc(&r.doc);
            ln!(self, "#[derive(Debug, Clone, Copy, PartialEq, Eq{def}{})]\n#[repr(u32)]", serde_sfx(self.ctx.emit_serde));
            self.sc(format_args!("pub enum {name} {{"), |g| {
                for (i, v) in r.variants.iter().enumerate() {
                    g.emit_doc(&v.doc);
                    if i == 0 {
                        g.line("#[default]");
                    }
                    ln!(g, "{} = {},", v.name, v.wire_value);
                }
            });
            let arms: String = r.variants.iter().map(|v| format!("{} => Ok({name}::{}), ", v.wire_value, v.name)).collect();
            ln!(
                self,
                "\nimpl TryFrom<u32> for {name} {{\n    type Error = u32;\n    fn try_from(v: u32) -> std::result::Result<Self, u32> {{ match v {{ {arms}other => Err(other) }} }}\n}}\n"
            );
        }
    }

    pub(super) fn emit_unions(&mut self) {
        for (name, ver, r) in sorted_latest(&self.schema.unions.unions) {
            let (needs_lt, (unk_int, _, _)) = (self.ctx.borrows_input(&name), width_prim_names(r.discriminant_width()));
            let lt = lt_tag(needs_lt);
            self.emit_doc(&r.doc);
            ln!(self, "#[derive(Debug, Clone{})]", serde_sfx(self.ctx.emit_serde && !needs_lt));
            self.sc(format_args!("pub enum {name}{lt} {{"), |g| {
                for v in &r.variants {
                    g.emit_doc(&v.doc);
                    ln!(g, "{}({}),", v.name, g.ctx.type_info(&v.payload).rust_type);
                }
                ln!(g, "Unknown {{ discriminant: {unk_int}, data: Vec<u8> }},");
            });
            let def_arm = r.variants.first().map_or_else(
                || format!("{name}::Unknown {{ discriminant: 0, data: Vec::new() }}"),
                |v| format!("{name}::{}(Default::default())", v.name),
            );
            let disc_arms: String = r.variants.iter().map(|v| format!("{name}::{}(_) => {}, ", v.name, v.discriminant)).collect();
            ln!(
                self,
                "\nimpl{lt} Default for {name}{lt} {{ fn default() -> Self {{ {def_arm} }} }}\nimpl{lt} {name}{lt} {{\n    #[allow(dead_code)]\n    pub const fn discriminant(&self) -> u64 {{ match self {{ {disc_arms}{name}::Unknown {{ discriminant, .. }} => *discriminant as u64 }} }}\n}}"
            );
            if needs_lt && self.ctx.emit_serde {
                self.emit_lazy_union_serde(&name, ver, r);
            }
            self.blank();
        }
    }

    fn emit_serde_visitor(&mut self, name: &str, exp: &str, sig: &str, call: &str, body: impl FnOnce(&mut Self)) {
        self.line("struct __Visitor<'buf>(std::marker::PhantomData<&'buf ()>);");
        self.sc("impl<'de: 'buf, 'buf> serde::de::Visitor<'de> for __Visitor<'buf> {", |g| {
            ln!(g, "type Value = {name}<'buf>;\nfn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {{ write!(f, \"{exp}\") }}");
            g.sc(sig, body);
        });
        self.line(call);
    }

    fn emit_lazy_union_serde(&mut self, name: &str, ver: i128, r: &ResolvedUnion) {
        let lower = name.to_snake_case();
        let interning = self.ctx.union_read_uses_intern(&TypeId { name: name.into(), version: ver });
        let ser_arms: String = r
            .variants
            .iter()
            .enumerate()
            .map(|(i, v)| format!("Self::{0}(v) => s.serialize_newtype_variant(\"{name}\", {i}, \"{0}\", v), ", v.name))
            .collect();
        let bin_ser = if interning {
            format!(
                "let (mut __i, mut __sc, mut __buf) = (InternBuilder::new(), Vec::new(), Vec::new());\n        write_{lower}_v{ver}(&mut __sc, self, &mut __i).map_err(serde::ser::Error::custom)?;\n        write_intern_table(&mut __buf, &__i.finish_table());\n        __buf.extend_from_slice(&__sc);"
            )
        } else {
            format!("let mut __buf = Vec::new();\n        write_{lower}_v{ver}(&mut __buf, self).map_err(serde::ser::Error::custom)?;")
        };
        ln!(
            self,
            "\nimpl<'buf> serde::Serialize for {name}<'buf> {{\n    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {{\n        if s.is_human_readable() {{\n            return match self {{\n                {ser_arms}\n                Self::Unknown {{ discriminant, data }} => {{ use serde::ser::SerializeStructVariant; let mut v = s.serialize_struct_variant(\"{name}\", {}, \"Unknown\", 2)?; v.serialize_field(\"discriminant\", discriminant)?; v.serialize_field(\"data\", data)?; v.end() }}\n            }};\n        }}\n        {bin_ser}\n        s.serialize_bytes(&__buf)\n    }}\n}}",
            r.variants.len()
        );

        let (disc_ty, _, _) = width_prim_names(r.discriminant_width());
        let hr_vars: String = r
            .variants
            .iter()
            .map(|v| {
                let ty = self.ctx.type_info(&v.payload).rust_type;
                format!("{}({}{ty}), ", v.name, if ty.contains("'buf") { "#[serde(borrow)] " } else { "" })
            })
            .collect();
        let hr_arms: String = r.variants.iter().map(|v| format!("HR::{0}(v) => Self::{0}(v), ", v.name)).collect();
        let bin_de = if interning {
            format!(
                "let mut __pos = 0;\nlet __t = read_intern_table(v, &mut __pos).map_err(serde::de::Error::custom)?;\nread_{lower}_v{ver}(v, &mut __pos, &__t).map_err(serde::de::Error::custom)"
            )
        } else {
            format!("read_{lower}_v{ver}(v, &mut 0).map_err(serde::de::Error::custom)")
        };
        self.sc(format_args!("\nimpl<'de: 'buf, 'buf> serde::Deserialize<'de> for {name}<'buf> {{\n    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {{"), |g| {
            g.indent();
            ln!(g, "if d.is_human_readable() {{\n    #[derive(serde::Deserialize)] #[serde(rename = \"{name}\")] enum HR<'buf> {{ {hr_vars}Unknown {{ discriminant: {disc_ty}, data: Vec<u8> }} }}\n    return Ok(match serde::Deserialize::deserialize(d)? {{ {hr_arms}HR::Unknown {{ discriminant, data }} => Self::Unknown {{ discriminant, data }} }});\n}}");
            g.emit_serde_visitor(name, &format!("bytes for {name}"), "fn visit_borrowed_bytes<E: serde::de::Error>(self, v: &'de [u8]) -> Result<Self::Value, E> {", "d.deserialize_bytes(__Visitor(std::marker::PhantomData))", |g| ln!(g, "{bin_de}"));
            g.dedent();
            g.line("}");
        });
    }

    pub(super) fn emit_bitsets(&mut self) {
        for (name, _, bs) in sorted_latest(&self.schema.bitsets.bitsets) {
            let len = bs.byte_width();
            self.emit_doc(&bs.doc);
            ln!(
                self,
                "#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash{})]\npub struct {name}(pub [u8; {len}]);\n",
                serde_sfx(self.ctx.emit_serde)
            );
            let active: Vec<_> = bs.variants.iter().enumerate().filter(|(_, v)| !v.name.starts_with("__deprecated_")).collect();
            self.sc(format_args!("impl {name} {{"), |g| {
                for &(idx, v) in &active {
                    let mut bytes = vec![0u8; len];
                    bytes[idx / 8] |= 1 << (idx % 8);
                    g.emit_doc(&v.doc);
                    ln!(g, "pub const {}: Self = Self([{}]);", v.name.to_shouty_snake_case(), fmt_hex_bytes(&bytes));
                }
                let empty = (0..len).map(|i| format!("self.0[{i}] == 0")).collect::<Vec<_>>().join(" && ");
                ln!(g, "#[inline] pub const fn is_empty(&self) -> bool {{ {empty} }}");
                for &(idx, v) in &active {
                    let (lo, b, bit) = (v.name.to_snake_case(), idx / 8, idx % 8);
                    ln!(g, "#[inline] pub const fn {lo}(&self) -> bool {{ (self.0[{b}] & (1 << {bit})) != 0 }}\n#[inline] pub fn set_{lo}(&mut self, val: bool) {{ if val {{ self.0[{b}] |= 1 << {bit}; }} else {{ self.0[{b}] &= !(1 << {bit}); }} }}\n#[inline] pub const fn with_{lo}(mut self, val: bool) -> Self {{ if val {{ self.0[{b}] |= 1 << {bit}; }} else {{ self.0[{b}] &= !(1 << {bit}); }} self }}");
                }
            });
            let def_bytes = self
                .schema
                .versions
                .iter()
                .flat_map(|v| &v.fields)
                .find_map(|f| match &f.default {
                    Some(DefaultValue::BitsetLiteral { ty_name, kvs }) if ty_name == &name => bitset_literal_bytes(&name, kvs, self.schema),
                    _ => None,
                })
                .unwrap_or_else(|| vec![0u8; len]);
            ln!(self, "\nimpl Default for {name} {{ #[inline] fn default() -> Self {{ {name}([{}]) }} }}", fmt_hex_bytes(&def_bytes));
            for (tr, m, op) in [("BitOr", "bitor", "|="), ("BitAnd", "bitand", "&=")] {
                let body: String = (0..len).map(|i| format!("self.0[{i}] {op} rhs.0[{i}]; ")).collect();
                ln!(
                    self,
                    "impl ::std::ops::{tr} for {name} {{ type Output = Self; #[inline] fn {m}(mut self, rhs: Self) -> Self {{ {body}self }} }}\nimpl ::std::ops::{tr}Assign for {name} {{ #[inline] fn {m}_assign(&mut self, rhs: Self) {{ {body}}} }}"
                );
            }
            let not_body: String = (0..len).map(|i| format!("self.0[{i}] = !self.0[{i}]; ")).collect();
            ln!(
                self,
                "impl ::std::ops::Not for {name} {{ type Output = Self; #[inline] fn not(mut self) -> Self {{ {not_body}self }} }}\n"
            );
        }
    }

    fn emit_named_struct(&mut self, name: &str, fields: &[FieldIR], consts: &[ResolvedConst], doc: &[String]) {
        let needs_lt = self.ctx.borrows_input(name);
        let lt = lt_tag(needs_lt);
        self.emit_doc(doc);
        ln!(
            self,
            "#[allow(clippy::type_complexity, reason = \"field types follow the schema\")]\n#[derive(Debug, Clone{})]",
            serde_sfx(self.ctx.emit_serde && !needs_lt)
        );
        self.sc(format_args!("pub struct {name}{lt} {{"), |g| {
            for f in fields {
                let mut ty = g.ctx.type_info(&f.ty).rust_type;
                if f.lazy {
                    ty = format!("LazyView<'buf, {ty}>");
                }
                g.emit_doc(&f.doc);
                ln!(g, "pub {}: {ty},", f.name);
            }
        });
        self.sc(format_args!("\nimpl{lt} Default for {name}{lt} {{\n    #[inline] fn default() -> Self {{ Self {{"), |g| {
            g.indent();
            for f in fields {
                let def = if f.lazy {
                    format!("LazyView::Owned({})", type_info(&f.ty).default_expr)
                } else {
                    get_field_default_expr(f.default.as_ref(), &f.ty, g.schema)
                };
                ln!(g, "{}: {def},", f.name);
            }
            g.dedent();
            g.line("} }");
        });
        if !consts.is_empty() {
            self.sc(format_args!("\nimpl{lt} {name}{lt} {{"), |g| {
                for c in consts {
                    let val = match &c.value {
                        DefaultValue::Bool(b) => b.to_string(),
                        DefaultValue::Int(i) => i.to_string(),
                        DefaultValue::Float(f) if f.fract() == 0.0 => format!("{f:.1}"),
                        DefaultValue::Float(f) => f.to_string(),
                        DefaultValue::Str(s) => format!("\"{s}\""),
                        _ => unreachable!(),
                    };
                    g.emit_doc(&c.doc);
                    if matches!(c.value, DefaultValue::Float(_)) {
                        g.line("#[allow(clippy::approx_constant, reason = \"preserve the schema literal\")]");
                    }
                    ln!(g, "pub const {}: {} = {val};", c.name.to_shouty_snake_case(), c.rust_type);
                }
            });
        }
        if needs_lt && self.ctx.emit_serde {
            self.emit_lazy_struct_serde(name, fields);
        }
    }

    fn emit_lazy_struct_serde(&mut self, name: &str, fields: &[FieldIR]) {
        self.sc(format_args!("\nimpl<'buf> serde::Serialize for {name}<'buf> {{\n    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {{"), |g| {
            g.indent();
            g.line("use serde::ser::SerializeStruct;");
            if fields.iter().any(|f| f.lazy) { g.line("let __hr = serializer.is_human_readable();"); }
            ln!(g, "let mut __s = serializer.serialize_struct(\"{name}\", {})?;", fields.len());
            for f in fields {
                let n = &f.name;
                if f.lazy {
                    ln!(g, "if __hr {{ __s.serialize_field(\"{n}\", &self.{n})?; }} else {{ match &self.{n} {{");
                    g.indent();
                    ln!(g, "LazyView::Raw {{ buf, .. }} => __s.serialize_field(\"{n}\", SerdeBytes::new(buf))?,");
                    g.sc("LazyView::Owned(__val) => {\n    let __write = |__buf: &mut Vec<u8>| -> PojocResult<()> {", |g| {
                        g.indent();
                        g.emit_write_expr(&f.ty, "__val", true, true);
                        g.line("Ok(())");
                        g.dedent();
                        ln!(g, "}};\nlet mut __buf = Vec::new();\n__write(&mut __buf).map_err(serde::ser::Error::custom)?;\n__s.serialize_field(\"{n}\", SerdeBytes::new(&__buf))?;");
                    });
                    g.dedent();
                    g.line("} }");
                } else { ln!(g, "__s.serialize_field(\"{n}\", &self.{n})?;"); }
            }
            g.line("__s.end()");
            g.dedent();
            g.line("}");
        });

        let flist = fields.iter().map(|f| format!("\"{}\"", f.name)).collect::<Vec<_>>().join(", ");
        let hr_fields: String = fields
            .iter()
            .map(|f| {
                let mut ty = self.ctx.type_info(&f.ty).rust_type;
                if f.lazy {
                    ty = format!("LazyView<'buf, {ty}>");
                }
                format!("{}{}: {ty}, ", if ty.contains("'buf") { "#[serde(borrow)] " } else { "" }, f.name)
            })
            .collect();
        let hr_init: String = fields.iter().map(|f| format!("{0}: value.{0}, ", f.name)).collect();
        self.sc(format_args!("\nimpl<'de: 'buf, 'buf> serde::Deserialize<'de> for {name}<'buf> {{\n    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {{"), |g| {
            g.indent();
            ln!(g, "if d.is_human_readable() {{\n    #[derive(serde::Deserialize)] #[allow(clippy::type_complexity)] #[serde(rename = \"{name}\")] struct HR<'buf> {{ {hr_fields}}}\n    let value: HR<'_> = serde::Deserialize::deserialize(d)?;\n    return Ok(Self {{ {hr_init}}});\n}}");
            g.emit_serde_visitor(name, &format!("struct {name}"), "fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {", &format!("d.deserialize_struct(\"{name}\", &[{flist}], __Visitor(std::marker::PhantomData))"), |g| {
                for (i, f) in fields.iter().enumerate() {
                    let n = &f.name;
                    if f.lazy { ln!(g, "let __{n}: &'de [u8] = &seq.next_element::<&'de SerdeBytes>()?.ok_or_else(|| serde::de::Error::invalid_length({i}, &\"{name}\"))?[..];"); }
                    else { ln!(g, "let {n} = seq.next_element()?.ok_or_else(|| serde::de::Error::invalid_length({i}, &\"{name}\"))?;"); }
                }
                let init: String = fields.iter().map(|f| if f.lazy { format!("{0}: LazyView::new(__{0}, {1}), ", f.name, lazy_field_helper_name(name, &f.name)) } else { format!("{}, ", f.name) }).collect();
                ln!(g, "Ok({name} {{ {init}}})");
            });
            g.dedent();
            g.line("}");
        });
    }
}
