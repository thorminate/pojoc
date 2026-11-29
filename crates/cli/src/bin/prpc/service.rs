use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub struct Service<'a> {
    pub name: &'a str,
    pub path: String,
    pub methods: Vec<Method<'a>>,
    pub schemas: HashMap<&'a str, Schema<'a>>,
}

pub struct Method<'a> {
    pub name: &'a str,
    pub id: u8,
    pub request: &'a str,
    pub response: &'a str,
    pub http_get: bool,
}

pub enum Schema<'a> {
    Inline(&'a str),
    File(PathBuf),
}

// Preserve inline schema text, using tokens to find braces and import paths.
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"//[^\r\n]*|"(?:\\[^\r\n]|[^"\\\r\n])*"|->|[A-Za-z_][A-Za-z_0-9]*|[0-9]+|[^\s]"#)
        .unwrap()
});
static IDENTIFIER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z_0-9]*$").unwrap());
pub static WORD_BOUNDARY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([a-z0-9])([A-Z])").unwrap());

fn tokens(source: &str) -> impl Iterator<Item = regex::Match<'_>> {
    TOKEN
        .find_iter(source)
        .filter(|m| !m.as_str().starts_with("//"))
}

struct Parser<'a> {
    tokens: std::iter::Peekable<std::vec::IntoIter<regex::Match<'a>>>,
    file: &'a Path,
    source: &'a str,
}

impl<'a> Parser<'a> {
    fn peek(&mut self) -> Option<&'a str> {
        self.tokens.peek().map(regex::Match::as_str)
    }

    fn error(&mut self, message: &str) -> String {
        let offset = self.peek_offset();
        self.error_at(message, offset)
    }

    fn peek_offset(&mut self) -> usize {
        self.tokens
            .peek()
            .map_or(self.source.len(), regex::Match::start)
    }

    fn error_at(&self, message: &str, offset: usize) -> String {
        let line = self.source.as_bytes()[..offset]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            + 1;
        format!("{}:{line}: {message}", self.file.display())
    }

    fn take(&mut self, expected: &str) -> Result<(), String> {
        if self.peek() != Some(expected) {
            return Err(self.error(&format!("Expected '{expected}'")));
        }
        self.tokens.next();
        Ok(())
    }

    fn identifier(&mut self) -> Result<&'a str, String> {
        if let Some(name) = self.peek().filter(|name| IDENTIFIER.is_match(name)) {
            self.tokens.next();
            Ok(name)
        } else {
            Err(self.error("Expected an identifier"))
        }
    }

    fn string(&mut self) -> Result<String, String> {
        let token = self
            .peek()
            .filter(|text| text.starts_with('"'))
            .ok_or_else(|| self.error("Expected a quoted string"))?;
        let value = serde_json::from_str(token).map_err(|_| self.error("Invalid quoted string"))?;
        self.tokens.next();
        Ok(value)
    }

    fn schema(&mut self, start: usize) -> Result<&'a str, String> {
        self.take("{")?;
        let mut depth = 1;
        for token in self.tokens.by_ref() {
            match token.as_str() {
                "{" => depth += 1,
                "}" => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                return Ok(&self.source[start..token.end()]);
            }
        }
        Err(self.error_at("Unclosed schema", start))
    }

    fn methods(&mut self) -> Result<Vec<Method<'a>>, String> {
        self.take("{")?;
        let mut methods = Vec::new();
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        while self.peek().is_some_and(|token| token != "}") {
            if self.peek() != Some("unary") {
                return Err(
                    self.error("Expected a unary method. Streaming methods are not supported")
                );
            }
            self.take("unary")?;
            let offset = self.peek_offset();
            let name = self.identifier()?;
            if matches!(name, "connection" | "then") {
                return Err(self.error_at(&format!("Method name '{name}' is reserved"), offset));
            }
            self.take("(")?;
            let request = self.identifier()?;
            self.take(")")?;
            self.take("->")?;
            let response = self.identifier()?;
            self.take("=")?;
            let id = self
                .peek()
                .filter(|text| text.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|text| text.parse::<u8>().ok())
                .ok_or_else(|| self.error("Method ID must be an integer from 0 to 255"))?;
            let id_offset = self.tokens.next().unwrap().start();
            if !ids.insert(id) {
                return Err(self.error_at(&format!("Duplicate method ID {id}"), id_offset));
            }
            if !names.insert(name) {
                return Err(self.error_at(&format!("Duplicate method name '{name}'"), offset));
            }
            let http_get = self.peek() == Some("http_get");
            if http_get {
                self.take("http_get")?;
            }
            methods.push(Method {
                name,
                id,
                request,
                response,
                http_get,
            });
        }
        self.take("}")?;
        if methods.is_empty() {
            return Err(self.error("Expected at least one method"));
        }
        Ok(methods)
    }
}

