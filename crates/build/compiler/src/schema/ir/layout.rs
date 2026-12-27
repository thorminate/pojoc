use super::ir_types::{FieldIR, FieldId, ResolvedType};
use crate::core::types::{
    ResolvedTypeRef::{self, *},
    TypeId, WireSize, normalize_type, primitive_info,
};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tail {
    String,
    FixedItems(u32),
    Strings(Option<usize>),
}

pub(crate) fn is_string(ty: &ResolvedTypeRef) -> bool {
    matches!(ty, Scalar(id) if normalize_type(&id.name) == "string")
}

pub(crate) fn tail_value_type(ty: &ResolvedTypeRef) -> &ResolvedTypeRef {
    match ty {
        Optional(inner) | Constrained { inner, .. } => tail_value_type(inner),
        _ => ty,
    }
}

pub(crate) fn select_tail(fields: &[&FieldIR], previous: Option<FieldId>, widths: &mut FixedWidths<'_>) -> Option<(usize, Tail)> {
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
                Array(item) if is_string(item) => Tail::Strings(None),
                FixedArray(item, n) if *n > 0 && is_string(item) => Tail::Strings(Some(*n)),
                Array(item) if !item.any_node(&mut |t| matches!(t, FixedMap(..) | Map(..))) => {
                    Tail::FixedItems(widths.of(item).filter(|&w| w != 0)?)
                }
                _ => return None,
            };
            Some((index, kind))
        })
        .min_by_key(|&(index, kind)| {
            let pref = match kind {
                Tail::String => 0u8,
                Tail::FixedItems(_) => 1,
                Tail::Strings(_) => 2,
            };
            (Some(fields[index].id) != previous, pref, index)
        })
}

pub(crate) struct FixedWidths<'a> {
    pub(crate) records: &'a HashMap<TypeId, ResolvedType>,
    pub(crate) cached_records: HashMap<TypeId, Option<u32>>,
}

impl FixedWidths<'_> {
    pub(crate) fn of(&mut self, ty: &ResolvedTypeRef) -> Option<u32> {
        match ty {
            Scalar(id) => {
                if let Some(p) = primitive_info(&id.name) {
                    return match p.wire_size {
                        WireSize::Fixed(w) => u32::try_from(w).ok(),
                        WireSize::Variable => None,
                    };
                }
                let record = self.records.get(id)?;
                if let Some(&w) = self.cached_records.get(id) {
                    return w;
                }
                self.cached_records.insert(id.clone(), None);
                let w = record.fields.iter().try_fold(0u32, |acc, f| (!f.lazy).then(|| acc.checked_add(self.of(&f.ty)?)).flatten());
                self.cached_records.insert(id.clone(), w);
                w
            }
            Enum(_, w) => Some(u32::from(*w)),
            Bitset(_, w) | FixedString(w) => u32::try_from(*w).ok(),
            VFloat { backing, .. } => u32::try_from(backing.wire_size()).ok(),
            FixedArray(t, n) => self.of(t)?.checked_mul(u32::try_from(*n).ok()?),
            FixedMap(k, v, n) => self.of(k)?.checked_add(self.of(v)?)?.checked_mul(u32::try_from(*n).ok()?),
            Tuple(items) => items.iter().try_fold(0u32, |acc, t| acc.checked_add(self.of(t)?)),
            Boxed(inner) | Constrained { inner, .. } => self.of(inner),
            _ => None,
        }
    }
}
