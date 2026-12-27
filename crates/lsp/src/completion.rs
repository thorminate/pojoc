use lsp_types::{CompletionItemKind as K, *};
use pojoc_compiler::core::types::{is_delta_eligible_str, is_primitive, normalize_type};
use pojoc_compiler::schema::ast::*;
use std::collections::{HashMap, HashSet};
use std::{fs, path::Path};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeclKind {
    Type,
    Enum,
    Union,
    Bitset,
}

#[derive(Default)]
pub struct SchemaIndex {
    pub(crate) decls: HashMap<String, DeclKind>,
    pub declared_versions: HashMap<String, Vec<i128>>,
    pub variants: HashMap<String, Vec<String>>,
    pub variants_at_version: HashMap<(String, i128), Vec<String>>,
    pub fields_before: HashMap<(Option<String>, i128), Vec<String>>,
    pub import_aliases: HashSet<String>,
    pub import_versions: HashMap<String, Vec<i128>>,
    pub generic_params: HashMap<String, Vec<String>>,
    pub schema_doc: Vec<String>,
    pub decl_docs: HashMap<String, Vec<String>>,
    pub field_docs: HashMap<(Option<String>, String), Vec<String>>,
    pub variant_docs: HashMap<(String, String), Vec<String>>,
    pub generic_field_asts: HashMap<String, Vec<(String, TypeAst, bool)>>,
}

