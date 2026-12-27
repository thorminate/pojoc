use super::ir_types::*;
use super::layout::{FixedWidths, is_string, select_tail};
use super::lineage::{SchemaLineage, sort_wire_fields};
use super::{id_gen::IdGen, resolver::Resolver};
use crate::core::types::*;
use crate::schema::ast::*;
use crate::schema::error::{AnalysisError, IntRangeBounds, SchemaWarning};
use crate::schema::span::Span;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

macro_rules! diagnostic {
    ($loc:expr, $kind:ident $(, $key:ident: $val:expr)* $(,)?) => {{
        let Loc { ver, span, line } = $loc;
        AnalysisError::$kind { version: ver, span, line, $($key: $val),* }
    }};
}

fn tid(name: impl Into<String>, version: i128) -> TypeId {
    TypeId { name: name.into(), version }
}

fn merge_doc(doc: &[String], parent: Vec<String>) -> Vec<String> {
    if doc.is_empty() { parent } else { doc.to_vec() }
}

#[derive(Clone, Copy)]
struct Loc {
    ver: i128,
    span: Span,
    line: u32,
}

impl Loc {
    fn new(ver: i128, span: Span, line: u32) -> Self {
        Self { ver, span, line }
    }
    fn not_found(self, op: &'static str, field: &str, ty: &str) -> AnalysisError {
        diagnostic!(self, FieldNotFound, op: op, field: field.into(), type_name: ty.into())
    }
    fn mismatch<T>(self, exp: &str, got: &DefaultValue) -> Result<T, AnalysisError> {
        Err(diagnostic!(self, TypeMismatch, expected: exp.into(), got: format!("{got:?}")))
    }
    fn unknown(self, name: &str) -> AnalysisError {
        diagnostic!(self, UnknownType, name: name.into())
    }
    fn arity(self, name: &str, expected: usize, found: usize) -> AnalysisError {
        diagnostic!(self, GenericArityMismatch, name: name.into(), expected: expected, found: found)
    }
    fn unknown_parent(self, child: &str, base: &ExtendsAst) -> AnalysisError {
        diagnostic!(self, UnknownParentType, child: child.into(), parent: format!("{}@{}", base.name, base.version))
    }
}

trait Named {
    fn name(&self) -> &str;
    fn set_name(&mut self, to: String);
}
macro_rules! impl_named {
    ($($t:ty),*) => {$(impl Named for $t {
        fn name(&self) -> &str { &self.name }
        fn set_name(&mut self, to: String) { self.name = to; }
    })*};
}
impl_named!(FieldIR, ResolvedConst, TemplateField, ConstFieldAst);

fn lookup_parent<'m, T>(map: &'m HashMap<TypeId, T>, child: &str, base: &ExtendsAst, ver: i128) -> Result<&'m T, AnalysisError> {
    let e = || Loc::new(ver, base.span, base.line).unknown_parent(child, base);
    if base.version >= ver {
        return Err(e());
    }
    map.get(&tid(&base.name, base.version)).ok_or_else(e)
}

#[derive(Debug, Clone)]
enum TemplateDefault {
    Literal(Option<DefaultValue>),
    AddedViaDiff(Option<DefaultValue>),
}

#[derive(Debug, Clone)]
struct TemplateField {
    id: FieldId,
    wire_name: String,
    name: String,
    ty: TypeAst,
    default: TemplateDefault,
    lazy: bool,
    seekable: bool,
    doc: Vec<String>,
    span: Span,
    line: u32,
}
impl TemplateField {
    fn from_ast(id: FieldId, f: &FieldAst, from_diff: bool) -> Self {
        let default =
            if from_diff { TemplateDefault::AddedViaDiff(f.default.clone()) } else { TemplateDefault::Literal(f.default.clone()) };
        Self {
            id,
            wire_name: f.name.clone(),
            name: f.name.clone(),
            ty: f.ty.clone(),
            default,
            lazy: f.lazy,
            seekable: f.seekable,
            doc: f.doc.clone(),
            span: f.span,
            line: f.line,
        }
    }
}

#[derive(Debug, Clone)]
struct TemplateShape {
    params: Vec<String>,
    fields: Vec<TemplateField>,
    consts: Vec<ConstFieldAst>,
    ancestor: Option<TypeId>,
    doc: Vec<String>,
}

#[derive(Debug)]
struct PendingGeneric {
    type_id: TypeId,
    shape: TemplateShape,
    subst: HashMap<String, ResolvedTypeRef>,
    found_version: i128,
}

#[derive(Debug)]
pub struct SchemaAnalyzer<'a> {
    resolver: Resolver<'a>,
    type_registry: TypeRegistry,
    enum_registry: EnumRegistry,
    union_registry: UnionRegistry,
    bitset_registry: BitsetRegistry,
    version_states: Vec<ResolvedVersion>,
    current: Option<ResolvedVersion>,
    imports: HashMap<String, Arc<ResolvedSchema>>,
    ids: IdGen,
    generic_identities: HashMap<TypeId, String>,
    pending_generics: Vec<PendingGeneric>,
    warnings: Vec<SchemaWarning>,
    seekable_since: HashMap<String, i128>,
    shape_cache: HashMap<(String, i128), TemplateShape>,
}

impl<'a> SchemaAnalyzer<'a> {
    pub fn new(ast: &'a SchemaAst, imports: HashMap<String, Arc<ResolvedSchema>>) -> Self {
        Self {
            resolver: Resolver { ast },
            imports,
            ids: IdGen::new(),
            type_registry: Default::default(),
            enum_registry: Default::default(),
            union_registry: Default::default(),
            bitset_registry: Default::default(),
            version_states: Vec::new(),
            current: None,
            generic_identities: HashMap::new(),
            pending_generics: Vec::new(),
            warnings: Vec::new(),
            seekable_since: HashMap::new(),
            shape_cache: HashMap::new(),
        }
    }

    fn reaches_interned(&self, ty: &ResolvedTypeRef) -> bool {
        type_reaches_intern_table(&self.type_registry, &self.union_registry, ty, &mut HashSet::new())
    }

    fn check_lazy_intern(&self, lazy: bool, name: &str, ty: &ResolvedTypeRef, loc: Loc) -> Result<(), AnalysisError> {
        if lazy && self.reaches_interned(ty) {
            return Err(
                diagnostic!(loc, InvalidIntern, reason: format!("field '{name}' cannot be both `lazy` and (transitively) interned")),
            );
        }
        Ok(())
    }

    fn warn_seek_intern(&mut self, seekable: bool, name: &str, ty: &ResolvedTypeRef, loc: Loc) {
        if seekable && !matches!(ty, ResolvedTypeRef::Interned(_)) && self.reaches_interned(ty) {
            self.warnings.push(SchemaWarning::SeekMaterializesInternTable {
                field: name.into(),
                version: loc.ver,
                span: loc.span,
                line: loc.line,
            });
        }
    }

