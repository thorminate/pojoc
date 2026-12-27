use crate::DocumentState;
use crate::completion::{BlockKind, DeclKind, Tok, cursor_in_line_comment, enclosing_open, matching_open, scan, tokenize_prefix};
use crate::hover::word_at;
use crate::{to_lsp_pos, uri_to_path};
use lsp_types::*;
use pojoc_compiler::schema::ast::*;
use pojoc_compiler::schema::lexer::{Keyword, SpannedToken, Token};
use pojoc_compiler::schema::{Lexer, LineIndex, Parser, Span};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DefRange {
    pub full: Range,
    pub selection: Range,
}

#[derive(Debug, Clone)]
pub(crate) struct ImportDef {
    pub path: String,
    pub path_range: Range,
    pub alias_def: DefRange,
}

#[derive(Debug, Clone)]
struct DeclDef {
    kind: DeclKind,
    range: DefRange,
    type_params: HashMap<String, DefRange>,
}

#[derive(Default)]
pub(crate) struct DefIndex {
    pub schema_def: Option<DefRange>,
    pub versions: HashMap<i128, DefRange>,
    pub imports: HashMap<String, ImportDef>,
    decls: HashMap<(String, i128), DeclDef>,
    decl_versions: HashMap<String, Vec<i128>>,
    root_fields_before: HashMap<i128, HashMap<String, DefRange>>,
    type_fields_before: HashMap<(String, i128), HashMap<String, DefRange>>,
    variants_before: HashMap<(String, i128), HashMap<String, DefRange>>,
    variants_after: HashMap<(String, i128), HashMap<String, DefRange>>,
}

pub(crate) struct DefinitionTarget {
    pub origin_range: Range,
    pub uri: Uri,
    pub range: DefRange,
}

