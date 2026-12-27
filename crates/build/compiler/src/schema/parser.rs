use crate::schema::ast::*;
use crate::schema::error::*;
use crate::schema::ir::ir_types::DefaultValue;
use crate::schema::lexer::{Keyword as K, SpannedToken, Token as T};
use crate::schema::span::Span;
use std::collections::{HashMap, HashSet};

type DeclarationHead = (Vec<String>, Span, u32, String, Option<ExtendsAst>);
type FloatParams = (Option<f64>, Option<f64>, Option<f64>);

pub struct Parser {
    tokens: Vec<SpannedToken>,
    pos: usize,
}

enum FieldEntry {
    Field(FieldAst),
    Const(ConstFieldAst),
}

impl Parser {
    pub fn new(tokens: Vec<SpannedToken>) -> Self {
        Self { tokens, pos: 0 }
    }
    fn peek(&self) -> &T {
        self.peek_ahead(0)
    }
    fn peek_ahead(&self, n: usize) -> &T {
        self.tokens.get(self.pos + n).map_or(&T::Eof, |t| &t.token)
    }
    fn line(&self) -> u32 {
        self.tokens.get(self.pos).map_or(0, |t| t.line)
    }
    fn span(&self) -> Span {
        self.tokens.get(self.pos).or_else(|| self.tokens.last()).map_or(Span::new(0, 0), |t| t.span)
    }
    fn last_span(&self) -> Span {
        self.tokens.get(self.pos.saturating_sub(1)).map_or_else(|| self.span(), |t| t.span)
    }
    fn here(&self) -> (Span, u32) {
        (self.span(), self.line())
    }
    fn spanned(&self, start: Span) -> Span {
        start.join(self.last_span())
    }

    fn advance(&mut self) -> T {
        let tok = self.peek().clone();
        if !matches!(tok, T::Eof) {
            self.pos += 1;
        }
        tok
    }
    fn next_spanned(&mut self) -> (T, Span, u32) {
        let (s, l) = self.here();
        (self.advance(), s, l)
    }
    fn eat(&mut self, tok: T) -> bool {
        (*self.peek() == tok).then(|| self.advance()).is_some()
    }
    fn eat_kw(&mut self, kw: K) -> bool {
        self.eat(T::Keyword(kw))
    }

    fn err_ua(&self, got: T, exp: impl Into<String>, span: Span, line: u32) -> ParseError {
        ParseError::UnexpectedToken { got, expected: exp.into(), span, line }
    }
    fn err_ia(&self, msg: impl Into<String>, span: Span, line: u32) -> ParseError {
        ParseError::InvalidSyntax { message: msg.into(), span, line }
    }
    fn err_u(&self, got: T, exp: impl Into<String>) -> ParseError {
        self.err_ua(got, exp, self.span(), self.line())
    }
    fn err_i(&self, msg: impl Into<String>) -> ParseError {
        self.err_ia(msg, self.span(), self.line())
    }

