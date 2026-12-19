use crate::schema::ast::*;
use crate::schema::error::*;
use crate::schema::lexer::{Keyword, SpannedToken, Token};
use crate::schema::span::Span;
use std::collections::{HashMap, HashSet};

pub struct Parser {
    tokens: Vec<SpannedToken>,
    pos: usize,
}

impl Parser {
    pub fn new(tokens: Vec<SpannedToken>) -> Self {
        Parser { tokens, pos: 0 }
    }

    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .map(|t| &t.token)
            .unwrap_or(&Token::Eof)
    }

    fn peek_ahead(&self, n: usize) -> &Token {
        self.tokens
            .get(self.pos + n)
            .map(|t| &t.token)
            .unwrap_or(&Token::Eof)
    }

    fn current_line(&self) -> u32 {
        self.tokens.get(self.pos).map(|t| t.line).unwrap_or(0)
    }

    fn current_span(&self) -> Span {
        self.tokens
            .get(self.pos)
            .map(|t| t.span)
            .or_else(|| self.tokens.last().map(|t| t.span))
            .unwrap_or(Span::new(0, 0))
    }

    fn last_consumed_span(&self) -> Span {
        self.tokens
            .get(self.pos.saturating_sub(1))
            .map(|t| t.span)
            .unwrap_or_else(|| self.current_span())
    }

    /// call before advancing, so errors point at the offending token, not the next one
    fn here(&self) -> (Span, u32) {
        (self.current_span(), self.current_line())
    }

    fn advance(&mut self) -> Token {
        let tok = self
            .tokens
            .get(self.pos)
            .map(|t| t.token.clone())
            .unwrap_or(Token::Eof);
        if !matches!(tok, Token::Eof) {
            self.pos += 1;
        }
        tok
    }

    fn advance_spanned(&mut self) -> (Token, Span, u32) {
        let (span, line) = self.here();
        (self.advance(), span, line)
    }

    fn err_unexpected_at(
        &self,
        got: Token,
        expected: impl Into<String>,
        span: Span,
        line: u32,
    ) -> ParseError {
        ParseError::UnexpectedToken {
            got,
            expected: expected.into(),
            span,
            line,
        }
    }

    fn err_invalid_at(&self, message: impl Into<String>, span: Span, line: u32) -> ParseError {
        ParseError::InvalidSyntax {
            message: message.into(),
            span,
            line,
        }
    }

    /// for error sites built off peek() with no advance yet, current_span/line is already correct
    fn err_unexpected(&self, got: Token, expected: impl Into<String>) -> ParseError {
        self.err_unexpected_at(got, expected, self.current_span(), self.current_line())
    }

    fn err_invalid(&self, message: impl Into<String>) -> ParseError {
        self.err_invalid_at(message, self.current_span(), self.current_line())
    }

    fn expect(&mut self, want: Token, label: &'static str) -> Result<(), ParseError> {
        let (got, span, line) = self.advance_spanned();
        if got == want {
            Ok(())
        } else {
            Err(self.err_unexpected_at(got, label, span, line))
        }
    }

    fn expect_keyword(&mut self, kw: Keyword) -> Result<(), ParseError> {
        let (got, span, line) = self.advance_spanned();
        match &got {
            Token::Keyword(k) if *k == kw => Ok(()),
            _ => Err(self.err_unexpected_at(got, format!("`{kw}`"), span, line)),
        }
    }

    fn expect_ident(&mut self) -> Result<String, ParseError> {
        let (got, span, line) = self.advance_spanned();
        match got {
            Token::Identifier(s) => Ok(s.to_string()),
            _ => Err(self.err_unexpected_at(got, "identifier", span, line)),
        }
    }

    fn parse_doc_comments(&mut self) -> Vec<String> {
        let mut doc = Vec::new();
        while let Token::DocComment(s) = self.peek().clone() {
            self.advance();
            doc.push(s.to_string());
        }
        doc
    }

    /// skips past doc-comment tokens; used at dispatch points that switch on the token itself
    fn peek_significant(&self) -> Token {
        let mut i = self.pos;
        while matches!(
            self.tokens.get(i).map(|t| &t.token),
            Some(Token::DocComment(_))
        ) {
            i += 1;
        }
        self.tokens
            .get(i)
            .map(|t| t.token.clone())
            .unwrap_or(Token::Eof)
    }

    fn expect_number(&mut self) -> Result<i128, ParseError> {
        let (got, span, line) = self.advance_spanned();
        match got {
            Token::IntLiteral(s) => s.parse::<i128>().map_err(|_| {
                self.err_invalid_at(format!("Number too large or invalid: {}", s), span, line)
            }),
            _ => Err(self.err_unexpected_at(got, "number", span, line)),
        }
    }

    pub fn parse_schema(&mut self) -> Result<SchemaAst, ParseError> {
        let doc = self.parse_doc_comments();
        let (start_span, start_line) = self.here();
        // `import` is only valid inside the `schema { }` block, not before it —
        // callers used to other languages' file-scope imports hit this first
        if matches!(self.peek(), Token::Keyword(Keyword::Import)) {
            return Err(self.err_invalid(
                "`import` must be declared inside the `schema { }` block, e.g. `schema Foo { import \"other.pojoc\" as Other ... }`",
            ));
        }
        self.expect_keyword(Keyword::Schema)?;
        let name = self.expect_ident()?;
        self.expect(Token::LBrace, "'{'")?;

        let mut imports = Vec::new();
        let mut seen_aliases = HashSet::new();
        while matches!(self.peek(), Token::Keyword(Keyword::Import)) {
            let (imp_span, imp_line) = self.here();
            self.advance();

            let path = match self.advance_spanned() {
                (Token::StringLiteral(s), _, _) => s.to_string(),
                (got, span, line) => {
                    return Err(self.err_unexpected_at(got, "string path", span, line));
                }
            };

            self.expect_keyword(Keyword::As)?;
            let (alias_span, alias_line) = self.here();
            let alias = self.expect_ident()?;
            if !seen_aliases.insert(alias.clone()) {
                return Err(self.err_invalid_at(
                    format!("duplicate import alias `{alias}`"),
                    alias_span,
                    alias_line,
                ));
            }

            let span = imp_span.join(self.last_consumed_span());
            imports.push(ImportDeclAst {
                path,
                alias,
                span,
                line: imp_line,
            });
        }

        let mut versions: Vec<VersionAst> = Vec::new();
        let mut seen_versions = HashSet::new();

        while !matches!(self.peek(), Token::RBrace | Token::Eof) {
            let version_ast = self.parse_version(versions.is_empty())?;
            if !seen_versions.insert(version_ast.version) {
                return Err(self.err_invalid(format!("duplicate version: {}", version_ast.version)));
            }
            if let Some(prev) = versions.last()
                && version_ast.version <= prev.version
            {
                return Err(self.err_invalid_at(
                    format!(
                        "version {} must be greater than previous version {}",
                        version_ast.version, prev.version
                    ),
                    version_ast.span,
                    version_ast.line,
                ));
            }
            versions.push(version_ast);
        }

        self.expect(Token::RBrace, "'}'")?;
        if !matches!(self.peek(), Token::Eof) {
            let (got, span, line) = self.advance_spanned();
            return Err(self.err_unexpected_at(got, "end of file", span, line));
        }
        let span = start_span.join(self.last_consumed_span());
        Ok(SchemaAst {
            name,
            imports,
            versions,
            doc,
            span,
            line: start_line,
        })
    }

    fn parse_version(&mut self, is_first_version: bool) -> Result<VersionAst, ParseError> {
        let (start_span, start_line) = self.here();
        self.expect_keyword(Keyword::Version)?;
        let version = self.expect_number()?;
        self.expect(Token::LBrace, "'{'")?;

        let mut seen_sections: HashSet<&'static str> = HashSet::new();
        // type/enum/union/bitset share one namespace per version; resolve() picks one
        // by priority if names collide, so catch the collision here instead
        let mut seen_decl_names: HashMap<String, &'static str> = HashMap::new();
        let mut blocks = Vec::new();

        while !matches!(self.peek(), Token::RBrace | Token::Eof) {
            let (block_span, block_line) = self.here();
            let block = self.parse_version_block()?;

            match &block {
                VersionBlockAst::Fields(_) => {
                    if !seen_sections.insert("fields") {
                        return Err(self.err_invalid(format!(
                            "version {} has duplicate `fields` block",
                            version
                        )));
                    }
                    // only the first version may use `fields`; later ones use `diff`,
                    // otherwise fields would silently duplicate on top of the prior version
                    if !is_first_version {
                        return Err(self.err_invalid_at(
                            format!(
                                "version {} uses a `fields` block, but only the schema's first version may — later versions must use `diff {{ }}` to describe changes",
                                version
                            ),
                            block_span,
                            block_line,
                        ));
                    }
                }
                VersionBlockAst::Diff(_) => {
                    if !seen_sections.insert("diff") {
                        return Err(self.err_invalid(format!(
                            "version {} has duplicate `diff` block",
                            version
                        )));
                    }
                    // the first version has no prior version to diff against —
                    // it must declare its shape with `fields { }` instead
                    if is_first_version {
                        return Err(self.err_invalid_at(
                            format!(
                                "version {} uses a `diff` block, but the first version must use `fields {{ }}` — there's nothing to diff against yet",
                                version
                            ),
                            block_span,
                            block_line,
                        ));
                    }
                }
                VersionBlockAst::TypeDef(td) => {
                    self.check_decl_name_unique(&mut seen_decl_names, &td.name, "type", version)?;
                }
                VersionBlockAst::EnumDef(ed) => {
                    self.check_decl_name_unique(&mut seen_decl_names, ed.name(), "enum", version)?;
                }
                VersionBlockAst::UnionDef(ud) => {
                    self.check_decl_name_unique(&mut seen_decl_names, ud.name(), "union", version)?;
                }
                VersionBlockAst::BitsetDef(bd) => {
                    self.check_decl_name_unique(
                        &mut seen_decl_names,
                        bd.name(),
                        "bitset",
                        version,
                    )?;
                }
            }

            blocks.push(block);
        }

        self.expect(Token::RBrace, "'}'")?;
        let span = start_span.join(self.last_consumed_span());
        Ok(VersionAst {
            version,
            blocks,
            span,
            line: start_line,
        })
    }

    /// Records `name` as declared with kind `kind` ("type"/"enum"/"union"/"bitset")
    /// in this version. Errors if the name was already taken — possibly by a
    /// different kind, since they all share one namespace.
    fn check_decl_name_unique(
        &self,
        seen: &mut HashMap<String, &'static str>,
        name: &str,
        kind: &'static str,
        version: i128,
    ) -> Result<(), ParseError> {
        if let Some(existing_kind) = seen.insert(name.to_string(), kind) {
            return Err(self.err_invalid(format!(
                "version {} declares `{}` as a {}, but it's already defined as a {}",
                version, name, kind, existing_kind
            )));
        }
        Ok(())
    }

    fn parse_version_block(&mut self) -> Result<VersionBlockAst, ParseError> {
        match self.peek_significant() {
            Token::Keyword(Keyword::Enum) => Ok(VersionBlockAst::EnumDef(self.parse_enum_def()?)),
            Token::Keyword(Keyword::Union) => {
                Ok(VersionBlockAst::UnionDef(self.parse_union_def()?))
            }
            Token::Keyword(Keyword::Type) => Ok(VersionBlockAst::TypeDef(self.parse_type_def()?)),
            Token::Keyword(Keyword::Bitset) => {
                Ok(VersionBlockAst::BitsetDef(self.parse_bitset_def()?))
            }
            Token::Keyword(Keyword::Fields) => {
                Ok(VersionBlockAst::Fields(self.parse_fields_block()?))
            }
            Token::Keyword(Keyword::Diff) => Ok(VersionBlockAst::Diff(self.parse_diff_block()?)),
            got => Err(self.err_unexpected(got, "enum / union / type / fields / diff")),
        }
    }

    fn parse_generic_params(&mut self) -> Result<Vec<String>, ParseError> {
        if !matches!(self.peek(), Token::LAngle) {
            return Ok(Vec::new());
        }
        self.advance();
        let mut params = Vec::new();
        loop {
            let (name, span, line) = {
                let (span, line) = self.here();
                (self.expect_ident()?, span, line)
            };
            if params.contains(&name) {
                return Err(self.err_invalid_at(
                    format!("duplicate type parameter '{name}'"),
                    span,
                    line,
                ));
            }
            params.push(name);
            match self.peek() {
                Token::Comma => {
                    self.advance();
                }
                Token::RAngle => {
                    self.advance();
                    break;
                }
                got => return Err(self.err_unexpected(got.clone(), "',' or '>'")),
            }
        }
        Ok(params)
    }

    fn parse_generic_args(&mut self) -> Result<Vec<GenericArgAst>, ParseError> {
        if !matches!(self.peek(), Token::LAngle) {
            return Ok(Vec::new());
        }
        self.advance();
        let mut args = Vec::new();
        loop {
            if matches!(self.peek(), Token::Identifier(s) if s == "_") {
                self.advance();
                args.push(GenericArgAst::Wildcard);
            } else {
                args.push(GenericArgAst::Type(self.parse_type()?));
            }
            match self.peek() {
                Token::Comma => {
                    self.advance();
                }
                Token::RAngle => {
                    self.advance();
                    break;
                }
                got => return Err(self.err_unexpected(got.clone(), "',' or '>'")),
            }
        }
        Ok(args)
    }

    fn parse_type_def(&mut self) -> Result<TypeDefAst, ParseError> {
        let doc = self.parse_doc_comments();
        let (start_span, start_line) = self.here();
        self.expect_keyword(Keyword::Type)?;
        let name = self.expect_ident()?;
        let params = self.parse_generic_params()?;

        let extends = if matches!(self.peek(), Token::Keyword(Keyword::Extends)) {
            let (ext_span, ext_line) = self.here();
            self.advance();
            let parent_name = self.expect_ident()?;
            let args = self.parse_generic_args()?;
            self.expect(Token::At, "'@'")?;
            let version = self.expect_number()?;
            let span = ext_span.join(self.last_consumed_span());
            Some(ExtendsAst {
                name: parent_name,
                version,
                args,
                span,
                line: ext_line,
            })
        } else {
            None
        };

        self.expect(Token::LBrace, "'{'")?;
        let body = if extends.is_some() {
            TypeBody::Diff(self.parse_diff_ops()?)
        } else {
            TypeBody::Fields(self.parse_field_list()?)
        };
        self.expect(Token::RBrace, "'}'")?;

        let span = start_span.join(self.last_consumed_span());
        Ok(TypeDefAst {
            name,
            params,
            extends,
            body,
            doc,
            span,
            line: start_line,
        })
    }

    fn parse_enum_def(&mut self) -> Result<EnumDefAst, ParseError> {
        let doc = self.parse_doc_comments();
        let (start_span, start_line) = self.here();
        self.expect_keyword(Keyword::Enum)?;
        let name = self.expect_ident()?;

        if matches!(self.peek(), Token::Keyword(Keyword::Extends)) {
            let (ext_span, ext_line) = self.here();
            self.advance();
            let base_name = self.expect_ident()?;
            self.expect(Token::At, "'@'")?;
            let base_version = self.expect_number()?;
            let base_span = ext_span.join(self.last_consumed_span());
            let base = ExtendsAst {
                name: base_name,
                version: base_version,
                args: Vec::new(),
                span: base_span,
                line: ext_line,
            };

            self.expect(Token::LBrace, "'{'")?;
            let ops = self.parse_enum_ops()?;
            self.expect(Token::RBrace, "'}'")?;

            let span = start_span.join(self.last_consumed_span());
            return Ok(EnumDefAst::Extension {
                name,
                base,
                ops,
                doc,
                span,
                line: start_line,
            });
        }

        self.expect(Token::LBrace, "'{'")?;
        let mut variants = Vec::new();
        let mut seen = HashSet::new();
        while matches!(self.peek(), Token::Identifier(_) | Token::DocComment(_)) {
            let variant_doc = self.parse_doc_comments();
            let (v_span, v_line) = self.here();
            let variant = self.expect_ident()?;
            if !seen.insert(variant.clone()) {
                return Err(self.err_invalid(format!("duplicate enum variant `{}`", variant)));
            }
            if matches!(self.peek(), Token::Comma) {
                self.advance();
            }
            variants.push(EnumVariantNode {
                name: variant,
                doc: variant_doc,
                span: v_span,
                line: v_line,
            });
        }
        self.expect(Token::RBrace, "'}'")?;
        let span = start_span.join(self.last_consumed_span());
        Ok(EnumDefAst::Definition {
            name,
            variants,
            doc,
            span,
            line: start_line,
        })
    }

    fn parse_enum_ops(&mut self) -> Result<Vec<EnumVariantOpAst>, ParseError> {
        let mut ops = Vec::new();
        let mut seen = HashSet::new();
        while !matches!(self.peek(), Token::RBrace | Token::Eof) {
            let doc = self.parse_doc_comments();
            let (op_span, op_line) = self.here();
            let op = match self.peek().clone() {
                Token::Plus => {
                    self.advance();
                    let name = self.expect_ident()?;
                    if matches!(self.peek(), Token::Comma) { self.advance(); }
                    EnumVariantOpAst::Add { name, doc, span: op_span.join(self.last_consumed_span()), line: op_line }
                }
                Token::Tilde => {
                    self.advance();
                    let from = self.expect_ident()?;
                    self.expect(Token::Arrow, "'->'")?;
                    let to = self.expect_ident()?;
                    if matches!(self.peek(), Token::Comma) { self.advance(); }
                    EnumVariantOpAst::Rename { from, to, span: op_span.join(self.last_consumed_span()), line: op_line }
                }
                Token::Minus => return Err(self.err_invalid(
                    "enum variants cannot be removed — removing a variant makes old wire values undecodable",
                )),
                got => return Err(self.err_unexpected(got, "+ (add) or ~ (rename) in enum extension")),
            };

            let key = match &op {
                EnumVariantOpAst::Add { name, .. } => name.clone(),
                EnumVariantOpAst::Rename { from, .. } => from.clone(),
            };
            if !seen.insert(key.clone()) {
                return Err(self.err_invalid(format!(
                    "variant `{}` appears more than once in enum ops",
                    key
                )));
            }
            ops.push(op);
        }
        Ok(ops)
    }

    fn parse_bitset_def(&mut self) -> Result<BitsetDefAst, ParseError> {
        let doc = self.parse_doc_comments();
        let (start_span, start_line) = self.here();
        self.expect_keyword(Keyword::Bitset)?;
        let name = self.expect_ident()?;

        if matches!(self.peek(), Token::Keyword(Keyword::Extends)) {
            let (ext_span, ext_line) = self.here();
            self.advance();
            let base_name = self.expect_ident()?;
            self.expect(Token::At, "'@'")?;
            let base_version = self.expect_number()?;
            let base_span = ext_span.join(self.last_consumed_span());
            let base = ExtendsAst {
                name: base_name,
                version: base_version,
                args: Vec::new(),
                span: base_span,
                line: ext_line,
            };

            self.expect(Token::LBrace, "'{'")?;
            let ops = self.parse_bitset_ops()?;
            self.expect(Token::RBrace, "'}'")?;

            let span = start_span.join(self.last_consumed_span());
            return Ok(BitsetDefAst::Extension {
                name,
                base,
                ops,
                doc,
                span,
                line: start_line,
            });
        }

        self.expect(Token::LBrace, "'{'")?;
        let mut variants = Vec::new();
        let mut seen = HashSet::new();

        while matches!(self.peek(), Token::Identifier(_) | Token::DocComment(_)) {
            let variant_doc = self.parse_doc_comments();
            let (v_span, v_line) = self.here();
            let v = self.expect_ident()?;
            if !seen.insert(v.clone()) {
                return Err(self.err_invalid(format!("duplicate bitset variant `{}`", v)));
            }
            if matches!(self.peek(), Token::Comma) {
                self.advance();
            }
            variants.push(BitsetVariantNode {
                name: v,
                doc: variant_doc,
                span: v_span,
                line: v_line,
            });
        }

        self.expect(Token::RBrace, "'}'")?;

        if variants.is_empty() {
            return Err(
                self.err_invalid(format!("bitset `{}` must have at least one variant", name))
            );
        }
        if variants.len() > 32 {
            return Err(self.err_invalid(format!("bitset `{}` exceeds 32 variants", name)));
        }

        let span = start_span.join(self.last_consumed_span());
        Ok(BitsetDefAst::Definition {
            name,
            variants,
            doc,
            span,
            line: start_line,
        })
    }

    fn parse_bitset_ops(&mut self) -> Result<Vec<BitsetOpAst>, ParseError> {
        let mut ops = Vec::new();
        let mut seen = HashSet::new();

        while !matches!(self.peek(), Token::RBrace | Token::Eof) {
            let doc = self.parse_doc_comments();
            let (op_span, op_line) = self.here();
            let op = match self.peek().clone() {
                Token::Plus => {
                    self.advance();
                    let name = self.expect_ident()?;
                    if matches!(self.peek(), Token::Comma) {
                        self.advance();
                    }
                    BitsetOpAst::Add {
                        name,
                        doc,
                        span: op_span.join(self.last_consumed_span()),
                        line: op_line,
                    }
                }
                Token::Minus => {
                    self.advance();
                    let name = self.expect_ident()?;
                    if matches!(self.peek(), Token::Comma) {
                        self.advance();
                    }
                    BitsetOpAst::Remove {
                        name,
                        span: op_span.join(self.last_consumed_span()),
                        line: op_line,
                    }
                }
                got => {
                    return Err(
                        self.err_unexpected(got, "+ (add) or - (remove) in bitset extension")
                    );
                }
            };

            let key = match &op {
                BitsetOpAst::Add { name, .. } => name.clone(),
                BitsetOpAst::Remove { name, .. } => name.clone(),
            };
            if !seen.insert(key.clone()) {
                return Err(self.err_invalid(format!(
                    "variant `{}` appears more than once in bitset ops",
                    key
                )));
            }
            ops.push(op);
        }
        Ok(ops)
    }

    fn parse_union_def(&mut self) -> Result<UnionDefAst, ParseError> {
        let doc = self.parse_doc_comments();
        let (start_span, start_line) = self.here();
        self.expect_keyword(Keyword::Union)?;
        let name = self.expect_ident()?;

        if matches!(self.peek(), Token::Keyword(Keyword::Extends)) {
            let (ext_span, ext_line) = self.here();
            self.advance();
            let base_name = self.expect_ident()?;
            self.expect(Token::At, "'@'")?;
            let base_version = self.expect_number()?;
            let base_span = ext_span.join(self.last_consumed_span());
            let base = ExtendsAst {
                name: base_name,
                version: base_version,
                args: Vec::new(),
                span: base_span,
                line: ext_line,
            };

            self.expect(Token::LBrace, "'{'")?;
            let ops = self.parse_union_ops()?;
            self.expect(Token::RBrace, "'}'")?;

            let span = start_span.join(self.last_consumed_span());
            return Ok(UnionDefAst::Extension {
                name,
                base,
                ops,
                doc,
                span,
                line: start_line,
            });
        }

        self.expect(Token::LBrace, "'{'")?;
        let mut variants = Vec::new();
        let mut seen = HashSet::new();

        while matches!(self.peek(), Token::Identifier(_) | Token::DocComment(_)) {
            let variant_doc = self.parse_doc_comments();
            let (v_span, v_line) = self.here();
            let variant_name = self.expect_ident()?;
            if !seen.insert(variant_name.clone()) {
                return Err(self.err_invalid(format!("duplicate union variant `{}`", variant_name)));
            }

            self.expect(Token::Colon, "':'")?;
            let payload_ty = self.parse_type()?;

            if matches!(self.peek(), Token::Comma) {
                self.advance();
            }

            let span = v_span.join(self.last_consumed_span());
            variants.push(UnionVariantAst {
                name: variant_name,
                payload_ty,
                doc: variant_doc,
                span,
                line: v_line,
            });
        }

        self.expect(Token::RBrace, "'}'")?;

        if variants.is_empty() {
            return Err(
                self.err_invalid(format!("union `{}` must have at least one variant", name))
            );
        }

        let span = start_span.join(self.last_consumed_span());
        Ok(UnionDefAst::Definition {
            name,
            variants,
            doc,
            span,
            line: start_line,
        })
    }

    fn parse_union_ops(&mut self) -> Result<Vec<UnionVariantOpAst>, ParseError> {
        let mut ops = Vec::new();
        let mut seen = HashSet::new();

        while !matches!(self.peek(), Token::RBrace | Token::Eof) {
            let doc = self.parse_doc_comments();
            let (op_span, op_line) = self.here();
            match self.peek().clone() {
                Token::Plus => {
                    self.advance();
                    let name = self.expect_ident()?;
                    self.expect(Token::Colon, "':'")?;
                    let payload_ty = self.parse_type()?;

                    if matches!(self.peek(), Token::Comma) {
                        self.advance();
                    }

                    if !seen.insert(name.clone()) {
                        return Err(self.err_invalid(format!(
                            "variant `{}` appears more than once in union ops",
                            name
                        )));
                    }

                    ops.push(UnionVariantOpAst::Add {
                        name,
                        payload_ty,
                        doc,
                        span: op_span.join(self.last_consumed_span()),
                        line: op_line,
                    });
                }
                Token::Tilde => {
                    self.advance();
                    let from = self.expect_ident()?;
                    self.expect(Token::Arrow, "'->'")?;
                    let to = self.expect_ident()?;
                    if matches!(self.peek(), Token::Comma) {
                        self.advance();
                    }

                    if !seen.insert(from.clone()) {
                        return Err(self.err_invalid(format!(
                            "variant `{}` appears more than once in union ops",
                            from
                        )));
                    }

                    ops.push(UnionVariantOpAst::Rename {
                        from,
                        to,
                        span: op_span.join(self.last_consumed_span()),
                        line: op_line,
                    });
                }
                Token::Minus => {
                    return Err(self.err_invalid("union variants cannot be removed — removing a variant makes old wire values undecodable"));
                }
                got => {
                    return Err(
                        self.err_unexpected(got, "+ (add) or ~ (rename) in union extension")
                    );
                }
            }
        }

        Ok(ops)
    }

    fn parse_fields_block(&mut self) -> Result<FieldsAst, ParseError> {
        self.expect_keyword(Keyword::Fields)?;
        self.expect(Token::LBrace, "'{'")?;
        let fields = self.parse_field_list()?;
        self.expect(Token::RBrace, "'}'")?;
        Ok(fields)
    }

    /// consumes a field's modifier prefix, which is canonically `seekable lazy`.
    /// the reverse order is rejected so a field's modifiers always render one way.
    fn parse_field_modifiers(&mut self) -> Result<(bool, bool), ParseError> {
        let seekable = matches!(self.peek(), Token::Keyword(Keyword::Seekable));
        if seekable {
            self.advance();
        }
        let lazy = matches!(self.peek(), Token::Keyword(Keyword::Lazy));
        if lazy {
            self.advance();
        }
        if matches!(self.peek(), Token::Keyword(Keyword::Seekable)) {
            return Err(self.err_invalid("`seekable` must come before `lazy`"));
        }
        Ok((seekable, lazy))
    }

    /// called just after consuming `const`, which admits no other modifier
    fn reject_const_modifiers(&mut self) -> Result<(), ParseError> {
        match self.peek() {
            Token::Keyword(k @ (Keyword::Lazy | Keyword::Seekable)) => {
                let k = k.to_string();
                Err(self.err_invalid(format!("a field cannot be both `const` and `{k}`")))
            }
            _ => Ok(()),
        }
    }

    fn parse_field_list(&mut self) -> Result<FieldsAst, ParseError> {
        let mut fields = Vec::new();
        let mut const_fields = Vec::new();
        let mut seen_names: HashSet<String> = HashSet::new();

        while matches!(self.peek(), Token::Identifier(_) | Token::DocComment(_)) {
            let doc = self.parse_doc_comments();
            let (start_span, start_line) = self.here();
            let name = self.expect_ident()?;
            if !seen_names.insert(name.clone()) {
                return Err(self.err_invalid(format!("field '{}' is defined twice", name)));
            }
            self.expect(Token::Colon, "':'")?;

            let is_const = matches!(self.peek(), Token::Keyword(Keyword::Const));

            if is_const {
                self.advance();
                self.reject_const_modifiers()?;
                let ty = self.parse_type()?;
                self.expect(Token::Equals, "'='")?;
                let value = self.parse_default()?;
                let span = start_span.join(self.last_consumed_span());
                const_fields.push(ConstFieldAst {
                    name,
                    ty,
                    value,
                    doc,
                    span,
                    line: start_line,
                });
            } else {
                let (seekable, lazy) = self.parse_field_modifiers()?;
                let ty = self.parse_type()?;
                let default = if matches!(self.peek(), Token::Equals) {
                    self.advance();
                    Some(self.parse_default()?)
                } else {
                    None
                };
                let span = start_span.join(self.last_consumed_span());
                fields.push(FieldAst {
                    name,
                    ty,
                    default,
                    lazy,
                    seekable,
                    doc,
                    span,
                    line: start_line,
                });
            }
        }
        Ok(FieldsAst {
            fields,
            const_fields,
        })
    }

    fn parse_type(&mut self) -> Result<TypeAst, ParseError> {
        let mut base = match self.peek().clone() {
            // `intern` is a type-level prefix, not a field-position-only
            // keyword — recognized here so it composes wherever a type is
            // parsed: array/map elements, tuple elements, generic args, and
            // (via the field-position call into `parse_type`) plain fields.
            // Semantic validity (must wrap a bare `string`) is checked once
            // the inner type is resolved, in the analyzer.
            Token::Keyword(Keyword::Intern) => {
                self.advance();
                let inner = self.parse_type()?;
                TypeAst::Interned(Box::new(inner))
            }
            Token::LBracket => {
                self.advance();
                let inner = self.parse_type()?;
                self.expect(Token::RBracket, "']'")?;
                TypeAst::Array(Box::new(inner))
            }
            Token::Identifier(_) => {
                let name = self.expect_ident()?;

                if matches!(self.peek(), Token::At) {
                    self.advance(); // consume @
                    let version = self.expect_number()?;
                    TypeAst::Imported {
                        alias: name,
                        version,
                    }
                } else if name == "vfloat" {
                    self.parse_vfloat_params()?
                } else if name == "map" {
                    self.expect(Token::LAngle, "'<'")?;
                    let k = self.parse_type()?;
                    self.expect(Token::Comma, "','")?;
                    let v = self.parse_type()?;
                    self.expect(Token::RAngle, "'>'")?;
                    TypeAst::Map(Box::new(k), Box::new(v))
                } else if matches!(self.peek(), Token::LAngle) {
                    self.advance();
                    let mut args = vec![self.parse_type()?];
                    while matches!(self.peek(), Token::Comma) {
                        self.advance();
                        args.push(self.parse_type()?);
                    }
                    self.expect(Token::RAngle, "'>'")?;
                    let alias = if matches!(self.peek(), Token::Keyword(Keyword::As)) {
                        self.advance();
                        Some(self.expect_ident()?)
                    } else {
                        None
                    };
                    TypeAst::Generic(name, args, alias)
                } else {
                    TypeAst::Named(name)
                }
            }
            Token::LParen => {
                self.advance();
                let mut elements = Vec::new();

                loop {
                    elements.push(self.parse_type()?);
                    match self.peek().clone() {
                        Token::Comma => {
                            self.advance();
                        }
                        Token::RParen => {
                            self.advance();
                            break;
                        }
                        got => return Err(self.err_unexpected(got, "',' or ')'")),
                    }
                }

                if elements.len() < 2 {
                    return Err(self.err_invalid("tuple must have at least 2 elements"));
                }

                TypeAst::Tuple(elements)
            }

            got => return Err(self.err_unexpected(got, "type name or '['")),
        };

        if matches!(self.peek(), Token::LParen)
            && matches!(self.peek_ahead(1), Token::Identifier(s) if s == "min" || s == "max")
        {
            base = self.parse_constraint_suffix(base)?;
        }

        if matches!(self.peek(), Token::LParen) {
            self.advance();

            if matches!(self.peek(), Token::Keyword(Keyword::Delta)) {
                self.advance();

                let fixed_len = if matches!(self.peek(), Token::Comma) {
                    self.advance();
                    let (n_span, n_line) = self.here();
                    let raw = self.expect_number()?;
                    let n = usize::try_from(raw).map_err(|_| {
                        self.err_invalid_at(
                            format!("fixed size `{raw}` is out of range"),
                            n_span,
                            n_line,
                        )
                    })?;
                    Some(n)
                } else {
                    None
                };

                self.expect(Token::RParen, "')'")?;

                base = match base {
                    TypeAst::Array(inner) => match fixed_len {
                        Some(n) => TypeAst::FixedDeltaArray(inner, n),
                        None => TypeAst::DeltaArray(inner),
                    },
                    other => {
                        return Err(self.err_invalid(format!(
                            "`(delta)` is only valid on integer arrays, not `{:?}`",
                            other
                        )));
                    }
                };
            } else {
                let (n_span, n_line) = self.here();
                let raw = self.expect_number()?;
                let n = usize::try_from(raw).map_err(|_| {
                    self.err_invalid_at(
                        format!("fixed size `{raw}` is out of range"),
                        n_span,
                        n_line,
                    )
                })?;

                if matches!(self.peek(), Token::Comma) {
                    return Err(
                        self.err_invalid("unexpected `,` after size; did you mean `(delta, N)`?")
                    );
                }

                self.expect(Token::RParen, "')'")?;

                base =
                    match base {
                        TypeAst::Array(inner) => TypeAst::FixedArray(inner, n),
                        TypeAst::Named(ref name) if name == "string" || name == "str" => {
                            TypeAst::FixedString(n)
                        }
                        TypeAst::Map(k, v) => TypeAst::FixedMap(k, v, n),
                        other => return Err(self.err_invalid(format!(
                            "`(N)` suffix is only valid on arrays, maps and `string`, not `{:?}`",
                            other
                        ))),
                    };
            }
        }

        if matches!(self.peek(), Token::QuestionMark) {
            self.advance();
            base = TypeAst::Optional(Box::new(base));
        }

        Ok(base)
    }

    fn parse_diff_block(&mut self) -> Result<Vec<DiffAst>, ParseError> {
        self.expect_keyword(Keyword::Diff)?;
        self.expect(Token::LBrace, "'{'")?;
        let ops = self.parse_diff_ops()?;
        self.expect(Token::RBrace, "'}'")?;
        Ok(ops)
    }

    fn parse_diff_ops(&mut self) -> Result<Vec<DiffAst>, ParseError> {
        let mut ops = Vec::new();
        let mut seen = HashSet::new();

        loop {
            let doc = self.parse_doc_comments();
            match self.peek().clone() {
                Token::RBrace | Token::Eof => break,
                Token::Plus => {
                    let op = self.parse_diff_add(doc)?;
                    let name = match &op {
                        DiffAst::Add { field } => &field.name,
                        DiffAst::AddConst { field } => &field.name,
                        _ => unreachable!(),
                    };
                    if !seen.insert(name.clone()) {
                        return Err(self.err_invalid(format!(
                            "field `{}` has multiple diff operations",
                            name
                        )));
                    }
                    ops.push(op);
                }
                Token::Minus => {
                    let op = self.parse_diff_remove()?;
                    let name = match &op {
                        DiffAst::Remove { name, .. } => name,
                        _ => unreachable!(),
                    };
                    if !seen.insert(name.clone()) {
                        return Err(self.err_invalid(format!(
                            "field `{}` has multiple diff operations",
                            name
                        )));
                    }
                    ops.push(op);
                }
                Token::Tilde => {
                    let op = self.parse_diff_tilde()?;
                    let name = match &op {
                        DiffAst::Rename { from, .. }
                        | DiffAst::Transform { from, .. }
                        | DiffAst::TransformConst { from, .. } => from,
                        DiffAst::UpdateType { name, .. } | DiffAst::UpdateConst { name, .. } => {
                            name
                        }
                        _ => unreachable!(),
                    };
                    if !seen.insert(name.clone()) {
                        return Err(self.err_invalid(format!(
                            "field `{}` has multiple diff operations",
                            name
                        )));
                    }
                    ops.push(op);
                }
                got => return Err(self.err_unexpected(got, "+ / - / ~")),
            }
        }

        Ok(ops)
    }

    fn parse_diff_add(&mut self, doc: Vec<String>) -> Result<DiffAst, ParseError> {
        let (start_span, start_line) = self.here();
        self.advance();
        let name = self.expect_ident()?;
        self.expect(Token::Colon, "':'")?;

        let is_const = matches!(self.peek(), Token::Keyword(Keyword::Const));

        if is_const {
            self.advance();
            self.reject_const_modifiers()?;
            let ty = self.parse_type()?;
            self.expect(Token::Equals, "'='")?;
            let value = self.parse_default()?;
            Ok(DiffAst::AddConst {
                field: ConstFieldAst {
                    name,
                    ty,
                    value,
                    doc,
                    span: start_span.join(self.last_consumed_span()),
                    line: start_line,
                },
            })
        } else {
            let (seekable, lazy) = self.parse_field_modifiers()?;
            let ty = self.parse_type()?;
            let default = if matches!(self.peek(), Token::Equals) {
                self.advance();
                Some(self.parse_default()?)
            } else {
                None
            };
            Ok(DiffAst::Add {
                field: FieldAst {
                    name,
                    ty,
                    default,
                    lazy,
                    seekable,
                    doc,
                    span: start_span.join(self.last_consumed_span()),
                    line: start_line,
                },
            })
        }
    }

    fn parse_diff_remove(&mut self) -> Result<DiffAst, ParseError> {
        let (start_span, start_line) = self.here();
        self.advance();
        let name = self.expect_ident()?;
        Ok(DiffAst::Remove {
            name,
            span: start_span.join(self.last_consumed_span()),
            line: start_line,
        })
    }

    fn parse_diff_tilde(&mut self) -> Result<DiffAst, ParseError> {
        let (start_span, start_line) = self.here();
        self.advance();

        let from = self.expect_ident()?;

        let mut rename_to: Option<String> = None;
        let mut ty: Option<TypeAst> = None;
        let mut lazy = false;
        let mut seekable = false;

        if matches!(self.peek(), Token::Arrow) {
            self.advance();
            rename_to = Some(self.expect_ident()?);
        }

        if matches!(self.peek(), Token::Colon) {
            self.advance();

            if matches!(self.peek(), Token::Keyword(Keyword::Const)) {
                self.advance();
                let ty = self.parse_type()?;
                self.expect(Token::Equals, "'='")?;
                let value = self.parse_default()?;
                return Ok(match rename_to {
                    Some(to) => DiffAst::TransformConst {
                        from,
                        to,
                        ty,
                        value,
                        span: start_span.join(self.last_consumed_span()),
                        line: start_line,
                    },
                    None => DiffAst::UpdateConst {
                        name: from,
                        ty,
                        value,
                        span: start_span.join(self.last_consumed_span()),
                        line: start_line,
                    },
                });
            }

            (seekable, lazy) = self.parse_field_modifiers()?;
            ty = Some(self.parse_type()?);
        }

        match (rename_to, ty) {
            (Some(to), Some(ty)) => Ok(DiffAst::Transform {
                from,
                to,
                ty: Some(ty),
                lazy,
                seekable,
                span: start_span.join(self.last_consumed_span()),
                line: start_line,
            }),
            (Some(to), None) => Ok(DiffAst::Rename {
                from,
                to,
                span: start_span.join(self.last_consumed_span()),
                line: start_line,
            }),
            (None, Some(ty)) => Ok(DiffAst::UpdateType {
                name: from,
                ty,
                lazy,
                seekable,
                span: start_span.join(self.last_consumed_span()),
                line: start_line,
            }),
            (None, None) => Err(self.err_unexpected(self.peek().clone(), "->, : or combination")),
        }
    }

    /// Parses a trailing `(min: .., max: ..)` validation-constraint suffix
    /// and wraps `base` in it. Mirrors `parse_vfloat_params`'s `Ident: value`
    /// shape but only accepts `min`/`max` (no `step`) and applies as a
    /// generic postfix on any already-parsed base type, not a dedicated
    /// leading keyword like `vfloat`.
    fn parse_constraint_suffix(&mut self, base: TypeAst) -> Result<TypeAst, ParseError> {
        if matches!(base, TypeAst::VFloat { .. } | TypeAst::Constrained { .. }) {
            return Err(self.err_invalid(
                "cannot combine a validation constraint with `vfloat`'s own min/max, or stack two constraint suffixes",
            ));
        }
        // Whether `base` is actually a number/array/map/string (as opposed to
        // e.g. a struct or enum name, which the parser can't tell apart from
        // a numeric scalar name yet) is validated later in the analyzer,
        // once type resolution knows what `base` actually refers to.

        self.expect(Token::LParen, "'('")?;

        let mut min: Option<f64> = None;
        let mut max: Option<f64> = None;

        while !matches!(self.peek(), Token::RParen | Token::Eof) {
            let key = self.expect_ident()?;
            self.expect(Token::Colon, "':'")?;
            let value = self.parse_vfloat_number()?;

            let slot = match key.as_str() {
                "min" => &mut min,
                "max" => &mut max,
                other => {
                    return Err(self.err_invalid(format!(
                        "unknown constraint parameter `{}` (expected `min` or `max`)",
                        other
                    )));
                }
            };

            if slot.replace(value).is_some() {
                return Err(self.err_invalid(format!("duplicate `{}` in constraint", key)));
            }

            if matches!(self.peek(), Token::Comma) {
                self.advance();
            }
        }

        self.expect(Token::RParen, "')'")?;

        if min.is_none() && max.is_none() {
            return Err(self.err_invalid("constraint requires at least one of `min` or `max`"));
        }
        if let (Some(mn), Some(mx)) = (min, max)
            && mn > mx
        {
            return Err(
                self.err_invalid(format!("constraint min ({mn}) is greater than max ({mx})"))
            );
        }

        Ok(TypeAst::Constrained {
            inner: Box::new(base),
            min,
            max,
        })
    }

    fn parse_vfloat_params(&mut self) -> Result<TypeAst, ParseError> {
        self.expect(Token::LParen, "'('")?;

        let mut min: Option<f64> = None;
        let mut max: Option<f64> = None;
        let mut step: Option<f64> = None;

        while !matches!(self.peek(), Token::RParen | Token::Eof) {
            let key = self.expect_ident()?;
            self.expect(Token::Colon, "':'")?;
            let value = self.parse_vfloat_number()?;

            let slot = match key.as_str() {
                "min" => &mut min,
                "max" => &mut max,
                "step" => &mut step,
                other => {
                    return Err(self.err_invalid(format!(
                        "unknown vfloat parameter `{}` (expected `min`, `max`, or `step`)",
                        other
                    )));
                }
            };

            if slot.replace(value).is_some() {
                return Err(self.err_invalid(format!("duplicate `{}` in vfloat", key)));
            }

            if matches!(self.peek(), Token::Comma) {
                self.advance();
            }
        }

        self.expect(Token::RParen, "')'")?;

        match (min, max, step) {
            (Some(min), Some(max), Some(step)) => Ok(TypeAst::VFloat { min, max, step }),
            _ => Err(self.err_invalid("vfloat requires `min`, `max`, and `step`")),
        }
    }

    fn parse_vfloat_number(&mut self) -> Result<f64, ParseError> {
        let negative = if matches!(self.peek(), Token::Minus) {
            self.advance();
            true
        } else {
            false
        };

        let (span, line) = self.here();
        let val = match self.advance() {
            Token::FloatLiteral(f) => f.parse::<f64>().map_err(|_| {
                self.err_invalid_at(format!("Invalid float literal context: {}", f), span, line)
            })?,
            Token::IntLiteral(n) => n.parse::<f64>().map_err(|_| {
                self.err_invalid_at(
                    format!("Invalid number context for float translation: {}", n),
                    span,
                    line,
                )
            })?,
            got => return Err(self.err_unexpected_at(got, "number", span, line)),
        };

        Ok(if negative { -val } else { val })
    }

    fn parse_default(&mut self) -> Result<DefaultValueAst, ParseError> {
        match self.peek().clone() {
            Token::Keyword(Keyword::True) => {
                self.advance();
                Ok(DefaultValueAst::Bool(true))
            }
            Token::Keyword(Keyword::False) => {
                self.advance();
                Ok(DefaultValueAst::Bool(false))
            }
            Token::StringLiteral(s) => {
                self.advance();
                Ok(DefaultValueAst::Str(s.to_string()))
            }
            Token::FloatLiteral(f) => {
                let (span, line) = self.here();
                self.advance();
                let val = f.parse::<f64>().map_err(|_| {
                    self.err_invalid_at(format!("Invalid float: {}", f), span, line)
                })?;
                Ok(DefaultValueAst::Float(val))
            }
            Token::IntLiteral(n) => {
                let (span, line) = self.here();
                self.advance();
                let val = n.parse::<i128>().map_err(|_| {
                    self.err_invalid_at(format!("Invalid integer (exceeds i64): {}", n), span, line)
                })?;
                Ok(DefaultValueAst::Int(val))
            }
            Token::LBracket => {
                self.advance();

                if matches!(self.peek(), Token::DotDot) {
                    self.advance();
                    let elem = self.parse_default()?;
                    self.expect(Token::RBracket, "']'")?;
                    return Ok(DefaultValueAst::Repeat(Box::new(elem)));
                }

                let mut elements = Vec::new();
                while !matches!(self.peek(), Token::RBracket | Token::Eof) {
                    elements.push(self.parse_default()?);
                    if matches!(self.peek(), Token::Comma) {
                        self.advance();
                    }
                }
                self.expect(Token::RBracket, "']'")?;
                Ok(DefaultValueAst::Array(elements))
            }
            Token::LBrace => {
                self.advance();
                let mut pairs = Vec::new();
                while !matches!(self.peek(), Token::RBrace | Token::Eof) {
                    let k = self.parse_default()?;
                    self.expect(Token::Colon, "':'")?;
                    let v = self.parse_default()?;
                    if matches!(self.peek(), Token::Comma) {
                        self.advance();
                    }
                    pairs.push((k, v));
                }
                self.expect(Token::RBrace, "'}'")?;
                Ok(DefaultValueAst::Map(pairs))
            }
            Token::Minus => {
                self.advance();
                let (span, line) = self.here();
                match self.peek().clone() {
                    Token::FloatLiteral(f) => {
                        self.advance();
                        let val = f.parse::<f64>().map_err(|_| {
                            self.err_invalid_at(format!("Invalid float: {}", f), span, line)
                        })?;
                        Ok(DefaultValueAst::Float(-val))
                    }
                    Token::IntLiteral(n) => {
                        self.advance();
                        let val = n.parse::<i128>().map_err(|_| {
                            self.err_invalid_at(
                                format!("Invalid integer (exceeds i64): {}", n),
                                span,
                                line,
                            )
                        })?;
                        Ok(DefaultValueAst::Int(-val))
                    }
                    got => Err(self.err_unexpected_at(got, "number after '-'", span, line)),
                }
            }
            Token::LParen => {
                self.advance();
                let mut elements = Vec::new();

                loop {
                    elements.push(self.parse_default()?);
                    match self.peek().clone() {
                        Token::Comma => {
                            self.advance();
                        }
                        Token::RParen => {
                            self.advance();
                            break;
                        }
                        got => return Err(self.err_unexpected(got, "',' or ')'")),
                    }
                }

                Ok(DefaultValueAst::Tuple(elements))
            }
            Token::Identifier(ty) => {
                self.advance();

                if matches!(self.peek(), Token::LParen) {
                    self.advance();
                    let mut kvs = Vec::new();
                    let mut seen = HashSet::new();

                    while !matches!(self.peek(), Token::RParen | Token::Eof) {
                        let flag_name = self.expect_ident()?;
                        self.expect(Token::Colon, "':'")?;

                        let (span, line) = self.here();
                        let val = match self.advance() {
                            Token::Keyword(Keyword::True) => true,
                            Token::Keyword(Keyword::False) => false,
                            got => {
                                return Err(self.err_unexpected_at(
                                    got,
                                    "true or false",
                                    span,
                                    line,
                                ));
                            }
                        };

                        if !seen.insert(flag_name.clone()) {
                            return Err(self.err_invalid(format!(
                                "duplicate default assignment for flag `{}`",
                                flag_name
                            )));
                        }

                        kvs.push((flag_name, val));

                        if matches!(self.peek(), Token::Comma) {
                            self.advance();
                        }
                    }
                    self.expect(Token::RParen, "')'")?;
                    Ok(DefaultValueAst::BitsetLiteral {
                        ty: ty.to_string(),
                        kvs,
                    })
                } else {
                    self.expect(Token::ColonColon, "'::'")?;
                    let variant = self.expect_ident()?;
                    Ok(DefaultValueAst::EnumVariant {
                        ty: ty.to_string(),
                        variant,
                    })
                }
            }
            got => Err(self.err_unexpected(got, "default value")),
        }
    }
}
