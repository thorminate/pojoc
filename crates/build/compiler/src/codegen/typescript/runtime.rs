use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

const MODULES: &[(&str, &str)] = &[
    ("Shared wire types", include_str!("runtime/types.ts")),
    ("Byte cursors and envelopes", include_str!("runtime/wire.ts")),
    ("Flat write cursor", include_str!("runtime/writer.ts")),
    ("Scalar writers", include_str!("runtime/scalar_writes.ts")),
    ("Scalar and packed values", include_str!("runtime/scalars.ts")),
    ("Payload operations", include_str!("runtime/compiled.ts")),
    ("Field access", include_str!("runtime/field_access.ts")),
    ("Bun varint reader", include_str!("runtime/profiles/bun/varint32.ts")),
    ("Bun string reader", include_str!("runtime/profiles/bun/text.ts")),
];

fn id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '$')
}

fn declarations(module: &'static str) -> Vec<(&'static str, &'static str)> {
    let body = module;
    let (mut starts, mut offset) = (Vec::new(), 0);
    for line in body.split_inclusive('\n') {
        let declaration = line.strip_prefix("export ").unwrap_or(line);
        if let Some(rest) = ["const ", "type ", "function "].iter().find_map(|k| declaration.strip_prefix(k)) {
            starts.push((rest.split(|c| !id_char(c)).next().unwrap(), offset));
        }
        offset += line.len();
    }
    starts
        .iter()
        .enumerate()
        .map(|(i, &(name, start))| {
            (name, body[start..starts.get(i + 1).map_or(body.len(), |&(_, s)| s)].trim_end().trim_start_matches("export "))
        })
        .collect()
}

pub(super) fn emit(out: &mut String, imports: &BTreeSet<&str>) {
    let modules: Vec<_> = MODULES.iter().map(|&(t, s)| (t, declarations(s))).collect();
    let by_name: BTreeMap<_, _> = modules.iter().flat_map(|(_, d)| d.iter().copied()).collect();
    let mut needed = BTreeSet::new();
    let mut pending: Vec<_> = imports.iter().map(|n| n.strip_prefix("type ").unwrap_or(n)).collect();
    while let Some(name) = pending.pop() {
        if needed.insert(name) {
            let decl = by_name.get(name).unwrap_or_else(|| panic!("missing standalone runtime declaration: {name}"));
            pending.extend(decl.split(|c| !id_char(c)).filter(|n| by_name.contains_key(n) && !needed.contains(n)));
        }
    }
    for (title, decls) in modules {
        let mut sel = decls.into_iter().filter(|(n, _)| needed.contains(n)).map(|(_, s)| s);
        if let Some(first) = sel.next() {
            writeln!(out, "// {title}.\n{first}").unwrap();
            for src in sel {
                writeln!(out, "\n{src}").unwrap();
            }
            out.push('\n');
        }
    }
}