    pub fn run(&mut self) -> Result<(), AnalysisError> {
        for v in &self.resolver.ast.versions {
            for b in &v.blocks {
                if let Some((name, _, span, line)) = b.decl_header() {
                    if name == self.resolver.ast.name {
                        return Err(diagnostic!(Loc::new(v.version, span, line), TypeNameShadowsSchema, name: name.to_string()));
                    }
                    if matches!(b, VersionBlockAst::TypeDef(_)) && name == "box" {
                        return Err(AnalysisError::InvalidBoxUsage { span, line });
                    }
                }
            }
        }
        self.collect_non_struct_defs()?;
        self.collect_types()?;
        self.collect_unions()?;
        for v in &self.resolver.ast.versions {
            self.process_version(v)?;
        }
        while let Some(it) = self.pending_generics.pop() {
            let (fields, const_fields) = self.instantiate_shape(&it.shape, &it.subst, it.found_version)?;
            let ancestor = it.shape.ancestor.map(|a| tid(&it.type_id.name, a.version));
            self.type_registry.types.insert(it.type_id, ResolvedType { fields, const_fields, bounded: None, ancestor, doc: it.shape.doc });
        }
        self.check_no_unboxed_recursion()
    }

    fn check_no_unboxed_recursion(&self) -> Result<(), AnalysisError> {
        fn collect_refs(ty: &ResolvedTypeRef, out: &mut Vec<TypeId>) {
            if matches!(ty, ResolvedTypeRef::Boxed(_)) {
                return;
            }
            if let ResolvedTypeRef::Scalar(id) = ty {
                out.push(id.clone());
            }
            for c in ty.children() {
                collect_refs(c, out);
            }
        }
        fn visit(id: &TypeId, reg: &TypeRegistry, st: &mut HashMap<TypeId, bool>, stk: &mut Vec<TypeId>) -> Option<Vec<TypeId>> {
            match st.get(id) {
                Some(true) => return None,
                Some(false) => {
                    let mut c = stk[stk.iter().position(|x| x == id).unwrap_or(0)..].to_vec();
                    c.push(id.clone());
                    return Some(c);
                }
                None => {}
            }
            st.insert(id.clone(), false);
            stk.push(id.clone());
            if let Some(r) = reg.types.get(id) {
                let mut refs = Vec::new();
                for f in &r.fields {
                    collect_refs(&f.ty, &mut refs);
                }
                for rf in refs {
                    if let Some(c) = visit(&rf, reg, st, stk) {
                        return Some(c);
                    }
                }
            }
            stk.pop();
            st.insert(id.clone(), true);
            None
        }
        let mut ids: Vec<_> = self.type_registry.types.keys().collect();
        ids.sort_by(|a, b| (a.name.as_str(), a.version).cmp(&(b.name.as_str(), b.version)));
        let (mut st, mut stk) = (HashMap::new(), Vec::new());
        for id in ids {
            if let Some(c) = visit(id, &self.type_registry, &mut st, &mut stk) {
                let cycle = c.iter().map(|t| t.name.as_str()).collect::<Vec<_>>().join(" -> ");
                return Err(AnalysisError::UnboxedRecursiveType {
                    type_name: c[0].name.clone(),
                    cycle,
                    version: c[0].version,
                    span: self.resolver.ast.span,
                    line: self.resolver.ast.line,
                });
            }
        }
        Ok(())
    }

