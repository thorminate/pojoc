use clap::{Args, Parser, Subcommand, ValueEnum};
use pojoc_build::codegen::typescript::{GenerationOptions, RuntimeProfile, generate_with_options};
use pojoc_build::codegen::{RustOptions, generate_with_options as generate_rust};
use pojoc_build::core::types::TypeId;
use pojoc_build::schema::ImportOrchestrator;
use pojoc_build::schema::ir::ir_types::{FieldIR, ResolvedConst, ResolvedSchema, latest_by_name};
use pojoc_build::schema::render::{render_default_value, render_modifiers, render_type_ref, rust_type_to_schema};
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

mod binary;

#[derive(Parser)]
#[command(name = "pojoc", version, about = "Pojoc schema compiler")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum Target {
    Rust,
    #[value(alias = "ts")]
    Typescript,
}

#[derive(Args)]
struct BuildArgs {
    /// Entry-point .pojoc file
    input: PathBuf,

    /// Output directory for generated source files
    #[arg(short, long, default_value = "out")]
    out_dir: PathBuf,

    /// Output target for the generated codec.
    #[arg(long, value_enum, default_value = "rust")]
    target: Target,

    /// Embed the runtime in the generated TypeScript module.
    #[arg(long)]
    standalone: bool,

    /// Omit dedicated TypeScript seek code for older wire layouts.
    #[arg(long)]
    compact: bool,

    /// Select the Node.js profile for TypeScript.
    #[arg(long, conflicts_with = "bun")]
    node: bool,

    /// Select the Bun profile for TypeScript.
    #[arg(long)]
    bun: bool,

    /// Print per-file diagnostics
    #[arg(short, long)]
    verbose: bool,

    /// Don't emit Serialize/Deserialize derives/impls in generated code.
    /// The consuming crate's `pojoc` dependency must have its own `serde`
    /// feature disabled to match, or the generated code won't compile.
    /// The standalone executable also omits its JSON stdio modes.
    #[arg(long)]
    no_serde: bool,

    /// Also compile a standalone, schema-specific executable using Cargo.
    #[arg(long = "bin")]
    emit_bin: bool,

    /// Use a specific Pojoc runtime crate for the standalone executable.
    #[arg(long, requires = "emit_bin", value_name = "DIR")]
    runtime_path: Option<PathBuf>,
}

#[derive(Subcommand)]
enum Command {
    /// Compile a schema and write output to disk
    Build(BuildArgs),

    /// Check a schema without writing output
    Check {
        /// Entry-point .pojoc file
        input: PathBuf,

        /// Print per-file diagnostics
        #[arg(short, long)]
        verbose: bool,
    },

    /// Print the schema's latest version with every diff applied
    Show {
        /// Entry-point .pojoc file
        input: PathBuf,

        /// Only print the root fields, omitting declared types
        #[arg(short, long)]
        fields_only: bool,
    },
}

fn main() {
    let res = match Cli::parse().command {
        Command::Build(args) => build(args),
        Command::Check { input, verbose } => {
            let t = Instant::now();
            resolve(&input).map(|_| log_ms(verbose, "check passed", t))
        }
        Command::Show { input, fields_only } => show(&input, fields_only),
    };
    if let Err(msg) = res {
        if !msg.is_empty() {
            eprintln!("error: {msg}");
        }
        std::process::exit(1);
    }
}

fn resolve(input: &Path) -> Result<Arc<ResolvedSchema>, String> {
    match ImportOrchestrator::new().resolve_root(input) {
        Ok(schema) => {
            for (w, p) in schema.warnings_recursive(input) {
                eprint!("{}", w.render(p));
            }
            Ok(schema)
        }
        Err(e) => {
            eprint!("{}", e.render(input));
            Err(String::new())
        }
    }
}

fn log_ms(verbose: bool, label: &str, t: Instant) {
    if verbose {
        println!("\x1b[2m  {label} in {:.1}ms\x1b[0m", t.elapsed().as_secs_f64() * 1000.0);
    }
}

