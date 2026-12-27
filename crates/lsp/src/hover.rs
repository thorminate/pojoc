use crate::completion::{BlockKind, DeclKind, SchemaIndex, Tok, cursor_in_line_comment, scan, tokenize_prefix};
use pojoc_compiler::core::types::TypeId;
use pojoc_compiler::schema::ast::TypeAst;
use pojoc_compiler::schema::ir::ir_types::{self, FieldIR, ResolvedConst, ResolvedSchema};
use pojoc_compiler::schema::render::{render_default_value, render_modifiers, render_type_ref, rust_type_to_schema};
use std::collections::HashMap;

enum HoverTarget {
    Schema,
    Decl(DeclKind, String),
    Field { owner: Option<String>, name: String },
    Variant { owner: String, name: String },
}

pub fn hover_for_position(
    text: &str,
    offset: usize,
    idx: &SchemaIndex,
    resolved: Option<&ResolvedSchema>,
) -> Option<(String, usize, usize)> {
    if cursor_in_line_comment(text, offset) {
        return None;
    }
    let (word, start, end) = word_at(text, offset)?;
    let state = scan(&tokenize_prefix(&text[..start]));
    let target = classify(&word, &state.pending, &state.stack, idx, resolved)?;
    Some((render_hover(target, idx, resolved)?, start, end))
}

pub(crate) fn word_at(text: &str, offset: usize) -> Option<(String, usize, usize)> {
    let off = text.floor_char_boundary(offset);
    let is_id = |c: char| c.is_alphanumeric() || c == '_';
    let start = text[..off].char_indices().rev().take_while(|&(_, c)| is_id(c)).last().map_or(off, |(i, _)| i);
    let end = text[off..].char_indices().take_while(|&(_, c)| is_id(c)).last().map_or(off, |(i, c)| off + i + c.len_utf8());
    (start != end).then(|| (text[start..end].into(), start, end))
}

fn classify(word: &str, pending: &[Tok], stack: &[BlockKind], idx: &SchemaIndex, resolved: Option<&ResolvedSchema>) -> Option<HoverTarget> {
    if let Some(Tok::Ident(k)) = pending.last() {
        match k.as_str() {
            "type" => return Some(HoverTarget::Decl(DeclKind::Type, word.into())),
            "enum" => return Some(HoverTarget::Decl(DeclKind::Enum, word.into())),
            "union" => return Some(HoverTarget::Decl(DeclKind::Union, word.into())),
            "bitset" => return Some(HoverTarget::Decl(DeclKind::Bitset, word.into())),
            "schema" => return Some(HoverTarget::Schema),
            _ => {}
        }
    }
    if let [.., Tok::Ident(owner), Tok::DoubleColon] = pending {
        return Some(HoverTarget::Variant { owner: owner.clone(), name: word.into() });
    }
    if !pending.contains(&Tok::Punct(':')) {
        match stack.last() {
            Some(BlockKind::TypeDef(o)) => {
                return Some(HoverTarget::Field { owner: Some(o.clone()), name: word.into() });
            }
            Some(BlockKind::Fields | BlockKind::Diff) => {
                return Some(HoverTarget::Field { owner: None, name: word.into() });
            }
            Some(BlockKind::EnumDef(o) | BlockKind::UnionDef(o) | BlockKind::BitsetDef(o)) => {
                return Some(HoverTarget::Variant { owner: o.clone(), name: word.into() });
            }
            _ => {}
        }
    }
    if let Some(&kind) = idx.decls.get(word) {
        return Some(HoverTarget::Decl(kind, word.into()));
    }
    if resolved.is_some_and(|r| r.types.types.keys().any(|id| id.name == word)) {
        return Some(HoverTarget::Decl(DeclKind::Type, word.into()));
    }
    idx.variant_docs.keys().find(|(_, v)| v == word).map(|(o, _)| HoverTarget::Variant { owner: o.clone(), name: word.into() })
}

fn latest<'a, V>(map: &'a HashMap<TypeId, V>, name: &str) -> Option<&'a V> {
    ir_types::latest_by_name(map).get(name).map(|(_, v)| *v)
}

