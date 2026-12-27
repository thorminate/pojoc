use super::plan::FieldPlan;
use std::collections::BTreeMap;
use std::fmt::{self, Write};

pub(super) const PRINT_WIDTH: usize = 80;

pub(super) fn string_literal(value: &str) -> String {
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
    if value.matches('"').count() > value.matches('\'').count() {
        format!("'{}'", out[1..out.len() - 1].replace("\\\"", "\"").replace('\'', "\\'"))
    } else {
        out
    }
}

pub(super) fn property_key(v: &str) -> String {
    let ok = v.as_bytes().split_first().is_some_and(|(a, r)| {
        (a.is_ascii_alphabetic() || matches!(a, b'_' | b'$')) && r.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$'))
    });
    if ok { v.into() } else { string_literal(v) }
}

pub(super) fn data_key(v: &str) -> String {
    if v == "__proto__" { r#"["__proto__"]"#.into() } else { property_key(v) }
}

pub(super) fn emit_type_union(out: &mut String, name: &str, members: &[String]) {
    let line = format!("type {name} = {};", members.join(" | "));
    if line.chars().count() <= PRINT_WIDTH {
        writeln!(out, "{line}").unwrap();
    } else {
        writeln!(out, "type {name} =").unwrap();
        for (i, m) in members.iter().enumerate() {
            writeln!(out, "  | {m}{}", if i + 1 == members.len() { ";" } else { "" }).unwrap();
        }
    }
}

pub(super) fn emit_bracket_list(out: &mut String, ind: usize, pre: &str, items: &[String], suf: &str) {
    let line = format!("{:ind$}{pre}[{}]{suf}", "", items.join(", "));
    if line.chars().count() <= PRINT_WIDTH {
        writeln!(out, "{line}").unwrap();
    } else {
        writeln!(out, "{:ind$}{pre}[", "").unwrap();
        for item in items {
            writeln!(out, "{:w$}{item},", "", w = ind + 2).unwrap();
        }
        writeln!(out, "{:ind$}]{suf}", "").unwrap();
    }
}

pub(super) fn emit_record(out: &mut String, fields: &[FieldPlan]) {
    if fields.is_empty() {
        return out.push_str("  return {};\n");
    }
    out.push_str("  return {\n");
    for (i, f) in fields.iter().enumerate() {
        writeln!(out, "    {}: v{i},", data_key(&f.name)).unwrap();
    }
    out.push_str("  };\n");
}

pub(super) fn emit_number_map<K: AsRef<str>, V: fmt::Display>(out: &mut String, entries: &BTreeMap<K, V>, ind: usize) {
    if entries.is_empty() {
        return out.push_str("{}");
    }
    out.push_str("{\n");
    for (k, v) in entries {
        writeln!(out, "{:w$}{}: {v},", "", property_key(k.as_ref()), w = ind + 2).unwrap();
    }
    write!(out, "{:ind$}}}", "").unwrap();
}

pub(super) fn emit_byte_array(out: &mut String, bytes: &[u8], ind: usize) {
    let col = out.rsplit('\n').next().unwrap_or_default().chars().count();
    let flat = format!("[{}]", bytes.iter().map(u8::to_string).collect::<Vec<_>>().join(", "));
    if bytes.is_empty() || col + flat.chars().count() < PRINT_WIDTH {
        return out.push_str(&flat);
    }
    let child = ind + 2;
    let mut c = child;
    write!(out, "[\n{:child$}", "").unwrap();
    for b in bytes {
        let lit = b.to_string();
        if c > child && c + lit.len() + 2 > PRINT_WIDTH {
            write!(out, "\n{:child$}", "").unwrap();
            c = child;
        }
        if c > child {
            out.push(' ');
            c += 1;
        }
        write!(out, "{lit},").unwrap();
        c += lit.len() + 1;
    }
    write!(out, "\n{:ind$}]", "").unwrap();
}
