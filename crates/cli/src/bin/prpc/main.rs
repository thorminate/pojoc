use clap::{Parser, Subcommand, ValueEnum};
use pojoc_build::codegen::{RustOptions, generate_with_options, typescript};
use pojoc_build::schema::ImportOrchestrator;
use std::collections::{BTreeSet, HashSet};
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod rust;
mod service;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Parser)]
#[command(version, about = "Generate typed pRPC services and Pojoc codecs")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Compile .prpc and .pojoc files into typed bindings.
    Generate {
        #[arg(long)]
        out_dir: PathBuf,
        #[arg(long, value_enum, default_value = "typescript")]
        target: Target,
        /// Files or glob patterns.
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Target {
    Rust,
    Typescript,
}

impl Target {
    fn extension(self) -> &'static str {
        match self {
            Self::Rust => "rs",
            Self::Typescript => "ts",
        }
    }

    fn compile(self, path: &Path) -> Result<String> {
        let schema = ImportOrchestrator::new()
            .resolve_root(path)
            .map_err(|error| error.render(path))?;
        for (warning, path) in schema.warnings_recursive(path) {
            eprint!("{}", warning.render(path));
        }
        match self {
            Self::Rust => Ok(generate_with_options(
                &schema,
                RustOptions { emit_serde: false },
            )),
            Self::Typescript => Ok(typescript::generate_with_options(
                &schema,
                typescript::GenerationOptions {
                    standalone: true,
                    runtime: typescript::RuntimeProfile::Portable,
                    compact: false,
                },
            )?),
        }
    }
}

fn main() -> ExitCode {
    let Command::Generate {
        out_dir,
        target,
        inputs,
    } = Cli::parse().command;
    match generate_inputs(&out_dir, target, &inputs) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn input_paths(inputs: &[PathBuf]) -> Result<BTreeSet<PathBuf>> {
    let mut paths = BTreeSet::new();
    let mut add = |path: PathBuf| -> Result<()> {
        if matches!(
            path.extension().and_then(|ext| ext.to_str()),
            Some("pojoc" | "prpc")
        ) {
            if !path.exists() {
                return Err(format!("Schema file does not exist: {}", path.display()).into());
            }
            if path.is_file() {
                paths.insert(std::path::absolute(path)?);
            }
        }
        Ok(())
    };
    for input in inputs {
        match input.to_str() {
            Some(pattern) if !input.exists() && pattern.contains(['*', '?', '[']) => {
                let options = glob::MatchOptions {
                    require_literal_leading_dot: true,
                    ..Default::default()
                };
                for path in glob::glob_with(pattern, options)? {
                    add(path?)?;
                }
            }
            _ => add(input.clone())?,
        }
    }
    if paths.is_empty() {
        return Err("No .pojoc or .prpc files matched the input".into());
    }
    Ok(paths)
}

fn generate_inputs(out: &Path, target: Target, inputs: &[PathBuf]) -> Result<()> {
    let paths = input_paths(inputs)?;
    let mut stems = HashSet::new();
    for path in &paths {
        if !stems.insert(path.file_stem()) {
            return Err("Input filenames must have distinct stems".into());
        }
    }

    for path in &paths {
        if path.extension().is_some_and(|ext| ext == "prpc") {
            generate_service(path, out, target)?;
        } else {
            let code = target.compile(path)?;
            write(
                &out.join(path.file_name().unwrap())
                    .with_extension(target.extension()),
                code,
            )?;
        }
    }
    Ok(())
}

fn write(path: &Path, code: String) -> Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    fs::write(path, code)
        .map_err(|error| format!("Could not write {}: {error}", path.display()).into())
}

fn generate_service(file: &Path, out: &Path, target: Target) -> Result<()> {
    let source = fs::read_to_string(file)
        .map_err(|error| format!("Could not read {}: {error}", file.display()))?;
    let service = service::parse(file, &source)?;
    let scratch = tempfile::tempdir()?;
    let inline = service
        .schemas
        .iter()
        .filter(|(_, schema)| matches!(schema, service::Schema::Inline(_)))
        .map(|(name, _)| format!("{name}.pojoc"))
        .collect();
    for (name, schema) in &service.schemas {
        if let service::Schema::Inline(source) = schema {
            let source = service::rewrite_imports(source, file.parent().unwrap(), &inline)?;
            fs::write(scratch.path().join(format!("{name}.pojoc")), source)?;
        }
    }
    let mut seen = HashSet::new();
    let codecs: Vec<_> = service
        .methods
        .iter()
        .flat_map(|m| [m.request, m.response])
        .filter(|name| seen.insert(*name))
        .collect();
    let stem = file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or("Expected a UTF-8 service filename")?;
    let directory = format!("{stem}.codecs");
    let code = match target {
        Target::Rust => rust::render(&service, &codecs, &directory)?,
        Target::Typescript => render_typescript(&service, &codecs, &directory),
    };
    let mut compiled = Vec::with_capacity(codecs.len());
    for name in codecs {
        let path = match &service.schemas[name] {
            service::Schema::File(path) => path.clone(),
            service::Schema::Inline(_) => scratch.path().join(format!("{name}.pojoc")),
        };
        compiled.push(target.compile(&path)?);
    }
    for (index, codec) in compiled.into_iter().enumerate() {
        write(
            &out.join(&directory)
                .join(format!("codec{index}.{}", target.extension())),
            codec,
        )?;
    }
    write(&out.join(format!("{stem}.{}", target.extension())), code)
}

fn render_typescript(service: &service::Service<'_>, codecs: &[&str], directory: &str) -> String {
    let quote = |value: &str| serde_json::to_string(value).unwrap();
    let mut out =
        String::from("import { defineService, pojocCodec, unary } from \"@pojoc/prpc\";\n");
    for index in 0..codecs.len() {
        let file = quote(&format!("./{directory}/codec{index}.ts"));
        writeln!(out, "import * as codec{index} from {file};").unwrap();
    }
    writeln!(
        out,
        "\nconst service = defineService({}, {{",
        quote(&service.path)
    )
    .unwrap();
    let bindings: std::collections::HashMap<_, _> = codecs
        .iter()
        .enumerate()
        .map(|(i, name)| (*name, i))
        .collect();
    for method in &service.methods {
        let options = if method.http_get {
            ", { httpGet: true }"
        } else {
            ""
        };
        writeln!(
            out,
            "  [{}]: unary(pojocCodec(codec{}), pojocCodec(codec{}), {}{options}),",
            quote(method.name),
            bindings[method.request],
            bindings[method.response],
            method.id
        )
        .unwrap();
    }
    out.push_str("});\n\n");
    if service.name != "default" {
        writeln!(out, "export {{ service as {} }};", service.name).unwrap();
    }
    out.push_str("export default service;\n");
    out
}