fn render_hover(target: HoverTarget, idx: &SchemaIndex, resolved: Option<&ResolvedSchema>) -> Option<String> {
    match target {
        HoverTarget::Schema => resolved
            .and_then(|r| {
                let l = r.versions.last()?;
                Some(md_doc(&render_type_sig(&r.name_hint, &l.fields, &l.const_fields), &r.doc))
            })
            .or_else(|| doc_only(&idx.schema_doc)),
        HoverTarget::Decl(kind, name) => {
            if let Some(r) = resolved {
                match kind {
                    DeclKind::Type => {
                        if let Some(t) = latest(&r.types.types, &name) {
                            return Some(md_doc(&render_type_sig(&name, &t.fields, &t.const_fields), &t.doc));
                        }
                    }
                    DeclKind::Enum => {
                        return latest(&r.enums.enums, &name).map(|e| {
                            md_doc(
                                &render_block(&format!("enum {name}"), e.variants.iter().map(|v| format!("{} = {}", v.name, v.wire_value))),
                                &e.doc,
                            )
                        });
                    }
                    DeclKind::Union => {
                        return latest(&r.unions.unions, &name).map(|u| {
                            md_doc(
                                &render_block(
                                    &format!("union {name}"),
                                    u.variants.iter().map(|v| format!("{}: {}", v.name, render_type_ref(&v.payload))),
                                ),
                                &u.doc,
                            )
                        });
                    }
                    DeclKind::Bitset => {
                        return latest(&r.bitsets.bitsets, &name).map(|b| {
                            md_doc(
                                &render_block(
                                    &format!("bitset {name}"),
                                    b.variants.iter().filter(|v| !v.name.starts_with("__deprecated_")).map(|v| v.name.clone()),
                                ),
                                &b.doc,
                            )
                        });
                    }
                }
            }
            if kind == DeclKind::Type
                && let Some(fields) = idx.generic_field_asts.get(&name)
            {
                let ps = idx.generic_params.get(&name).map_or(&[][..], Vec::as_slice);
                let hdr = if ps.is_empty() { format!("type {name}") } else { format!("type {name}<{}>", ps.join(", ")) };
                let sig = render_block(
                    &hdr,
                    fields.iter().map(|(n, ty, lazy)| format!("{n}: {}{}", if *lazy { "lazy " } else { "" }, render_type_ast(ty))),
                );
                return Some(md_doc(&sig, idx.decl_docs.get(&name).map_or(&[], Vec::as_slice)));
            }
            idx.decl_docs.get(&name).and_then(|d| doc_only(d))
        }
        HoverTarget::Field { owner, name } => {
            if let Some(r) = resolved {
                let pair = match &owner {
                    Some(o) => latest(&r.types.types, o).map(|t| (&t.fields[..], &t.const_fields[..])),
                    None => r.versions.last().map(|l| (&l.fields[..], &l.const_fields[..])),
                };
                if let Some((fields, consts)) = pair {
                    if let Some(f) = fields.iter().find(|f| f.name == name) {
                        return Some(md_doc(&format!("{name}: {}{}", render_modifiers(f), render_type_ref(&f.ty)), &f.doc));
                    }
                    if let Some(c) = consts.iter().find(|c| c.name == name) {
                        return Some(md_doc(
                            &format!("const {name}: {} = {}", rust_type_to_schema(c.rust_type), render_default_value(&c.value)),
                            &c.doc,
                        ));
                    }
                }
            }
            if let Some(o) = &owner
                && let Some((_, ty, lazy)) = idx.generic_field_asts.get(o).and_then(|fs| fs.iter().find(|(n, ..)| n == &name))
            {
                let sig = format!("{name}: {}{}", if *lazy { "lazy " } else { "" }, render_type_ast(ty));
                return Some(md_doc(&sig, idx.field_docs.get(&(owner.clone(), name.clone())).map_or(&[], Vec::as_slice)));
            }
            idx.field_docs.get(&(owner, name)).and_then(|d| doc_only(d))
        }
        HoverTarget::Variant { owner, name } => {
            if let Some(r) = resolved {
                if let Some(v) = latest(&r.enums.enums, &owner).and_then(|e| e.variants.iter().find(|v| v.name == name)) {
                    return Some(md_doc(&format!("{owner}::{} = {}", v.name, v.wire_value), &v.doc));
                }
                if let Some(v) = latest(&r.unions.unions, &owner).and_then(|u| u.variants.iter().find(|v| v.name == name)) {
                    return Some(md_doc(&format!("{owner}::{}({})", v.name, render_type_ref(&v.payload)), &v.doc));
                }
                return latest(&r.bitsets.bitsets, &owner)
                    .and_then(|b| b.variants.iter().find(|v| v.name == name))
                    .map(|v| md_doc(&format!("{owner}::{}", v.name), &v.doc));
            }
            idx.variant_docs.get(&(owner, name)).and_then(|d| doc_only(d))
        }
    }
}

