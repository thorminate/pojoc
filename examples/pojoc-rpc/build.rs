use pojoc_build::{TypeScriptOptions, compile, compile_typescript};

fn main() {
    let output = std::env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR");
    for schema in [
        "schemas/user_query.pojoc",
        "schemas/user_batch.pojoc",
        "schemas/compact_user_batch.pojoc",
        "schemas/tenant_user_query.pojoc",
    ] {
        compile(schema, &output).unwrap_or_else(|error| panic!("{}", error.render()));
        compile_typescript(
            schema,
            &output,
            TypeScriptOptions {
                standalone: true,
                ..TypeScriptOptions::default()
            },
        )
        .unwrap_or_else(|error| panic!("{}", error.render()));
    }
}
