use super::literals::PRINT_WIDTH;
use std::collections::BTreeSet;
use std::fmt::Write;

pub(super) fn emit_decode(
    out: &mut String,
    current: u64,
    fixed_size: Option<u64>,
    reader: &str,
    single_version: bool,
) {
    out.push_str("\nexport function decode(input: Input): __Current {\n");
    // A one-byte current version can be recognized without parsing a varint.
    // Leave noncanonical headers and errors to __openFrame.
    if single_version && current < 128 {
        out.push_str(
            "  const data = input instanceof Uint8Array ? input : new Uint8Array(input);\n",
        );
        if let Some(size) = fixed_size {
            writeln!(out, "  if (data[0] === {current}) {{").unwrap();
            out.push_str("    const pos = 1;\n");
            writeln!(out, "    const end = pos + {size};").unwrap();
        } else {
            writeln!(out, "  if (data[0] === {current} && data.length >= 5) {{").unwrap();
            out.push_str(
                "    const pos = 5;\n    const size =\n      (data[1]! | (data[2]! << 8) | (data[3]! << 16) | (data[4]! << 24)) >>> 0;\n    const end = pos + size;\n",
            );
        }
        out.push_str(
            "    if (end <= data.length) {\n      const r = { data, view: undefined, pos, end, version };\n",
        );
        writeln!(out, "      return finishDecode(r, {reader}(r));").unwrap();
        out.push_str("    }\n  }\n  return __decodeFrame(__openFrame(data));\n");
    } else {
        out.push_str("  return __decodeFrame(__openFrame(input));\n");
    }
    out.push_str(
        r#"}

export function decodeFrom(input: Input, offset = 0) {
  const r = __openFrame(input, offset);
  return { value: __decodeFrame(r), version: r.version, offset: r.end };
}
"#,
    );
}

pub(super) fn emit_imports(out: &mut String, imports: &BTreeSet<&str>, runtime: &str) {
    let inline = format!(
        "import {{ {} }} from \"{runtime}\";",
        imports.iter().copied().collect::<Vec<_>>().join(", ")
    );
    if inline.len() <= PRINT_WIDTH {
        writeln!(out, "{inline}").unwrap();
    } else {
        out.push_str("import {\n");
        for item in imports {
            writeln!(out, "  {item},").unwrap();
        }
        writeln!(out, "}} from \"{runtime}\";").unwrap();
    }
}
