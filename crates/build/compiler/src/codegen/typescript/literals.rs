use std::collections::BTreeMap;
use std::fmt::{self, Write};

pub(super) const PRINT_WIDTH: usize = 80;

fn json_escape_double_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => write!(out, "\\u{:04x}", c as u32).unwrap(),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(super) fn string_literal(value: &str) -> String {
    let literal = json_escape_double_quoted(value);
    if value.matches('"').count() > value.matches('\'').count() {
        let inner = &literal[1..literal.len() - 1];
        format!("'{}'", inner.replace("\\\"", "\"").replace('\'', "\\'"))
    } else {
        literal
    }
}

pub(super) fn property_key(value: &str) -> String {
    if value.as_bytes().split_first().is_some_and(|(first, rest)| {
        (first.is_ascii_alphabetic() || matches!(first, b'_' | b'$'))
            && rest
                .iter()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'$'))
    }) {
        value.to_owned()
    } else {
        string_literal(value)
    }
}

pub(super) fn data_key(value: &str) -> String {
    if value == "__proto__" {
        r#"["__proto__"]"#.to_owned()
    } else {
        property_key(value)
    }
}

pub(super) fn emit_number_map<K: AsRef<str>, V: fmt::Display>(
    out: &mut String,
    entries: &BTreeMap<K, V>,
    indent: usize,
) {
    if entries.is_empty() {
        out.push_str("{}");
        return;
    }
    out.push_str("{\n");
    for (key, value) in entries {
        writeln!(
            out,
            "{:indent$}{}: {value},",
            "",
            property_key(key.as_ref()),
            indent = indent + 2
        )
        .unwrap();
    }
    write!(out, "{:indent$}}}", "").unwrap();
}

pub(super) fn emit_byte_array(out: &mut String, bytes: &[u8], indent: usize) {
    let column = out.rsplit('\n').next().unwrap_or_default().chars().count();
    let flat = format!(
        "[{}]",
        bytes
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
    if bytes.is_empty() || column + flat.chars().count() < PRINT_WIDTH {
        out.push_str(&flat);
        return;
    }
    out.push_str("[\n");
    let child_indent = indent + 2;
    let mut column = child_indent;
    write!(out, "{:child_indent$}", "").unwrap();
    for byte in bytes {
        let literal = byte.to_string();
        let width = literal.len() + 1;
        if column > child_indent && column + width + 1 > PRINT_WIDTH {
            writeln!(out).unwrap();
            write!(out, "{:child_indent$}", "").unwrap();
            column = child_indent;
        }
        if column > child_indent {
            out.push(' ');
            column += 1;
        }
        write!(out, "{literal},").unwrap();
        column += width;
    }
    out.push('\n');
    write!(out, "{:indent$}]", "").unwrap();
}
