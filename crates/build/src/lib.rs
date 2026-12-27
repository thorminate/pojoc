//! Compile Pojoc schemas in Rust with `schema!` (the `macros`
//! feature), or generate files from a `build.rs`.
//!
//! ```no_run
//! let out_dir = std::env::var("OUT_DIR").unwrap();
//! pojoc_build::compile_dir("schemas", &out_dir).unwrap_or_else(|e| panic!("\n{}", e.render()));
//! ```

#[doc(hidden)]
pub use pojoc_compiler::{codegen, core, schema};

#[cfg(feature = "macros")]
pub use pojoc_build_macros::schema;

pub use codegen::RustOptions;
pub use codegen::typescript::{GenerationOptions as TypeScriptOptions, RuntimeProfile as TypeScriptRuntime};

use schema::{ImportOrchestrator, ir_types::ResolvedSchema};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("failed to compile schema {path}: {source}")]
    Analysis { path: PathBuf, source: Box<schema::AnalysisError> },
    #[error("failed to read directory {path}: {source}")]
    ReadDir { path: PathBuf, source: io::Error },
    #[error("failed to generate TypeScript for schema {path}: {source}")]
    TypeScript { path: PathBuf, source: codegen::typescript::Error },
    #[error("failed to write generated code to {path}: {source}")]
    Write { path: PathBuf, source: io::Error },
    #[error("schema path {0} has no file stem")]
    NoFileStem(PathBuf),
}

impl Error {
    pub fn render(&self) -> String {
        match self {
            Self::Analysis { path, source } => source.render(path),
            other => other.to_string(),
        }
    }
}

pub fn compile(schema: impl AsRef<Path>, out_dir: impl AsRef<Path>) -> Result<PathBuf, Error> {
    compile_with(schema.as_ref(), out_dir.as_ref(), ".rs", |r, _| Ok(codegen::generate(r)))
}

/// ```no_run
/// use pojoc_build::{TypeScriptOptions, compile_typescript};
///
/// compile_typescript(
///     "schemas/user.pojoc",
///     "web/generated",
///     TypeScriptOptions {
///         standalone: true,
///         ..TypeScriptOptions::default()
///     },
/// )?;
/// # Ok::<(), pojoc_build::Error>(())
/// ```
pub fn compile_typescript(schema: impl AsRef<Path>, out_dir: impl AsRef<Path>, options: TypeScriptOptions) -> Result<PathBuf, Error> {
    compile_with(schema.as_ref(), out_dir.as_ref(), ".ts", |r, path| {
        codegen::typescript::generate_with_options(r, options).map_err(|source| Error::TypeScript { path: path.to_path_buf(), source })
    })
}

fn compile_with(
    schema_path: &Path,
    out_dir: &Path,
    suffix: &str,
    emit: impl FnOnce(&Arc<ResolvedSchema>, &Path) -> Result<String, Error>,
) -> Result<PathBuf, Error> {
    println!("cargo:rerun-if-changed={}", schema_path.display());
    let mut orch = ImportOrchestrator::new();
    let resolved =
        orch.resolve_root(schema_path).map_err(|source| Error::Analysis { path: schema_path.to_path_buf(), source: Box::new(source) })?;
    let mut imports: Vec<_> = orch.source_paths().collect();
    imports.sort_unstable();
    for p in imports {
        if Some(p) != resolved.source_path.as_deref() {
            println!("cargo:rerun-if-changed={}", p.display());
        }
    }
    for (w, p) in resolved.warnings_recursive(schema_path) {
        println!("cargo::warning={}: {}", p.display(), w);
    }
    let mut name = schema_path.file_stem().ok_or_else(|| Error::NoFileStem(schema_path.to_path_buf()))?.to_os_string();
    name.push(suffix);
    let out_path = out_dir.join(name);
    let code = emit(&resolved, schema_path)?;
    if std::fs::read(&out_path).as_deref().ok() != Some(code.as_bytes()) {
        std::fs::create_dir_all(out_dir).map_err(|source| Error::Write { path: out_dir.to_path_buf(), source })?;
        std::fs::write(&out_path, code).map_err(|source| Error::Write { path: out_path.clone(), source })?;
    }
    Ok(out_path)
}

pub fn compile_dir(schema_dir: impl AsRef<Path>, out_dir: impl AsRef<Path>) -> Result<Vec<PathBuf>, Error> {
    let (schema_dir, out_dir) = (schema_dir.as_ref(), out_dir.as_ref());
    println!("cargo:rerun-if-changed={}", schema_dir.display());
    let rd_err = |source| Error::ReadDir { path: schema_dir.to_path_buf(), source };
    let mut entries: Vec<_> = std::fs::read_dir(schema_dir)
        .map_err(rd_err)?
        .map(|e| e.map(|e| e.path()).map_err(rd_err))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "pojoc"))
        .collect();
    entries.sort();
    entries.into_iter().map(|p| compile(p, out_dir)).collect()
}
