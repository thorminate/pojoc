#[cfg(feature = "compare-benches")]
macro_rules! generated {
    ($vis:vis $name:ident, $path:literal) => {
        $vis mod $name {
            #![allow(warnings, clippy::all)]
            include!(concat!(env!("OUT_DIR"), $path));
        }
    };
}

macro_rules! generated_strict {
    ($vis:vis $name:ident, $path:literal) => {
        $vis mod $name {
            include!(concat!(env!("OUT_DIR"), $path));
        }
    };
}

#[cfg(feature = "compare-benches")]
generated!(pub proto_player,  "/proto_player.rs");
#[cfg(feature = "compare-benches")]
generated!(pub player_capnp,  "/schemas/player_capnp.rs");
#[cfg(feature = "compare-benches")]
generated!(flatbuf, "/flatbuf.rs");
#[cfg(feature = "compare-benches")]
generated!(pub player_bebop,  "/bebop-schema/player.rs");
generated_strict!(pub pojoc_player, "/pojoc_player.rs");
generated_strict!(pub pojoc_edge,   "/pojoc_edge.rs");
generated_strict!(pub pojoc_recursive, "/pojoc_recursive.rs");
generated_strict!(pub pojoc_constraints, "/pojoc_constraints.rs");
generated_strict!(pub pojoc_interning, "/pojoc_interning.rs");
generated_strict!(pub pojoc_union_width, "/pojoc_union_width.rs");
generated_strict!(pub pojoc_seek_bench, "/pojoc_seek_bench.rs");
generated_strict!(pub pojoc_seek_many, "/pojoc_seek_many.rs");
generated_strict!(pub pojoc_seek_nested, "/pojoc_seek_nested.rs");
generated_strict!(pub pojoc_nested_pluck, "/pojoc_nested_pluck.rs");
generated_strict!(pub pojoc_seek_retype, "/pojoc_seek_retype.rs");
generated_strict!(pub pojoc_read_offsets, "/pojoc_read_offsets.rs");
generated_strict!(pub pojoc_stdio_bench, "/pojoc_stdio_bench.rs");
generated_strict!(pub pojoc_stdio_hybrid, "/pojoc_stdio_hybrid.rs");
generated_strict!(pub pojoc_stdio_lazy, "/pojoc_stdio_lazy.rs");
generated_strict!(pub pojoc_import_root, "/pojoc_import_root.rs");
generated_strict!(pub pojoc_typescript_fixed_records, "/pojoc_typescript_fixed_records.rs");
generated_strict!(pub pojoc_fixed_envelope, "/pojoc_fixed_envelope.rs");

generated_strict!(pub pojoc_wire_tail, "/pojoc_wire_tail.rs");
generated_strict!(pub pojoc_wire_tail_union, "/pojoc_wire_tail_union.rs");

#[cfg(feature = "compare-benches")]
pub use flatbuf::fb_player;
pub mod stdio_rkyv;

#[cfg(feature = "compare-benches")]
generated!(pub proto_intern_bench, "/proto_intern_bench.rs");
#[cfg(feature = "compare-benches")]
generated!(pub intern_bench_capnp, "/schemas/intern_bench_capnp.rs");
#[cfg(feature = "compare-benches")]
generated!(flatbuf_intern_bench, "/flatbuf_intern_bench.rs");
#[cfg(feature = "compare-benches")]
generated!(pub intern_bench_bebop, "/bebop-schema/intern_bench.rs");
generated_strict!(pub pojoc_intern_bench, "/pojoc_intern_bench.rs");

#[cfg(feature = "compare-benches")]
pub use flatbuf_intern_bench::fb_intern_bench;
