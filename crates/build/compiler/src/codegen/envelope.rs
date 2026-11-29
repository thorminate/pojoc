use crate::schema::ir::{ir_types::ResolvedSchema, layout::FixedWidths};
use std::collections::BTreeMap;

pub(super) fn fixed_payload_sizes(schema: &ResolvedSchema) -> BTreeMap<i128, u32> {
    let mut widths = FixedWidths {
        records: &schema.types.types,
        cached_records: Default::default(),
    };
    schema
        .lineage
        .versions
        .iter()
        .filter_map(|version| {
            let size = version.fields.iter().try_fold(0u32, |size, field| {
                if field.lazy {
                    return None;
                }
                size.checked_add(widths.of(&field.source_ty)?)
            })?;
            Some((version.version, size))
        })
        .collect()
}

pub(super) fn version_bytes(mut version: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    while version >= 128 {
        bytes.push((version as u8) | 0x80);
        version >>= 7;
    }
    bytes.push(version as u8);
    bytes
}
