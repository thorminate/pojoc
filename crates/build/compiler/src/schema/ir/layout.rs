use super::ir_types::{FieldIR, ResolvedType};
use crate::core::types::{ResolvedTypeRef, TypeId, WireSize, normalize_type, primitive_info};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tail {
    String,
    FixedItems(u32),
    Strings(Option<usize>),
}

impl Tail {
    fn preference(self) -> u8 {
        match self {
            Self::String => 0,
            Self::FixedItems(_) => 1,
            Self::Strings(_) => 2,
        }
    }
}

pub(crate) fn is_string(ty: &ResolvedTypeRef) -> bool {
    matches!(ty, ResolvedTypeRef::Scalar(id) if normalize_type(&id.name) == "string")
}

pub(crate) fn tail_value_type(ty: &ResolvedTypeRef) -> &ResolvedTypeRef {
    match ty {
        ResolvedTypeRef::Optional(inner) | ResolvedTypeRef::Constrained { inner, .. } => {
            tail_value_type(inner)
        }
        _ => ty,
    }
}

pub(crate) fn select_tail(
    fields: &[&FieldIR],
    previous: Option<super::ir_types::FieldId>,
    widths: &mut FixedWidths<'_>,
) -> Option<(usize, Tail)> {
    fields
        .iter()
        .enumerate()
        .filter_map(|(index, field)| {
            if field.seekable || field.lazy {
                return None;
            }
            let ty = tail_value_type(&field.ty);
            let kind = match ty {
                _ if is_string(ty) => Tail::String,
                ResolvedTypeRef::Array(item) if is_string(item) => Tail::Strings(None),
                ResolvedTypeRef::FixedArray(item, count) if *count > 0 && is_string(item) => {
                    Tail::Strings(Some(*count))
                }
                ResolvedTypeRef::Array(item)
                    if !item.any_node(&mut |ty| {
                        matches!(ty, ResolvedTypeRef::FixedMap(..) | ResolvedTypeRef::Map(..))
                    }) =>
                {
                    Tail::FixedItems(widths.of(item).filter(|&width| width != 0)?)
                }
                _ => return None,
            };
            Some((index, kind))
        })
        .min_by_key(|&(index, kind)| (Some(fields[index].id) != previous, kind.preference(), index))
}

pub(crate) struct FixedWidths<'a> {
    pub(crate) records: &'a HashMap<TypeId, ResolvedType>,
    pub(crate) cached_records: HashMap<TypeId, Option<u32>>,
}

impl FixedWidths<'_> {
    pub(crate) fn of(&mut self, ty: &ResolvedTypeRef) -> Option<u32> {
        match ty {
            ResolvedTypeRef::Scalar(id) => {
                if let Some(primitive) = primitive_info(&id.name) {
                    return match primitive.wire_size {
                        WireSize::Fixed(width) => u32::try_from(width).ok(),
                        WireSize::Variable => None,
                    };
                }
                let record = self.records.get(id)?;
                if let Some(&width) = self.cached_records.get(id) {
                    return width;
                }
                self.cached_records.insert(id.clone(), None);
                let width = record.fields.iter().try_fold(0u32, |size, field| {
                    if field.lazy {
                        return None;
                    }
                    size.checked_add(self.of(&field.ty)?)
                });
                self.cached_records.insert(id.clone(), width);
                width
            }
            ResolvedTypeRef::Enum(_, width) => Some(u32::from(*width)),
            ResolvedTypeRef::Bitset(_, width) | ResolvedTypeRef::FixedString(width) => {
                u32::try_from(*width).ok()
            }
            ResolvedTypeRef::VFloat { backing, .. } => u32::try_from(backing.wire_size()).ok(),
            ResolvedTypeRef::FixedArray(item, len) => {
                self.of(item)?.checked_mul(u32::try_from(*len).ok()?)
            }
            ResolvedTypeRef::FixedMap(key, value, len) => self
                .of(key)?
                .checked_add(self.of(value)?)?
                .checked_mul(u32::try_from(*len).ok()?),
            ResolvedTypeRef::Tuple(items) => items
                .iter()
                .try_fold(0u32, |size, item| size.checked_add(self.of(item)?)),
            ResolvedTypeRef::Boxed(inner) | ResolvedTypeRef::Constrained { inner, .. } => {
                self.of(inner)
            }
            _ => None,
        }
    }
}
