use super::{decode, encode, writer::CodeWriter};
use crate::core::types::{CodegenContext, ResolvedTypeRef, is_bulk_castable_scalar, type_info};
use crate::schema::ir::layout::{Tail, tail_value_type};

pub(super) fn read(ty: &ResolvedTypeRef, tail: Tail, field: &str, ctx: &CodegenContext) -> String {
    let mut bounded = ty;
    if let ResolvedTypeRef::Optional(inner) = bounded {
        bounded = inner;
    }
    let bounds = match bounded {
        ResolvedTypeRef::Constrained { min, max, .. } => (*min, *max),
        _ => (None, None),
    };
    let constrained = bounds.0.is_some() || bounds.1.is_some();
    let guard = |count: &str| {
        let checks: Vec<_> = [
            bounds.0.map(|min| format!("({count} as f64) < {min}f64")),
            bounds.1.map(|max| format!("({count} as f64) > {max}f64")),
        ]
        .into_iter()
        .flatten()
        .collect();
        if checks.is_empty() {
            return String::new();
        }
        let min = bounds.0.map_or("None".into(), |v| format!("Some({v}f64)"));
        let max = bounds.1.map_or("None".into(), |v| format!("Some({v}f64)"));
        format!(
            "if {} {{ return Err(Error::ConstraintViolation {{ field: {field:?}, min: {min}, max: {max} }}); }}",
            checks.join(" || ")
        )
    };
    match tail {
        Tail::String if constrained => format!(
            "{{ let __bytes = __buf.len().checked_sub(*__pos).ok_or(Error::UnexpectedEof)?; {} read_tail_string(__buf, __pos)? }}",
            guard("__bytes")
        ),
        Tail::String => "read_tail_string(__buf, __pos)?".into(),
        Tail::Strings(None) if constrained => format!(
            "{{ let __count = tail_strings_count(__buf, __pos, None)?; {} read_tail_strings_count(__buf, __pos, __count)? }}",
            guard("__count"),
        ),
        Tail::Strings(None) => "read_tail_strings(__buf, __pos)?".into(),
        Tail::Strings(Some(n)) => format!(
            "{{ {} read_fixed_tail_strings::<{n}>(__buf, __pos)? }}",
            guard(&n.to_string())
        ),
        Tail::FixedItems(width) => {
            let ResolvedTypeRef::Array(item) = tail_value_type(ty) else {
                unreachable!();
            };
            let count_guard = guard("__n");
            if matches!(item.as_ref(), ResolvedTypeRef::Scalar(id) if is_bulk_castable_scalar(&id.name))
            {
                let ty = type_info(item).rust_type;
                if !constrained {
                    return format!("read_tail_pod_array::<{ty}>(__buf, __pos)?");
                }
                return format!(
                    "{{ let __n = tail_array_count(__buf, *__pos, {width})?; {count_guard} read_pod_array_count::<{ty}>(__buf, __pos, __n)? }}"
                );
            }
            let expr = decode::emit_read_expr(item, ctx);
            format!(
                "{{ let __n = tail_array_count(__buf, *__pos, {width})?; {count_guard}                 check_object_count(__n)?; let mut __items = PojocVec::new();                 for _ in 0..__n {{ __items.push({expr}); }} __items }}"
            )
        }
    }
}

pub(super) fn skip(tail: Tail, w: &mut CodeWriter) {
    match tail {
        Tail::String => w.line("*__pos = __buf.len();"),
        Tail::FixedItems(width) => {
            w.line(&format!("tail_array_count(__buf, *__pos, {width})?;"));
            w.line("*__pos = __buf.len();");
        }
        Tail::Strings(n) => w.line(&format!("skip_tail_strings(__buf, __pos, {n:?})?;")),
    }
}

pub(super) fn write(
    ty: &ResolvedTypeRef,
    tail: Tail,
    value: &str,
    ctx: &CodegenContext,
    w: &mut CodeWriter,
) {
    match tail {
        Tail::String => w.line(&format!("__buf.extend_from_slice({value}.as_bytes());")),
        Tail::Strings(n) => {
            if n.is_none() {
                w.line(&format!("write_array_len(__buf, {value}.len());"));
            }
            w.line(&format!("write_tail_strings(__buf, &{value}[..]);"));
        }
        Tail::FixedItems(_) => {
            let ResolvedTypeRef::Array(item) = tail_value_type(ty) else {
                unreachable!();
            };
            if matches!(item.as_ref(), ResolvedTypeRef::Scalar(id) if is_bulk_castable_scalar(&id.name))
            {
                w.line(&format!("write_tail_pod_array(__buf, {value}.as_slice());"));
            } else {
                w.line(&format!("for __item in {value}.iter() {{"));
                w.indent();
                encode::emit_write_expr(
                    item,
                    &encode::deref_if_copy(item, "__item"),
                    None,
                    true,
                    ctx,
                    w,
                );
                w.dedent();
                w.line("}");
            }
        }
    }
}

pub(super) fn empty_size(tail: Tail) -> usize {
    match tail {
        Tail::String | Tail::FixedItems(_) => 0,
        Tail::Strings(None) => 1,
        Tail::Strings(Some(n)) => n.saturating_sub(1),
    }
}

pub(super) fn write_empty(tail: Tail, w: &mut CodeWriter) {
    match empty_size(tail) {
        0 => {}
        1 => w.line("__buf.push(0);"),
        bytes => w.line(&format!("__buf.resize(__buf.len() + {bytes}, 0);")),
    }
}