impl DefIndex {
    pub fn build(ast: &SchemaAst, text: &str) -> Self {
        let Ok(tokens) = Lexer::new(text).tokenize() else {
            return Self::default();
        };
        let li = LineIndex::new(text);
        let mut idx = Self::default();

        let schema_sel = ident_after_kw(tokens_in(&tokens, ast.span), Keyword::Schema).unwrap_or(ast.span);
        idx.schema_def = Some(def_range(text, &li, ast.span, schema_sel));

        for imp in &ast.imports {
            let ts = tokens_in(&tokens, imp.span);
            let path_span = ts
                .iter()
                .find_map(|t| match t.token {
                    Token::StringLiteral(_) => Some(inner_string_span(t.span)),
                    _ => None,
                })
                .unwrap_or(imp.span);
            let alias_span = ident_after_kw(ts, Keyword::As).unwrap_or(imp.span);
            idx.imports.insert(
                imp.alias.clone(),
                ImportDef {
                    path: imp.path.clone(),
                    path_range: to_range(text, &li, path_span),
                    alias_def: def_range(text, &li, imp.span, alias_span),
                },
            );
        }

        let mut root_running: HashMap<String, DefRange> = HashMap::new();
        let mut type_fields_after: HashMap<(String, i128), HashMap<String, DefRange>> = HashMap::new();

        for v in &ast.versions {
            let vts = tokens_in(&tokens, v.span);
            let ver_sel = match vts {
                [a, b, ..] if a.token == Token::Keyword(Keyword::Version) => a.span.join(b.span),
                _ => v.span,
            };
            idx.versions.insert(v.version, def_range(text, &li, v.span, ver_sel));
            idx.root_fields_before.insert(v.version, root_running.clone());

            for block in &v.blocks {
                match block {
                    VersionBlockAst::TypeDef(t) => {
                        let ts = tokens_in(&tokens, t.span);
                        let name_span = ident_after_kw(ts, Keyword::Type).unwrap_or(t.span);
                        let type_params = collect_type_params(ts, name_span, text, &li);
                        idx.record_decl(
                            &t.name,
                            v.version,
                            DeclDef { kind: DeclKind::Type, range: def_range(text, &li, t.span, name_span), type_params },
                        );
                        match &t.body {
                            TypeBody::Fields(f) => {
                                type_fields_after.insert((t.name.clone(), v.version), collect_fields(f, &tokens, text, &li));
                            }
                            TypeBody::Diff(ops) => {
                                let mut map = t
                                    .extends
                                    .as_ref()
                                    .and_then(|e| type_fields_after.get(&(e.name.clone(), e.version)))
                                    .cloned()
                                    .unwrap_or_default();
                                idx.type_fields_before.insert((t.name.clone(), v.version), map.clone());
                                apply_field_diff(&mut map, ops, &tokens, text, &li);
                                type_fields_after.insert((t.name.clone(), v.version), map);
                            }
                        }
                    }
                    VersionBlockAst::EnumDef(e) => match e {
                        EnumDefAst::Definition { name, variants, span, .. } => {
                            let name_span = ident_after_kw(tokens_in(&tokens, *span), Keyword::Enum).unwrap_or(*span);
                            idx.record_decl(
                                name,
                                v.version,
                                DeclDef {
                                    kind: DeclKind::Enum,
                                    range: def_range(text, &li, *span, name_span),
                                    type_params: HashMap::new(),
                                },
                            );
                            let map = variants.iter().map(|var| (var.name.clone(), def_range(text, &li, var.span, var.span))).collect();
                            idx.variants_after.insert((name.clone(), v.version), map);
                        }
                        EnumDefAst::Extension { name, base, ops, span, .. } => {
                            let name_span = ident_after_kw(tokens_in(&tokens, *span), Keyword::Enum).unwrap_or(*span);
                            idx.record_decl(
                                name,
                                v.version,
                                DeclDef {
                                    kind: DeclKind::Enum,
                                    range: def_range(text, &li, *span, name_span),
                                    type_params: HashMap::new(),
                                },
                            );
                            let mut map = idx.variants_after.get(&(base.name.clone(), base.version)).cloned().unwrap_or_default();
                            idx.variants_before.insert((name.clone(), v.version), map.clone());
                            for op in ops {
                                match op {
                                    EnumVariantOpAst::Add { name: vn, span: s, .. } => {
                                        let sel = first_ident(tokens_in(&tokens, *s)).unwrap_or(*s);
                                        map.insert(vn.clone(), def_range(text, &li, *s, sel));
                                    }
                                    EnumVariantOpAst::Rename { from, to, span: s, .. } => {
                                        map.remove(from);
                                        let sel = ident_after_arrow(tokens_in(&tokens, *s)).unwrap_or(*s);
                                        map.insert(to.clone(), def_range(text, &li, *s, sel));
                                    }
                                }
                            }
                            idx.variants_after.insert((name.clone(), v.version), map);
                        }
                    },
                    VersionBlockAst::UnionDef(u) => match u {
                        UnionDefAst::Definition { name, variants, span, .. } => {
                            let name_span = ident_after_kw(tokens_in(&tokens, *span), Keyword::Union).unwrap_or(*span);
                            idx.record_decl(
                                name,
                                v.version,
                                DeclDef {
                                    kind: DeclKind::Union,
                                    range: def_range(text, &li, *span, name_span),
                                    type_params: HashMap::new(),
                                },
                            );
                            let map = variants
                                .iter()
                                .map(|var| {
                                    let sel = first_ident(tokens_in(&tokens, var.span)).unwrap_or(var.span);
                                    (var.name.clone(), def_range(text, &li, var.span, sel))
                                })
                                .collect();
                            idx.variants_after.insert((name.clone(), v.version), map);
                        }
                        UnionDefAst::Extension { name, base, ops, span, .. } => {
                            let name_span = ident_after_kw(tokens_in(&tokens, *span), Keyword::Union).unwrap_or(*span);
                            idx.record_decl(
                                name,
                                v.version,
                                DeclDef {
                                    kind: DeclKind::Union,
                                    range: def_range(text, &li, *span, name_span),
                                    type_params: HashMap::new(),
                                },
                            );
                            let mut map = idx.variants_after.get(&(base.name.clone(), base.version)).cloned().unwrap_or_default();
                            idx.variants_before.insert((name.clone(), v.version), map.clone());
                            for op in ops {
                                match op {
                                    UnionVariantOpAst::Add { name: vn, span: s, .. } => {
                                        let sel = first_ident(tokens_in(&tokens, *s)).unwrap_or(*s);
                                        map.insert(vn.clone(), def_range(text, &li, *s, sel));
                                    }
                                    UnionVariantOpAst::Rename { from, to, span: s, .. } => {
                                        map.remove(from);
                                        let sel = ident_after_arrow(tokens_in(&tokens, *s)).unwrap_or(*s);
                                        map.insert(to.clone(), def_range(text, &li, *s, sel));
                                    }
                                }
                            }
                            idx.variants_after.insert((name.clone(), v.version), map);
                        }
                    },
                    VersionBlockAst::BitsetDef(b) => match b {
                        BitsetDefAst::Definition { name, variants, span, .. } => {
                            let name_span = ident_after_kw(tokens_in(&tokens, *span), Keyword::Bitset).unwrap_or(*span);
                            idx.record_decl(
                                name,
                                v.version,
                                DeclDef {
                                    kind: DeclKind::Bitset,
                                    range: def_range(text, &li, *span, name_span),
                                    type_params: HashMap::new(),
                                },
                            );
                            let map = variants.iter().map(|var| (var.name.clone(), def_range(text, &li, var.span, var.span))).collect();
                            idx.variants_after.insert((name.clone(), v.version), map);
                        }
                        BitsetDefAst::Extension { name, base, ops, span, .. } => {
                            let name_span = ident_after_kw(tokens_in(&tokens, *span), Keyword::Bitset).unwrap_or(*span);
                            idx.record_decl(
                                name,
                                v.version,
                                DeclDef {
                                    kind: DeclKind::Bitset,
                                    range: def_range(text, &li, *span, name_span),
                                    type_params: HashMap::new(),
                                },
                            );
                            let mut map = idx.variants_after.get(&(base.name.clone(), base.version)).cloned().unwrap_or_default();
                            idx.variants_before.insert((name.clone(), v.version), map.clone());
                            for op in ops {
                                match op {
                                    BitsetOpAst::Add { name: vn, span: s, .. } => {
                                        let sel = first_ident(tokens_in(&tokens, *s)).unwrap_or(*s);
                                        map.insert(vn.clone(), def_range(text, &li, *s, sel));
                                    }
                                    BitsetOpAst::Remove { name: vn, .. } => {
                                        map.remove(vn);
                                    }
                                }
                            }
                            idx.variants_after.insert((name.clone(), v.version), map);
                        }
                    },
                    VersionBlockAst::Fields(f) => {
                        root_running = collect_fields(f, &tokens, text, &li);
                    }
                    VersionBlockAst::Diff(ops) => {
                        apply_field_diff(&mut root_running, ops, &tokens, text, &li);
                    }
                }
            }
        }
        idx
    }

    fn record_decl(&mut self, name: &str, ver: i128, def: DeclDef) {
        self.decls.insert((name.into(), ver), def);
        self.decl_versions.entry(name.into()).or_default().push(ver);
    }

    fn resolve_decl_ver(&self, name: &str, max_ver: Option<i128>) -> Option<i128> {
        let vers = self.decl_versions.get(name)?;
        match max_ver {
            Some(v) => vers.iter().copied().rev().find(|&dv| dv <= v),
            None => vers.last().copied(),
        }
    }

    fn resolve_decl(&self, name: &str, max_ver: Option<i128>) -> Option<&DeclDef> {
        let dv = self.resolve_decl_ver(name, max_ver)?;
        self.decls.get(&(name.into(), dv))
    }

    fn resolve_decl_exact(&self, name: &str, ver: i128) -> Option<&DeclDef> {
        self.decls.get(&(name.into(), ver))
    }

