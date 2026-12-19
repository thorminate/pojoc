use super::plan::{FieldPlan, WireType};
use crate::core::types::{WireSize, primitive_info};
use std::fmt::Write;

pub(super) fn fixed_scalar(ty: &WireType) -> Option<(&'static str, usize)> {
    let info = primitive_info(ty.as_primitive()?)?;
    let WireSize::Fixed(width) = info.wire_size else {
        return None;
    };
    Some((info.typescript_reader?, width))
}

pub(super) fn emit_fixed_read(
    out: &mut String,
    ty: &WireType,
    index: usize,
    start: usize,
    offset: usize,
) {
    let (accessor, width) = fixed_scalar(ty).unwrap();
    let position = |offset: usize| {
        if offset == 0 {
            format!("p{start}")
        } else {
            format!("p{start} + {offset}")
        }
    };
    // The generated reader calls takeBytes for the entire fixed-width run.
    let byte = |index| format!("r.data[{}]!", position(offset + index));
    let first = byte(0);
    match ty.as_primitive().unwrap() {
        "u8" => writeln!(out, "  const v{index} = {first};").unwrap(),
        "i8" => writeln!(out, "  const v{index} = ({first} << 24) >> 24;").unwrap(),
        "bool" => writeln!(out, "  const v{index} = {first} !== 0;").unwrap(),
        "u16" => writeln!(out, "  const v{index} = {first} | ({} << 8);", byte(1)).unwrap(),
        "i16" => writeln!(
            out,
            "  const v{index} = (({first} | ({} << 8)) << 16) >> 16;",
            byte(1),
        )
        .unwrap(),
        // Keep each byte in a 32-bit word on its own line.
        "i32" | "u32" => {
            writeln!(out, "  const v{index} =").unwrap();
            let unsigned = ty.is_primitive("u32");
            if unsigned {
                writeln!(out, "    ({first} |").unwrap();
                for i in 1..width - 1 {
                    writeln!(out, "      ({} << {}) |", byte(i), i * 8).unwrap();
                }
                writeln!(out, "      ({} << 24)) >>>\n    0;", byte(3)).unwrap();
            } else {
                writeln!(out, "    {first} |").unwrap();
                for i in 1..width - 1 {
                    writeln!(out, "    ({} << {}) |", byte(i), i * 8).unwrap();
                }
                writeln!(out, "    ({} << 24);", byte(3)).unwrap();
            }
        }
        _ => writeln!(
            out,
            "  const v{index} = cursorView(r).{accessor}({}, true);",
            position(offset),
        )
        .unwrap(),
    }
}

pub(super) fn record_array(fields: &[FieldPlan]) -> Option<(&str, &str)> {
    let [field] = fields else { return None };
    if field.cast {
        return None;
    }
    let WireType::Array { item, count: None } = &field.ty else {
        return None;
    };
    let WireType::Record { wire, current } = item.as_ref() else {
        return None;
    };
    if wire != current {
        return None;
    }
    Some((&field.name, current))
}
