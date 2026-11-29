use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

const MODULES: &[(&str, &str)] = &[
    ("Shared wire types", include_str!("runtime/types.ts")),
    (
        "Byte cursors and envelopes",
        include_str!("runtime/wire.ts"),
    ),
    ("Flat write cursor", include_str!("runtime/writer.ts")),
    ("Scalar writers", include_str!("runtime/scalar_writes.ts")),
    (
        "Scalar and packed values",
        include_str!("runtime/scalars.ts"),
    ),
    ("Payload operations", include_str!("runtime/compiled.ts")),
    ("Field access", include_str!("runtime/field_access.ts")),
    (
        "Node string readers",
        include_str!("runtime/profiles/node/text.ts"),
    ),
    (
        "Node intern table readers",
        include_str!("runtime/profiles/node/table.ts"),
    ),
    (
        "Bun varint reader",
        include_str!("runtime/profiles/bun/varint32.ts"),
    ),
    (
        "Bun string reader",
        include_str!("runtime/profiles/bun/text.ts"),
    ),
];

fn identifier_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '$')
}

fn declarations(module: &'static str) -> Vec<(&'static str, &'static str)> {
    // These runtime modules use unindented, named declarations and keep their
    // imports and export lists outside the body.
    let (body, _) = module
        .split_once("\nexport ")
        .expect("runtime module must end with an export list");
    let mut starts = Vec::new();
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        for keyword in ["const ", "type ", "function "] {
            if let Some(rest) = line.strip_prefix(keyword) {
                let name = rest.split(|c| !identifier_char(c)).next().unwrap();
                starts.push((name, offset));
                break;
            }
        }
        offset += line.len();
    }
    starts
        .iter()
        .enumerate()
        .map(|(i, &(name, start))| {
            let end = starts.get(i + 1).map_or(body.len(), |&(_, start)| start);
            (name, body[start..end].trim_end())
        })
        .collect()
}

pub(super) fn emit(out: &mut String, imports: &BTreeSet<&str>) {
    let modules: Vec<_> = MODULES
        .iter()
        .map(|&(title, source)| (title, declarations(source)))
        .collect();
    let by_name: BTreeMap<_, _> = modules
        .iter()
        .flat_map(|(_, declarations)| declarations.iter().copied())
        .collect();
    let mut needed = BTreeSet::new();
    let mut pending: Vec<_> = imports
        .iter()
        .map(|name| name.strip_prefix("type ").unwrap_or(name))
        .collect();
    while let Some(name) = pending.pop() {
        if needed.insert(name) {
            let declaration = by_name
                .get(name)
                .unwrap_or_else(|| panic!("missing standalone runtime declaration: {name}"));
            pending.extend(
                declaration
                    .split(|c| !identifier_char(c))
                    .filter(|name| by_name.contains_key(name) && !needed.contains(name)),
            );
        }
    }

    for (title, declarations) in modules {
        let mut selected = declarations
            .into_iter()
            .filter(|(name, _)| needed.contains(name))
            .map(|(_, source)| source);
        if let Some(first) = selected.next() {
            writeln!(out, "// {title}.\n{first}").unwrap();
            for source in selected {
                writeln!(out, "\n{source}").unwrap();
            }
            out.push('\n');
        }
    }
}
