//! Renders resolved IR back into `.pojoc` source syntax (shared by LSP and `pojoc show`).

use crate::core::types::ResolvedTypeRef::{self, *};
use crate::schema::ir::ir_types::{DefaultValue, FieldIR};

pub fn render_type_ref(ty: &ResolvedTypeRef) -> String {
    match ty {
        Scalar(id) | Union(id) | Enum(id, _) | Bitset(id, _) => id.name.clone(),
        Array(t) => format!("[{}]", render_type_ref(t)),
        FixedArray(t, n) => format!("[{}]({n})", render_type_ref(t)),
        DeltaArray(t) => format!("[{}](delta)", render_type_ref(t)),
        FixedDeltaArray(t, n) => format!("[{}](delta, {n})", render_type_ref(t)),
        FixedString(n) => format!("string({n})"),
        Map(k, v) => format!("map<{}, {}>", render_type_ref(k), render_type_ref(v)),
        FixedMap(k, v, n) => format!("map<{}, {}>({n})", render_type_ref(k), render_type_ref(v)),
        Tuple(els) => format!("({})", els.iter().map(render_type_ref).collect::<Vec<_>>().join(", ")),
        VFloat { min, max, step, .. } => format!("vfloat(min: {min}, max: {max}, step: {step})"),
        Optional(t) => format!("{}?", render_type_ref(t)),
        Boxed(t) => format!("box<{}>", render_type_ref(t)),
        Constrained { inner, min, max } => {
            let bounds = match (min, max) {
                (Some(mn), Some(mx)) => format!("min: {mn}, max: {mx}"),
                (Some(mn), None) => format!("min: {mn}"),
                (None, Some(mx)) => format!("max: {mx}"),
                (None, None) => String::new(),
            };
            format!("{}({bounds})", render_type_ref(inner))
        }
        Interned(t) => format!("intern {}", render_type_ref(t)),
        ImportedSchema { alias, version, .. } => format!("{alias}@{version}"),
    }
}

pub fn render_modifiers(f: &FieldIR) -> String {
    format!("{}{}", if f.seekable { "seekable " } else { "" }, if f.lazy { "lazy " } else { "" })
}

pub fn rust_type_to_schema(rust_type: &str) -> &str {
    if rust_type == "&'static str" { "string" } else { rust_type }
}

pub fn render_default_value(value: &DefaultValue) -> String {
    match value {
        DefaultValue::Bool(b) => b.to_string(),
        DefaultValue::Int(i) => i.to_string(),
        DefaultValue::Float(f) if f.fract() == 0.0 => format!("{f:.1}"),
        DefaultValue::Float(f) => f.to_string(),
        DefaultValue::Str(s) => format!("\"{s}\""),
        _ => String::new(),
    }
}