fn doc_only(doc: &[String]) -> Option<String> {
    (!doc.is_empty()).then(|| doc.join("\n"))
}
fn md_doc(sig: &str, doc: &[String]) -> String {
    if doc.is_empty() { format!("```pojoc\n{sig}\n```") } else { format!("```pojoc\n{sig}\n```\n\n---\n\n{}", doc.join("\n")) }
}
fn render_block(header: &str, items: impl IntoIterator<Item = String>) -> String {
    let mut lines = vec![format!("{header} {{")];
    lines.extend(items.into_iter().map(|s| format!("    {s},")));
    lines.push("}".into());
    lines.join("\n")
}
fn render_type_sig(name: &str, fields: &[FieldIR], consts: &[ResolvedConst]) -> String {
    render_block(
        &format!("type {name}"),
        consts
            .iter()
            .map(|c| format!("const {}: {} = {}", c.name, rust_type_to_schema(c.rust_type), render_default_value(&c.value)))
            .chain(fields.iter().map(|f| format!("{}: {}{}", f.name, render_modifiers(f), render_type_ref(&f.ty)))),
    )
}
fn render_type_ast(ty: &TypeAst) -> String {
    let join = |ts: &[TypeAst]| ts.iter().map(render_type_ast).collect::<Vec<_>>().join(", ");
    match ty {
        TypeAst::Named(n) => n.clone(),
        TypeAst::Generic(n, args, alias) => alias.clone().unwrap_or_else(|| format!("{n}<{}>", join(args))),
        TypeAst::Optional(t) => format!("{}?", render_type_ast(t)),
        TypeAst::Array(t) => format!("[{}]", render_type_ast(t)),
        TypeAst::FixedArray(t, n) => format!("[{}]({n})", render_type_ast(t)),
        TypeAst::DeltaArray(t) => format!("[{}](delta)", render_type_ast(t)),
        TypeAst::FixedDeltaArray(t, n) => format!("[{}](delta, {n})", render_type_ast(t)),
        TypeAst::FixedString(n) => format!("string({n})"),
        TypeAst::Map(k, v) => format!("map<{}, {}>", render_type_ast(k), render_type_ast(v)),
        TypeAst::FixedMap(k, v, n) => {
            format!("map<{}, {}>({n})", render_type_ast(k), render_type_ast(v))
        }
        TypeAst::Tuple(ts) => format!("({})", join(ts)),
        TypeAst::VFloat { min, max, step } => {
            format!("vfloat(min: {min}, max: {max}, step: {step})")
        }
        TypeAst::Imported { alias, version } => format!("{alias}@{version}"),
        TypeAst::Constrained { inner, min, max } => {
            let b = match (min, max) {
                (Some(a), Some(b)) => format!("min: {a}, max: {b}"),
                (Some(a), None) => format!("min: {a}"),
                (None, Some(b)) => format!("max: {b}"),
                _ => String::new(),
            };
            format!("{}({b})", render_type_ast(inner))
        }
        TypeAst::Interned(t) => format!("intern {}", render_type_ast(t)),
        TypeAst::Wildcard => "_".into(),
    }
}

#[rustfmt::skip]
#[cfg(test)]
mod tests {
    use super::*;
    use pojoc_compiler::schema::ir::analyzer::SchemaAnalyzer;
    use pojoc_compiler::schema::{Lexer, Parser};

    /// `text_with_cursor` must contain exactly one `|` marking the hover
    /// position, and must form a complete, analyzable schema once stripped.
    fn hover(text_with_cursor: &str) -> Option<String> {
        let offset = text_with_cursor
            .find('|')
            .expect("test input must contain a `|` cursor marker");
        let text: String = text_with_cursor.replacen('|', "", 1);

        let tokens = Lexer::new(&text).tokenize().expect("lex failed");
        let ast = Parser::new(tokens)
            .parse_schema()
            .unwrap_or_else(|e| panic!("test schema must parse cleanly: {e}\n{text}"));
        let idx = SchemaIndex::build(&ast);

        let mut analyzer = SchemaAnalyzer::new(&ast, HashMap::new());
        analyzer
            .run()
            .unwrap_or_else(|e| panic!("test schema must analyze cleanly: {e}\n{text}"));
        let resolved = analyzer
            .finish()
            .unwrap_or_else(|e| panic!("test schema must finish cleanly: {e}\n{text}"));

        hover_for_position(&text, offset, &idx, Some(&resolved)).map(|(md, _, _)| md)
    }