    fn collect_non_struct_defs(&mut self) -> Result<(), AnalysisError> {
        for v in &self.resolver.ast.versions {
            let ver = v.version;
            for block in &v.blocks {
                match block {
                    VersionBlockAst::EnumDef(ed) => {
                        let resolved = match ed {
                            EnumDefAst::Definition { variants, doc, .. } => {
                                let mut out = vec![EnumVariant { name: "Unknown".into(), wire_value: 0, doc: Vec::new() }];
                                for (i, vn) in variants.iter().enumerate() {
                                    if vn.name == "Unknown" {
                                        return Err(
                                            diagnostic!(Loc::new(ver, vn.span, vn.line), ReservedVariantName, name: vn.name.clone(), type_name: ed.name().into()),
                                        );
                                    }
                                    out.push(EnumVariant { name: vn.name.clone(), wire_value: (i + 1) as u32, doc: vn.doc.clone() });
                                }
                                ResolvedEnum { variants: out, doc: doc.clone() }
                            }
                            EnumDefAst::Extension { name, base, ops, doc, .. } => {
                                let p = lookup_parent(&self.enum_registry.enums, name, base, ver)?;
                                let (mut vars, pdoc) = (p.variants.clone(), p.doc.clone());
                                for op in ops {
                                    match op {
                                        EnumVariantOpAst::Rename { from, to, span, line } => {
                                            vars.iter_mut()
                                                .find(|x| x.name == *from)
                                                .ok_or_else(|| Loc::new(ver, *span, *line).not_found("rename", from, name))?
                                                .name = to.clone();
                                        }
                                        EnumVariantOpAst::Add { name: vn, doc: vd, .. } => {
                                            let w = vars.iter().map(|x| x.wire_value).max().map_or(0, |m| m + 1);
                                            vars.push(EnumVariant { name: vn.clone(), wire_value: w, doc: vd.clone() });
                                        }
                                    }
                                }
                                ResolvedEnum { variants: vars, doc: merge_doc(doc, pdoc) }
                            }
                        };
                        self.enum_registry.enums.insert(tid(ed.name(), ver), resolved);
                    }
                    VersionBlockAst::BitsetDef(bd) => {
                        let resolved = match bd {
                            BitsetDefAst::Definition { variants, doc, .. } => ResolvedBitset {
                                variants: variants.iter().map(|x| BitsetVariant { name: x.name.clone(), doc: x.doc.clone() }).collect(),
                                doc: doc.clone(),
                            },
                            BitsetDefAst::Extension { name, base, ops, doc, .. } => {
                                let p = lookup_parent(&self.bitset_registry.bitsets, name, base, ver)?;
                                let (mut vars, pdoc) = (p.variants.clone(), p.doc.clone());
                                for op in ops {
                                    match op {
                                        BitsetOpAst::Add { name: vn, doc: vd, .. } => {
                                            vars.push(BitsetVariant { name: vn.clone(), doc: vd.clone() })
                                        }
                                        BitsetOpAst::Remove { name: vn, span, line } => {
                                            vars.iter_mut()
                                                .find(|x| x.name == *vn)
                                                .ok_or_else(|| Loc::new(ver, *span, *line).not_found("remove", vn, name))?
                                                .name = format!("__deprecated_{vn}");
                                        }
                                    }
                                }
                                ResolvedBitset { variants: vars, doc: merge_doc(doc, pdoc) }
                            }
                        };
                        self.bitset_registry.bitsets.insert(tid(bd.name(), ver), resolved);
                    }
                    VersionBlockAst::UnionDef(ud) => {
                        self.union_registry.unions.entry(tid(ud.name(), ver)).or_default();
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn collect_types(&mut self) -> Result<(), AnalysisError> {
        let empty = HashMap::new();
        for v in &self.resolver.ast.versions {
            for b in &v.blocks {
                if let VersionBlockAst::TypeDef(td) = b
                    && td.params.is_empty()
                {
                    let (shape, fv) = self.template_shape(&td.name, Loc::new(v.version, td.span, td.line))?;
                    let (fields, const_fields) = self.instantiate_shape(&shape, &empty, fv)?;
                    self.type_registry.types.insert(
                        tid(&td.name, v.version),
                        ResolvedType { fields, const_fields, bounded: None, ancestor: shape.ancestor, doc: shape.doc },
                    );
                }
            }
        }
        Ok(())
    }

    fn collect_unions(&mut self) -> Result<(), AnalysisError> {
        let empty = HashMap::new();
        for v in &self.resolver.ast.versions {
            let ver = v.version;
            for b in &v.blocks {
                let VersionBlockAst::UnionDef(ud) = b else {
                    continue;
                };
                let resolved = match ud {
                    UnionDefAst::Definition { variants, doc, .. } => ResolvedUnion {
                        variants: variants
                            .iter()
                            .enumerate()
                            .map(|(i, uv)| {
                                Ok(UnionVariant {
                                    name: uv.name.clone(),
                                    payload: self.resolve(&uv.payload_ty, Loc::new(ver, uv.span, uv.line), &empty)?,
                                    discriminant: i as u64,
                                    doc: uv.doc.clone(),
                                })
                            })
                            .collect::<Result<_, _>>()?,
                        doc: doc.clone(),
                    },
                    UnionDefAst::Extension { name, base, ops, doc, .. } => {
                        let p = lookup_parent(&self.union_registry.unions, name, base, ver)?;
                        let (mut vars, pdoc) = (p.variants.clone(), p.doc.clone());
                        for op in ops {
                            match op {
                                UnionVariantOpAst::Add { name: vn, payload_ty, doc: vd, span, line } => {
                                    let loc = Loc::new(ver, *span, *line);
                                    if vars.iter().any(|x| x.name == *vn) {
                                        return Err(diagnostic!(loc, FieldAlreadyExists, field: vn.clone()));
                                    }
                                    let payload = self.resolve(payload_ty, loc, &empty)?;
                                    let d = vars.iter().map(|x| x.discriminant).max().map_or(0, |m| m + 1);
                                    vars.push(UnionVariant { name: vn.clone(), payload, discriminant: d, doc: vd.clone() });
                                }
                                UnionVariantOpAst::Rename { from, to, span, line } => {
                                    vars.iter_mut()
                                        .find(|x| x.name == *from)
                                        .ok_or_else(|| Loc::new(ver, *span, *line).not_found("rename", from, name))?
                                        .name = to.clone();
                                }
                            }
                        }
                        ResolvedUnion { variants: vars, doc: merge_doc(doc, pdoc) }
                    }
                };
                self.union_registry.unions.insert(tid(ud.name(), ver), resolved);
            }
        }
        Ok(())
    }

    fn template_shape(&mut self, name: &str, loc: Loc) -> Result<(TemplateShape, i128), AnalysisError> {
        let (td, fv) = self.resolver.resolve_type_def(name, loc.ver).ok_or_else(|| loc.unknown(name))?;
        Ok((self.build_shape(td, fv)?, fv))
    }

    fn build_shape(&mut self, td: &TypeDefAst, ver: i128) -> Result<TemplateShape, AnalysisError> {
        let key = (td.name.clone(), ver);
        if let Some(s) = self.shape_cache.get(&key) {
            return Ok(s.clone());
        }
        let shape = match &td.body {
            TypeBody::Fields(f) => TemplateShape {
                params: td.params.clone(),
                fields: f.fields.iter().map(|fa| TemplateField::from_ast(self.ids.next_id(), fa, false)).collect(),
                consts: f.const_fields.clone(),
                ancestor: None,
                doc: td.doc.clone(),
            },
            TypeBody::Diff(ops) => {
                let ext = td.extends.as_ref().expect("diff requires extends").clone();
                let eloc = Loc::new(ver, ext.span, ext.line);
                let atd = (ext.version < ver)
                    .then(|| self.resolver.resolve_type_def_exact(&ext.name, ext.version))
                    .flatten()
                    .ok_or_else(|| eloc.unknown_parent(&td.name, &ext))?;
                let anc = self.build_shape(atd, ext.version)?;
                if ext.args.len() != anc.params.len() {
                    return Err(eloc.arity(&ext.name, anc.params.len(), ext.args.len()));
                }
                let ren: HashMap<&str, &GenericArgAst> = anc.params.iter().map(String::as_str).zip(&ext.args).collect();
                let mut fields: Vec<_> =
                    anc.fields.iter().map(|f| TemplateField { ty: substitute_ast(&f.ty, &ren), ..f.clone() }).collect();
                let mut consts: Vec<_> =
                    anc.consts.iter().map(|c| ConstFieldAst { ty: substitute_ast(&c.ty, &ren), ..c.clone() }).collect();
                self.apply_diff_ops(
                    &td.name,
                    ops,
                    ver,
                    &mut fields,
                    &mut consts,
                    true,
                    |s, f, _| Ok(TemplateField::from_ast(s.ids.next_id(), f, true)),
                    |f, _| Ok(f.clone()),
                    |_, f, _, to, ty, lazy, seek, loc| {
                        f.name = to.into();
                        if let Some(t) = ty {
                            (f.ty, f.span, f.line, f.default) = (t.clone(), loc.span, loc.line, TemplateDefault::Literal(None));
                        }
                        (f.lazy, f.seekable) = (lazy, seek);
                        Ok(())
                    },
                    |c, to, ty, val, loc| {
                        (c.name, c.ty, c.value, c.span, c.line) = (to.into(), ty.clone(), val.clone(), loc.span, loc.line);
                        Ok(())
                    },
                )?;
                for (n, ty, sp, ln) in
                    fields.iter().map(|f| (&f.name, &f.ty, f.span, f.line)).chain(consts.iter().map(|c| (&c.name, &c.ty, c.span, c.line)))
                {
                    if type_ast_contains_wildcard(ty) {
                        return Err(
                            diagnostic!(Loc::new(ver, sp, ln), UnresolvedGenericWildcard, field: n.clone(), type_name: td.name.clone()),
                        );
                    }
                }
                TemplateShape {
                    params: td.params.clone(),
                    fields,
                    consts,
                    ancestor: Some(tid(ext.name, ext.version)),
                    doc: merge_doc(&td.doc, anc.doc),
                }
            }
        };
        self.shape_cache.insert(key, shape.clone());
        Ok(shape)
    }

    fn resolve_added_default(
        &self,
        raw: Option<&DefaultValue>,
        ty: &ResolvedTypeRef,
        field: &str,
        lazy: bool,
        loc: Loc,
    ) -> Result<Option<DefaultValue>, AnalysisError> {
        if lazy && !matches!(ty, ResolvedTypeRef::Optional(_)) {
            return Err(diagnostic!(loc, LazyDiffFieldMustBeOptional, field: field.into()));
        }
        match ty {
            ResolvedTypeRef::Scalar(id) if !is_primitive(&id.name) => Ok(Some(DefaultValue::Struct)),
            ResolvedTypeRef::Union(_) => Ok(Some(DefaultValue::Struct)),
            ResolvedTypeRef::Optional(_) if raw.is_none() => Ok(Some(DefaultValue::None)),
            _ => {
                let lit = raw.cloned().ok_or_else(|| diagnostic!(loc, MissingDefault, field: field.into()))?;
                self.coerce_value(lit, ty, field, loc).map(Some)
            }
        }
    }

    fn instantiate_shape(
        &mut self,
        shape: &TemplateShape,
        subst: &HashMap<String, ResolvedTypeRef>,
        ver: i128,
    ) -> Result<(Vec<FieldIR>, Vec<ResolvedConst>), AnalysisError> {
        let consts = shape.consts.iter().map(|c| resolve_const(c, ver)).collect::<Result<_, _>>()?;
        let fields = shape
            .fields
            .iter()
            .map(|f| {
                let loc = Loc::new(ver, f.span, f.line);
                let ty = self.resolve(&f.ty, loc, subst)?;
                let default = match &f.default {
                    TemplateDefault::Literal(r) => r.clone().map(|v| self.coerce_value(v, &ty, &f.name, loc)).transpose()?,
                    TemplateDefault::AddedViaDiff(r) => self.resolve_added_default(r.as_ref(), &ty, &f.name, f.lazy, loc)?,
                };
                self.check_lazy_intern(f.lazy, &f.name, &ty, loc)?;
                Ok(FieldIR::new(f.id, f.wire_name.clone(), f.name.clone(), ty, default, f.lazy, f.seekable, f.doc.clone()))
            })
            .collect::<Result<_, _>>()?;
        Ok((fields, consts))
    }

    fn process_version(&mut self, v: &VersionAst) -> Result<(), AnalysisError> {
        let mut ctx = self.current.take().unwrap_or(ResolvedVersion { version: v.version, fields: Vec::new(), const_fields: Vec::new() });
        ctx.version = v.version;
        for b in &v.blocks {
            match b {
                VersionBlockAst::Fields(f) => {
                    let empty = HashMap::new();
                    for fld in &f.fields {
                        let loc = Loc::new(v.version, fld.span, fld.line);
                        let ty = self.resolve(&fld.ty, loc, &empty)?;
                        let default = fld.default.clone().map(|val| self.coerce_value(val, &ty, &fld.name, loc)).transpose()?;
                        self.check_lazy_intern(fld.lazy, &fld.name, &ty, loc)?;
                        self.warn_seek_intern(fld.seekable, &fld.name, &ty, loc);
                        ctx.fields.push(FieldIR::new(
                            self.ids.next_id(),
                            fld.name.clone(),
                            fld.name.clone(),
                            ty,
                            default,
                            fld.lazy,
                            fld.seekable,
                            fld.doc.clone(),
                        ));
                    }
                    for cf in &f.const_fields {
                        ctx.const_fields.push(resolve_const(cf, v.version)?);
                    }
                }
                VersionBlockAst::Diff(d) => self.handle_diff(d, v.version, &mut ctx)?,
                _ => {}
            }
        }
        self.version_states.push(ctx.clone());
        for f in ctx.fields.iter().filter(|f| f.seekable) {
            self.seekable_since.entry(f.name.clone()).or_insert(v.version);
        }
        self.current = Some(ctx);
        Ok(())
    }

    fn handle_diff(&mut self, diff: &[DiffAst], ver: i128, ctx: &mut ResolvedVersion) -> Result<(), AnalysisError> {
        self.apply_diff_ops(
            "<root>",
            diff,
            ver,
            &mut ctx.fields,
            &mut ctx.const_fields,
            false,
            |s, f, loc| {
                let ty = s.resolve(&f.ty, loc, &HashMap::new())?;
                let default = s.resolve_added_default(f.default.as_ref(), &ty, &f.name, f.lazy, loc)?;
                s.check_lazy_intern(f.lazy, &f.name, &ty, loc)?;
                s.warn_seek_intern(f.seekable, &f.name, &ty, loc);
                Ok(FieldIR::new(s.ids.next_id(), f.name.clone(), f.name.clone(), ty, default, f.lazy, f.seekable, f.doc.clone()))
            },
            |f, loc| resolve_const(f, loc.ver),
            |s, f, old, new, new_ty, lazy, seek, loc| {
                f.name = new.into();
                if let Some(ty) = new_ty {
                    let res = s.resolve(ty, loc, &HashMap::new())?;
                    if !lazy {
                        check_type_update(&f.ty, &res, new, loc)?;
                    }
                    (f.ty, f.default) = (res, None);
                }
                f.lazy = lazy;
                if f.seekable && !seek {
                    let was = s.seekable_since.get(old).copied().unwrap_or(loc.ver - 1);
                    s.warnings.push(SchemaWarning::SeekableDroppedByDiff {
                        field: old.into(),
                        was,
                        version: loc.ver,
                        span: loc.span,
                        line: loc.line,
                    });
                }
                f.seekable = seek;
                s.warn_seek_intern(seek, new, &f.ty, loc);
                s.check_lazy_intern(f.lazy, new, &f.ty, loc)
            },
            |c, to, ty, val, loc| {
                *c = resolve_const(
                    &ConstFieldAst {
                        name: to.into(),
                        ty: ty.clone(),
                        value: val.clone(),
                        doc: c.doc.clone(),
                        span: loc.span,
                        line: loc.line,
                    },
                    loc.ver,
                )?;
                Ok(())
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_diff_ops<F: Named, C: Named>(
        &mut self,
        ty_name: &str,
        ops: &[DiffAst],
        ver: i128,
        fs: &mut Vec<F>,
        cs: &mut Vec<C>,
        strict_update: bool,
        mut on_add_f: impl FnMut(&mut Self, &FieldAst, Loc) -> Result<F, AnalysisError>,
        mut on_add_c: impl FnMut(&ConstFieldAst, Loc) -> Result<C, AnalysisError>,
        mut on_upd_f: impl FnMut(&mut Self, &mut F, &str, &str, Option<&TypeAst>, bool, bool, Loc) -> Result<(), AnalysisError>,
        mut on_upd_c: impl FnMut(&mut C, &str, &TypeAst, &DefaultValue, Loc) -> Result<(), AnalysisError>,
    ) -> Result<(), AnalysisError> {
        for op in ops {
            match op {
                DiffAst::Add { .. } | DiffAst::AddConst { .. } => {
                    let (name, loc) = match op {
                        DiffAst::Add { field: f } => (&f.name, Loc::new(ver, f.span, f.line)),
                        DiffAst::AddConst { field: f } => (&f.name, Loc::new(ver, f.span, f.line)),
                        _ => unreachable!(),
                    };
                    if fs.iter().any(|x| x.name() == name) || cs.iter().any(|x| x.name() == name) {
                        return Err(diagnostic!(loc, FieldAlreadyExists, field: name.clone()));
                    }
                    match op {
                        DiffAst::Add { field: f } => fs.push(on_add_f(self, f, loc)?),
                        DiffAst::AddConst { field: f } => cs.push(on_add_c(f, loc)?),
                        _ => unreachable!(),
                    }
                }
                DiffAst::Remove { name, span, line } => {
                    if !fs.iter().any(|x| x.name() == name) && !cs.iter().any(|x| x.name() == name) {
                        return Err(Loc::new(ver, *span, *line).not_found("remove", name, ty_name));
                    }
                    fs.retain(|x| x.name() != name);
                    cs.retain(|x| x.name() != name);
                }
                DiffAst::Rename { from, to, span, line } => {
                    if let Some(f) = fs.iter_mut().find(|x| x.name() == from) {
                        f.set_name(to.clone());
                    } else if let Some(c) = cs.iter_mut().find(|x| x.name() == from) {
                        c.set_name(to.clone());
                    } else {
                        return Err(Loc::new(ver, *span, *line).not_found("rename", from, ty_name));
                    }
                }
                DiffAst::UpdateType { name, ty, lazy, seekable, span, line } => {
                    let loc = Loc::new(ver, *span, *line);
                    if let Some(f) = fs.iter_mut().find(|x| x.name() == name) {
                        on_upd_f(self, f, name, name, Some(ty), *lazy, *seekable, loc)?;
                    } else if strict_update && !cs.iter().any(|x| x.name() == name) {
                        return Err(loc.not_found("update type", name, ty_name));
                    }
                }
                DiffAst::Transform { from, to, ty, lazy, seekable, span, line } => {
                    let loc = Loc::new(ver, *span, *line);
                    if let Some(f) = fs.iter_mut().find(|x| x.name() == from) {
                        on_upd_f(self, f, from, to, ty.as_ref(), *lazy, *seekable, loc)?;
                    } else if let Some(c) = cs.iter_mut().find(|x| x.name() == from) {
                        c.set_name(to.clone());
                    } else {
                        return Err(loc.not_found("transform", from, ty_name));
                    }
                }
                DiffAst::UpdateConst { name, ty, value, span, line } => {
                    let loc = Loc::new(ver, *span, *line);
                    let c = cs.iter_mut().find(|x| x.name() == name).ok_or_else(|| loc.not_found("update const", name, ty_name))?;
                    on_upd_c(c, name, ty, value, loc)?;
                }
                DiffAst::TransformConst { from, to, ty, value, span, line } => {
                    let loc = Loc::new(ver, *span, *line);
                    let c = cs.iter_mut().find(|x| x.name() == from).ok_or_else(|| loc.not_found("transform const", from, ty_name))?;
                    on_upd_c(c, to, ty, value, loc)?;
                }
            }
        }
        Ok(())
    }

    fn coerce_value(&self, value: DefaultValue, ty: &ResolvedTypeRef, field: &str, loc: Loc) -> Result<DefaultValue, AnalysisError> {
        use ResolvedTypeRef::*;
        match value {
            DefaultValue::Repeat(el) => match ty {
                FixedArray(i, n) | FixedDeltaArray(i, n) => {
                    return Ok(DefaultValue::Array(vec![self.coerce_value(*el, i, field, loc)?; *n]));
                }
                o => return Err(diagnostic!(loc, TypeMismatch, expected: format!("{o:?}"), got: "spread default (`..`)".into())),
            },
            DefaultValue::None => {
                return if matches!(ty, Optional(_)) {
                    Ok(DefaultValue::None)
                } else {
                    return Err(diagnostic!(loc, TypeMismatch, expected: format!("{ty:?}"), got: "none".into()));
                };
            }
            DefaultValue::Struct => {
                let i = match ty {
                    Boxed(x) => x.as_ref(),
                    x => x,
                };
                return if matches!(i, Union(_)) || matches!(i, Scalar(id) if !is_primitive(&id.name)) {
                    Ok(DefaultValue::Struct)
                } else {
                    return Err(diagnostic!(loc, TypeMismatch, expected: format!("{ty:?}"), got: "struct".into()));
                };
            }
            _ => {}
        }
        let len_err = |k: &'static str, exp: usize, got: usize| diagnostic!(loc, FixedSizeDefaultLengthMismatch, field: field.into(), kind: k, expected: exp, got: got);
        match ty {
            Optional(i) | Constrained { inner: i, .. } | Interned(i) | Boxed(i) => self.coerce_value(value, i, field, loc),
            FixedString(n) => match value {
                DefaultValue::Str(s) => {
                    let b = s.into_bytes();
                    if b.len() != *n {
                        return Err(diagnostic!(loc, FixedStringDefaultLengthMismatch, field: field.into(), expected: *n, got: b.len()));
                    }
                    Ok(DefaultValue::FixedBytes(b))
                }
                o => loc.mismatch("string", &o),
            },
            Array(i) | DeltaArray(i) | FixedArray(i, _) | FixedDeltaArray(i, _) => {
                let exp = match ty {
                    FixedArray(_, n) | FixedDeltaArray(_, n) => Some(*n),
                    _ => None,
                };
                let DefaultValue::Array(els) = value else {
                    return loc.mismatch("array", &value);
                };
                if let Some(n) = exp
                    && els.len() != n
                {
                    return Err(len_err("array", n, els.len()));
                }
                Ok(DefaultValue::Array(els.into_iter().map(|e| self.coerce_value(e, i, field, loc)).collect::<Result<_, _>>()?))
            }
            Map(k, v) | FixedMap(k, v, _) => {
                let exp = match ty {
                    FixedMap(_, _, n) => Some(*n),
                    _ => None,
                };
                let DefaultValue::Map(ps) = value else {
                    return loc.mismatch("map", &value);
                };
                if let Some(n) = exp
                    && ps.len() != n
                {
                    return Err(len_err("map", n, ps.len()));
                }
                Ok(DefaultValue::Map(
                    ps.into_iter()
                        .map(|(pk, pv)| Ok((self.coerce_value(pk, k, field, loc)?, self.coerce_value(pv, v, field, loc)?)))
                        .collect::<Result<_, _>>()?,
                ))
            }
            Tuple(els) => {
                let DefaultValue::Tuple(vs) = value else {
                    return loc.mismatch("tuple", &value);
                };
                if vs.len() != els.len() {
                    return Err(len_err("tuple", els.len(), vs.len()));
                }
                Ok(DefaultValue::Tuple(
                    vs.into_iter().zip(els).map(|(v, t)| self.coerce_value(v, t, field, loc)).collect::<Result<_, _>>()?,
                ))
            }
            Bitset(id, _) => match value {
                DefaultValue::BitsetLiteral { ty_name, kvs } => {
                    if ty_name != id.name {
                        return Err(diagnostic!(loc, TypeMismatch, expected: id.name.clone(), got: ty_name));
                    }
                    let def = self.bitset_registry.bitsets.get(id).ok_or_else(|| loc.unknown(&id.name))?;
                    for (flag, _) in &kvs {
                        if !def.variants.iter().any(|v| v.name == *flag) {
                            return Err(loc.not_found("default assignment", flag, &id.name));
                        }
                    }
                    Ok(DefaultValue::BitsetLiteral { ty_name, kvs })
                }
                DefaultValue::Int(0) => Ok(DefaultValue::BitsetLiteral { ty_name: id.name.clone(), kvs: Vec::new() }),
                o => loc.mismatch(&id.name, &o),
            },
            VFloat { min, max, .. } => {
                let f = match &value {
                    DefaultValue::Float(f) => *f,
                    DefaultValue::Int(i) => *i as f64,
                    o => return loc.mismatch("vfloat (number)", o),
                };
                if f < *min || f > *max {
                    return Err(diagnostic!(loc, VFloatDefaultOutOfRange, field: field.into(), value: f, min: *min, max: *max));
                }
                Ok(DefaultValue::Float(f))
            }
            Enum(id, _) => match value {
                DefaultValue::EnumVariant { ty_name, variant } => {
                    if ty_name != id.name {
                        return Err(diagnostic!(loc, TypeMismatch, expected: id.name.clone(), got: ty_name));
                    }
                    let def = self.enum_registry.enums.get(id).ok_or_else(|| loc.unknown(&id.name))?;
                    if !def.variants.iter().any(|v| v.name == variant) {
                        return Err(diagnostic!(loc, UnknownEnumVariant, type_name: id.name.clone(), variant: variant));
                    }
                    Ok(DefaultValue::EnumVariant { ty_name, variant })
                }
                o => loc.mismatch(&id.name, &o),
            },
            Scalar(id) if is_primitive(&id.name) => coerce_scalar(value, &id.name, field, loc),
            Scalar(id) => loc.mismatch(&format!("no literal default for struct type `{}`", id.name), &value),
            Union(id) => loc.mismatch(&format!("no literal default for union `{}`", id.name), &value),
            ImportedSchema { alias, .. } => loc.mismatch(&format!("no literal default for imported type `{alias}`"), &value),
        }
    }

    fn resolve(&mut self, ty: &TypeAst, loc: Loc, subst: &HashMap<String, ResolvedTypeRef>) -> Result<ResolvedTypeRef, AnalysisError> {
        use ResolvedTypeRef as R;
        let chk_fix = |k: &'static str, n: usize, max: usize| {
            if n > max { Err(diagnostic!(loc, FixedSizeTooLarge, kind: k, n: n)) } else { Ok(()) }
        };
        let chk_delta = |r: &R| {
            if is_delta_eligible(r) { Ok(()) } else { Err(diagnostic!(loc, InvalidDeltaElementType, type_desc: format!("{r:?}"))) }
        };
        match ty {
            TypeAst::Named(n) => {
                if let Some(b) = subst.get(n) {
                    return Ok(b.clone());
                }
                if is_primitive(n) {
                    return Ok(R::Scalar(tid(n, loc.ver)));
                }
                if let Some((id, b)) = latest_at(&self.bitset_registry.bitsets, n, loc.ver) {
                    return Ok(R::Bitset(id.clone(), b.byte_width()));
                }
                if let Some((id, e)) = latest_at(&self.enum_registry.enums, n, loc.ver) {
                    return Ok(R::Enum(id.clone(), e.byte_width()));
                }
                if let Some((id, _)) = latest_at(&self.union_registry.unions, n, loc.ver) {
                    return Ok(R::Union(id.clone()));
                }
                if let Some((td, fv)) = self.resolver.resolve_type_def(n, loc.ver) {
                    if !td.params.is_empty() {
                        return Err(loc.arity(n, td.params.len(), 0));
                    }
                    return Ok(R::Scalar(tid(n, fv)));
                }
                Err(loc.unknown(n))
            }
            TypeAst::Generic(name, args, alias) => {
                if name == "box" {
                    if alias.is_some() {
                        return Err(AnalysisError::InvalidBoxUsage { span: loc.span, line: loc.line });
                    }
                    if args.len() != 1 {
                        return Err(loc.arity("box", 1, args.len()));
                    }
                    return Ok(R::Boxed(Box::new(self.resolve(&args[0], loc, subst)?)));
                }
                let rargs: Vec<_> = args.iter().map(|a| self.resolve(a, loc, subst)).collect::<Result<_, _>>()?;
                let (shape, fv) = self.template_shape(name, loc)?;
                if shape.params.len() != rargs.len() {
                    return Err(loc.arity(name, shape.params.len(), rargs.len()));
                }
                let new_subst = shape.params.iter().cloned().zip(rargs.iter().cloned()).collect();
                let mangled = mangle_generic_name(name, &rargs);
                let id = tid(alias.clone().unwrap_or_else(|| mangled.clone()), fv);
                let coll = || diagnostic!(Loc::new(fv, loc.span, loc.line), GenericNameCollision, name: id.name.clone());
                if let Some(ex) = self.generic_identities.get(&id) {
                    return if *ex == mangled { Ok(R::Scalar(id)) } else { Err(coll()) };
                }
                if self.type_registry.types.contains_key(&id) {
                    return Err(coll());
                }
                self.generic_identities.insert(id.clone(), mangled);
                self.pending_generics.push(PendingGeneric { type_id: id.clone(), shape, subst: new_subst, found_version: fv });
                Ok(R::Scalar(id))
            }
            TypeAst::Wildcard => unreachable!("TypeAst::Wildcard eliminated before resolve()"),
            TypeAst::Array(i) => Ok(R::Array(Box::new(self.resolve(i, loc, subst)?))),
            TypeAst::FixedArray(i, n) => {
                chk_fix("array", *n, 256)?;
                Ok(R::FixedArray(Box::new(self.resolve(i, loc, subst)?), *n))
            }
            TypeAst::DeltaArray(i) => {
                let r = self.resolve(i, loc, subst)?;
                chk_delta(&r)?;
                Ok(R::DeltaArray(Box::new(r)))
            }
            TypeAst::FixedDeltaArray(i, n) => {
                chk_fix("array", *n, 256)?;
                let r = self.resolve(i, loc, subst)?;
                chk_delta(&r)?;
                Ok(R::FixedDeltaArray(Box::new(r), *n))
            }
            TypeAst::FixedString(n) => Ok(R::FixedString(*n)),
            TypeAst::Map(k, v) => Ok(R::Map(Box::new(self.resolve(k, loc, subst)?), Box::new(self.resolve(v, loc, subst)?))),
            TypeAst::FixedMap(k, v, n) => {
                chk_fix("map", *n, 1024)?;
                Ok(R::FixedMap(Box::new(self.resolve(k, loc, subst)?), Box::new(self.resolve(v, loc, subst)?), *n))
            }
            TypeAst::Tuple(els) => Ok(R::Tuple(els.iter().map(|t| self.resolve(t, loc, subst)).collect::<Result<_, _>>()?)),
            TypeAst::VFloat { min, max, step } => {
                if !step.is_finite() || *step <= 0.0 {
                    return Err(diagnostic!(loc, InvalidVFloat, reason: "step must be > 0".into()));
                }
                if !min.is_finite() || !max.is_finite() || max <= min {
                    return Err(diagnostic!(loc, InvalidVFloat, reason: "max must be finite and greater than min".into()));
                }
                let range = (max - min) / step;
                let backing = if range <= u16::MAX as f64 {
                    VFloatBacking::U16
                } else if range <= u32::MAX as f64 {
                    VFloatBacking::U32
                } else {
                    return Err(diagnostic!(loc, VFloatRangeTooLarge, range: range));
                };
                Ok(R::VFloat { min: *min, max: *max, step: *step, backing })
            }
            TypeAst::Optional(v) => Ok(R::Optional(Box::new(self.resolve(v, loc, subst)?))),
            TypeAst::Constrained { inner, min, max } => {
                let r = self.resolve(inner, loc, subst)?;
                let is_num = matches!(&r, R::Scalar(id) if numeric_cast_ok(&id.name));
                let is_cnt = matches!(&r, R::Array(_) | R::DeltaArray(_) | R::Map(_, _));
                if !is_num && !is_string(&r) && !is_cnt {
                    return Err(
                        diagnostic!(loc, InvalidConstraint, reason: "a min/max constraint is only valid on a number, string, array, or map type".into()),
                    );
                }
                if let (Some(mn), Some(mx)) = (min, max)
                    && mn > mx
                {
                    return Err(diagnostic!(loc, InvalidConstraint, reason: format!("min ({mn}) is greater than max ({mx})")));
                }
                if (is_string(&r) || is_cnt) && (min.is_some_and(|m| m < 0.0) || max.is_some_and(|m| m < 0.0)) {
                    return Err(diagnostic!(loc, InvalidConstraint, reason: "a length/count bound cannot be negative".into()));
                }
                Ok(R::Constrained { inner: Box::new(r), min: *min, max: *max })
            }
            TypeAst::Interned(i) => {
                let r = self.resolve(i, loc, subst)?;
                if !is_string(&r) {
                    return Err(
                        diagnostic!(loc, InvalidIntern, reason: "`intern` must wrap a bare `string` (not optional, constrained, or any other type)".into()),
                    );
                }
                Ok(R::Interned(Box::new(r)))
            }
            TypeAst::Imported { alias, version: iv } => {
                let s = self.imports.get(alias).ok_or_else(|| AnalysisError::UnknownImportAlias {
                    alias: alias.clone(),
                    span: loc.span,
                    line: loc.line,
                })?;
                if !s.versions.iter().any(|v| v.version == *iv) {
                    let max = s.versions.iter().map(|v| v.version).max().unwrap_or(0);
                    return Err(diagnostic!(Loc::new(*iv, loc.span, loc.line), ImportVersionOutOfRange, alias: alias.clone(), max: max));
                }
                Ok(R::ImportedSchema { alias: alias.clone(), root_name: s.name_hint.clone(), version: *iv })
            }
        }
    }

    pub fn finish(mut self) -> Result<ResolvedSchema, AnalysisError> {
        if self.version_states.is_empty() {
            return Err(AnalysisError::NoVersions { span: self.resolver.ast.span, line: self.resolver.ast.line });
        }
        for r in self.type_registry.types.values_mut() {
            sort_wire_fields(&mut r.fields);
        }
        let mut rids: Vec<_> = self.type_registry.types.keys().cloned().collect();
        rids.sort_by(|a, b| (a.version, &a.name).cmp(&(b.version, &b.name)));
        let (mut tails, mut prev) = (HashMap::new(), HashMap::new());
        let mut widths = FixedWidths { records: &self.type_registry.types, cached_records: Default::default() };
        for id in rids {
            let rec = &self.type_registry.types[&id];
            let fs: Vec<_> = rec.fields.iter().collect();
            let prior = rec.ancestor.as_ref().and_then(|a| prev.get(a)).copied();
            if let Some((idx, kind)) = select_tail(&fs, prior, &mut widths) {
                prev.insert(id.clone(), fs[idx].id);
                tails.insert(id, (idx, kind));
            }
        }
        let lineage = SchemaLineage::build_from(&self.version_states, &mut widths);
        let bounded: HashSet<_> = self
            .union_registry
            .unions
            .values()
            .flat_map(|u| &u.variants)
            .filter_map(|v| match &v.payload {
                ResolvedTypeRef::Scalar(id) => Some(id),
                _ => None,
            })
            .collect();
        for (id, (idx, tail)) in tails {
            if bounded.contains(&id) {
                let rec = self.type_registry.types.get_mut(&id).unwrap();
                let mut fields = rec.fields.clone();
                let f = fields.remove(idx);
                fields.push(f);
                rec.bounded = Some(BoundedRecordLayout { fields, tail });
            }
        }
        Ok(ResolvedSchema {
            name_hint: self.resolver.ast.name.clone(),
            versions: self.version_states,
            types: self.type_registry,
            unions: self.union_registry,
            enums: self.enum_registry,
            bitsets: self.bitset_registry,
            imports: self.imports,
            lineage,
            doc: self.resolver.ast.doc.clone(),
            warnings: self.warnings,
            source_path: None,
        })
    }
}

fn coerce_scalar(val: DefaultValue, name: &str, field: &str, loc: Loc) -> Result<DefaultValue, AnalysisError> {
    match normalize_type(name) {
        "bool" => match val {
            DefaultValue::Bool(_) => Ok(val),
            o => loc.mismatch("bool", &o),
        },
        "string" => match val {
            DefaultValue::Str(_) => Ok(val),
            o => loc.mismatch("string", &o),
        },
        ty @ ("f32" | "f64") => match val {
            DefaultValue::Float(f) if f.is_finite() => Ok(DefaultValue::Float(f)),
            DefaultValue::Float(f) => loc.mismatch(&format!("finite {ty}"), &DefaultValue::Float(f)),
            DefaultValue::Int(i) => Ok(DefaultValue::Float(i as f64)),
            o => loc.mismatch(ty, &o),
        },
        ty @ ("u8" | "u16" | "u32" | "u64" | "i8" | "i16" | "i32" | "i64" | "varint32" | "varint64") => {
            let DefaultValue::Int(n) = val else {
                return loc.mismatch(ty, &val);
            };
            let (lo, hi): (i128, i128) = match ty {
                "u8" => (0, u8::MAX as _),
                "u16" => (0, u16::MAX as _),
                "u32" | "varint32" => (0, u32::MAX as _),
                "u64" | "varint64" => (0, u64::MAX as _),
                "i8" => (i8::MIN as _, i8::MAX as _),
                "i16" => (i16::MIN as _, i16::MAX as _),
                "i32" => (i32::MIN as _, i32::MAX as _),
                _ => (i64::MIN as _, i64::MAX as _),
            };
            if n < lo || n > hi {
                return Err(
                    diagnostic!(loc, IntDefaultOutOfRange, field: field.into(), bounds: Box::new(IntRangeBounds { value: n, min: lo, max: hi })),
                );
            }
            Ok(DefaultValue::Int(n))
        }
        other => loc.mismatch(other, &val),
    }
}

fn resolve_const(f: &ConstFieldAst, ver: i128) -> Result<ResolvedConst, AnalysisError> {
    let loc = Loc::new(ver, f.span, f.line);
    let rust_type = match &f.ty {
        TypeAst::Named(n) => match normalize_type(n) {
            "varint32" | "varint64" => return Err(diagnostic!(loc, VarintsCannotBeConst)),
            "string" => "&'static str",
            norm => primitive_info(norm)
                .map(|p| p.rust_type)
                .ok_or_else(|| diagnostic!(loc, TypeMismatch, expected: "primitive type".into(), got: norm.into()))?,
        },
        o => return Err(diagnostic!(loc, TypeMismatch, expected: "primitive type".into(), got: format!("{o:?}"))),
    };
    let ok = matches!(
        (&f.value, rust_type),
        (DefaultValue::Bool(_), "bool")
            | (DefaultValue::Int(_), "u8" | "u16" | "u32" | "u64" | "i8" | "i16" | "i32" | "i64")
            | (DefaultValue::Float(_), "f32" | "f64")
            | (DefaultValue::Str(_), "&'static str")
    );
    if !ok {
        return loc.mismatch(rust_type, &f.value);
    }
    Ok(ResolvedConst { name: f.name.clone(), rust_type, value: f.value.clone(), doc: f.doc.clone() })
}

fn check_type_update(old: &ResolvedTypeRef, new: &ResolvedTypeRef, field: &str, loc: Loc) -> Result<(), AnalysisError> {
    if retype_is_supported(old, new) {
        return Ok(());
    }
    let lbl = |t: &ResolvedTypeRef| match t {
        ResolvedTypeRef::Scalar(id) => id.name.clone(),
        o => mangle_type_ref(o),
    };
    Err(diagnostic!(loc, IncompatibleStructRetype, field: field.into(), old_type: lbl(old).into(), new_type: lbl(new).into()))
}

fn numeric_cast_ok(name: &str) -> bool {
    is_primitive(name) && !matches!(normalize_type(name), "string" | "bool")
}

fn retype_is_supported(mut old: &ResolvedTypeRef, mut new: &ResolvedTypeRef) -> bool {
    use ResolvedTypeRef::*;
    loop {
        match (old, new) {
            (Optional(o), Optional(n)) | (Boxed(o), Boxed(n)) => {
                old = o;
                new = n;
            }
            (o, Optional(n)) | (o, Boxed(n)) => {
                old = o;
                new = n;
            }
            (Optional(o), n) | (Boxed(o), n) => {
                old = o;
                new = n;
            }
            _ => break,
        }
    }
    match (old, new) {
        (Scalar(f), Scalar(t)) => f.name == t.name || (numeric_cast_ok(&f.name) && numeric_cast_ok(&t.name)),
        (FixedString(_), FixedString(_)) => true,
        (FixedMap(fk, fv, _), FixedMap(tk, tv, _)) => same_rust_type(fk, tk) && same_rust_type(fv, tv),
        (FixedArray(fe, _), Map(tk, tv)) => matches!(tk.as_ref(), Scalar(id) if id.name == "i32") && same_rust_type(fe, tv),
        (Bitset(..), Scalar(t)) => numeric_cast_ok(&t.name),
        (FixedDeltaArray(fe, _), FixedDeltaArray(te, _)) => same_rust_type(fe, te),
        _ => same_rust_type(old, new),
    }
}

fn same_rust_type(a: &ResolvedTypeRef, b: &ResolvedTypeRef) -> bool {
    use ResolvedTypeRef::*;
    fn peel(mut t: &ResolvedTypeRef) -> &ResolvedTypeRef {
        while let Constrained { inner, .. } | Interned(inner) = t {
            t = inner;
        }
        t
    }
    match (peel(a), peel(b)) {
        (Scalar(x), Scalar(y)) => match (primitive_info(&x.name), primitive_info(&y.name)) {
            (Some(px), Some(py)) => px.rust_type == py.rust_type,
            (None, None) => x.name == y.name,
            _ => false,
        },
        (VFloat { .. }, VFloat { .. }) => true,
        (VFloat { .. }, Scalar(s)) | (Scalar(s), VFloat { .. }) => normalize_type(&s.name) == "f32",
        (Enum(x, _), Enum(y, _)) | (Bitset(x, _), Bitset(y, _)) | (Union(x), Union(y)) => x.name == y.name,
        (Array(x) | DeltaArray(x), Array(y) | DeltaArray(y)) => same_rust_type(x, y),
        (FixedArray(x, nx) | FixedDeltaArray(x, nx), FixedArray(y, ny) | FixedDeltaArray(y, ny)) => nx == ny && same_rust_type(x, y),
        (FixedString(nx), FixedString(ny)) => nx == ny,
        (Map(xk, xv), Map(yk, yv)) => same_rust_type(xk, yk) && same_rust_type(xv, yv),
        (FixedMap(xk, xv, nx), FixedMap(yk, yv, ny)) => nx == ny && same_rust_type(xk, yk) && same_rust_type(xv, yv),
        (Tuple(xs), Tuple(ys)) => xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| same_rust_type(x, y)),
        (Optional(x), Optional(y)) | (Boxed(x), Boxed(y)) => same_rust_type(x, y),
        (ImportedSchema { alias: ax, root_name: rx, .. }, ImportedSchema { alias: ay, root_name: ry, .. }) => ax == ay && rx == ry,
        _ => false,
    }
}

fn substitute_ast(ty: &TypeAst, ren: &HashMap<&str, &GenericArgAst>) -> TypeAst {
    use TypeAst::*;
    let s = |t: &TypeAst| Box::new(substitute_ast(t, ren));
    match ty {
        Named(n) => match ren.get(n.as_str()) {
            Some(GenericArgAst::Type(r)) => r.clone(),
            Some(GenericArgAst::Wildcard) => Wildcard,
            None => Named(n.clone()),
        },
        Generic(n, args, al) => Generic(n.clone(), args.iter().map(|a| substitute_ast(a, ren)).collect(), al.clone()),
        Optional(t) => Optional(s(t)),
        Array(t) => Array(s(t)),
        FixedArray(t, n) => FixedArray(s(t), *n),
        DeltaArray(t) => DeltaArray(s(t)),
        FixedDeltaArray(t, n) => FixedDeltaArray(s(t), *n),
        Map(k, v) => Map(s(k), s(v)),
        FixedMap(k, v, n) => FixedMap(s(k), s(v), *n),
        Tuple(els) => Tuple(els.iter().map(|e| substitute_ast(e, ren)).collect()),
        Constrained { inner, min, max } => Constrained { inner: s(inner), min: *min, max: *max },
        Interned(t) => Interned(s(t)),
        _ => ty.clone(),
    }
}

fn type_ast_contains_wildcard(ty: &TypeAst) -> bool {
    use TypeAst::*;
    match ty {
        Wildcard => true,
        Generic(_, a, _) | Tuple(a) => a.iter().any(type_ast_contains_wildcard),
        Optional(t) | Array(t) | FixedArray(t, _) | DeltaArray(t) | FixedDeltaArray(t, _) | Constrained { inner: t, .. } | Interned(t) => {
            type_ast_contains_wildcard(t)
        }
        Map(k, v) | FixedMap(k, v, _) => type_ast_contains_wildcard(k) || type_ast_contains_wildcard(v),
        _ => false,
    }
}

fn mangle_generic_name(base: &str, args: &[ResolvedTypeRef]) -> String {
    args.iter().fold(base.to_string(), |mut acc, a| {
        acc.push_str(&mangle_type_ref(a));
        acc
    })
}

fn mangle_type_ref(ty: &ResolvedTypeRef) -> String {
    use ResolvedTypeRef::*;
    let pascal = |s: &str| -> String {
        s.split('_')
            .flat_map(|p| {
                let mut c = p.chars();
                c.next().into_iter().flat_map(char::to_uppercase).chain(c)
            })
            .collect()
    };
    match ty {
        Scalar(id) => pascal(&id.name),
        Enum(id, _) | Union(id) | Bitset(id, _) => id.name.clone(),
        Array(t) => format!("{}Array", mangle_type_ref(t)),
        FixedArray(t, n) => format!("{}Array{n}", mangle_type_ref(t)),
        DeltaArray(t) => format!("{}DeltaArray", mangle_type_ref(t)),
        FixedDeltaArray(t, n) => format!("{}DeltaArray{n}", mangle_type_ref(t)),
        FixedString(n) => format!("String{n}"),
        Map(k, v) => format!("MapOf{}To{}", mangle_type_ref(k), mangle_type_ref(v)),
        FixedMap(k, v, n) => format!("MapOf{}To{}{n}", mangle_type_ref(k), mangle_type_ref(v)),
        Tuple(els) => els.iter().map(mangle_type_ref).collect(),
        VFloat { .. } => "VFloat".into(),
        Optional(t) => format!("Opt{}", mangle_type_ref(t)),
        Boxed(t) => format!("Box{}", mangle_type_ref(t)),
        Constrained { inner, .. } => mangle_type_ref(inner),
        Interned(t) => format!("Interned{}", mangle_type_ref(t)),
        ImportedSchema { alias, root_name, .. } => format!("{}{root_name}", pascal(alias)),
    }
}
