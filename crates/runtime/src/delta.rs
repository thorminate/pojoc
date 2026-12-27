use crate::PojocVec;
use crate::decode::MAX_COLLECTION_ELEMENTS;
use crate::error::Error;
use crate::varint::*;

#[inline]
pub fn zigzag_encode(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}
#[inline]
pub fn zigzag_decode(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}
#[inline]
pub fn write_signed_varint(out: &mut Vec<u8>, v: i64) {
    write_varint64(out, zigzag_encode(v));
}
#[inline]
pub fn read_signed_varint(buf: &[u8], pos: &mut usize) -> Result<i64, Error> {
    Ok(zigzag_decode(read_varint64(buf, pos)?))
}
#[inline]
pub fn skip_signed_varint(buf: &[u8], pos: &mut usize) -> Result<(), Error> {
    skip_varint64(buf, pos)
}

pub trait DeltaElement: Copy + Default {
    fn write_first(out: &mut Vec<u8>, value: Self);
    fn read_first(buf: &[u8], pos: &mut usize) -> Result<Self, Error>;
    fn skip_first(buf: &[u8], pos: &mut usize) -> Result<(), Error>;
    fn delta_to(self, prev: Self) -> i64;
    fn apply_delta(prev: Self, delta: i64) -> Self;
    fn first_encoded_size(value: Self) -> usize;
}

macro_rules! impl_delta {
    ($($t:ty => ($wf:expr, $rf:expr, $sf:expr, $dt:expr, $ad:expr, $sz:expr)),* $(,)?) => {$(
        impl DeltaElement for $t {
            #[inline] fn write_first(out: &mut Vec<u8>, v: Self) { $wf(out, v); }
            #[inline] fn read_first(buf: &[u8], pos: &mut usize) -> Result<Self, Error> { $rf(buf, pos) }
            #[inline] fn skip_first(buf: &[u8], pos: &mut usize) -> Result<(), Error> { $sf(buf, pos) }
            #[inline] fn delta_to(self, p: Self) -> i64 { $dt(self, p) }
            #[inline] fn apply_delta(p: Self, d: i64) -> Self { $ad(p, d) }
            #[inline] fn first_encoded_size(v: Self) -> usize { $sz(v) }
        }
    )*};
}
impl_delta!(
    u8 => (|o, v| write_varint32(o, v as u32), |b, p| Ok(read_varint32(b, p)? as u8), skip_varint32, |a, b| a as i64 - b as i64, |p, d| (p as i64).wrapping_add(d) as u8, |v| varint64_size(v as u64)),
    u16 => (|o, v| write_varint32(o, v as u32), |b, p| Ok(read_varint32(b, p)? as u16), skip_varint32, |a, b| a as i64 - b as i64, |p, d| (p as i64).wrapping_add(d) as u16, |v| varint64_size(v as u64)),
    u32 => (write_varint32, read_varint32, skip_varint32, |a, b| a as i64 - b as i64, |p, d| (p as i64).wrapping_add(d) as u32, |v| varint64_size(v as u64)),
    u64 => (write_varint64, read_varint64, skip_varint64, |a: u64, b| a.wrapping_sub(b) as i64, |p: u64, d| p.wrapping_add(d as u64), varint64_size),
    i8 => (|o, v| write_signed_varint(o, v as i64), |b, p| Ok(read_signed_varint(b, p)? as i8), skip_signed_varint, |a, b| a as i64 - b as i64, |p, d| (p as i64).wrapping_add(d) as i8, |v| varint64_size(zigzag_encode(v as i64))),
    i16 => (|o, v| write_signed_varint(o, v as i64), |b, p| Ok(read_signed_varint(b, p)? as i16), skip_signed_varint, |a, b| a as i64 - b as i64, |p, d| (p as i64).wrapping_add(d) as i16, |v| varint64_size(zigzag_encode(v as i64))),
    i32 => (|o, v| write_signed_varint(o, v as i64), |b, p| Ok(read_signed_varint(b, p)? as i32), skip_signed_varint, |a, b| a as i64 - b as i64, |p, d| (p as i64).wrapping_add(d) as i32, |v| varint64_size(zigzag_encode(v as i64))),
    i64 => (write_signed_varint, read_signed_varint, skip_signed_varint, i64::wrapping_sub, i64::wrapping_add, |v| varint64_size(zigzag_encode(v))),
);

#[inline]
pub fn write_delta_array<T: DeltaElement>(out: &mut Vec<u8>, items: &[T]) {
    write_varint32(out, u32::try_from(items.len()).expect("delta array length exceeds u32"));
    write_fixed_delta_array(out, items);
}

#[inline]
pub fn write_fixed_delta_array<T: DeltaElement>(out: &mut Vec<u8>, items: &[T]) {
    let Some((&first, rest)) = items.split_first() else {
        return;
    };
    let mut prev = first;
    T::write_first(out, prev);
    for &item in rest {
        write_signed_varint(out, item.delta_to(prev));
        prev = item;
    }
}

#[inline]
pub fn read_delta_array<T: DeltaElement>(buf: &[u8], pos: &mut usize) -> Result<PojocVec<T>, Error> {
    let len = read_varint32(buf, pos)? as usize;
    if len > MAX_COLLECTION_ELEMENTS {
        return Err(Error::InvalidLength);
    }
    if len > buf.len().saturating_sub(*pos) {
        return Err(Error::UnexpectedEof);
    }
    let mut out = PojocVec::with_capacity(len.min(4096));
    if len == 0 {
        return Ok(out);
    }
    let mut prev = T::read_first(buf, pos)?;
    out.push(prev);
    for _ in 1..len {
        prev = T::apply_delta(prev, read_signed_varint(buf, pos)?);
        out.push(prev);
    }
    Ok(out)
}

#[inline]
pub fn read_fixed_delta_array<T: DeltaElement, const N: usize>(buf: &[u8], pos: &mut usize) -> Result<[T; N], Error> {
    let mut out = [T::default(); N];
    if N == 0 {
        return Ok(out);
    }
    out[0] = T::read_first(buf, pos)?;
    for i in 1..N {
        out[i] = T::apply_delta(out[i - 1], read_signed_varint(buf, pos)?);
    }
    Ok(out)
}

#[inline]
fn skip_delta_count<T: DeltaElement>(buf: &[u8], pos: &mut usize, len: usize) -> Result<(), Error> {
    if len == 0 {
        return Ok(());
    }
    T::skip_first(buf, pos)?;
    for _ in 1..len {
        skip_signed_varint(buf, pos)?;
    }
    Ok(())
}

#[inline]
pub fn skip_delta_array<T: DeltaElement>(buf: &[u8], pos: &mut usize) -> Result<(), Error> {
    let len = read_varint32(buf, pos)? as usize;
    skip_delta_count::<T>(buf, pos, len)
}

#[inline]
pub fn skip_fixed_delta_array<T: DeltaElement, const N: usize>(buf: &[u8], pos: &mut usize) -> Result<(), Error> {
    skip_delta_count::<T>(buf, pos, N)
}

#[inline]
pub fn delta_array_size_hint<T: DeltaElement>(items: &[T]) -> usize {
    varint_size(items.len()) + fixed_delta_array_size_hint(items)
}

#[inline]
pub fn fixed_delta_array_size_hint<T: DeltaElement>(items: &[T]) -> usize {
    let Some((&first, rest)) = items.split_first() else {
        return 0;
    };
    let (mut size, mut prev) = (T::first_encoded_size(first), first);
    for &item in rest {
        size += varint64_size(zigzag_encode(item.delta_to(prev)));
        prev = item;
    }
    size
}