    #[test]
    fn hover_on_type_declaration_shows_fields_and_doc() {
        let md = hover(
            r#"
schema Test {
  version 1 {
    /// A small widget.
    type |Widget {
      /// The widget's name.
      name: string = "w"
    }
  }
}
"#,
        )
        .expect("expected hover");
        assert!(md.contains("type Widget {"), "{md}");
        assert!(md.contains("name: string"), "{md}");
        assert!(md.contains("A small widget."), "{md}");
    }

    #[test]
    fn hover_on_field_name_shows_its_own_doc_not_the_whole_type() {
        let md = hover(
            r#"
schema Test {
  version 1 {
    /// A small widget.
    type Widget {
      /// The widget's name.
      |name: string = "w"
    }
  }
}
"#,
        )
        .expect("expected hover");
        assert!(md.contains("name: string"), "{md}");
        assert!(md.contains("The widget's name."), "{md}");
        assert!(!md.contains("type Widget"), "{md}");
    }

    #[test]
    fn hover_on_const_field_shows_value_and_doc() {
        let md = hover(
            r#"
schema Test {
  version 1 {
    type Widget {
      /// Pi, to f64 precision.
      |pi: const f64 = 3.14
    }
  }
}
"#,
        )
        .expect("expected hover");
        assert!(md.contains("const pi: f64 = 3.14"), "{md}");
        assert!(md.contains("Pi, to f64 precision."), "{md}");
    }

    #[test]
    fn hover_on_field_type_reference_resolves_the_referenced_type() {
        let md = hover(
            r#"
schema Test {
  version 1 {
    /// Boundary values.
    enum Color {
      Red,
      Green,
    }
    type Widget {
      color: |Color = Color::Red
    }
  }
}
"#,
        )
        .expect("expected hover");
        assert!(md.contains("enum Color {"), "{md}");
        assert!(md.contains("Boundary values."), "{md}");
    }

    #[test]
    fn hover_on_enum_declaration_lists_variants() {
        let md = hover(
            r#"
schema Test {
  version 1 {
    /// Boundary values.
    enum |Color {
      Red,
      Green,
    }
  }
}
"#,
        )
        .expect("expected hover");
        assert!(md.contains("enum Color {"), "{md}");
        assert!(md.contains("Red = 1"), "{md}");
        assert!(md.contains("Green = 2"), "{md}");
        assert!(md.contains("Boundary values."), "{md}");
    }

    #[test]
    fn hover_on_enum_variant_declaration_shows_its_own_doc() {
        let md = hover(
            r#"
schema Test {
  version 1 {
    enum Color {
      /// The first color.
      |Red,
      Green,
    }
  }
}
"#,
        )
        .expect("expected hover");
        assert!(md.contains("Color::Red = 1"), "{md}");
        assert!(md.contains("The first color."), "{md}");
    }

    #[test]
    fn hover_on_enum_variant_access_resolves_owner_qualified() {
        let md = hover(
            r#"
schema Test {
  version 1 {
    enum Color {
      /// The first color.
      Red,
      Green,
    }
    type Widget {
      color: Color = Color::|Red
    }
  }
}
"#,
        )
        .expect("expected hover");
        assert!(md.contains("Color::Red = 1"), "{md}");
        assert!(md.contains("The first color."), "{md}");
    }

    #[test]
    fn hover_on_bitset_declaration_lists_flags() {
        let md = hover(
            r#"
schema Test {
  version 1 {
    /// Coarse permission flags.
    bitset |Flags {
      Read,
      Write,
    }
  }
}
"#,
        )
        .expect("expected hover");
        assert!(md.contains("bitset Flags {"), "{md}");
        assert!(md.contains("Read"), "{md}");
        assert!(md.contains("Write"), "{md}");
        assert!(md.contains("Coarse permission flags."), "{md}");
    }

    #[test]
    fn hover_on_union_declaration_lists_variants_with_payload() {
        let md = hover(
            r#"
schema Test {
  version 1 {
    type Payload {
      x: i32 = 0
    }
    /// Every action a player can take.
    union |Action {
      Move: Payload,
    }
  }
}
"#,
        )
        .expect("expected hover");
        assert!(md.contains("union Action {"), "{md}");
        assert!(md.contains("Move: Payload"), "{md}");
        assert!(md.contains("Every action a player can take."), "{md}");
    }

