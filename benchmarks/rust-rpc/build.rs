fn main() {
    tonic_prost_build::compile_protos("../rpc/board.proto").unwrap();
    let out = std::env::var_os("OUT_DIR").unwrap();
    for name in ["settings", "drawing", "recovery", "ack", "snapshot"] {
        let path = format!("../rpc/{name}.pojoc");
        println!("cargo:rerun-if-changed={path}");
        pojoc_build::compile(path, &out).unwrap_or_else(|error| panic!("{}", error.render()));
    }
}