    fn resolve_variant(&self, owner: &str, variant: &str, max_ver: Option<i128>) -> Option<DefRange> {
        let dv = self.resolve_decl_ver(owner, max_ver)?;
        self.variants_after.get(&(owner.into(), dv))?.get(variant).copied()
    }
}

pub(crate) fn document_links_for_doc(own_uri: &Uri, defs: &DefIndex, docs: &HashMap<String, DocumentState>) -> Vec<DocumentLink> {
    let mut links = Vec::new();
    for imp in defs.imports.values() {
        if let Some((target_uri, _)) = resolve_import_uri(own_uri, &imp.path, docs) {
            links.push(DocumentLink {
                range: imp.path_range,
                target: Some(target_uri),
                tooltip: Some(format!("Open {}", imp.path)),
                data: None,
            });
        }
    }
    links
}

pub(crate) fn definition_for_position(
    own_uri: &Uri,
    text: &str,
    offset: usize,
    defs: &DefIndex,
    docs: &HashMap<String, DocumentState>,
) -> Option<DefinitionTarget> {
    if cursor_in_line_comment(text, offset) {
        return None;
    }
    let li = LineIndex::new(text);

    // 1. Cursor inside `import "path.pojoc" as Alias` string literal.
    if let Some((path, span)) = import_string_at(text, offset) {
        let (target_uri, range) = resolve_import_target(own_uri, path, None, docs)?;
        return Some(DefinitionTarget { origin_range: to_range(text, &li, span), uri: target_uri, range });
    }

    let (word, start, end) = word_at(text, offset)?;
    let origin_range = to_range(text, &li, Span::new(start, end));
    let state = scan(&tokenize_prefix(&text[..start]));
    let (pending, stack) = (&state.pending, &state.stack);
    let stmt = current_stmt(pending);
    let ver = stack.iter().rev().find_map(|b| if let BlockKind::Version(v) = b { Some(*v) } else { None });

    // 2. Cursor on version number after `@` (`Alias@2`, `extends Base@1`, `extends Base<A>@3`).
    if word.bytes().all(|b| b.is_ascii_digit()) {
        if stmt.last() == Some(&Tok::Punct('@')) {
            let target_ver: i128 = word.parse().ok()?;
            let before_at = &stmt[..stmt.len() - 1];
            if let Some(base_name) = extends_base_before_at(before_at) {
                let d = defs.resolve_decl_exact(base_name, target_ver)?;
                return Some(DefinitionTarget { origin_range, uri: own_uri.clone(), range: d.range });
            }
            if let Some(Tok::Ident(alias)) = before_at.last()
                && let Some(imp) = defs.imports.get(alias)
            {
                let (uri, range) =
                    resolve_import_target(own_uri, &imp.path, Some(target_ver), docs).unwrap_or_else(|| (own_uri.clone(), imp.alias_def));
                return Some(DefinitionTarget { origin_range, uri, range });
            }
        }
        return None;
    }

    // 3. Import alias declaration: `import "..." as |Alias` -> jump to imported file.
    if matches!(stmt, [.., Tok::Ident(imp), Tok::Ident(as_kw)] if imp == "import" && as_kw == "as") {
        let imp = defs.imports.get(&word)?;
        let (uri, range) = resolve_import_target(own_uri, &imp.path, None, docs)?;
        return Some(DefinitionTarget { origin_range, uri, range });
    }

    // 4. Generic monomorphization alias (`Box<bool> as |FlagBox`) or declaration name (`type |Foo`).
    if let Some(Tok::Ident(k)) = stmt.last()
        && matches!(k.as_str(), "as" | "schema" | "type" | "enum" | "union" | "bitset")
    {
        return None;
    }

    // 5. Type parameter declaration header: `type Box<|T>` (before `extends`).
    if let Some((oi, '<')) = enclosing_open(stmt)
        && matches!(stmt.first(), Some(Tok::Ident(k)) if k == "type")
        && !stmt[..oi].iter().any(|t| matches!(t, Tok::Ident(k) if k == "extends"))
    {
        return None;
    }

    // 6. `extends |Base@N` or `extends |Base<...>@N`.
    if matches!(stmt.last(), Some(Tok::Ident(k)) if k == "extends") {
        let target_ver = parse_at_version_after(&text[end..], true);
        let d = match target_ver {
            Some(tv) => defs.resolve_decl_exact(&word, tv),
            None => defs.resolve_decl(&word, ver.map(|v| v - 1)),
        }?;
        return Some(DefinitionTarget { origin_range, uri: own_uri.clone(), range: d.range });
    }

    // 7. Qualified enum/union variant: `Owner::|Variant`.
    if let [.., Tok::Ident(owner), Tok::DoubleColon] = stmt {
        let range = defs.resolve_variant(owner, &word, ver)?;
        return Some(DefinitionTarget { origin_range, uri: own_uri.clone(), range });
    }

    // 8. Bitset literal flag name: `Flags(|Read: true, |Write: false)` (not after `:`).
    if let Some((oi, '(')) = enclosing_open(stmt)
        && oi > 0
        && stmt.last() != Some(&Tok::Punct(':'))
        && let Tok::Ident(bs_name) = &stmt[oi - 1]
        && defs.resolve_decl(bs_name, ver).is_some_and(|d| d.kind == DeclKind::Bitset)
    {
        let range = defs.resolve_variant(bs_name, &word, ver)?;
        return Some(DefinitionTarget { origin_range, uri: own_uri.clone(), range });
    }

    // 9. Constraint/vfloat parameter names (`min`, `max`, `step`) inside `(...)` before `:`.
    if let Some((oi, '(')) = enclosing_open(stmt)
        && stmt.last() != Some(&Tok::Punct(':'))
        && oi > 0
        && (stmt[oi - 1] == Tok::Punct(']')
            || matches!(&stmt[oi - 1], Tok::Ident(n) if n == "vfloat" || pojoc_compiler::core::types::is_primitive(n)))
    {
        return None;
    }

    // 10. Member/diff declarations and diff targets (before `:` and `=`).
    if !stmt.contains(&Tok::Punct(':')) && !stmt.contains(&Tok::Punct('=')) {
        if stmt.last() == Some(&Tok::Arrow) {
            return None;
        }
        match stack.last() {
            Some(BlockKind::Diff) => {
                if matches!(stmt, [Tok::Punct('-' | '~')]) {
                    let v = ver?;
                    let range = defs.root_fields_before.get(&v)?.get(&word).copied()?;
                    return Some(DefinitionTarget { origin_range, uri: own_uri.clone(), range });
                }
                return None;
            }
            Some(BlockKind::TypeDef(owner)) => {
                if matches!(stmt, [Tok::Punct('-' | '~')]) {
                    let v = ver?;
                    let range = defs.type_fields_before.get(&(owner.clone(), v))?.get(&word).copied()?;
                    return Some(DefinitionTarget { origin_range, uri: own_uri.clone(), range });
                }
                return None;
            }
            Some(BlockKind::EnumDef(owner) | BlockKind::UnionDef(owner) | BlockKind::BitsetDef(owner)) => {
                if matches!(stmt, [Tok::Punct('-' | '~')]) {
                    let v = ver?;
                    let range = defs.variants_before.get(&(owner.clone(), v))?.get(&word).copied()?;
                    return Some(DefinitionTarget { origin_range, uri: own_uri.clone(), range });
                }
                return None;
            }
            Some(BlockKind::Fields) => return None,
            _ => {}
        }
    }

    // 11. Type parameter use inside a generic type's body or `extends` args.
    if let Some(owner) = enclosing_type_name(stack, stmt)
        && let Some(d) = defs.resolve_decl(owner, ver)
        && let Some(&range) = d.type_params.get(&word)
    {
        return Some(DefinitionTarget { origin_range, uri: own_uri.clone(), range });
    }

    // 12. Imported schema reference: `Alias@N` or bare `Alias`.
    if let Some(imp) = defs.imports.get(&word) {
        let target_ver = parse_at_version_after(&text[end..], false);
        let (uri, range) = resolve_import_target(own_uri, &imp.path, target_ver, docs).unwrap_or_else(|| (own_uri.clone(), imp.alias_def));
        return Some(DefinitionTarget { origin_range, uri, range });
    }

    // 13. Local type / enum / union / bitset reference (latest declared at <= current version).
    let d = defs.resolve_decl(&word, ver)?;
    Some(DefinitionTarget { origin_range, uri: own_uri.clone(), range: d.range })
}