    fn expect(&mut self, want: T, lbl: &'static str) -> Result<(), ParseError> {
        let (got, s, l) = self.next_spanned();
        if got == want { Ok(()) } else { Err(self.err_ua(got, lbl, s, l)) }
    }
    fn expect_kw(&mut self, kw: K) -> Result<(), ParseError> {
        let (got, s, l) = self.next_spanned();
        if got == T::Keyword(kw.clone()) { Ok(()) } else { Err(self.err_ua(got, format!("`{kw}`"), s, l)) }
    }
    fn expect_ident(&mut self) -> Result<String, ParseError> {
        match self.next_spanned() {
            (T::Identifier(s), _, _) => Ok(s.into()),
            (g, s, l) => Err(self.err_ua(g, "identifier", s, l)),
        }
    }
    fn expect_num(&mut self) -> Result<i128, ParseError> {
        match self.next_spanned() {
            (T::IntLiteral(s), sp, l) => s.parse().map_err(|_| self.err_ia(format!("Number too large or invalid: {s}"), sp, l)),
            (g, sp, l) => Err(self.err_ua(g, "number", sp, l)),
        }
    }
    fn parse_usize(&mut self) -> Result<usize, ParseError> {
        let (s, l) = self.here();
        let raw = self.expect_num()?;
        usize::try_from(raw).map_err(|_| self.err_ia(format!("fixed size `{raw}` is out of range"), s, l))
    }
    fn parse_docs(&mut self) -> Vec<String> {
        let mut d = Vec::new();
        while let T::DocComment(s) = self.peek().clone() {
            self.advance();
            d.push(s.into());
        }
        d
    }
    fn peek_sig(&self) -> T {
        self.tokens[self.pos..].iter().find(|t| !matches!(t.token, T::DocComment(_))).map_or(T::Eof, |t| t.token.clone())
    }
    fn braced<R>(&mut self, f: impl FnOnce(&mut Self) -> Result<R, ParseError>) -> Result<R, ParseError> {
        self.expect(T::LBrace, "'{'")?;
        let r = f(self)?;
        self.expect(T::RBrace, "'}'")?;
        Ok(r)
    }
    fn delimited<R>(
        &mut self,
        close: T,
        exp: &'static str,
        mut item: impl FnMut(&mut Self) -> Result<R, ParseError>,
    ) -> Result<Vec<R>, ParseError> {
        let mut out = Vec::new();
        loop {
            out.push(item(self)?);
            if self.eat(T::Comma) {
                continue;
            }
            if self.eat(close.clone()) {
                return Ok(out);
            }
            return Err(self.err_u(self.peek().clone(), exp));
        }
    }

    fn parse_extends(&mut self, allow_args: bool) -> Result<Option<ExtendsAst>, ParseError> {
        let (s, line) = self.here();
        if !self.eat_kw(K::Extends) {
            return Ok(None);
        }
        let name = self.expect_ident()?;
        let args = if allow_args && self.eat(T::LAngle) {
            self.delimited(T::RAngle, "',' or '>'", |p| {
                if matches!(p.peek(), T::Identifier(s) if s == "_") {
                    p.advance();
                    Ok(GenericArgAst::Wildcard)
                } else {
                    Ok(GenericArgAst::Type(p.parse_type()?))
                }
            })?
        } else {
            Vec::new()
        };
        self.expect(T::At, "'@'")?;
        let version = self.expect_num()?;
        Ok(Some(ExtendsAst { name, version, args, span: self.spanned(s), line }))
    }

    pub fn parse_schema(&mut self) -> Result<SchemaAst, ParseError> {
        let doc = self.parse_docs();
        let (start, line) = self.here();
        if matches!(self.peek(), T::Keyword(K::Import)) {
            return Err(self.err_i(
                "`import` must be declared inside the `schema { }` block, e.g. `schema Foo { import \"other.pojoc\" as Other ... }`",
            ));
        }
        self.expect_kw(K::Schema)?;
        let name = self.expect_ident()?;
        self.expect(T::LBrace, "'{'")?;
        let (mut imports, mut seen) = (Vec::new(), HashSet::new());
        while self.eat_kw(K::Import) {
            let (is, il) = (self.last_span(), self.line());
            let path = match self.next_spanned() {
                (T::StringLiteral(s), _, _) => s.into(),
                (g, sp, ln) => return Err(self.err_ua(g, "string path", sp, ln)),
            };
            self.expect_kw(K::As)?;
            let (as_s, as_l) = self.here();
            let alias = self.expect_ident()?;
            if !seen.insert(alias.clone()) {
                return Err(self.err_ia(format!("duplicate import alias `{alias}`"), as_s, as_l));
            }
            imports.push(ImportDeclAst { path, alias, span: self.spanned(is), line: il });
        }
        let mut versions: Vec<VersionAst> = Vec::new();
        while !matches!(self.peek(), T::RBrace | T::Eof) {
            let ver = self.parse_version(versions.is_empty())?;
            if versions.iter().any(|v| v.version == ver.version) {
                return Err(self.err_i(format!("duplicate version: {}", ver.version)));
            }
            if let Some(p) = versions.last()
                && ver.version <= p.version
            {
                return Err(self.err_ia(
                    format!("version {} must be greater than previous version {}", ver.version, p.version),
                    ver.span,
                    ver.line,
                ));
            }
            versions.push(ver);
        }
        self.expect(T::RBrace, "'}'")?;
        if !matches!(self.peek(), T::Eof) {
            let (g, s, l) = self.next_spanned();
            return Err(self.err_ua(g, "end of file", s, l));
        }
        Ok(SchemaAst { name, imports, versions, doc, span: self.spanned(start), line })
    }

