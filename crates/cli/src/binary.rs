use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::Command;

pub fn build(out_dir: &Path, stem: &OsStr, codec: &str, no_serde: bool, runtime_path: Option<&Path>) -> io::Result<()> {
    let runtime = runtime_dependency(runtime_path)?;
    let out_dir = out_dir.canonicalize()?;
    let project = tempfile::tempdir_in(&out_dir)?;
    let path = project.path();
    let src = path.join("src");
    std::fs::create_dir(&src)?;
    std::fs::write(src.join("codec.rs"), codec)?;
    let (json_mode, features, serde) = if no_serde {
        ("", "", "")
    } else {
        (", json", ", features = [\"sidecar-json\"]", "serde = { version = \"1\", features = [\"derive\"] }\n")
    };
    std::fs::write(
        src.join("main.rs"),
        format!("pub mod codec {{ include!(\"codec.rs\"); }}\npojoc::stdio_sidecar!(codec{json_mode});\n"),
    )?;
    std::fs::write(
        path.join("Cargo.toml"),
        format!(
            "[package]\nname = \"pojoc-sidecar\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\
             [workspace]\n[dependencies]\npojoc = {{ {runtime}, default-features = false{features} }}\n{serde}"
        ),
    )?;

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status =
        Command::new(cargo).current_dir(path).args(["install", "--path", ".", "--root", "install", "--no-track", "--quiet"]).status()?;
    if !status.success() {
        return Err(io::Error::other(format!("Cargo exited with {status}")));
    }

    let suffix = std::env::consts::EXE_SUFFIX;
    let exe = path.join("install").join("bin").join(format!("pojoc-sidecar{suffix}"));
    let mut out_name = stem.to_os_string();
    out_name.push(suffix);
    std::fs::rename(exe, out_dir.join(out_name))
}

fn runtime_dependency(runtime_path: Option<&Path>) -> io::Result<String> {
    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtime");
    let path = runtime_path.or_else(|| checkout.join("Cargo.toml").is_file().then_some(checkout.as_path()));
    let mut dep = format!("version = \"={}\"", env!("CARGO_PKG_VERSION"));
    if let Some(p) = path {
        let p = p.canonicalize().map_err(|e| io::Error::new(e.kind(), format!("runtime path `{}`: {e}", p.display())))?;
        if !p.join("Cargo.toml").is_file() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("missing Cargo.toml in runtime path `{}`", p.display())));
        }
        let s = p.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "runtime path must be UTF-8"))?;
        dep.push_str(&format!(", path = {}", serde_json::to_string(s).map_err(io::Error::other)?));
    }
    Ok(dep)
}
