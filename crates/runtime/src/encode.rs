use crate::{WireScalar, write_varint64};

#[inline]
pub fn write_u8(buf: &mut Vec<u8>, v: u8) {
    buf.push(v);
}
#[inline]
pub fn write_bool(buf: &mut Vec<u8>, v: bool) {
    buf.push(v as u8);
}
#[inline]
pub fn write_i8(buf: &mut Vec<u8>, v: i8) {
    buf.push(v as u8);
}

macro_rules! le_writers {
    ($(($name:ident, $ty:ty)),* $(,)?) => {$(
        #[inline]
        pub fn $name(buf: &mut Vec<u8>, v: $ty) {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    )*};
}
le_writers!(
    (write_u16, u16),
    (write_u32, u32),
    (write_u64, u64),
    (write_i16, i16),
    (write_i32, i32),
    (write_i64, i64),
    (write_f32, f32),
    (write_f64, f64),
);

#[inline]
pub fn write_bytes(buf: &mut Vec<u8>, v: &[u8]) {
    write_varint64(buf, v.len() as u64);
    buf.extend_from_slice(v);
}
#[inline]
pub fn write_fixed_bytes<const N: usize>(buf: &mut Vec<u8>, v: &[u8; N]) {
    buf.extend_from_slice(v);
}
#[inline]
pub fn write_fixed_array<T: Copy, F: Fn(&mut Vec<u8>, T), const N: usize>(buf: &mut Vec<u8>, arr: &[T; N], f: F) {
    for &item in arr {
        f(buf, item);
    }
}
#[inline]
pub fn write_string(buf: &mut Vec<u8>, v: &str) {
    write_bytes(buf, v.as_bytes());
}
#[inline]
pub fn write_array_len(buf: &mut Vec<u8>, len: usize) {
    write_varint64(buf, len as u64);
}
#[inline]
pub fn write_pod_array<T: WireScalar>(buf: &mut Vec<u8>, values: &[T]) {
    write_array_len(buf, values.len());
    write_tail_pod_array(buf, values);
}
#[inline]
pub fn write_tail_pod_array<T: WireScalar>(buf: &mut Vec<u8>, values: &[T]) {
    if cfg!(target_endian = "little") {
        buf.extend_from_slice(bytemuck::cast_slice(values));
    } else {
        let swapped: crate::PojocVec<T> = values.iter().map(|v| v.to_wire_le()).collect();
        buf.extend_from_slice(bytemuck::cast_slice(&swapped));
    }
}
#[inline]
pub fn write_fixed_pod_array<T: WireScalar, const N: usize>(buf: &mut Vec<u8>, arr: &[T; N]) {
    write_tail_pod_array(buf, arr);
}
#[inline]
pub fn write_tail_strings(buf: &mut Vec<u8>, values: &[&str]) {
    if let Some((last, prefix)) = values.split_last() {
        for v in prefix {
            write_string(buf, v);
        }
        buf.extend_from_slice(last.as_bytes());
    }
}
#[inline]
pub fn write_envelope_header(buf: &mut Vec<u8>, version: u64) -> usize {
    write_varint64(buf, version);
    let len_pos = buf.len();
    buf.extend_from_slice(&[0; 4]);
    len_pos
}
#[inline]
pub fn write_envelope_header_with_hint(buf: &mut Vec<u8>, version: &[u8], payload_hint: usize) -> usize {
    let hint = payload_hint.min(u32::MAX as usize);
    buf.reserve(hint.saturating_add(version.len() + 4));
    buf.extend_from_slice(version);
    let len_pos = buf.len();
    buf.extend_from_slice(&(hint as u32).to_le_bytes());
    len_pos
}
#[inline]
pub fn patch_envelope_length(buf: &mut [u8], len_pos: usize, payload_len: usize) -> usize {
    let length = u32::try_from(payload_len).expect("envelope payload too large for u32 length");
    let start = len_pos + 4;
    buf[len_pos..start].copy_from_slice(&length.to_le_bytes());
    start
}
