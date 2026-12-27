use crate::schema::ast::ImportDeclAst;
use crate::schema::error::AnalysisError;
use crate::schema::ir::analyzer::SchemaAnalyzer;
use crate::schema::ir::ir_types::ResolvedSchema;
use crate::schema::lexer::Lexer;
use crate::schema::parser::Parser;
use crate::schema::span::Span;
use crate::schema::{IndexableError, LoadError, SchemaAst};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{fs, io};

#[derive(Default)]
pub struct ImportOrchestrator {
    cache: HashMap<PathBuf, Arc<ResolvedSchema>>,
    in_progress: Vec<PathBuf>,
}

impl ImportOrchestrator {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn source_paths(&self) -> impl Iterator<Item = &Path> {
        self.cache.keys().map(PathBuf::as_path)
    }

    pub fn resolve_root(&mut self, path: &Path) -> Result<Arc<ResolvedSchema>, AnalysisError> {
        let can = self.canonicalize(path, path, Span::new(0, 0), 0, true)?;
        self.resolve_canonical(can, path, Span::new(0, 0), 0, true)
    }

    pub fn resolve_imports_for(&mut self, ast: &SchemaAst, own: &Path) -> Result<HashMap<String, Arc<ResolvedSchema>>, AnalysisError> {
        let can = fs::canonicalize(own).unwrap_or_else(|_| own.to_path_buf());
        self.in_progress.push(can.clone());
        let res = self.resolve_import_list(&ast.imports, own);
        self.in_progress.retain(|p| p != &can);
        res
    }

    fn resolve_import_list(
        &mut self,
        decls: &[ImportDeclAst],
        importer: &Path,
    ) -> Result<HashMap<String, Arc<ResolvedSchema>>, AnalysisError> {
        let base = importer.parent().unwrap_or_else(|| Path::new("."));
        let mut imports = HashMap::new();
        for d in decls {
            let can = self.canonicalize(&base.join(&d.path), importer, d.span, d.line, false)?;
            imports.insert(d.alias.clone(), self.resolve_canonical(can, importer, d.span, d.line, false)?);
        }
        Ok(imports)
    }

    fn canonicalize(&self, path: &Path, importer: &Path, span: Span, line: u32, is_root: bool) -> Result<PathBuf, AnalysisError> {
        fs::canonicalize(path).map_err(|_| AnalysisError::ImportNotFound {
            path: path.display().to_string(),
            is_root,
            origin: importer.to_path_buf(),
            span,
            line,
        })
    }

    fn resolve_canonical(
        &mut self,
        can: PathBuf,
        importer: &Path,
        span: Span,
        line: u32,
        is_root: bool,
    ) -> Result<Arc<ResolvedSchema>, AnalysisError> {
        if let Some(c) = self.cache.get(&can) {
            return Ok(c.clone());
        }
        let origin = importer.to_path_buf();
        if let Some(idx) = self.in_progress.iter().position(|p| p == &can) {
            let chain = self.in_progress[idx..]
                .iter()
                .chain(std::iter::once(&can))
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(" → ");
            return Err(AnalysisError::CircularImport { chain, origin, span, line });
        }
        let path = can.display().to_string();
        let source = load_source(&can).map_err(|e| match e {
            LoadError::NotFound => AnalysisError::ImportNotFound { path, is_root, origin, span, line },
            LoadError::NotUtf8 { offset } => AnalysisError::ImportNotUtf8 { path, offset, is_root, origin, span, line },
            LoadError::Io { kind } => AnalysisError::ImportReadFailed { path, is_root, origin, span, line, kind },
        })?;
        self.in_progress.push(can.clone());
        let outcome = self.load_and_analyze(&can, &source);
        self.in_progress.pop();
        let resolved = outcome?;
        self.cache.insert(can, resolved.clone());
        Ok(resolved)
    }

    fn load_and_analyze(&mut self, can: &Path, source: &str) -> Result<Arc<ResolvedSchema>, AnalysisError> {
        let me = |e: &dyn IndexableError, m: String| AnalysisError::ImportParseFailed {
            path: can.display().to_string(),
            src: m,
            span: e.span(),
            line: e.line(),
        };
        let tokens = Lexer::new(source).tokenize().map_err(|e| me(&e, e.to_string()))?;
        let ast = Parser::new(tokens).parse_schema().map_err(|e| me(&e, e.to_string()))?;
        let imports = self.resolve_import_list(&ast.imports, can)?;
        let mut analyzer = SchemaAnalyzer::new(&ast, imports);
        analyzer.run()?;
        let mut resolved = analyzer.finish()?;
        resolved.source_path = Some(can.to_path_buf());
        Ok(Arc::new(resolved))
    }
}

fn load_source(path: &Path) -> Result<String, LoadError> {
    let bytes = fs::read(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => LoadError::NotFound,
        kind => LoadError::Io { kind },
    })?;
    let mut s = String::from_utf8(bytes).map_err(|e| LoadError::NotUtf8 { offset: e.utf8_error().valid_up_to() })?;
    if s.starts_with('\u{feff}') {
        s.drain(..3);
    }
    Ok(s)
}