    fn parse_version(&mut self, is_first: bool) -> Result<VersionAst, ParseError> {
        let (start, line) = self.here();
        self.expect_kw(K::Version)?;
        let version = self.expect_num()?;
        self.expect(T::LBrace, "'{'")?;
        let (mut secs, mut decls, mut blocks) = (HashSet::new(), HashMap::<String, &'static str>::new(), Vec::new());
        while !matches!(self.peek(), T::RBrace | T::Eof) {
            let (bs, bl) = self.here();
            let block = match self.peek_sig() {
                T::Keyword(K::Enum) => VersionBlockAst::EnumDef(self.parse_enum_def()?),
                T::Keyword(K::Union) => VersionBlockAst::UnionDef(self.parse_union_def()?),
                T::Keyword(K::Type) => VersionBlockAst::TypeDef(self.parse_type_def()?),
                T::Keyword(K::Bitset) => VersionBlockAst::BitsetDef(self.parse_bitset_def()?),
                T::Keyword(K::Fields) => {
                    self.expect_kw(K::Fields)?;
                    VersionBlockAst::Fields(self.braced(Self::parse_field_list)?)
                }
                T::Keyword(K::Diff) => {
                    self.expect_kw(K::Diff)?;
                    VersionBlockAst::Diff(self.braced(Self::parse_diff_ops)?)
                }
                got => return Err(self.err_u(got, "enum / union / type / fields / diff")),
            };
            match &block {
                VersionBlockAst::Fields(_) => {
                    if !secs.insert("fields") {
                        return Err(self.err_i(format!("version {version} has duplicate `fields` block")));
                    }
                    if !is_first {
                        return Err(self.err_ia(format!("version {version} uses a `fields` block, but only the schema's first version may — later versions must use `diff {{ }}` to describe changes"), bs, bl));
                    }
                }
                VersionBlockAst::Diff(_) => {
                    if !secs.insert("diff") {
                        return Err(self.err_i(format!("version {version} has duplicate `diff` block")));
                    }
                    if is_first {
                        return Err(self.err_ia(format!("version {version} uses a `diff` block, but the first version must use `fields {{ }}` — there's nothing to diff against yet"), bs, bl));
                    }
                }
                _ => {
                    if let Some((n, k, _, _)) = block.decl_header()
                        && let Some(prev) = decls.insert(n.into(), k)
                    {
                        return Err(self.err_i(format!("version {version} declares `{n}` as a {k}, but it's already defined as a {prev}")));
                    }
                }
            }
            blocks.push(block);
        }
        self.expect(T::RBrace, "'}'")?;
        Ok(VersionAst { version, blocks, span: self.spanned(start), line })
    }

    fn parse_type_def(&mut self) -> Result<TypeDefAst, ParseError> {
        let doc = self.parse_docs();
        let (start, line) = self.here();
        self.expect_kw(K::Type)?;
        let name = self.expect_ident()?;
        let params = if self.eat(T::LAngle) {
            let mut seen = HashSet::new();
            self.delimited(T::RAngle, "',' or '>'", |p| {
                let (s, l) = p.here();
                let n = p.expect_ident()?;
                if !seen.insert(n.clone()) {
                    return Err(p.err_ia(format!("duplicate type parameter '{n}'"), s, l));
                }
                Ok(n)
            })?
        } else {
            Vec::new()
        };
        let extends = self.parse_extends(true)?;
        let body = self.braced(|p| {
            if extends.is_some() { Ok(TypeBody::Diff(p.parse_diff_ops()?)) } else { Ok(TypeBody::Fields(p.parse_field_list()?)) }
        })?;
        Ok(TypeDefAst { name, params, extends, body, doc, span: self.spanned(start), line })
    }

    fn parse_decl_head(&mut self, kw: K) -> Result<DeclarationHead, ParseError> {
        let doc = self.parse_docs();
        let (s, l) = self.here();
        self.expect_kw(kw)?;
        Ok((doc, s, l, self.expect_ident()?, self.parse_extends(false)?))
    }

    fn parse_simple_variants(&mut self, kind: &str) -> Result<Vec<VariantNode>, ParseError> {
        let (mut vars, mut seen) = (Vec::new(), HashSet::new());
        while matches!(self.peek(), T::Identifier(_) | T::DocComment(_)) {
            let doc = self.parse_docs();
            let (span, line) = self.here();
            let name = self.expect_ident()?;
            if !seen.insert(name.clone()) {
                return Err(self.err_i(format!("duplicate {kind} variant `{name}`")));
            }
            self.eat(T::Comma);
            vars.push(VariantNode { name, doc, span, line });
        }
        Ok(vars)
    }

    fn parse_rename(&mut self) -> Result<(String, String), ParseError> {
        self.advance();
        let from = self.expect_ident()?;
        self.expect(T::Arrow, "'->'")?;
        let to = self.expect_ident()?;
        self.eat(T::Comma);
        Ok((from, to))
    }

    fn parse_ops<R>(
        &mut self,
        kind: &str,
        mut next: impl FnMut(&mut Self, Vec<String>, Span, u32) -> Result<(String, R), ParseError>,
    ) -> Result<Vec<R>, ParseError> {
        let (mut ops, mut seen) = (Vec::new(), HashSet::new());
        while !matches!(self.peek(), T::RBrace | T::Eof) {
            let doc = self.parse_docs();
            let (s, l) = self.here();
            let (key, op) = next(self, doc, s, l)?;
            if !seen.insert(key.clone()) {
                return Err(self.err_i(format!("variant `{key}` appears more than once in {kind} ops")));
            }
            ops.push(op);
        }
        Ok(ops)
    }

    fn parse_enum_def(&mut self) -> Result<EnumDefAst, ParseError> {
        let (doc, start, line, name, base) = self.parse_decl_head(K::Enum)?;
        if let Some(base) = base {
            let ops = self.braced(|p| {
                p.parse_ops("enum", |p, doc, s, l| match p.peek().clone() {
                    T::Plus => {
                        p.advance();
                        let n = p.expect_ident()?;
                        p.eat(T::Comma);
                        Ok((n.clone(), EnumVariantOpAst::Add { name: n, doc, span: p.spanned(s), line: l }))
                    }
                    T::Tilde => {
                        let (from, to) = p.parse_rename()?;
                        Ok((from.clone(), EnumVariantOpAst::Rename { from, to, span: p.spanned(s), line: l }))
                    }
                    T::Minus => Err(p.err_i("enum variants cannot be removed — removing a variant makes old wire values undecodable")),
                    got => Err(p.err_u(got, "+ (add) or ~ (rename) in enum extension")),
                })
            })?;
            return Ok(EnumDefAst::Extension { name, base, ops, doc, span: self.spanned(start), line });
        }
        let variants = self.braced(|p| p.parse_simple_variants("enum"))?;
        Ok(EnumDefAst::Definition { name, variants, doc, span: self.spanned(start), line })
    }

    fn parse_bitset_def(&mut self) -> Result<BitsetDefAst, ParseError> {
        let (doc, start, line, name, base) = self.parse_decl_head(K::Bitset)?;
        if let Some(base) = base {
            let ops = self.braced(|p| {
                p.parse_ops("bitset", |p, doc, s, l| match p.peek().clone() {
                    T::Plus => {
                        p.advance();
                        let n = p.expect_ident()?;
                        p.eat(T::Comma);
                        Ok((n.clone(), BitsetOpAst::Add { name: n, doc, span: p.spanned(s), line: l }))
                    }
                    T::Minus => {
                        p.advance();
                        let n = p.expect_ident()?;
                        p.eat(T::Comma);
                        Ok((n.clone(), BitsetOpAst::Remove { name: n, span: p.spanned(s), line: l }))
                    }
                    got => Err(p.err_u(got, "+ (add) or - (remove) in bitset extension")),
                })
            })?;
            return Ok(BitsetDefAst::Extension { name, base, ops, doc, span: self.spanned(start), line });
        }
        let variants = self.braced(|p| p.parse_simple_variants("bitset"))?;
        if variants.is_empty() {
            return Err(self.err_i(format!("bitset `{name}` must have at least one variant")));
        }
        if variants.len() > 32 {
            return Err(self.err_i(format!("bitset `{name}` exceeds 32 variants")));
        }
        Ok(BitsetDefAst::Definition { name, variants, doc, span: self.spanned(start), line })
    }

    fn parse_union_def(&mut self) -> Result<UnionDefAst, ParseError> {
        let (doc, start, line, name, base) = self.parse_decl_head(K::Union)?;
        if let Some(base) = base {
            let ops = self.braced(|p| {
                p.parse_ops("union", |p, doc, s, l| match p.peek().clone() {
                    T::Plus => {
                        p.advance();
                        let n = p.expect_ident()?;
                        p.expect(T::Colon, "':'")?;
                        let payload_ty = p.parse_type()?;
                        p.eat(T::Comma);
                        Ok((n.clone(), UnionVariantOpAst::Add { name: n, payload_ty, doc, span: p.spanned(s), line: l }))
                    }
                    T::Tilde => {
                        let (from, to) = p.parse_rename()?;
                        Ok((from.clone(), UnionVariantOpAst::Rename { from, to, span: p.spanned(s), line: l }))
                    }
                    T::Minus => Err(p.err_i("union variants cannot be removed — removing a variant makes old wire values undecodable")),
                    got => Err(p.err_u(got, "+ (add) or ~ (rename) in union extension")),
                })
            })?;
            return Ok(UnionDefAst::Extension { name, base, ops, doc, span: self.spanned(start), line });
        }
        let variants = self.braced(|p| {
            let (mut vars, mut seen) = (Vec::new(), HashSet::new());
            while matches!(p.peek(), T::Identifier(_) | T::DocComment(_)) {
                let vdoc = p.parse_docs();
                let (vs, vl) = p.here();
                let vn = p.expect_ident()?;
                if !seen.insert(vn.clone()) {
                    return Err(p.err_i(format!("duplicate union variant `{vn}`")));
                }
                p.expect(T::Colon, "':'")?;
                let payload_ty = p.parse_type()?;
                p.eat(T::Comma);
                vars.push(UnionVariantAst { name: vn, payload_ty, doc: vdoc, span: p.spanned(vs), line: vl });
            }
            Ok(vars)
        })?;
        if variants.is_empty() {
            return Err(self.err_i(format!("union `{name}` must have at least one variant")));
        }
        Ok(UnionDefAst::Definition { name, variants, doc, span: self.spanned(start), line })
    }

    fn parse_mods(&mut self) -> Result<(bool, bool), ParseError> {
        let (seekable, lazy) = (self.eat_kw(K::Seekable), self.eat_kw(K::Lazy));
        if matches!(self.peek(), T::Keyword(K::Seekable)) {
            return Err(self.err_i("`seekable` must come before `lazy`"));
        }
        Ok((seekable, lazy))
    }

    fn parse_field_entry(&mut self, name: String, doc: Vec<String>, start: Span, line: u32) -> Result<FieldEntry, ParseError> {
        self.expect(T::Colon, "':'")?;
        if self.eat_kw(K::Const) {
            if let T::Keyword(k @ (K::Lazy | K::Seekable)) = self.peek() {
                return Err(self.err_i(format!("a field cannot be both `const` and `{k}`")));
            }
            let ty = self.parse_type()?;
            self.expect(T::Equals, "'='")?;
            let value = self.parse_default()?;
            return Ok(FieldEntry::Const(ConstFieldAst { name, ty, value, doc, span: self.spanned(start), line }));
        }
        let (seekable, lazy) = self.parse_mods()?;
        let ty = self.parse_type()?;
        let default = if self.eat(T::Equals) { Some(self.parse_default()?) } else { None };
        Ok(FieldEntry::Field(FieldAst { name, ty, default, lazy, seekable, doc, span: self.spanned(start), line }))
    }

    fn parse_field_list(&mut self) -> Result<FieldsAst, ParseError> {
        let (mut fields, mut const_fields, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
        while matches!(self.peek(), T::Identifier(_) | T::DocComment(_)) {
            let doc = self.parse_docs();
            let (s, l) = self.here();
            let name = self.expect_ident()?;
            if !seen.insert(name.clone()) {
                return Err(self.err_i(format!("field '{name}' is defined twice")));
            }
            match self.parse_field_entry(name, doc, s, l)? {
                FieldEntry::Field(f) => fields.push(f),
                FieldEntry::Const(c) => const_fields.push(c),
            }
        }
        Ok(FieldsAst { fields, const_fields })
    }

    fn parse_type(&mut self) -> Result<TypeAst, ParseError> {
        let mut base = match self.peek().clone() {
            T::Keyword(K::Intern) => {
                self.advance();
                TypeAst::Interned(Box::new(self.parse_type()?))
            }
            T::LBracket => {
                self.advance();
                let i = self.parse_type()?;
                self.expect(T::RBracket, "']'")?;
                TypeAst::Array(Box::new(i))
            }
            T::Identifier(_) => {
                let name = self.expect_ident()?;
                if self.eat(T::At) {
                    TypeAst::Imported { alias: name, version: self.expect_num()? }
                } else if name == "vfloat" {
                    let (Some(min), Some(max), Some(step)) = self.parse_f64_params(true)? else {
                        return Err(self.err_i("vfloat requires `min`, `max`, and `step`"));
                    };
                    TypeAst::VFloat { min, max, step }
                } else if name == "map" {
                    self.expect(T::LAngle, "'<'")?;
                    let k = self.parse_type()?;
                    self.expect(T::Comma, "','")?;
                    let v = self.parse_type()?;
                    self.expect(T::RAngle, "'>'")?;
                    TypeAst::Map(Box::new(k), Box::new(v))
                } else if self.eat(T::LAngle) {
                    let args = self.delimited(T::RAngle, "',' or '>'", Self::parse_type)?;
                    let alias = if self.eat_kw(K::As) { Some(self.expect_ident()?) } else { None };
                    TypeAst::Generic(name, args, alias)
                } else {
                    TypeAst::Named(name)
                }
            }
            T::LParen => {
                self.advance();
                let els = self.delimited(T::RParen, "',' or ')'", Self::parse_type)?;
                if els.len() < 2 {
                    return Err(self.err_i("tuple must have at least 2 elements"));
                }
                TypeAst::Tuple(els)
            }
            got => return Err(self.err_u(got, "type name or '['")),
        };

        if matches!(self.peek(), T::LParen) && matches!(self.peek_ahead(1), T::Identifier(s) if s == "min" || s == "max") {
            if matches!(base, TypeAst::VFloat { .. } | TypeAst::Constrained { .. }) {
                return Err(
                    self.err_i("cannot combine a validation constraint with `vfloat`'s own min/max, or stack two constraint suffixes")
                );
            }
            let (min, max, _) = self.parse_f64_params(false)?;
            if min.is_none() && max.is_none() {
                return Err(self.err_i("constraint requires at least one of `min` or `max`"));
            }
            if let (Some(mn), Some(mx)) = (min, max)
                && mn > mx
            {
                return Err(self.err_i(format!("constraint min ({mn}) is greater than max ({mx})")));
            }
            base = TypeAst::Constrained { inner: Box::new(base), min, max };
        }

        if self.eat(T::LParen) {
            if self.eat_kw(K::Delta) {
                let len = if self.eat(T::Comma) { Some(self.parse_usize()?) } else { None };
                self.expect(T::RParen, "')'")?;
                base = match base {
                    TypeAst::Array(i) => len.map_or(TypeAst::DeltaArray(i.clone()), |n| TypeAst::FixedDeltaArray(i, n)),
                    o => {
                        return Err(self.err_i(format!("`(delta)` is only valid on integer arrays, not `{o:?}`")));
                    }
                };
            } else {
                let n = self.parse_usize()?;
                if matches!(self.peek(), T::Comma) {
                    return Err(self.err_i("unexpected `,` after size; did you mean `(delta, N)`?"));
                }
                self.expect(T::RParen, "')'")?;
                base = match base {
                    TypeAst::Array(i) => TypeAst::FixedArray(i, n),
                    TypeAst::Named(ref s) if s == "string" || s == "str" => TypeAst::FixedString(n),
                    TypeAst::Map(k, v) => TypeAst::FixedMap(k, v, n),
                    o => {
                        return Err(self.err_i(format!("`(N)` suffix is only valid on arrays, maps and `string`, not `{o:?}`")));
                    }
                };
            }
        }
        if self.eat(T::QuestionMark) {
            base = TypeAst::Optional(Box::new(base));
        }
        Ok(base)
    }

    fn parse_diff_ops(&mut self) -> Result<Vec<DiffAst>, ParseError> {
        let (mut ops, mut seen) = (Vec::new(), HashSet::new());
        while !matches!(self.peek(), T::RBrace | T::Eof) {
            let doc = self.parse_docs();
            let op = match self.peek().clone() {
                T::Plus => {
                    let (s, l) = self.here();
                    self.advance();
                    let name = self.expect_ident()?;
                    match self.parse_field_entry(name, doc, s, l)? {
                        FieldEntry::Field(field) => DiffAst::Add { field },
                        FieldEntry::Const(field) => DiffAst::AddConst { field },
                    }
                }
                T::Minus => {
                    let (s, l) = self.here();
                    self.advance();
                    let name = self.expect_ident()?;
                    DiffAst::Remove { name, span: self.spanned(s), line: l }
                }
                T::Tilde => self.parse_diff_tilde()?,
                got => return Err(self.err_u(got, "+ / - / ~")),
            };
            let n = op.target_name().to_string();
            if !seen.insert(n.clone()) {
                return Err(self.err_i(format!("field `{n}` has multiple diff operations")));
            }
            ops.push(op);
        }
        Ok(ops)
    }

    fn parse_diff_tilde(&mut self) -> Result<DiffAst, ParseError> {
        let (start, line) = self.here();
        self.advance();
        let from = self.expect_ident()?;
        let rename = if self.eat(T::Arrow) { Some(self.expect_ident()?) } else { None };
        let (mut ty, mut lazy, mut seekable) = (None, false, false);
        if self.eat(T::Colon) {
            if self.eat_kw(K::Const) {
                let ty = self.parse_type()?;
                self.expect(T::Equals, "'='")?;
                let value = self.parse_default()?;
                let span = self.spanned(start);
                return Ok(match rename {
                    Some(to) => DiffAst::TransformConst { from, to, ty, value, span, line },
                    None => DiffAst::UpdateConst { name: from, ty, value, span, line },
                });
            }
            (seekable, lazy) = self.parse_mods()?;
            ty = Some(self.parse_type()?);
        }
        let span = self.spanned(start);
        match (rename, ty) {
            (Some(to), Some(ty)) => Ok(DiffAst::Transform { from, to, ty: Some(ty), lazy, seekable, span, line }),
            (Some(to), None) => Ok(DiffAst::Rename { from, to, span, line }),
            (None, Some(ty)) => Ok(DiffAst::UpdateType { name: from, ty, lazy, seekable, span, line }),
            (None, None) => Err(self.err_u(self.peek().clone(), "->, : or combination")),
        }
    }

    fn parse_f64_params(&mut self, allow_step: bool) -> Result<FloatParams, ParseError> {
        self.expect(T::LParen, "'('")?;
        let (mut min, mut max, mut step) = (None, None, None);
        let ctx = if allow_step { "vfloat" } else { "constraint" };
        while !matches!(self.peek(), T::RParen | T::Eof) {
            let key = self.expect_ident()?;
            self.expect(T::Colon, "':'")?;
            let neg = self.eat(T::Minus);
            let (tok, s, l) = self.next_spanned();
            let v: f64 = match tok {
                T::FloatLiteral(f) => f.parse().map_err(|_| self.err_ia(format!("Invalid float literal context: {f}"), s, l))?,
                T::IntLiteral(n) => {
                    n.parse().map_err(|_| self.err_ia(format!("Invalid number context for float translation: {n}"), s, l))?
                }
                got => return Err(self.err_ua(got, "number", s, l)),
            };
            let slot = match (key.as_str(), allow_step) {
                ("min", _) => &mut min,
                ("max", _) => &mut max,
                ("step", true) => &mut step,
                (o, true) => {
                    return Err(self.err_i(format!("unknown vfloat parameter `{o}` (expected `min`, `max`, or `step`)")));
                }
                (o, false) => {
                    return Err(self.err_i(format!("unknown constraint parameter `{o}` (expected `min` or `max`)")));
                }
            };
            if slot.replace(if neg { -v } else { v }).is_some() {
                return Err(self.err_i(format!("duplicate `{key}` in {ctx}")));
            }
            self.eat(T::Comma);
        }
        self.expect(T::RParen, "')'")?;
        Ok((min, max, step))
    }

    fn parse_num_default(&mut self, neg: bool) -> Result<DefaultValue, ParseError> {
        match self.next_spanned() {
            (T::FloatLiteral(f), s, l) => {
                let v: f64 = f.parse().map_err(|_| self.err_ia(format!("Invalid float: {f}"), s, l))?;
                Ok(DefaultValue::Float(if neg { -v } else { v }))
            }
            (T::IntLiteral(n), s, l) => {
                let v: i128 = n.parse().map_err(|_| self.err_ia(format!("Invalid integer (exceeds i64): {n}"), s, l))?;
                Ok(DefaultValue::Int(if neg { -v } else { v }))
            }
            (got, s, l) => Err(self.err_ua(got, "number after '-'", s, l)),
        }
    }

    fn parse_default(&mut self) -> Result<DefaultValue, ParseError> {
        match self.peek().clone() {
            T::Keyword(K::True) => {
                self.advance();
                Ok(DefaultValue::Bool(true))
            }
            T::Keyword(K::False) => {
                self.advance();
                Ok(DefaultValue::Bool(false))
            }
            T::StringLiteral(s) => {
                self.advance();
                Ok(DefaultValue::Str(s.into()))
            }
            T::FloatLiteral(_) | T::IntLiteral(_) => self.parse_num_default(false),
            T::Minus => {
                self.advance();
                self.parse_num_default(true)
            }
            T::LBracket => {
                self.advance();
                if self.eat(T::DotDot) {
                    let el = self.parse_default()?;
                    self.expect(T::RBracket, "']'")?;
                    return Ok(DefaultValue::Repeat(Box::new(el)));
                }
                let mut els = Vec::new();
                while !matches!(self.peek(), T::RBracket | T::Eof) {
                    els.push(self.parse_default()?);
                    self.eat(T::Comma);
                }
                self.expect(T::RBracket, "']'")?;
                Ok(DefaultValue::Array(els))
            }
            T::LBrace => Ok(DefaultValue::Map(self.braced(|p| {
                let mut ps = Vec::new();
                while !matches!(p.peek(), T::RBrace | T::Eof) {
                    let k = p.parse_default()?;
                    p.expect(T::Colon, "':'")?;
                    let v = p.parse_default()?;
                    p.eat(T::Comma);
                    ps.push((k, v));
                }
                Ok(ps)
            })?)),
            T::LParen => {
                self.advance();
                Ok(DefaultValue::Tuple(self.delimited(T::RParen, "',' or ')'", Self::parse_default)?))
            }
            T::Identifier(ty) => {
                self.advance();
                if self.eat(T::LParen) {
                    let (mut kvs, mut seen) = (Vec::new(), HashSet::new());
                    while !matches!(self.peek(), T::RParen | T::Eof) {
                        let flag = self.expect_ident()?;
                        self.expect(T::Colon, "':'")?;
                        let val = match self.next_spanned() {
                            (T::Keyword(K::True), _, _) => true,
                            (T::Keyword(K::False), _, _) => false,
                            (got, s, l) => return Err(self.err_ua(got, "true or false", s, l)),
                        };
                        if !seen.insert(flag.clone()) {
                            return Err(self.err_i(format!("duplicate default assignment for flag `{flag}`")));
                        }
                        kvs.push((flag, val));
                        self.eat(T::Comma);
                    }
                    self.expect(T::RParen, "')'")?;
                    Ok(DefaultValue::BitsetLiteral { ty_name: ty.into(), kvs })
                } else {
                    self.expect(T::ColonColon, "'::'")?;
                    Ok(DefaultValue::EnumVariant { ty_name: ty.into(), variant: self.expect_ident()? })
                }
            }
            got => Err(self.err_u(got, "default value")),
        }
    }
}