impl SchemaIndex {
    pub fn build(ast: &SchemaAst) -> Self {
        let mut idx = Self {
            import_aliases: ast.imports.iter().map(|i| i.alias.clone()).collect(),
            schema_doc: ast.doc.clone(),
            ..Default::default()
        };
        let (mut running, mut type_running) = (Vec::new(), HashMap::<String, Vec<String>>::new());
        for v in &ast.versions {
            idx.fields_before.insert((None, v.version), running.clone());
            for block in &v.blocks {
                match block {
                    VersionBlockAst::TypeDef(t) => {
                        idx.record_decl(&t.name, DeclKind::Type, v.version);
                        if !t.params.is_empty() {
                            idx.generic_params.insert(t.name.clone(), t.params.clone());
                        }
                        match &t.body {
                            TypeBody::Fields(f) => {
                                idx.decl_docs.insert(t.name.clone(), t.doc.clone());
                                idx.record_field_docs(Some(&t.name), f);
                                idx.generic_field_asts
                                    .insert(t.name.clone(), f.fields.iter().map(|fl| (fl.name.clone(), fl.ty.clone(), fl.lazy)).collect());
                                type_running.insert(t.name.clone(), field_names(f));
                            }
                            TypeBody::Diff(ops) => {
                                idx.set_doc(&t.name, &t.doc);
                                let entry = type_running.entry(t.name.clone()).or_default();
                                idx.fields_before.insert((Some(t.name.clone()), v.version), entry.clone());
                                idx.apply_diff(Some(&t.name), entry, ops);
                                apply_diff_asts(idx.generic_field_asts.entry(t.name.clone()).or_default(), ops);
                            }
                        }
                    }
                    VersionBlockAst::EnumDef(e) => {
                        idx.record_decl(e.name(), DeclKind::Enum, v.version);
                        match e {
                            EnumDefAst::Definition { name, variants, doc, .. } => {
                                idx.set_variants(name, doc, variants.iter().map(|x| (&x.name, &x.doc)))
                            }
                            EnumDefAst::Extension { name, ops, doc, .. } => {
                                idx.set_doc(name, doc);
                                for op in ops {
                                    match op {
                                        EnumVariantOpAst::Add { name: n, doc, .. } => idx.add_var(name, n, doc),
                                        EnumVariantOpAst::Rename { from, to, .. } => idx.rename_var(name, from, to),
                                    }
                                }
                            }
                        }
                    }
                    VersionBlockAst::UnionDef(u) => {
                        idx.record_decl(u.name(), DeclKind::Union, v.version);
                        match u {
                            UnionDefAst::Definition { name, variants, doc, .. } => {
                                idx.set_variants(name, doc, variants.iter().map(|x| (&x.name, &x.doc)))
                            }
                            UnionDefAst::Extension { name, ops, doc, .. } => {
                                idx.set_doc(name, doc);
                                for op in ops {
                                    match op {
                                        UnionVariantOpAst::Add { name: n, doc, .. } => idx.add_var(name, n, doc),
                                        UnionVariantOpAst::Rename { from, to, .. } => idx.rename_var(name, from, to),
                                    }
                                }
                            }
                        }
                    }
                    VersionBlockAst::BitsetDef(b) => {
                        idx.record_decl(b.name(), DeclKind::Bitset, v.version);
                        match b {
                            BitsetDefAst::Definition { name, variants, doc, .. } => {
                                idx.set_variants(name, doc, variants.iter().map(|x| (&x.name, &x.doc)))
                            }
                            BitsetDefAst::Extension { name, ops, doc, .. } => {
                                idx.set_doc(name, doc);
                                for op in ops {
                                    match op {
                                        BitsetOpAst::Add { name: n, doc, .. } => idx.add_var(name, n, doc),
                                        BitsetOpAst::Remove { name: n, .. } => {
                                            idx.variants.entry(name.clone()).or_default().retain(|x| x != n);
                                            idx.variant_docs.remove(&(name.clone(), n.clone()));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    VersionBlockAst::Fields(f) => {
                        idx.record_field_docs(None, f);
                        running = field_names(f);
                    }
                    VersionBlockAst::Diff(ops) => idx.apply_diff(None, &mut running, ops),
                }
            }
            for (name, vars) in &idx.variants {
                idx.variants_at_version.insert((name.clone(), v.version), vars.clone());
            }
        }
        idx
    }

    fn record_decl(&mut self, name: &str, kind: DeclKind, ver: i128) {
        self.decls.insert(name.into(), kind);
        self.declared_versions.entry(name.into()).or_default().push(ver);
    }
    fn set_doc(&mut self, name: &str, doc: &[String]) {
        if !doc.is_empty() {
            self.decl_docs.insert(name.into(), doc.to_vec());
        }
    }
    fn set_variants<'a>(&mut self, name: &str, doc: &[String], vars: impl Iterator<Item = (&'a String, &'a Vec<String>)>) {
        self.decl_docs.insert(name.into(), doc.to_vec());
        let names = vars
            .map(|(vn, vd)| {
                self.variant_docs.insert((name.into(), vn.clone()), vd.clone());
                vn.clone()
            })
            .collect();
        self.variants.insert(name.into(), names);
    }
    fn add_var(&mut self, owner: &str, name: &str, doc: &[String]) {
        self.variants.entry(owner.into()).or_default().push(name.into());
        self.variant_docs.insert((owner.into(), name.into()), doc.to_vec());
    }
    fn rename_var(&mut self, owner: &str, from: &str, to: &str) {
        if let Some(s) = self.variants.entry(owner.into()).or_default().iter_mut().find(|v| *v == from) {
            *s = to.into();
        }
        if let Some(d) = self.variant_docs.remove(&(owner.into(), from.into())) {
            self.variant_docs.insert((owner.into(), to.into()), d);
        }
    }
    fn record_field_docs(&mut self, owner: Option<&str>, f: &FieldsAst) {
        let o = owner.map(str::to_string);
        for (n, d) in f.fields.iter().map(|x| (&x.name, &x.doc)).chain(f.const_fields.iter().map(|x| (&x.name, &x.doc))) {
            self.field_docs.insert((o.clone(), n.clone()), d.clone());
        }
    }
    fn apply_diff(&mut self, owner: Option<&str>, fields: &mut Vec<String>, ops: &[DiffAst]) {
        let key = |n: &str| (owner.map(str::to_string), n.to_string());
        for op in ops {
            match op {
                DiffAst::Add { field } => {
                    fields.push(field.name.clone());
                    self.field_docs.insert(key(&field.name), field.doc.clone());
                }
                DiffAst::AddConst { field } => {
                    fields.push(field.name.clone());
                    self.field_docs.insert(key(&field.name), field.doc.clone());
                }
                DiffAst::Remove { name, .. } => {
                    fields.retain(|f| f != name);
                    self.field_docs.remove(&key(name));
                }
                DiffAst::Rename { from, to, .. } | DiffAst::Transform { from, to, .. } | DiffAst::TransformConst { from, to, .. } => {
                    if let Some(s) = fields.iter_mut().find(|f| *f == from) {
                        *s = to.clone();
                    }
                    if let Some(d) = self.field_docs.remove(&key(from)) {
                        self.field_docs.insert(key(to), d);
                    }
                }
                DiffAst::UpdateType { .. } | DiffAst::UpdateConst { .. } => {}
            }
        }
    }
    fn variants_for(&self, name: &str, ver: Option<i128>) -> &[String] {
        ver.and_then(|v| self.variants_at_version.get(&(name.into(), v))).or_else(|| self.variants.get(name)).map_or(&[], Vec::as_slice)
    }
    fn type_like_names_at(&self, ver: Option<i128>) -> Vec<&str> {
        self.decls
            .keys()
            .map(String::as_str)
            .filter(|n| ver.is_none_or(|v| self.declared_versions.get(*n).is_some_and(|vs| vs.iter().any(|&d| d <= v))))
            .collect()
    }
}

fn field_names(f: &FieldsAst) -> Vec<String> {
    f.fields.iter().map(|x| x.name.clone()).chain(f.const_fields.iter().map(|x| x.name.clone())).collect()
}

fn apply_diff_asts(fields: &mut Vec<(String, TypeAst, bool)>, ops: &[DiffAst]) {
    for op in ops {
        match op {
            DiffAst::Add { field } => fields.push((field.name.clone(), field.ty.clone(), field.lazy)),
            DiffAst::Remove { name, .. } => fields.retain(|(n, ..)| n != name),
            DiffAst::Rename { from, to, .. } => {
                if let Some(f) = fields.iter_mut().find(|(n, ..)| n == from) {
                    f.0 = to.clone();
                }
            }
            DiffAst::UpdateType { name, ty, lazy, .. } => {
                if let Some(f) = fields.iter_mut().find(|(n, ..)| n == name) {
                    (f.1, f.2) = (ty.clone(), *lazy);
                }
            }
            DiffAst::Transform { from, to, ty, lazy, .. } => {
                if let Some(f) = fields.iter_mut().find(|(n, ..)| n == from) {
                    f.0 = to.clone();
                    if let Some(t) = ty {
                        f.1 = t.clone();
                    }
                    f.2 = *lazy;
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tok {
    Ident(String),
    Number(String),
    Punct(char),
    DoubleColon,
    Arrow,
    Newline,
}

pub(crate) fn tokenize_prefix(src: &str) -> Vec<Tok> {
    let (mut toks, mut chars) = (Vec::new(), src.char_indices().peekable());
    while let Some((start, c)) = chars.next() {
        match c {
            '\n' => toks.push(Tok::Newline),
            c if c.is_whitespace() => {}
            '/' if matches!(chars.peek(), Some(&(_, '/'))) => while chars.next_if(|&(_, ch)| ch != '\n').is_some() {},
            '"' => {
                while let Some((_, ch)) = chars.next() {
                    if ch == '\\' {
                        chars.next();
                    } else if ch == '"' {
                        break;
                    }
                }
            }
            c if c.is_alphabetic() || c == '_' => {
                let mut end = start + c.len_utf8();
                while let Some((i, ch)) = chars.next_if(|&(_, ch)| ch == '_' || ch.is_alphanumeric()) {
                    end = i + ch.len_utf8();
                }
                toks.push(Tok::Ident(src[start..end].into()));
            }
            c if c.is_ascii_digit() => {
                let mut end = start + c.len_utf8();
                while let Some((i, ch)) = chars.next_if(|&(_, ch)| ch.is_ascii_digit() || ch == '.') {
                    end = i + ch.len_utf8();
                }
                toks.push(Tok::Number(src[start..end].into()));
            }
            ':' if chars.next_if(|&(_, ch)| ch == ':').is_some() => toks.push(Tok::DoubleColon),
            '-' if chars.next_if(|&(_, ch)| ch == '>').is_some() => toks.push(Tok::Arrow),
            _ => toks.push(Tok::Punct(c)),
        }
    }
    toks
}

#[derive(Debug, Clone)]
pub(crate) enum BlockKind {
    Root,
    Schema,
    Version(i128),
    TypeDef(String),
    EnumDef(String),
    UnionDef(String),
    BitsetDef(String),
    Fields,
    Diff,
    Other,
}

pub(crate) struct ScanState {
    pub(crate) stack: Vec<BlockKind>,
    pub(crate) pending: Vec<Tok>,
    consumed: Vec<HashSet<String>>,
}

pub(crate) fn scan(tokens: &[Tok]) -> ScanState {
    let (mut stack, mut consumed, mut pending, mut depth) = (vec![BlockKind::Root], vec![HashSet::new()], Vec::new(), 0i32);
    for tok in tokens {
        match tok {
            Tok::Punct('{') => {
                stack.push(match pending.as_slice() {
                    [Tok::Ident(k), Tok::Ident(_), ..] if k == "schema" => BlockKind::Schema,
                    [Tok::Ident(k), Tok::Number(n), ..] if k == "version" => BlockKind::Version(n.parse().unwrap_or(0)),
                    [Tok::Ident(k), Tok::Ident(n), ..] if k == "type" => BlockKind::TypeDef(n.clone()),
                    [Tok::Ident(k), Tok::Ident(n), ..] if k == "enum" => BlockKind::EnumDef(n.clone()),
                    [Tok::Ident(k), Tok::Ident(n), ..] if k == "union" => BlockKind::UnionDef(n.clone()),
                    [Tok::Ident(k), Tok::Ident(n), ..] if k == "bitset" => BlockKind::BitsetDef(n.clone()),
                    [Tok::Ident(k), ..] if k == "fields" => BlockKind::Fields,
                    [Tok::Ident(k), ..] if k == "diff" => BlockKind::Diff,
                    _ => BlockKind::Other,
                });
                consumed.push(HashSet::new());
                pending.clear();
                depth = 0;
            }
            Tok::Punct('}') => {
                if stack.len() > 1 {
                    stack.pop();
                    consumed.pop();
                }
                pending.clear();
                depth = 0;
            }
            Tok::Newline if depth == 0 => {
                if matches!(stack.last(), Some(BlockKind::Diff))
                    && let [Tok::Punct('-' | '~'), Tok::Ident(n), ..] = pending.as_slice()
                {
                    consumed.last_mut().unwrap().insert(n.clone());
                }
                pending.clear();
            }
            Tok::Newline => {}
            Tok::Punct(c @ ('(' | '[' | '<')) => {
                depth += 1;
                pending.push(Tok::Punct(*c));
            }
            Tok::Punct(c @ (')' | ']' | '>')) => {
                depth -= 1;
                pending.push(Tok::Punct(*c));
            }
            other => pending.push(other.clone()),
        }
    }
    ScanState { stack, pending, consumed }
}

pub(crate) fn enclosing_open(tokens: &[Tok]) -> Option<(usize, char)> {
    let mut depth = 0i32;
    for (i, tok) in tokens.iter().enumerate().rev() {
        match tok {
            Tok::Punct(')' | ']' | '>') => depth += 1,
            Tok::Punct(c @ ('(' | '[' | '<')) if depth == 0 => return Some((i, *c)),
            Tok::Punct('(' | '[' | '<') => depth -= 1,
            _ => {}
        }
    }
    None
}

pub(crate) fn matching_open(tokens: &[Tok], close_idx: usize) -> Option<usize> {
    let (open, close) = match tokens.get(close_idx) {
        Some(Tok::Punct(']')) => ('[', ']'),
        Some(Tok::Punct(')')) => ('(', ')'),
        Some(Tok::Punct('>')) => ('<', '>'),
        _ => return None,
    };
    let mut depth = 0i32;
    for i in (0..=close_idx).rev() {
        if tokens[i] == Tok::Punct(close) {
            depth += 1;
        } else if tokens[i] == Tok::Punct(open) {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

pub fn completions_for_position(text: &str, offset: usize, idx: &SchemaIndex, schema_path: Option<&Path>) -> Vec<CompletionItem> {
    if cursor_in_line_comment(text, offset) {
        return Vec::new();
    }
    if let Some((dir, partial)) = import_path_parts(text, offset) {
        return schema_path.map_or_else(Vec::new, |p| import_path_completions(p, &dir, &partial));
    }
    let state = scan(&tokenize_prefix(&text[..offset.min(text.len())]));
    let (pending, stack) = (&state.pending, &state.stack);
    let ver = stack.iter().rev().find_map(|f| if let BlockKind::Version(v) = f { Some(*v) } else { None });
    let own = stack
        .iter()
        .rev()
        .find_map(|f| if let BlockKind::TypeDef(n) = f { idx.generic_params.get(n).map(Vec::as_slice) } else { None })
        .unwrap_or(&[]);

    if let Some(items) = default_value_items(pending, idx, ver) {
        return items;
    }
    if let [.., Tok::Ident(name), Tok::Punct('@')] = pending.as_slice() {
        let is_ext = pending.len() >= 3 && matches!(&pending[pending.len() - 3], Tok::Ident(k) if k == "extends");
        return if is_ext {
            idx.declared_versions
                .get(name)
                .into_iter()
                .flatten()
                .filter(|v| ver.is_none_or(|b| **v < b))
                .map(|v| it(v.to_string(), K::CONSTANT))
                .collect()
        } else if idx.import_aliases.contains(name) {
            let d = format!("version of imported schema `{name}`");
            idx.import_versions.get(name).into_iter().flatten().map(|v| itd(v.to_string(), K::CONSTANT, &d)).collect()
        } else {
            Vec::new()
        };
    }
    if let [.., Tok::Ident(n), Tok::DoubleColon] | [.., Tok::Ident(n), Tok::DoubleColon, Tok::Ident(_)] = pending.as_slice() {
        if !matches!(idx.decls.get(n), Some(DeclKind::Enum | DeclKind::Union)) {
            return Vec::new();
        }
        return idx
            .variants_for(n, ver)
            .iter()
            .map(|v| itdoc(v.clone(), K::ENUM_MEMBER, idx.variant_docs.get(&(n.clone(), v.clone()))))
            .collect();
    }
    if let Some(items) = bracket_completions(text, offset, pending, idx, ver, own) {
        return items;
    }
    if matches!(pending.as_slice(), [.., Tok::Ident(k)] | [.., Tok::Ident(k), Tok::Ident(_)] if k == "extends") {
        return idx.type_like_names_at(ver).into_iter().map(|n| itdoc(n.into(), K::CLASS, idx.decl_docs.get(n))).collect();
    }
    if matches!(pending.as_slice(), [.., Tok::Punct(':')] | [.., Tok::Punct(':'), Tok::Ident(_)]) {
        return type_position_items(idx, ver, own);
    }
    if matches!(stack.last(), Some(BlockKind::Diff))
        && let Some(v) = ver
    {
        let owner = stack.iter().rev().find_map(|f| if let BlockKind::TypeDef(n) = f { Some(n.clone()) } else { None });
        match pending.as_slice() {
            [] => {
                return [("+", "add a field/variant"), ("-", "remove a field/variant"), ("~", "rename or retype a field/variant")]
                    .map(|(op, d)| itd(op.into(), K::OPERATOR, d))
                    .to_vec();
            }
            [Tok::Punct('-' | '~')] | [Tok::Punct('-' | '~'), Tok::Ident(_)] => {
                let used = state.consumed.last().unwrap();
                return idx
                    .fields_before
                    .get(&(owner.clone(), v))
                    .into_iter()
                    .flatten()
                    .filter(|n| !used.contains(*n))
                    .map(|n| itdoc(n.clone(), K::FIELD, idx.field_docs.get(&(owner.clone(), n.clone()))))
                    .collect();
            }
            _ => {}
        }
    }
    if !pending.is_empty() {
        return Vec::new();
    }
    block_completions(stack.last(), idx)
}

fn bracket_completions(
    text: &str,
    offset: usize,
    pending: &[Tok],
    idx: &SchemaIndex,
    ver: Option<i128>,
    own: &[String],
) -> Option<Vec<CompletionItem>> {
    if let Some((oi, '(')) = enclosing_open(pending)
        && oi > 0
        && pending[oi - 1] == Tok::Punct(']')
        && let Some(lb) = matching_open(pending, oi - 1)
    {
        let elig = matches!(&pending[lb + 1..oi - 1], [Tok::Ident(n)] if is_delta_eligible_str(n))
            && !pending[oi + 1..].iter().any(|t| matches!(t, Tok::Ident(s) if s == "delta"));
        let mut items = if elig {
            vec![
                itd("delta".into(), K::KEYWORD, "delta-encode this array (integer elements only)"),
                sn("delta, size", "delta, $1", K::SNIPPET, Some("fixed-size delta array")),
            ]
        } else {
            Vec::new()
        };
        items.extend(psn(&["min", "max"], Some("bounds this array's element count")));
        return Some(items);
    }
    if let Some(colon) = match pending {
        [.., Tok::Ident(_), Tok::Punct(':')] => Some(pending.len() - 1),
        [.., Tok::Ident(_), Tok::Punct(':'), Tok::Ident(_)] => Some(pending.len() - 2),
        _ => None,
    } && let Some((oi, '(')) = enclosing_open(&pending[..colon])
        && oi > 0
        && matches!(&pending[oi - 1], Tok::Ident(n) if idx.decls.get(n) == Some(&DeclKind::Bitset))
    {
        return Some(["true", "false"].map(|v| it(v.into(), K::VALUE)).to_vec());
    }
    let (oi, br) = enclosing_open(pending)?;
    let owner = oi.checked_sub(1).and_then(|i| if let Tok::Ident(s) = &pending[i] { Some(s.as_str()) } else { None });
    let is_ext = oi >= 2 && matches!(&pending[oi - 2], Tok::Ident(k) if k == "extends");
    match (owner, br) {
        (Some("vfloat"), '(') => Some(psn(&["min", "max", "step"], None)),
        (Some(n), '(') if is_primitive(n) && normalize_type(n) != "bool" => Some(psn(&["min", "max"], None)),
        (Some(n), '(') if idx.decls.get(n) == Some(&DeclKind::Bitset) => {
            let (used, has_val) = (used_bitset_flags(pending, oi), cursor_already_has_value(text, offset));
            Some(
                idx.variants_for(n, ver)
                    .iter()
                    .filter(|v| !used.contains(*v))
                    .map(|v| {
                        let doc = idx.variant_docs.get(&(n.into(), v.clone()));
                        if has_val {
                            itdoc(v.clone(), K::PROPERTY, doc)
                        } else {
                            CompletionItem { documentation: doc_opt(doc), ..sn(&format!("{v}:"), &format!("{v}: $0"), K::PROPERTY, None) }
                        }
                    })
                    .collect(),
            )
        }
        (_, '[') => Some(if suffix_has_delta(text, offset) {
            ["u8", "u16", "u32", "u64", "i8", "i16", "i32", "i64", "f32", "f64", "varint32", "varint64"]
                .map(|p| it(p.into(), K::TYPE_PARAMETER))
                .to_vec()
        } else {
            type_position_items(idx, ver, own)
        }),
        (_, '<') if is_ext => {
            let mut items = type_position_items(idx, ver, own);
            items.push(itd("_".into(), K::KEYWORD, "drop this ancestor type parameter"));
            Some(items)
        }
        (_, '<') if matches!(pending.first(), Some(Tok::Ident(k)) if k == "type") => Some(Vec::new()),
        (_, '<') => Some(type_position_items(idx, ver, own)),
        _ => None,
    }
}

fn block_completions(top: Option<&BlockKind>, idx: &SchemaIndex) -> Vec<CompletionItem> {
    match top {
        Some(BlockKind::Root) => vec![kw("schema", "schema $1 {\n\t$0\n}", "define a new schema")],
        Some(BlockKind::Schema) => {
            let n = idx.fields_before.keys().filter_map(|(o, v)| o.is_none().then_some(*v)).max().map_or(1, |v| v + 1);
            vec![
                kw(&format!("version {n}"), &format!("version {n} {{\n\t$0\n}}"), &format!("add version {n} block")),
                kw("import", "import \"$1\" as $2", "import another schema"),
            ]
        }
        Some(BlockKind::Version(v)) => {
            let mut items: Vec<_> = [
                ("type", "type $1 {\n\t$0\n}", "define a type"),
                ("enum", "enum $1 {\n\t$0\n}", "define an enum"),
                ("union", "union $1 {\n\t$0\n}", "define a union"),
                ("bitset", "bitset $1 {\n\t$0\n}", "define a bitset"),
            ]
            .map(|(l, i, d)| kw(l, i, d))
            .to_vec();
            if *v == 1 {
                items.insert(0, kw("fields", "fields {\n\t$0\n}", "field declarations block"));
            } else if *v > 1 {
                items.insert(0, kw("diff", "diff {\n\t$0\n}", "schema diff block"));
            }
            items
        }
        _ => Vec::new(),
    }
}

fn default_value_items(pending: &[Tok], idx: &SchemaIndex, ver: Option<i128>) -> Option<Vec<CompletionItem>> {
    let eq = match pending {
        [.., Tok::Punct('=')] => pending.len() - 1,
        [.., Tok::Punct('='), Tok::Ident(_) | Tok::Number(_)] => pending.len() - 2,
        _ => return None,
    };
    let mut depth = 0i32;
    let colon = (0..eq).rev().find(|&i| match pending[i] {
        Tok::Punct(')' | ']' | '>') => {
            depth += 1;
            false
        }
        Tok::Punct('(' | '[' | '<') => {
            depth -= 1;
            false
        }
        Tok::Punct(':') if depth == 0 => true,
        _ => false,
    })?;
    let mut toks = &pending[colon + 1..eq];
    while let Some(Tok::Ident(k)) = toks.first()
        && matches!(k.as_str(), "const" | "lazy" | "seekable")
    {
        toks = &toks[1..];
    }
    match toks.first()? {
        Tok::Punct('[') => Some(vec![sn("[]", "[$0]", K::VALUE, None)]),
        Tok::Ident(n) => match n.as_str() {
            "bool" => Some(["true", "false"].map(|v| it(v.into(), K::VALUE)).to_vec()),
            "string" => Some(vec![sn("\"\"", "\"$0\"", K::VALUE, None)]),
            "map" => Some(vec![sn("{}", "{$0}", K::VALUE, None)]),
            "vfloat" => {
                let v = toks
                    .windows(3)
                    .find_map(|w| match w {
                        [Tok::Ident(k), Tok::Punct(':'), Tok::Number(n)] if k == "min" => Some(n.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "0.0".into());
                Some(vec![CompletionItem { insert_text: Some(v.clone()), ..itd(v, K::VALUE, "min value") }])
            }
            _ if idx.decls.get(n) == Some(&DeclKind::Enum) => Some(
                idx.variants_for(n, ver)
                    .iter()
                    .map(|v| itdoc(format!("{n}::{v}"), K::ENUM_MEMBER, idx.variant_docs.get(&(n.clone(), v.clone()))))
                    .collect(),
            ),
            _ if idx.decls.get(n) == Some(&DeclKind::Bitset) => Some(vec![
                itd("0".into(), K::VALUE, "no flags set"),
                sn(&format!("{n}(...)"), &format!("{n}($1: $2)"), K::SNIPPET, Some("bitset literal")),
            ]),
            _ => None,
        },
        _ => None,
    }
}

fn it(label: String, kind: K) -> CompletionItem {
    CompletionItem { label, kind: Some(kind), ..Default::default() }
}
fn itd(label: String, kind: K, detail: &str) -> CompletionItem {
    CompletionItem { detail: Some(detail.into()), ..it(label, kind) }
}
fn itdoc(label: String, kind: K, doc: Option<&Vec<String>>) -> CompletionItem {
    CompletionItem { documentation: doc_opt(doc), ..it(label, kind) }
}
fn sn(label: &str, insert: &str, kind: K, detail: Option<&str>) -> CompletionItem {
    CompletionItem {
        insert_text: Some(insert.into()),
        insert_text_format: Some(InsertTextFormat::SNIPPET),
        detail: detail.map(str::to_string),
        ..it(label.into(), kind)
    }
}
fn kw(label: &str, insert: &str, detail: &str) -> CompletionItem {
    sn(label, insert, K::KEYWORD, Some(detail))
}
fn psn(names: &[&str], detail: Option<&str>) -> Vec<CompletionItem> {
    names.iter().map(|p| sn(&format!("{p}:"), &format!("{p}: $0"), K::PROPERTY, detail)).collect()
}
fn doc_opt(doc: Option<&Vec<String>>) -> Option<Documentation> {
    doc.filter(|d| !d.is_empty()).map(|d| Documentation::MarkupContent(MarkupContent { kind: MarkupKind::Markdown, value: d.join("\n") }))
}

fn type_position_items(idx: &SchemaIndex, ver: Option<i128>, own: &[String]) -> Vec<CompletionItem> {
    const PRIMS: &[&str] = &["u8", "u16", "u32", "u64", "i8", "i16", "i32", "i64", "f32", "f64", "varint32", "varint64", "bool", "string"];
    let mut items: Vec<_> = own
        .iter()
        .map(|p| itd(p.clone(), K::TYPE_PARAMETER, "type parameter"))
        .chain(PRIMS.iter().map(|p| it((*p).into(), K::TYPE_PARAMETER)))
        .chain(idx.type_like_names_at(ver).into_iter().map(|n| {
            let doc = idx.decl_docs.get(n);
            match idx.generic_params.get(n) {
                Some(ps) if !ps.is_empty() => {
                    let ph = (1..=ps.len()).map(|i| format!("${i}")).collect::<Vec<_>>().join(", ");
                    CompletionItem {
                        documentation: doc_opt(doc),
                        ..sn(&format!("{n}<{}>", ps.join(", ")), &format!("{n}<{ph}>"), K::SNIPPET, Some("generic type"))
                    }
                }
                _ => itdoc(n.into(), K::CLASS, doc),
            }
        }))
        .chain(idx.import_aliases.iter().map(|n| itd(format!("{n}@"), K::MODULE, "imported schema")))
        .collect();
    items.extend([
        it("lazy".into(), K::KEYWORD),
        it("const".into(), K::KEYWORD),
        itd("seekable".into(), K::KEYWORD, "seekable T — generates seek_<field> accessors that read this field alone"),
        itd("intern".into(), K::KEYWORD, "intern string — dedups repeated values into a shared table"),
        sn("vfloat(min, max, step)", "vfloat(min: $1, max: $2, step: $3)", K::SNIPPET, None),
        sn("map<K, V>", "map<$1, $2>", K::SNIPPET, None),
        sn("box<T>", "box<$1>", K::SNIPPET, Some("heap indirection, required for self-referencing types")),
    ]);
    items
}

fn cursor_already_has_value(text: &str, offset: usize) -> bool {
    text.get(offset..).is_some_and(|s| s.trim_start_matches(|c: char| c.is_alphanumeric() || c == '_').trim_start().starts_with(':'))
}

fn used_bitset_flags(pending: &[Tok], open_idx: usize) -> HashSet<String> {
    let (mut used, mut i) = (HashSet::new(), open_idx + 1);
    while i + 2 < pending.len() {
        if let [Tok::Ident(n), Tok::Punct(':'), Tok::Ident(_)] = &pending[i..i + 3] {
            used.insert(n.clone());
            i += 3 + usize::from(pending.get(i + 3) == Some(&Tok::Punct(',')));
        } else {
            i += 1;
        }
    }
    used
}

fn import_path_parts(text: &str, offset: usize) -> Option<(String, String)> {
    let prefix = &text[..offset.min(text.len())];
    let (b, mut i, mut open_q, mut last) = (prefix.as_bytes(), 0, None, None);
    while i < b.len() {
        let c = b[i] as char;
        if open_q.is_none() && c == '/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == '"' {
            open_q = open_q.is_none().then_some(i);
            i += 1;
        } else if open_q.is_some() {
            i += 1 + usize::from(c == '\\');
        } else if c.is_alphabetic() || c == '_' {
            let s = i;
            while i < b.len() && ((b[i] as char) == '_' || (b[i] as char).is_alphanumeric()) {
                i += 1;
            }
            last = Some(&prefix[s..i]);
        } else {
            if !c.is_whitespace() {
                last = None;
            }
            i += 1;
        }
    }
    let typed = (last == Some("import")).then_some(&prefix[open_q? + 1..])?;
    Some(match typed.rfind('/') {
        Some(k) => (typed[..=k].into(), typed[k + 1..].into()),
        None => (String::new(), typed.into()),
    })
}

fn import_path_completions(schema_path: &Path, dir: &str, partial: &str) -> Vec<CompletionItem> {
    let Ok(entries) = schema_path.parent().map(|d| fs::read_dir(d.join(dir))).transpose() else {
        return Vec::new();
    };
    let lower = partial.to_lowercase();
    let mut items: Vec<_> = entries
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !name.to_lowercase().starts_with(&lower) {
                return None;
            }
            let (label, kind) = if e.file_type().ok()?.is_dir() {
                (format!("{name}/"), K::FOLDER)
            } else if name.ends_with(".pojoc") {
                (name, K::FILE)
            } else {
                return None;
            };
            Some(CompletionItem { insert_text: Some(label.clone()), ..it(label, kind) })
        })
        .collect();
    items.sort_by(|a, b| a.label.cmp(&b.label));
    items
}

fn suffix_has_delta(text: &str, offset: usize) -> bool {
    let rest = &text[offset.min(text.len())..];
    let (b, mut i, mut depth) = (rest.as_bytes(), 0, 0i32);
    while i < b.len() {
        match b[i] {
            b'[' => depth += 1,
            b']' if depth == 0 => {
                i += 1;
                break;
            }
            b']' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    while i < b.len() && (b[i] as char).is_whitespace() {
        i += 1;
    }
    if b.get(i) != Some(&b'(') {
        return false;
    }
    i += 1;
    let start = i;
    depth = 0;
    while i < b.len() {
        match b[i] {
            b'(' => depth += 1,
            b')' if depth == 0 => break,
            b')' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    tokenize_prefix(&rest[start..i]).iter().any(|t| matches!(t, Tok::Ident(s) if s == "delta"))
}

pub(crate) fn cursor_in_line_comment(text: &str, offset: usize) -> bool {
    let prefix = &text[..offset.min(text.len())];
    let b = &prefix.as_bytes()[prefix.rfind('\n').map_or(0, |i| i + 1)..];
    let (mut i, mut in_str) = (0, false);
    while i < b.len() {
        match b[i] {
            b'\\' if in_str => i += 1,
            b'"' => in_str = !in_str,
            b'/' if !in_str && b.get(i + 1) == Some(&b'/') => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

#[rustfmt::skip]
#[cfg(test)]
mod tests {
    use super::*;
    use pojoc_compiler::schema::{Lexer, Parser};

    /// `text_with_cursor` must contain exactly one `|`, and must still form a
    /// *complete, parseable* schema once it's stripped out (mirroring how the
    /// real server always indexes the last-known-good AST, never a
    /// mid-edit/incomplete one) — put the marker where completion should
    /// trigger, with enough valid text after it to close out the statement.
    fn complete(text_with_cursor: &str) -> Vec<CompletionItem> {
        let offset = text_with_cursor
            .find('|')
            .expect("test input must contain a `|` cursor marker");
        let text: String = text_with_cursor.replacen('|', "", 1);

        let tokens = Lexer::new(&text).tokenize().expect("lex failed");
        let ast = Parser::new(tokens)
            .parse_schema()
            .unwrap_or_else(|e| panic!("test schema must parse cleanly: {e}\n{text}"));
        let idx = SchemaIndex::build(&ast);

        completions_for_position(&text, offset, &idx, None)
    }

    fn labels(items: &[CompletionItem]) -> Vec<&str> {
        items.iter().map(|i| i.label.as_str()).collect()
    }

    #[test]
    fn suggests_generic_instantiation_snippet_at_type_position() {
        let items = complete(
            r#"
schema Test {
  version 1 {
    type Box<T> {
      value: T
    }
    fields {
      x: |i32
    }
  }
}
"#,
        );
        let item = items
            .iter()
            .find(|i| i.label == "Box<T>")
            .expect("Box<T> snippet not offered");
        assert_eq!(item.insert_text.as_deref(), Some("Box<$1>"));
        assert_eq!(item.insert_text_format, Some(InsertTextFormat::SNIPPET));
        // bare "Box" is never a valid type on its own, so it shouldn't be offered
        assert!(!labels(&items).contains(&"Box"));
    }

    #[test]
    fn multi_param_generic_snippet_has_one_tab_stop_per_param() {
        let items = complete(
            r#"
schema Test {
  version 1 {
    type Pair<A, B> {
      first: A
      second: B
    }
    fields {
      x: |i32
    }
  }
}
"#,
        );
        let item = items
            .iter()
            .find(|i| i.label == "Pair<A, B>")
            .expect("Pair<A, B> snippet not offered");
        assert_eq!(item.insert_text.as_deref(), Some("Pair<$1, $2>"));
    }

    #[test]
    fn extends_generic_args_offers_wildcard_and_types() {
        let items = complete(
            r#"
schema Test {
  version 1 {
    type Box<T> {
      value: T
    }
  }
  version 2 {
    type Pair<A, B> extends Box<|i32>@1 {
      + other: B?
    }
  }
}
"#,
        );
        let ls = labels(&items);
        assert!(ls.contains(&"_"), "expected `_` wildcard, got {ls:?}");
        assert!(ls.contains(&"i32"), "expected primitive types, got {ls:?}");
    }

    #[test]
    fn type_param_declaration_offers_nothing() {
        let items = complete(
            r#"
schema Test {
  version 1 {
    type Box<|T> {
      value: T
    }
  }
}
"#,
        );
        assert!(
            items.is_empty(),
            "expected no completions while declaring type params, got {items:?}"
        );
    }

    #[test]
    fn non_generic_type_position_is_unaffected() {
        let items = complete(
            r#"
schema Test {
  version 1 {
    type Plain {
      x: i32
    }
    fields {
      y: |i32
    }
  }
}
"#,
        );
        let item = items
            .iter()
            .find(|i| i.label == "Plain")
            .expect("Plain not offered");
        assert_eq!(item.kind, Some(CompletionItemKind::CLASS));
        assert_eq!(item.insert_text, None);
    }

    #[test]
    fn suggests_own_type_params_inside_generic_body() {
        let items = complete(
            r#"
schema Test {
  version 1 {
    type Triple<A, B, C> {
      first: |i32
    }
  }
}
"#,
        );
        let ls = labels(&items);
        for p in ["A", "B", "C"] {
            assert!(ls.contains(&p), "expected type param `{p}`, got {ls:?}");
        }
        let a = items.iter().find(|i| i.label == "A").unwrap();
        assert_eq!(a.kind, Some(CompletionItemKind::TYPE_PARAMETER));
    }

    #[test]
    fn own_type_params_offered_in_extended_generic_body_too() {
        let items = complete(
            r#"
schema Test {
  version 1 {
    type Mono<A> {
      value: A
    }
  }
  version 2 {
    type Mono<A> extends Mono<A>@1 {
      + second: |A
    }
  }
}
"#,
        );
        assert!(labels(&items).contains(&"A"));
    }

    #[test]
    fn own_type_params_not_offered_outside_a_type_body() {
        let items = complete(
            r#"
schema Test {
  version 1 {
    type Box<T> {
      value: T
    }
    fields {
      x: |i32
    }
  }
}
"#,
        );
        assert!(!labels(&items).contains(&"T"));
    }

    #[test]
    fn suggests_intern_and_box_at_type_position() {
        let items = complete(
            r#"
schema Test {
  version 1 {
    fields {
      x: |i32
    }
  }
}
"#,
        );
        assert!(labels(&items).contains(&"intern"));
        let boxed = items
            .iter()
            .find(|i| i.label == "box<T>")
            .expect("box<T> snippet not offered");
        assert_eq!(boxed.insert_text.as_deref(), Some("box<$1>"));
        assert_eq!(boxed.insert_text_format, Some(InsertTextFormat::SNIPPET));
    }

    #[test]
    fn suggests_min_max_inside_scalar_constraint_suffix() {
        let items = complete(
            r#"
schema Test {
  version 1 {
    fields {
      count: u8(|min: 0) = 0
    }
  }
}
"#,
        );
        let labels = labels(&items);
        assert!(labels.contains(&"min:"));
        assert!(labels.contains(&"max:"));
        // `step` is vfloat-only, not a valid constraint parameter
        assert!(!labels.contains(&"step:"));
    }

    #[test]
    fn suggests_min_max_inside_array_constraint_suffix() {
        let items = complete(
            r#"
schema Test {
  version 1 {
    fields {
      tags: [string](|min: 0, max: 5) = []
    }
  }
}
"#,
        );
        let labels = labels(&items);
        assert!(labels.contains(&"min:"));
        assert!(labels.contains(&"max:"));
    }

    #[test]
    fn tokenize_prefix_handles_unicode_identifiers_without_panic() {
        let toks = tokenize_prefix(
            "schema Café { // naïve comment\n  version 1 { fields { über: string = \"héllo\" } }",
        );
        assert!(toks.contains(&Tok::Ident("Café".to_string())));
        assert!(toks.contains(&Tok::Ident("über".to_string())));
    }
}
