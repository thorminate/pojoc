use crate::schema::lexer::Token;
use crate::schema::span::Span;
use std::io;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub trait IndexableError {
    fn span(&self) -> Span;
    fn line(&self) -> u32;
}

#[derive(Debug, Error)]
pub enum ParseError {
    #[error("unexpected token `{got}`, expected {expected}")]
    UnexpectedToken { got: Token, expected: String, span: Span, line: u32 },
    #[error("unexpected EOF")]
    UnexpectedEof,
    #[error("{message}")]
    InvalidSyntax { message: String, span: Span, line: u32 },
}

impl IndexableError for ParseError {
    fn span(&self) -> Span {
        match self {
            Self::UnexpectedToken { span, .. } | Self::InvalidSyntax { span, .. } => *span,
            Self::UnexpectedEof => Span::new(0, 0),
        }
    }
    fn line(&self) -> u32 {
        match self {
            Self::UnexpectedToken { line, .. } | Self::InvalidSyntax { line, .. } => *line,
            Self::UnexpectedEof => 0,
        }
    }
}

#[derive(Debug, Error)]
pub enum LexError {
    #[error("unexpected character `{ch}`")]
    UnexpectedChar { ch: char, span: Span, line: u32 },
}

impl IndexableError for LexError {
    fn span(&self) -> Span {
        let Self::UnexpectedChar { span, .. } = self;
        *span
    }
    fn line(&self) -> u32 {
        let Self::UnexpectedChar { line, .. } = self;
        *line
    }
}

#[derive(Debug)]
pub struct IntRangeBounds {
    pub value: i128,
    pub min: i128,
    pub max: i128,
}

