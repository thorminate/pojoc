use crate::schema::error::LexError;
use crate::schema::span::Span;
use compact_str::CompactString;
use std::fmt;

macro_rules! keywords {
    ($($var:ident => $lit:literal),* $(,)?) => {
        #[derive(Debug, Clone, PartialEq)]
        pub enum Keyword { $($var),* }
        impl Keyword {
            fn from_str(s: &str) -> Option<Self> { match s { $($lit => Some(Self::$var),)* _ => None } }
            fn as_str(&self) -> &'static str { match self { $(Self::$var => $lit,)* } }
        }
    };
}
keywords!(
    Schema => "schema", Version => "version", Type => "type", Enum => "enum",
    Union => "union", Bitset => "bitset", Fields => "fields", Diff => "diff",
    Extends => "extends", Const => "const", Delta => "delta", Lazy => "lazy",
    Intern => "intern", Seekable => "seekable", True => "true", False => "false",
    Import => "import", As => "as",
);
impl fmt::Display for Keyword {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

macro_rules! define_tokens {
    (single: [$($svar:ident => $sch:literal),* $(,)?], other: [$($ovar:ident => $olit:literal),* $(,)?] $(,)?) => {
        #[derive(Debug, Clone, PartialEq)]
        pub enum Token {
            IntLiteral(CompactString),
            FloatLiteral(CompactString),
            Identifier(CompactString),
            StringLiteral(CompactString),
            DocComment(CompactString),
            Keyword(Keyword),
            $($svar,)*
            $($ovar,)*
        }
        impl Token {
            fn from_single(c: char) -> Option<Self> {
                match c { $($sch => Some(Self::$svar),)* _ => None }
            }
        }
        impl fmt::Display for Token {
            fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
                match self {
                    Self::IntLiteral(s) | Self::FloatLiteral(s) | Self::Identifier(s) | Self::StringLiteral(s) => f.write_str(s),
                    Self::DocComment(s) => write!(f, "///{s}"),
                    Self::Keyword(k) => write!(f, "{k}"),
                    $(Self::$svar => write!(f, "{}", $sch),)*
                    $(Self::$ovar => f.write_str($olit),)*
                }
            }
        }
    };
}
define_tokens!(
    single: [
        Equals => '=', LBrace => '{', RBrace => '}', LBracket => '[', RBracket => ']',
        LParen => '(', RParen => ')', LAngle => '<', RAngle => '>', Plus => '+',
        Tilde => '~', Comma => ',', At => '@', QuestionMark => '?',
    ],
    other: [Colon => ":", ColonColon => "::", Arrow => "->", Minus => "-", DotDot => "..", Eof => "EOF"],
);

#[derive(Debug, Clone)]
pub struct SpannedToken {
    pub token: Token,
    pub span: Span,
    pub line: u32,
}

pub struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    pub line: u32,
}

impl<'a> Lexer<'a> {
    pub fn new(input: &'a str) -> Self {
        Self { src: input, pos: 0, line: 1 }
    }
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }
    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }
    fn eat(&mut self, c: char) -> bool {
        (self.peek() == Some(c)).then(|| self.pos += c.len_utf8()).is_some()
    }
    fn read_while(&mut self, mut pred: impl FnMut(char) -> bool) -> &'a str {
        let start = self.pos;
        while let Some(c) = self.peek().filter(|&c| pred(c)) {
            self.pos += c.len_utf8();
        }
        &self.src[start..self.pos]
    }
    fn at_doc(&self) -> bool {
        let r = self.rest();
        r.starts_with("///") && !r.starts_with("////")
    }

    fn skip_ws(&mut self) {
        loop {
            let start = self.pos;
            while let Some(c) = self.peek().filter(|c| c.is_whitespace()) {
                if c == '\n' {
                    self.line += 1;
                }
                self.pos += c.len_utf8();
            }
            if !self.at_doc() && self.rest().starts_with("//") {
                self.pos += 2;
                self.read_while(|c| c != '\n');
                if self.eat('\n') {
                    self.line += 1;
                }
            } else if self.pos == start {
                break;
            }
        }
    }

    pub fn tokenize(&mut self) -> Result<Vec<SpannedToken>, LexError> {
        let mut tokens = Vec::new();
        loop {
            self.skip_ws();
            let (start, line) = (self.pos, self.line);
            let Some(c) = self.peek() else {
                tokens.push(SpannedToken { token: Token::Eof, span: Span::new(start, start), line });
                return Ok(tokens);
            };
            let token = if let Some(tok) = Token::from_single(c) {
                self.pos += 1;
                tok
            } else {
                match c {
                    ':' => {
                        self.pos += 1;
                        if self.eat(':') { Token::ColonColon } else { Token::Colon }
                    }
                    '-' => {
                        self.pos += 1;
                        if self.eat('>') { Token::Arrow } else { Token::Minus }
                    }
                    '.' => {
                        self.pos += 1;
                        if self.eat('.') {
                            Token::DotDot
                        } else {
                            return Err(LexError::UnexpectedChar { ch: '.', span: Span::new(start, self.pos), line });
                        }
                    }
                    '"' => {
                        self.pos += 1;
                        let s = self.read_while(|c| c != '"');
                        if !self.eat('"') {
                            return Err(LexError::UnexpectedChar { ch: '"', span: Span::new(start, self.pos), line });
                        }
                        Token::StringLiteral(CompactString::from(s))
                    }
                    '/' if self.at_doc() => {
                        self.pos += 3;
                        self.eat(' ');
                        Token::DocComment(CompactString::from(self.read_while(|c| c != '\n')))
                    }
                    c if c.is_alphabetic() || c == '_' => {
                        let s = self.read_while(|c| c.is_alphanumeric() || c == '_');
                        Keyword::from_str(s).map_or_else(|| Token::Identifier(s.into()), Token::Keyword)
                    }
                    c if c.is_ascii_digit() => {
                        self.read_while(|c| c.is_ascii_digit());
                        let mut flt = self.eat('.');
                        if flt {
                            self.read_while(|c| c.is_ascii_digit());
                        }
                        if matches!(self.peek(), Some('e' | 'E')) {
                            flt = true;
                            self.pos += 1;
                            if matches!(self.peek(), Some('+' | '-')) {
                                self.pos += 1;
                            }
                            self.read_while(|c| c.is_ascii_digit());
                        }
                        let s = CompactString::from(&self.src[start..self.pos]);
                        if flt { Token::FloatLiteral(s) } else { Token::IntLiteral(s) }
                    }
                    c => {
                        return Err(LexError::UnexpectedChar { ch: c, span: Span::new(start, start + c.len_utf8()), line });
                    }
                }
            };
            tokens.push(SpannedToken { token, span: Span::new(start, self.pos), line });
        }
    }
}