fn build(a: BuildArgs) -> Result<(), String> {
    match a.target {
        Target::Rust if a.standalone => {
            return Err("--standalone is a TypeScript target option".into());
        }
        Target::Rust if a.compact => return Err("--compact is a TypeScript target option".into()),
        Target::Rust if a.node || a.bun => {
            let flag = if a.node { "--node" } else { "--bun" };
            return Err(format!("{flag} is a TypeScript target option"));
        }
        Target::Typescript if a.emit_bin || a.no_serde => {
            return Err("--bin and --no-serde are Rust target options".into());
        }
        _ => {}
    }

    let t = Instant::now();
    let schema = resolve(&a.input)?;
    log_ms(a.verbose, "parsed & analyzed", t);

    let t = Instant::now();
    let (code, ext) = match a.target {
        Target::Rust => (generate_rust(&schema, RustOptions { emit_serde: !a.no_serde }), ".rs"),
        Target::Typescript => {
            let runtime = if a.bun {
                RuntimeProfile::Bun
            } else if a.node {
                RuntimeProfile::Node
            } else {
                RuntimeProfile::Portable
            };
            let code = generate_with_options(&schema, GenerationOptions { standalone: a.standalone, runtime, compact: a.compact })
                .map_err(|e| e.to_string())?;
            (code, ".ts")
        }
    };
    log_ms(a.verbose, "codegen", t);

    if !a.out_dir.exists() {
        std::fs::create_dir_all(&a.out_dir).map_err(|e| format!("could not create output dir `{}`: {e}", a.out_dir.display()))?;
    }
    let stem = a.input.file_stem().unwrap();
    let mut name = stem.to_os_string();
    name.push(ext);
    let out_file = a.out_dir.join(name);

    let t = Instant::now();
    std::fs::write(&out_file, &code).map_err(|e| format!("could not write `{}`: {e}", out_file.display()))?;
    log_ms(a.verbose, &format!("wrote `{}`", out_file.display()), t);

    if a.emit_bin {
        binary::build(&a.out_dir, stem, &code, a.no_serde, a.runtime_path.as_deref())
            .map_err(|e| format!("could not build standalone executable: {e}"))?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Style(bool);

impl Style {
    fn detect() -> Self {
        Self(std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none())
    }
    fn paint(self, code: &str, s: &str) -> String {
        if self.0 { format!("\x1b[{code}m{s}\x1b[0m") } else { s.into() }
    }
    fn assign(self, lit: &str) -> String {
        format!("{} {}", self.paint("2", "="), self.paint("33", lit))
    }
}

fn paint_type(s: Style, rendered: &str) -> String {
    let (mut out, mut word) = (String::new(), String::new());
    let flush = |w: &mut String, o: &mut String| {
        if !w.is_empty() {
            let code = match w.as_str() {
                "intern" | "delta" => "32",
                "min" | "max" | "step" => "2",
                w if w.starts_with(|c: char| c.is_ascii_digit() || c == '-') => "33",
                _ => "36",
            };
            o.push_str(&s.paint(code, w));
            w.clear();
        }
    };
    for c in rendered.chars() {
        if c.is_alphanumeric() || matches!(c, '_' | '.' | '-') {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            if c.is_whitespace() {
                out.push(c);
            } else {
                out.push_str(&s.paint("2", &c.to_string()));
            }
        }
    }
    flush(&mut word, &mut out);
    out
}

fn latest_sorted<V>(map: &HashMap<TypeId, V>) -> Vec<(String, &V)> {
    let mut out: Vec<_> = latest_by_name(map).into_iter().map(|(n, (_, v))| (n, v)).collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn struct_lines(s: Style, consts: &[ResolvedConst], fields: &[FieldIR]) -> Vec<String> {
    consts
        .iter()
        .map(|c| {
            format!(
                "{}: {} {} {}",
                c.name,
                s.paint("35", "const"),
                paint_type(s, rust_type_to_schema(c.rust_type)),
                s.assign(&render_default_value(&c.value))
            )
        })
        .chain(fields.iter().map(|f| {
            let mods = render_modifiers(f);
            let mut out = format!("{}: ", f.name);
            if !mods.is_empty() {
                out.push_str(&s.paint("32", mods.trim_end()));
                out.push(' ');
            }
            out.push_str(&paint_type(s, &render_type_ref(&f.ty)));
            if let Some(d) = f.default.as_ref().map(render_default_value).filter(|d| !d.is_empty()) {
                out.push(' ');
                out.push_str(&s.assign(&d));
            }
            out
        }))
        .collect()
}

fn print_block(s: Style, kw: &str, name: Option<&str>, body: Vec<String>) {
    let head = match name {
        Some(n) => format!("{} {}", s.paint("35", kw), s.paint("1;33", n)),
        None => s.paint("35", kw),
    };
    if body.is_empty() {
        println!("\n{head} {}", s.paint("2", "{}"));
        return;
    }
    println!("\n{head} {}", s.paint("2", "{"));
    for line in body {
        println!("  {line}");
    }
    println!("{}", s.paint("2", "}"));
}

fn show(input: &Path, fields_only: bool) -> Result<(), String> {
    let schema = resolve(input)?;
    let latest = schema.versions.last().ok_or("schema declares no versions")?;
    let s = Style::detect();
    let count = schema.versions.len();
    let suffix = if count > 1 { s.paint("2", &format!(" (latest of {count})")) } else { String::new() };
    println!(
        "{} {} {}{suffix}",
        s.paint("35", "schema"),
        s.paint("1;33", &schema.name_hint),
        s.paint("2", &format!("v{}", latest.version)),
    );
    if !fields_only {
        for (n, e) in latest_sorted(&schema.enums.enums) {
            let body = e.variants.iter().map(|v| format!("{} {}", v.name, s.assign(&v.wire_value.to_string()))).collect();
            print_block(s, "enum", Some(&n), body);
        }
        for (n, b) in latest_sorted(&schema.bitsets.bitsets) {
            print_block(s, "bitset", Some(&n), b.variants.iter().map(|v| v.name.clone()).collect());
        }
        for (n, u) in latest_sorted(&schema.unions.unions) {
            let body = u.variants.iter().map(|v| format!("{}: {}", v.name, paint_type(s, &render_type_ref(&v.payload)))).collect();
            print_block(s, "union", Some(&n), body);
        }
        for (n, t) in latest_sorted(&schema.types.types) {
            print_block(s, "type", Some(&n), struct_lines(s, &t.const_fields, &t.fields));
        }
    }
    print_block(s, "fields", None, struct_lines(s, &latest.const_fields, &latest.fields));
    Ok(())
}