fn enclosing_type_name<'a>(stack: &'a [BlockKind], stmt: &'a [Tok]) -> Option<&'a str> {
    if let Some(n) = stack.iter().rev().find_map(|b| if let BlockKind::TypeDef(n) = b { Some(n.as_str()) } else { None }) {
        return Some(n);
    }
    match stmt {
        [Tok::Ident(k), Tok::Ident(name), ..] if k == "type" => Some(name.as_str()),
        _ => None,
    }
}

fn extends_base_before_at(tokens: &[Tok]) -> Option<&str> {
    match tokens {
        [.., Tok::Ident(ext), Tok::Ident(base)] if ext == "extends" => Some(base.as_str()),
        [.., Tok::Punct('>')] => {
            let open = matching_open(tokens, tokens.len() - 1)?;
            if open >= 2
                && let (Tok::Ident(ext), Tok::Ident(base)) = (&tokens[open - 2], &tokens[open - 1])
                && ext == "extends"
            {
                return Some(base.as_str());
            }
            None
        }
        _ => None,
    }
}

fn current_stmt(pending: &[Tok]) -> &[Tok] {
    let (mut depth, mut last_comma) = (0i32, None);
    for (i, tok) in pending.iter().enumerate() {
        match tok {
            Tok::Punct('(' | '[' | '<') => depth += 1,
            Tok::Punct(')' | ']' | '>') => depth -= 1,
            Tok::Punct(',') if depth == 0 => last_comma = Some(i),
            _ => {}
        }
    }
    last_comma.map_or(pending, |i| &pending[i + 1..])
}

