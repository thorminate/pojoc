use super::{WireSize, normalize_type};

pub(crate) struct PrimitiveInfo {
    pub canonical: &'static str,
    pub wire_size: WireSize,
    pub rust_type: &'static str,
    pub rust_default: &'static str,
    pub typescript_type: &'static str,
    pub typescript_array: Option<&'static str>,
    pub typescript_reader: Option<&'static str>,
    pub typescript_read_fn: &'static str,
    pub typescript_writer: &'static str,
}

#[rustfmt::skip]
pub(crate) fn primitive_info(name: &str) -> Option<PrimitiveInfo> {
    use WireSize::{Fixed, Variable};
    let p = |canonical, rust_type, typescript_type, rust_default, wire_size, typescript_array, typescript_reader, typescript_read_fn, typescript_writer| {
        Some(PrimitiveInfo { canonical, wire_size, rust_type, rust_default, typescript_type, typescript_array, typescript_reader, typescript_read_fn, typescript_writer })
    };
    match normalize_type(name) {
        "u8"       => p("u8",       "u8",        "number",  "0u8",    Fixed(1), Some("Uint8Array"),     Some("getUint8"),     "readByte",     "writeU8"),
        "i8"       => p("i8",       "i8",        "number",  "0i8",    Fixed(1), Some("Int8Array"),      Some("getInt8"),      "readI8",       "writeI8"),
        "u16"      => p("u16",      "u16",       "number",  "0u16",   Fixed(2), Some("Uint16Array"),    Some("getUint16"),    "readU16",      "writeU16"),
        "i16"      => p("i16",      "i16",       "number",  "0i16",   Fixed(2), Some("Int16Array"),     Some("getInt16"),     "readI16",      "writeI16"),
        "u32"      => p("u32",      "u32",       "number",  "0u32",   Fixed(4), Some("Uint32Array"),    Some("getUint32"),    "readU32",      "writeU32"),
        "i32"      => p("i32",      "i32",       "number",  "0i32",   Fixed(4), Some("Int32Array"),     Some("getInt32"),     "readI32",      "writeI32"),
        "u64"      => p("u64",      "u64",       "bigint",  "0u64",   Fixed(8), Some("BigUint64Array"), Some("getBigUint64"), "readU64",      "writeU64"),
        "i64"      => p("i64",      "i64",       "bigint",  "0i64",   Fixed(8), Some("BigInt64Array"),  Some("getBigInt64"),  "readI64",      "writeI64"),
        "f32"      => p("f32",      "f32",       "number",  "0.0f32", Fixed(4), Some("Float32Array"),   Some("getFloat32"),   "readF32",      "writeF32"),
        "f64"      => p("f64",      "f64",       "number",  "0.0f64", Fixed(8), Some("Float64Array"),   Some("getFloat64"),   "readF64",      "writeF64"),
        "bool"     => p("bool",     "bool",      "boolean", "false",  Fixed(1), None,                   Some("getUint8"),     "readBool",     "writeBool"),
        "varint32" => p("varint32", "u32",       "number",  "0u32",   Variable, None,                   None,                 "readVarint32", "writeVarint32Value"),
        "varint64" => p("varint64", "u64",       "bigint",  "0u64",   Variable, None,                   None,                 "readVarint",   "writeVarint64Value"),
        "string"   => p("string",   "&'buf str", "string",  "\"\"",   Variable, None,                   None,                 "readString",   "writeString"),
        _ => None,
    }
}