// All analysis diagnostics carry a source location, including import errors.
macro_rules! analysis_errors {
    ($(#[$message:meta] $name:ident { $($fields:tt)* }),+ $(,)?) => {
        #[derive(Debug, Error)]
        pub enum AnalysisError {
            $(#[$message] $name { span: Span, line: u32, $($fields)* }),+
        }
        impl IndexableError for AnalysisError {
            fn span(&self) -> Span { match self { $(Self::$name { span, .. } => *span),+ } }
            fn line(&self) -> u32 { match self { $(Self::$name { line, .. } => *line),+ } }
        }
    };
}

analysis_errors! {
    #[error("unknown type '{name}' referenced in version {version}")]
    UnknownType { name: String, version: i128 },
    #[error("type '{child}' in version {version} extends unknown type '{parent}'")]
    UnknownParentType { child: String, parent: String, version: i128 },
    #[error("generic type '{name}' in version {version} expects {expected} type argument(s), got {found}")]
    GenericArityMismatch { name: String, expected: usize, found: usize, version: i128 },
    #[error("generic instantiation '{name}' in version {version} collides with an existing type of the same name")]
    GenericNameCollision { name: String, version: i128 },
    #[error("type '{type_name}' in version {version} drops a type parameter via `_` but field '{field}' still references it — remove or retype it in this diff")]
    UnresolvedGenericWildcard { field: String, type_name: String, version: i128 },
    #[error("version {version}: enum '{type_name}' has no variant '{variant}'")]
    UnknownEnumVariant { type_name: String, variant: String, version: i128 },
    #[error("type '{name}' in version {version} uses 'extends' but body must be a diff")]
    ExtendsWithFullDefinition { name: String, version: i128 },
    #[error("diff op '{op}' references unknown field '{field}' in type '{type_name}' version {version}")]
    FieldNotFound { op: &'static str, field: String, type_name: String, version: i128 },
    #[error("field '{field}' in version {version} doesn't have a default value")]
    MissingDefault { field: String, version: i128 },
    #[error("field '{field}' in version {version} has a fixed {kind} of {expected} entries but default value has {got} entries")]
    FixedSizeDefaultLengthMismatch { field: String, kind: &'static str, expected: usize, got: usize, version: i128 },
    #[error("version {version}: diff adds field `{field}` but it already exists")]
    FieldAlreadyExists { version: i128, field: String },
    #[error("field '{field}' in version {version} has a fixed string of {expected} bytes but default value is {got} bytes")]
    FixedStringDefaultLengthMismatch { field: String, expected: usize, got: usize, version: i128 },
    #[error("version {version}: {kind} fixed size {n} is too large, consider not using a fixed size")]
    FixedSizeTooLarge { kind: &'static str, n: usize, version: i128 },
    #[error("version {version}: type mismatch: expected {expected}, got {got}")]
    TypeMismatch { expected: String, got: String, version: i128 },
    #[error("version {version}: varints cannot be used in const fields")]
    VarintsCannotBeConst { version: i128 },
    #[error("version {version}: invalid vfloat: {reason}")]
    InvalidVFloat { reason: String, version: i128 },
    #[error("version {version}: vfloat range is too large: {range}")]
    VFloatRangeTooLarge { range: f64, version: i128 },
    #[error("field '{field}' in version {version}'s default value {value} is out of range (min: {min}, max: {max})")]
    VFloatDefaultOutOfRange { field: String, value: f64, min: f64, max: f64, version: i128 },
    #[error("field '{field}' in version {version}'s default value {} is out of range (min: {}, max: {})", bounds.value, bounds.min, bounds.max)]
    IntDefaultOutOfRange { field: String, bounds: Box<IntRangeBounds>, version: i128 },
    #[error("version {version}: `(delta)` can only be applied to integer array elements (u8/u16/u32/u64/i8/i16/i32/i64), not `{type_desc}`")]
    InvalidDeltaElementType { type_desc: String, version: i128 },
    #[error("version {version}: reserved variant name `{name}` cannot be used in type `{type_name}`")]
    ReservedVariantName { name: String, type_name: String, version: i128 },
    #[error("version {version}: lazy field '{field}' added via diff must be optional (`lazy T?`) so older messages can default to None")]
    LazyDiffFieldMustBeOptional { field: String, version: i128 },
    #[error("version {version}: field '{field}' in type '{type_name}': `seekable` is only allowed on root schema fields, since accessors are generated against the schema's own per-version decoders")]
    SeekableOnlyOnRootFields { field: String, type_name: String, version: i128 },
    #[error("unknown import alias '{alias}'")]
    UnknownImportAlias { alias: String },
    #[error("import '{alias}' references version {version} but schema only has versions up to {max}")]
    ImportVersionOutOfRange { alias: String, version: i128, max: i128 },
    #[error("{}", if *is_root { format!("could not find file '{path}'") } else { format!("import path '{path}' could not be found") })]
    ImportNotFound { path: String, is_root: bool, origin: PathBuf },
    #[error("{}", if *is_root { format!("file '{path}' is not valid UTF-8 (invalid byte at offset {offset})") } else { format!("import is not valid UTF-8: {path} (invalid byte at offset {offset})") })]
    ImportNotUtf8 { path: String, offset: usize, is_root: bool, origin: PathBuf },
    #[error("{}", if *is_root { format!("failed to read file '{path}': {kind}") } else { format!("failed to read import '{path}': {kind}") })]
    ImportReadFailed { path: String, is_root: bool, origin: PathBuf, kind: io::ErrorKind },
    #[error("circular import detected: {chain}")]
    CircularImport { chain: String, origin: PathBuf },
    #[error("{src}")]
    ImportParseFailed { path: String, src: String },
    #[error("schema must have at least one version")]
    NoVersions {  },
    #[error("type '{name}' in version {version} has the same name as its enclosing schema '{name}' — rename one of them")]
    TypeNameShadowsSchema { name: String, version: i128 },
    #[error("'box' is a reserved builtin type and cannot be aliased with `as`, or redeclared")]
    InvalidBoxUsage {  },
    #[error("version {version}: invalid constraint: {reason}")]
    InvalidConstraint { reason: String, version: i128 },
    #[error("version {version}: invalid `intern`: {reason}")]
    InvalidIntern { reason: String, version: i128 },
    #[error("type '{type_name}' in version {version} is recursive without `box<>`: {cycle} forms a cycle — wrap at least one field in `box<T>` to break it")]
    UnboxedRecursiveType { type_name: String, cycle: String, version: i128 },
    #[error("version {version}: field '{field}' can't be retyped from '{old_type}' to unrelated type '{new_type}' — add a new field instead")]
    IncompatibleStructRetype { field: Box<str>, old_type: Box<str>, new_type: Box<str>, version: i128 },
}

impl AnalysisError {
    fn source_path<'a>(&'a self, root: &'a Path) -> &'a Path {
        match self {
            AnalysisError::ImportParseFailed { path, .. } => Path::new(path.as_str()),
            AnalysisError::ImportNotFound { origin, .. }
            | AnalysisError::ImportNotUtf8 { origin, .. }
            | AnalysisError::ImportReadFailed { origin, .. }
            | AnalysisError::CircularImport { origin, .. } => origin.as_path(),
            _ => root,
        }
    }

    pub fn render(&self, root: &Path) -> String {
        render_snippet("error", &self.to_string(), self.line() as usize, self.span(), self.source_path(root))
    }
}

pub(crate) fn render_snippet(severity: &str, message: &str, line: usize, span: Span, source_path: &Path) -> String {
    if line == 0 {
        return format!("{severity}: {message}\n");
    }
    let source = std::fs::read_to_string(source_path).unwrap_or_default();
    let canonical = source_path.canonicalize().unwrap_or_else(|_| source_path.to_path_buf()).display().to_string();
    let display_path = canonical.strip_prefix(r"\\?\").unwrap_or(&canonical);

    let line_idx = line.saturating_sub(1);
    let line_text = source.lines().nth(line_idx).unwrap_or("");
    let line_start: usize = source.split_inclusive('\n').take(line_idx).map(str::len).sum();
    let col_start = span.start.saturating_sub(line_start);
    let caret_len = span.end.saturating_sub(line_start).saturating_sub(col_start).max(1);
    let gutter = line.to_string();
    let pad = " ".repeat(gutter.len());
    format!(
        "{severity}: {message}\n {pad} --> {display_path}:{line}:{col_start}\n {pad} |\n {gutter} | {line_text}\n {pad} | {}{}\n",
        " ".repeat(col_start),
        "^".repeat(caret_len),
    )
}

#[derive(Debug, Clone, Error)]
pub enum SchemaWarning {
    #[error(
        "version {version}: field '{field}' is `seekable` and reaches the intern table through a container or named type, so seeking it materializes the whole table. a bare `seekable intern string` resolves a single index instead"
    )]
    SeekMaterializesInternTable { field: String, version: i128, span: Span, line: u32 },

    #[error(
        "version {version}: field '{field}' was `seekable` in version {was} but this `~` does not restate it, so its accessors will no longer be generated. write `~ {field}: seekable ...` to keep them"
    )]
    SeekableDroppedByDiff { field: String, was: i128, version: i128, span: Span, line: u32 },
}

impl SchemaWarning {
    pub fn span(&self) -> Span {
        match self {
            Self::SeekMaterializesInternTable { span, .. } | Self::SeekableDroppedByDiff { span, .. } => *span,
        }
    }
    pub fn line(&self) -> u32 {
        match self {
            Self::SeekMaterializesInternTable { line, .. } | Self::SeekableDroppedByDiff { line, .. } => *line,
        }
    }
    pub fn render(&self, root: &Path) -> String {
        render_snippet("warning", &self.to_string(), self.line() as usize, self.span(), root)
    }
}

#[derive(Debug, Error)]
pub enum LoadError {
    #[error("file not found")]
    NotFound,
    #[error("not valid UTF-8 (invalid byte at offset {offset})")]
    NotUtf8 { offset: usize },
    #[error("read failed: {kind}")]
    Io { kind: io::ErrorKind },
}

impl IndexableError for LoadError {
    fn line(&self) -> u32 {
        0
    }
    fn span(&self) -> Span {
        Span::new(0, 0)
    }
}

#[derive(Debug, Error)]
pub enum SchemaError {
    #[error(transparent)]
    Lex(#[from] LexError),
    #[error(transparent)]
    Parse(#[from] ParseError),
    #[error(transparent)]
    Analysis(#[from] AnalysisError),
    #[error(transparent)]
    Load(#[from] LoadError),
}