fn parse_at_version_after(rest: &str, allow_generics: bool) -> Option<i128> {
    let mut s = rest.trim_start();
    if allow_generics && s.starts_with('<') {
        let mut depth = 0i32;
        let mut end = None;
        for (i, c) in s.char_indices() {
            match c {
                '<' => depth += 1,
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        s = s[end?..].trim_start();
    }
    let after_at = s.strip_prefix('@')?.trim_start();
    let digits_end = after_at.find(|c: char| !c.is_ascii_digit()).unwrap_or(after_at.len());
    (digits_end > 0).then(|| after_at[..digits_end].parse().ok()).flatten()
}

fn import_string_at(text: &str, offset: usize) -> Option<(&str, Span)> {
    let off = text.floor_char_boundary(offset);
    let mut chars = text.char_indices().peekable();
    let mut last_word: Option<&str> = None;
    while let Some((i, c)) = chars.next() {
        if c == '/' && matches!(chars.peek(), Some(&(_, '/'))) {
            while chars.next_if(|&(_, ch)| ch != '\n').is_some() {}
            continue;
        }
        if c == '"' {
            let open = i;
            let mut close = None;
            while let Some((j, ch)) = chars.next() {
                if ch == '\\' {
                    chars.next();
                } else if ch == '"' {
                    close = Some(j);
                    break;
                } else if ch == '\n' {
                    break;
                }
            }
            if let Some(close) = close
                && last_word == Some("import")
                && open <= off
                && off <= close
            {
                let span = if close > open + 1 { Span::new(open + 1, close) } else { Span::new(open, close + 1) };
                return Some((&text[open + 1..close], span));
            }
            last_word = None;
        } else if c.is_alphabetic() || c == '_' {
            let mut end = i + c.len_utf8();
            while let Some((j, ch)) = chars.next_if(|&(_, ch)| ch == '_' || ch.is_alphanumeric()) {
                end = j + ch.len_utf8();
            }
            last_word = Some(&text[i..end]);
        } else if !c.is_whitespace() {
            last_word = None;
        }
    }
    None
}

fn resolve_import_uri(own_uri: &Uri, rel_path: &str, docs: &HashMap<String, DocumentState>) -> Option<(Uri, PathBuf)> {
    let own_path = uri_to_path(own_uri)?;
    let canonical = fs::canonicalize(own_path.parent()?.join(rel_path)).ok()?;
    for uri_str in docs.keys() {
        if let Ok(u) = uri_str.parse::<Uri>()
            && let Some(p) = uri_to_path(&u)
            && fs::canonicalize(p).ok().as_ref() == Some(&canonical)
        {
            return Some((u, canonical));
        }
    }
    let clean = strip_verbatim(canonical.clone());
    let uri = path_to_uri(&clean)?;
    Some((uri, canonical))
}

fn resolve_import_target(
    own_uri: &Uri,
    rel_path: &str,
    version: Option<i128>,
    docs: &HashMap<String, DocumentState>,
) -> Option<(Uri, DefRange)> {
    let (target_uri, canonical) = resolve_import_uri(own_uri, rel_path, docs)?;
    if let Some(doc) = docs.get(target_uri.as_str()) {
        return Some((target_uri, pick_imported_range(&doc.defs, version)));
    }
    let mut source = fs::read_to_string(&canonical).ok()?;
    if source.starts_with('\u{feff}') {
        source.drain(..3);
    }
    let range = Lexer::new(&source)
        .tokenize()
        .ok()
        .and_then(|t| Parser::new(t).parse_schema().ok())
        .map(|ast| pick_imported_range(&DefIndex::build(&ast, &source), version))
        .unwrap_or_else(zero_def_range);
    Some((target_uri, range))
}

fn pick_imported_range(defs: &DefIndex, version: Option<i128>) -> DefRange {
    version.and_then(|v| defs.versions.get(&v).copied()).or(defs.schema_def).unwrap_or_else(zero_def_range)
}

fn zero_def_range() -> DefRange {
    let p = Position { line: 0, character: 0 };
    let r = Range { start: p, end: p };
    DefRange { full: r, selection: r }
}

fn path_to_uri(path: &Path) -> Option<Uri> {
    url::Url::from_file_path(path).ok()?.as_str().parse().ok()
}

#[cfg(windows)]
fn strip_verbatim(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

#[cfg(not(windows))]
fn strip_verbatim(path: PathBuf) -> PathBuf {
    path
}

fn to_range(text: &str, li: &LineIndex, span: Span) -> Range {
    Range { start: to_lsp_pos(li.position(text, span.start)), end: to_lsp_pos(li.position(text, span.end)) }
}

fn def_range(text: &str, li: &LineIndex, full: Span, selection: Span) -> DefRange {
    DefRange { full: to_range(text, li, full), selection: to_range(text, li, selection) }
}

fn inner_string_span(span: Span) -> Span {
    if span.end >= span.start + 2 { Span::new(span.start + 1, span.end - 1) } else { span }
}

fn tokens_in(tokens: &[SpannedToken], span: Span) -> &[SpannedToken] {
    let lo = tokens.partition_point(|t| t.span.start < span.start);
    let hi = tokens.partition_point(|t| t.span.end <= span.end);
    &tokens[lo..hi.max(lo)]
}

fn ident_after_kw(tokens: &[SpannedToken], kw: Keyword) -> Option<Span> {
    let pos = tokens.iter().position(|t| t.token == Token::Keyword(kw.clone()))?;
    match tokens.get(pos + 1) {
        Some(t) if matches!(t.token, Token::Identifier(_)) => Some(t.span),
        _ => None,
    }
}

fn first_ident(tokens: &[SpannedToken]) -> Option<Span> {
    tokens.iter().find(|t| matches!(t.token, Token::Identifier(_))).map(|t| t.span)
}

fn ident_after_arrow(tokens: &[SpannedToken]) -> Option<Span> {
    let pos = tokens.iter().position(|t| t.token == Token::Arrow)?;
    match tokens.get(pos + 1) {
        Some(t) if matches!(t.token, Token::Identifier(_)) => Some(t.span),
        _ => None,
    }
}

fn collect_type_params(tokens: &[SpannedToken], name_span: Span, text: &str, li: &LineIndex) -> HashMap<String, DefRange> {
    let mut out = HashMap::new();
    let Some(name_idx) = tokens.iter().position(|t| t.span == name_span) else {
        return out;
    };
    if tokens.get(name_idx + 1).map(|t| &t.token) != Some(&Token::LAngle) {
        return out;
    }
    for tok in &tokens[name_idx + 2..] {
        match &tok.token {
            Token::RAngle => break,
            Token::Identifier(n) => {
                out.insert(n.to_string(), def_range(text, li, tok.span, tok.span));
            }
            _ => {}
        }
    }
    out
}

fn collect_fields(f: &FieldsAst, tokens: &[SpannedToken], text: &str, li: &LineIndex) -> HashMap<String, DefRange> {
    let mut map = HashMap::new();
    for field in &f.fields {
        let sel = first_ident(tokens_in(tokens, field.span)).unwrap_or(field.span);
        map.insert(field.name.clone(), def_range(text, li, field.span, sel));
    }
    for c in &f.const_fields {
        let sel = first_ident(tokens_in(tokens, c.span)).unwrap_or(c.span);
        map.insert(c.name.clone(), def_range(text, li, c.span, sel));
    }
    map
}

fn apply_field_diff(map: &mut HashMap<String, DefRange>, ops: &[DiffAst], tokens: &[SpannedToken], text: &str, li: &LineIndex) {
    for op in ops {
        match op {
            DiffAst::Add { field } => {
                let sel = first_ident(tokens_in(tokens, field.span)).unwrap_or(field.span);
                map.insert(field.name.clone(), def_range(text, li, field.span, sel));
            }
            DiffAst::AddConst { field } => {
                let sel = first_ident(tokens_in(tokens, field.span)).unwrap_or(field.span);
                map.insert(field.name.clone(), def_range(text, li, field.span, sel));
            }
            DiffAst::Remove { name, .. } => {
                map.remove(name);
            }
            DiffAst::Rename { from, to, span, .. }
            | DiffAst::Transform { from, to, span, .. }
            | DiffAst::TransformConst { from, to, span, .. } => {
                map.remove(from);
                let sel = ident_after_arrow(tokens_in(tokens, *span)).unwrap_or(*span);
                map.insert(to.clone(), def_range(text, li, *span, sel));
            }
            DiffAst::UpdateType { name, span, .. } | DiffAst::UpdateConst { name, span, .. } => {
                let sel = first_ident(tokens_in(tokens, *span)).unwrap_or(*span);
                map.insert(name.clone(), def_range(text, li, *span, sel));
            }
        }
    }
}

#[rustfmt::skip]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::position_to_offset;

    fn test_uri() -> Uri {
        "file:///test.pojoc".parse().unwrap()
    }

    fn slice_range(text: &str, range: Range) -> &str {
        let s = position_to_offset(text, range.start);
        let e = position_to_offset(text, range.end);
        &text[s..e]
    }

    fn goto(text_with_cursor: &str) -> Option<(DefinitionTarget, String)> {
        let offset = text_with_cursor.find('|').expect("test input must contain `|`");
        let text = text_with_cursor.replacen('|', "", 1);
        let tokens = Lexer::new(&text).tokenize().expect("lex failed");
        let ast = Parser::new(tokens).parse_schema().expect("parse failed");
        let defs = DefIndex::build(&ast, &text);
        let target = definition_for_position(&test_uri(), &text, offset, &defs, &HashMap::new())?;
        Some((target, text))
    }

    #[test]
    fn goto_type_reference_resolves_latest_version_at_or_before_current() {
        let (target, text) = goto(
            r#"
schema Test {
  version 1 {
    type Widget { x: i32 = 0 }
    fields { a: Widget }
  }
  version 2 {
    type Widget extends Widget@1 { + y: i32 = 0 }
    diff { ~ a: |Widget }
  }
}
"#,
        )
        .expect("expected definition");
        assert_eq!(slice_range(&text, target.range.selection), "Widget");
        // Must jump to version 2's Widget, not version 1's.
        assert_eq!(target.range.selection.start.line, 7);
    }

    #[test]
    fn goto_type_reference_in_v1_resolves_v1_not_later_v2() {
        let (target, text) = goto(
            r#"
schema Test {
  version 1 {
    type Widget { x: i32 = 0 }
    fields { a: |Widget }
  }
  version 2 {
    type Widget extends Widget@1 { + y: i32 = 0 }
  }
}
"#,
        )
        .expect("expected definition");
        assert_eq!(slice_range(&text, target.range.selection), "Widget");
        assert_eq!(target.range.selection.start.line, 3);
    }

    #[test]
    fn goto_extends_base_and_version_number() {
        let schema = r#"
schema Test {
  version 1 {
    type Mono<A> { value: A }
  }
  version 2 {
    type Duo<A, B> extends |Mono<A>@1 {
      + extra: B?
    }
  }
}
"#;
        let (target, text) = goto(schema).expect("expected definition on extends base");
        assert_eq!(slice_range(&text, target.range.selection), "Mono");
        assert_eq!(target.range.selection.start.line, 3);

        let schema_ver = schema.replace("|Mono<A>@1", "Mono<A>@|1");
        let (target_ver, text_ver) = goto(&schema_ver).expect("expected definition on extends @version");
        assert_eq!(slice_range(&text_ver, target_ver.range.selection), "Mono");
        assert_eq!(target_ver.range.selection.start.line, 3);
    }

    #[test]
    fn goto_type_param_in_body_and_extends_args() {
        let (t1, text1) = goto(
            r#"
schema Test {
  version 1 {
    type Box<T> {
      value: |T
    }
  }
}
"#,
        )
        .expect("expected type param def");
        assert_eq!(slice_range(&text1, t1.range.selection), "T");
        assert_eq!(t1.range.selection.start.line, 3);

        let (t2, text2) = goto(
            r#"
schema Test {
  version 1 {
    type Mono<A> { value: A }
  }
  version 2 {
    type Duo<A, B> extends Mono<|A>@1 {
      + extra: B?
    }
  }
}
"#,
        )
        .expect("expected type param def in extends args");
        assert_eq!(slice_range(&text2, t2.range.selection), "A");
        assert_eq!(t2.range.selection.start.line, 6);
    }

    #[test]
    fn goto_enum_and_variant_in_default() {
        let (t_enum, text) = goto(
            r#"
schema Test {
  version 1 {
    enum Color { Red, Green }
    fields { c: Color = |Color::Red }
  }
}
"#,
        )
        .expect("expected enum def");
        assert_eq!(slice_range(&text, t_enum.range.selection), "Color");
        assert_eq!(t_enum.range.selection.start.line, 3);

        let (t_var, text2) = goto(
            r#"
schema Test {
  version 1 {
    enum Color { Red, Green }
    fields { c: Color = Color::|Green }
  }
}
"#,
        )
        .expect("expected enum variant def");
        assert_eq!(slice_range(&text2, t_var.range.selection), "Green");
        assert_eq!(t_var.range.selection.start.line, 3);
    }

    #[test]
    fn goto_bitset_flag_in_default_literal() {
        let (target, text) = goto(
            r#"
schema Test {
  version 1 {
    bitset Flags {
      Read,
      Write,
    }
    fields {
      f: Flags = Flags(Read: true, |Write: false)
    }
  }
}
"#,
        )
        .expect("expected bitset flag def");
        assert_eq!(slice_range(&text, target.range.selection), "Write");
        assert_eq!(target.range.selection.start.line, 5);
    }

    #[test]
    fn goto_diff_field_and_cross_name_extends_field() {
        let (t_root, text) = goto(
            r#"
schema Test {
  version 1 {
    fields {
      old_name: i32 = 0
    }
  }
  version 2 {
    diff {
      ~ |old_name -> new_name: i64
    }
  }
  version 3 {
    diff {
      - new_name
    }
  }
}
"#,
        )
        .expect("expected root field def");
        assert_eq!(slice_range(&text, t_root.range.selection), "old_name");
        assert_eq!(t_root.range.selection.start.line, 4);

        // Removing renamed field in v3 jumps to the rename in v2.
        let (t_v3, text_v3) = goto(
            r#"
schema Test {
  version 1 {
    fields {
      old_name: i32 = 0
    }
  }
  version 2 {
    diff {
      ~ old_name -> new_name: i64
    }
  }
  version 3 {
    diff {
      - |new_name
    }
  }
}
"#,
        )
        .expect("expected renamed field def");
        assert_eq!(slice_range(&text_v3, t_v3.range.selection), "new_name");
        assert_eq!(t_v3.range.selection.start.line, 9);

        // Cross-name generic evolution: Mono@3 extends Duo@2 which added `secondary`.
        let (t_ext, text_ext) = goto(
            r#"
schema Test {
  version 1 {
    type Mono<A> { value: A }
  }
  version 2 {
    type Duo<A, B> extends Mono<A>@1 {
      + secondary: B?
    }
  }
  version 3 {
    type Mono<A> extends Duo<A, _>@2 {
      - |secondary
    }
  }
}
"#,
        )
        .expect("expected inherited field def");
        assert_eq!(slice_range(&text_ext, t_ext.range.selection), "secondary");
        assert_eq!(t_ext.range.selection.start.line, 7);
    }

    #[test]
    fn goto_enum_and_bitset_extension_targets() {
        let (t_enum, text) = goto(
            r#"
schema Test {
  version 1 {
    enum Bounds {
      MinU8,
      MaxU8,
    }
  }
  version 2 {
    enum Bounds extends Bounds@1 {
      ~ |MinU8 -> ResetZero
    }
  }
}
"#,
        )
        .expect("expected enum variant def");
        assert_eq!(slice_range(&text, t_enum.range.selection), "MinU8");
        assert_eq!(t_enum.range.selection.start.line, 4);

        let (t_bs, text_bs) = goto(
            r#"
schema Test {
  version 1 {
    bitset Privs {
      Read,
      Admin,
    }
  }
  version 2 {
    bitset Privs extends Privs@1 {
      - |Admin
    }
  }
}
"#,
        )
        .expect("expected bitset variant def");
        assert_eq!(slice_range(&text_bs, t_bs.range.selection), "Admin");
        assert_eq!(t_bs.range.selection.start.line, 5);
    }

    #[test]
    fn declarations_and_primitives_return_none() {
        assert!(goto("schema Test { version 1 { type |Widget { x: i32 = 0 } } }").is_none());
        assert!(goto("schema Test { version 1 { type Box<|T> { value: T } } }").is_none());
        assert!(goto("schema Test { version 1 { fields { x: |i32 = 0 } } }").is_none());
        assert!(goto("schema Test { version 1 { type Widget { |Widget: i32 = 0 } } }").is_none());
        assert!(goto("schema Test { version 1 { type Box<T> { x: T } fields { b: Box<bool> as |FlagBox } } }").is_none());
        assert!(goto("schema Test { version 1 { union U { Move: i32, |Attack: i32 } } }").is_none());
    }

    #[test]
    fn goto_imported_file_path_alias_and_version() {
        let root_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/schemas/import_root.pojoc");
        let leaf_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/schemas/import_leaf.pojoc");
        let root_text = fs::read_to_string(&root_path).expect("read import_root.pojoc");
        let leaf_text = fs::read_to_string(&leaf_path).expect("read import_leaf.pojoc");
        let root_uri = path_to_uri(&strip_verbatim(fs::canonicalize(&root_path).unwrap())).unwrap();
        let leaf_uri = path_to_uri(&strip_verbatim(fs::canonicalize(&leaf_path).unwrap())).unwrap();

        let tokens = Lexer::new(&root_text).tokenize().unwrap();
        let ast = Parser::new(tokens).parse_schema().unwrap();
        let defs = DefIndex::build(&ast, &root_text);

        // 1. Ctrl+click on `"import_leaf.pojoc"` -> `schema ImportLeaf`.
        let path_off = root_text.find("import_leaf.pojoc").unwrap() + 3;
        let t_path = definition_for_position(&root_uri, &root_text, path_off, &defs, &HashMap::new()).unwrap();
        assert_eq!(t_path.uri, leaf_uri);
        assert_eq!(slice_range(&leaf_text, t_path.range.selection), "ImportLeaf");

        // 2. Ctrl+click on `Leaf` in `import "import_leaf.pojoc" as Leaf` -> `schema ImportLeaf`.
        let alias_decl_off = root_text.find("as Leaf").unwrap() + 4;
        let t_alias = definition_for_position(&root_uri, &root_text, alias_decl_off, &defs, &HashMap::new()).unwrap();
        assert_eq!(t_alias.uri, leaf_uri);
        assert_eq!(slice_range(&leaf_text, t_alias.range.selection), "ImportLeaf");

        // 3. Ctrl+click on `Leaf` in `~ child: Leaf@2` -> `version 2` in `import_leaf.pojoc`.
        let ref_v2_off = root_text.find("Leaf@2").unwrap() + 1;
        let t_v2 = definition_for_position(&root_uri, &root_text, ref_v2_off, &defs, &HashMap::new()).unwrap();
        assert_eq!(t_v2.uri, leaf_uri);
        assert_eq!(slice_range(&leaf_text, t_v2.range.selection), "version 2");

        // 4. Ctrl+click on `2` in `Leaf@2` -> `version 2` in `import_leaf.pojoc`.
        let ver_num_off = root_text.find("Leaf@2").unwrap() + 5;
        let t_v2_num = definition_for_position(&root_uri, &root_text, ver_num_off, &defs, &HashMap::new()).unwrap();
        assert_eq!(t_v2_num.uri, leaf_uri);
        assert_eq!(slice_range(&leaf_text, t_v2_num.range.selection), "version 2");

        // 5. Document links list `"import_leaf.pojoc"`.
        let links = document_links_for_doc(&root_uri, &defs, &HashMap::new());
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].target.as_ref(), Some(&leaf_uri));
        assert_eq!(slice_range(&root_text, links[0].range), "import_leaf.pojoc");
    }

    #[test]
    fn goto_edge_schema_covers_recursive_imports_bitsets_and_diff_chains() {
        let edge_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/schemas/edge.pojoc");
        let player_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/schemas/player.pojoc");
        let edge_text = fs::read_to_string(&edge_path).expect("read edge.pojoc");
        let player_text = fs::read_to_string(&player_path).expect("read player.pojoc");
        let edge_uri = path_to_uri(&strip_verbatim(fs::canonicalize(&edge_path).unwrap())).unwrap();
        let player_uri = path_to_uri(&strip_verbatim(fs::canonicalize(&player_path).unwrap())).unwrap();

        let tokens = Lexer::new(&edge_text).tokenize().unwrap();
        let ast = Parser::new(tokens).parse_schema().unwrap();
        let defs = DefIndex::build(&ast, &edge_text);

        // Self-recursive `next: box<LinkedNode>?` jumps to `type LinkedNode` (while the comment mention does not).
        let rec_off = edge_text.find("next: box<LinkedNode>?").unwrap() + "next: box<".len();
        let t_rec = definition_for_position(&edge_uri, &edge_text, rec_off, &defs, &HashMap::new()).unwrap();
        assert_eq!(t_rec.uri, edge_uri);
        assert_eq!(slice_range(&edge_text, t_rec.range.selection), "LinkedNode");

        // `Player@6` jumps to `version 6` in `player.pojoc`.
        let imp_off = edge_text.find("Player@6").unwrap() + 1;
        let t_imp = definition_for_position(&edge_uri, &edge_text, imp_off, &defs, &HashMap::new()).unwrap();
        assert_eq!(t_imp.uri, player_uri);
        assert_eq!(slice_range(&player_text, t_imp.range.selection), "version 6");

        // `map<string, Payload>` in v3 resolves `Payload` at v2 (latest <= v3), not v1 or v5.
        let map_off = edge_text.find("control_map: map<string, Payload>").unwrap() + "control_map: map<string, ".len();
        let t_map = definition_for_position(&edge_uri, &edge_text, map_off, &defs, &HashMap::new()).unwrap();
        assert_eq!(slice_range(&edge_text, t_map.range.selection), "Payload");
        assert!(slice_range(&edge_text, t_map.range.full).contains("extends Payload@1"));

        // `~ u8_max -> u8_to_i64: i64` followed by `~ i64_max -> i64_to_f32: f32`: `->` must not break later lines.
        let i64_off = edge_text.find("~ i64_max ->").unwrap() + 3;
        let t_i64 = definition_for_position(&edge_uri, &edge_text, i64_off, &defs, &HashMap::new()).unwrap();
        assert_eq!(slice_range(&edge_text, t_i64.range.selection), "i64_max");

        // Comment reference returns None.
        let comment_off = edge_text.find("// Re-pin to Payload@2").unwrap() + 14;
        assert!(definition_for_position(&edge_uri, &edge_text, comment_off, &defs, &HashMap::new()).is_none());
    }

    #[test]
    fn handle_request_returns_location_link_or_scalar_location() {
        use crate::handle_request;
        use lsp_server::{Request, RequestId};

        let text = "schema T {\n  version 1 {\n    type Foo { x: i32 = 0 }\n    fields { f: Foo }\n  }\n}\n".to_string();
        let uri: Uri = "file:///req_test.pojoc".parse().unwrap();
        let tokens = Lexer::new(&text).tokenize().unwrap();
        let ast = Parser::new(tokens).parse_schema().unwrap();
        let mut docs = HashMap::new();
        docs.insert(
            uri.as_str().to_owned(),
            DocumentState { text, index: Default::default(), defs: DefIndex::build(&ast, "schema T {\n  version 1 {\n    type Foo { x: i32 = 0 }\n    fields { f: Foo }\n  }\n}\n"), last_resolved: None },
        );

        let params = GotoDefinitionParams {
            text_document_position_params: TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: Position { line: 3, character: 17 },
            },
            work_done_progress_params: Default::default(),
            partial_result_params: Default::default(),
        };

        let req_link = Request::new(RequestId::from(1), "textDocument/definition".into(), serde_json::to_value(&params).unwrap());
        let resp_link = handle_request(req_link, &docs, true).unwrap();
        let parsed_link: Option<GotoDefinitionResponse> = serde_json::from_value(resp_link.response_result.unwrap()).unwrap();
        match parsed_link {
            Some(GotoDefinitionResponse::Link(links)) => {
                assert_eq!(links.len(), 1);
                assert_eq!(links[0].target_uri, uri);
                assert_eq!(links[0].target_selection_range.start.line, 2);
                assert!(links[0].origin_selection_range.is_some());
            }
            other => panic!("expected LocationLink, got {other:?}"),
        }

        let req_scalar = Request::new(RequestId::from(2), "textDocument/definition".into(), serde_json::to_value(&params).unwrap());
        let resp_scalar = handle_request(req_scalar, &docs, false).unwrap();
        let parsed_scalar: Option<GotoDefinitionResponse> = serde_json::from_value(resp_scalar.response_result.unwrap()).unwrap();
        match parsed_scalar {
            Some(GotoDefinitionResponse::Scalar(loc)) => {
                assert_eq!(loc.uri, uri);
                assert_eq!(loc.range.start.line, 2);
            }
            other => panic!("expected Scalar Location, got {other:?}"),
        }
    }
}