    #[test]
    fn hover_on_union_variant_declaration_shows_its_own_doc() {
        let md = hover(
            r#"
schema Test {
  version 1 {
    type Payload {
      x: i32 = 0
    }
    union Action {
      /// A move action.
      |Move: Payload,
    }
  }
}
"#,
        )
        .expect("expected hover");
        assert!(md.contains("Action::Move(Payload)"), "{md}");
        assert!(md.contains("A move action."), "{md}");
    }

    #[test]
    fn hover_on_root_field_resolves_against_root_struct() {
        let md = hover(
            r#"
schema Test {
  version 1 {
    type Widget {
      x: i32 = 0
    }
    fields {
      |root_widget: Widget
    }
  }
}
"#,
        )
        .expect("expected hover");
        assert!(md.contains("root_widget: Widget"), "{md}");
    }

    #[test]
    fn hover_on_unknown_identifier_returns_none() {
        // `true` here is a bool literal, not a declared name anywhere in
        // the schema — no type/field/variant matches it, so no hover.
        let md = hover(
            r#"
schema Test {
  version 1 {
    fields {
      x: bool = |true
    }
  }
}
"#,
        );
        assert!(md.is_none());
    }

    #[test]
    fn hover_on_generic_template_declaration_shows_abstract_shape() {
        // Box<T> itself is never a resolved TypeId, only its instantiations are
        let md = hover(
            r#"
schema Test {
  version 1 {
    /// A generic container.
    type |Box<T> {
      value: T
    }
    fields {
      b: Box<i32>
    }
  }
}
"#,
        )
        .expect("expected hover on the generic template's own declaration");
        assert!(md.contains("type Box<T> {"), "{md}");
        assert!(md.contains("value: T"), "{md}");
        assert!(md.contains("A generic container."), "{md}");
    }

    #[test]
    fn hover_on_generic_template_field_shows_its_type_param() {
        let md = hover(
            r#"
schema Test {
  version 1 {
    type Box<T> {
      /// The wrapped value.
      |value: T
    }
    fields {
      b: Box<i32>
    }
  }
}
"#,
        )
        .expect("expected hover on a generic template's own field");
        assert!(md.contains("value: T"), "{md}");
        assert!(md.contains("The wrapped value."), "{md}");
    }

    #[test]
    fn hover_on_generic_instantiation_reference_shows_template_shape() {
        // hovering at a use site can't know which instantiation is meant, shows the template
        let md = hover(
            r#"
schema Test {
  version 1 {
    /// A generic container.
    type Box<T> {
      value: T
    }
    fields {
      b: |Box<i32>
    }
  }
}
"#,
        )
        .expect("expected hover on a generic instantiation reference");
        assert!(md.contains("type Box<T> {"), "{md}");
        assert!(md.contains("A generic container."), "{md}");
    }

    #[test]
    fn hover_on_as_alias_resolves_the_monomorphized_type() {
        // as-alias only exists as a resolved TypeId, absent from every raw-AST name set
        let md = hover(
            r#"
schema Test {
  version 1 {
    type Box<T> {
      value: T
    }
    fields {
      b: Box<bool> as |FlagBox
    }
  }
}
"#,
        )
        .expect("expected hover on an `as Alias` monomorphization");
        assert!(md.contains("type FlagBox {"), "{md}");
        assert!(md.contains("value: bool"), "{md}");
    }

    #[test]
    fn hover_on_generic_field_added_via_extends_diff() {
        // extends-added fields must also show in the raw-AST fallback shape
        let md = hover(
            r#"
schema Test {
  version 1 {
    type Box<T> {
      value: T
    }
    fields {
      b: Box<i32>
    }
  }
  version 2 {
    type Box<T> extends Box<T>@1 {
      /// A human-readable tag.
      + |label: string = "unlabeled"
    }
  }
}
"#,
        )
        .expect("expected hover on a field added via extends diff");
        assert!(md.contains("label: string"), "{md}");
        assert!(md.contains("A human-readable tag."), "{md}");
    }

    #[test]
    fn word_at_handles_unicode_identifiers_without_panic() {
        let line = "  café_naïve: string";
        assert_eq!(
            word_at(line, 4).map(|(w, _, _)| w).as_deref(),
            Some("café_naïve")
        );
        // Mid-UTF-8-codepoint byte offset must floor cleanly without panicking.
        assert_eq!(
            word_at(line, 6).map(|(w, _, _)| w).as_deref(),
            Some("café_naïve")
        );
    }
}