pub fn parse<'a>(file: &'a Path, source: &'a str) -> Result<Service<'a>, String> {
    let mut parser = Parser {
        tokens: tokens(source).collect::<Vec<_>>().into_iter().peekable(),
        file,
        source,
    };
    let mut service = None;
    let mut schemas = HashMap::new();
    while let Some(token) = parser.tokens.next() {
        let (name, schema) = match token.as_str() {
            "import" => {
                let path = parser.string()?;
                if !path.ends_with(".pojoc") {
                    return Err(parser.error("Expected a .pojoc import"));
                }
                parser.take("as")?;
                (
                    parser.identifier()?,
                    Schema::File(file.with_file_name(path)),
                )
            }
            "schema" => (
                parser.identifier()?,
                Schema::Inline(parser.schema(token.start())?),
            ),
            "service" => {
                if service.is_some() {
                    return Err(parser.error_at("Expected only one service", token.start()));
                }
                let name = parser.identifier()?;
                let path = if parser.peek().is_some_and(|text| text.starts_with('"')) {
                    parser.string()?
                } else {
                    let name = WORD_BOUNDARY.replace_all(name, "${1}-${2}");
                    format!("/rpc/v1/{}", name.to_ascii_lowercase())
                };
                if !path.starts_with('/')
                    || path.len() < 2
                    || path.contains("//")
                    || !path
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_/-".contains(&b))
                {
                    return Err(parser.error("Expected an absolute service URL path"));
                }
                service = Some((name, path, parser.methods()?));
                continue;
            }
            _ => {
                return Err(parser.error_at("Expected a service, schema, or import", token.start()));
            }
        };
        if schemas.insert(name, schema).is_some() {
            return Err(parser.error_at(&format!("Duplicate schema name '{name}'"), token.start()));
        }
    }
    let (name, path, methods) = service.ok_or_else(|| parser.error("Expected a service"))?;
    for method in &methods {
        for name in [method.request, method.response] {
            if !schemas.contains_key(name) {
                return Err(parser.error(&format!(
                    "Method '{}' uses unknown schema '{name}'",
                    method.name
                )));
            }
        }
    }
    Ok(Service {
        name,
        path,
        methods,
        schemas,
    })
}

pub fn rewrite_imports(
    source: &str,
    directory: &Path,
    inline: &HashSet<String>,
) -> Result<String, serde_json::Error> {
    let mut output = String::new();
    let mut start = 0;
    let mut tokens = tokens(source).peekable();
    while let Some(token) = tokens.next() {
        if token.as_str() != "import" {
            continue;
        }
        let Some(path) = tokens.next_if(|path| path.as_str().starts_with('"')) else {
            continue;
        };
        let imported: String = serde_json::from_str(path.as_str())?;
        if inline.contains(imported.strip_prefix("./").unwrap_or(&imported)) {
            continue;
        }
        output.push_str(&source[start..path.start()]);
        output.push_str(&serde_json::to_string(&directory.join(imported))?);
        start = path.end();
    }
    output.push_str(&source[start..]);
    Ok(output)
}
