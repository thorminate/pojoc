use crate::{Error, PojocResult, PojocVec, read_varint64};

pub const MAX_COLLECTION_ELEMENTS: usize = 16_777_216;

#[inline]
pub fn read_u8(buf: &[u8], pos: &mut usize) -> PojocResult<u8> {
    let b = *buf.get(*pos).ok_or(Error::UnexpectedEof)?;
    *pos += 1;
    Ok(b)
}
#[inline]
pub fn read_bool(buf: &[u8], pos: &mut usize) -> PojocResult<bool> {
    Ok(read_u8(buf, pos)? != 0)
}
#[inline]
pub fn read_i8(buf: &[u8], pos: &mut usize) -> PojocResult<i8> {
    Ok(read_u8(buf, pos)? as i8)
}

/// # Safety
/// caller must guarantee `*pos < buf.len()`
#[inline]
pub unsafe fn read_u8_unchecked(buf: &[u8], pos: &mut usize) -> u8 {
    let p = *pos;
    *pos = p + 1;
    unsafe { *buf.get_unchecked(p) }
}
/// # Safety
/// caller must guarantee `*pos < buf.len()`
#[inline]
pub unsafe fn read_bool_unchecked(buf: &[u8], pos: &mut usize) -> bool {
    unsafe { read_u8_unchecked(buf, pos) != 0 }
}
/// # Safety
/// caller must guarantee `*pos < buf.len()`
#[inline]
pub unsafe fn read_i8_unchecked(buf: &[u8], pos: &mut usize) -> i8 {
    unsafe { read_u8_unchecked(buf, pos) as i8 }
}

macro_rules! le_readers {
    ($(($checked:ident, $unchecked:ident, $ty:ty, $n:literal)),* $(,)?) => {$(
        #[inline]
        pub fn $checked(buf: &[u8], pos: &mut usize) -> PojocResult<$ty> {
            Ok(<$ty>::from_le_bytes(read_fixed_bytes::<$n>(buf, pos)?))
        }
        /// # Safety
        /// caller must guarantee `*pos + N <= buf.len()`
        #[inline]
        pub unsafe fn $unchecked(buf: &[u8], pos: &mut usize) -> $ty {
            <$ty>::from_le_bytes(unsafe { read_fixed_bytes_unchecked::<$n>(buf, pos) })
        }
    )*};
}
le_readers!(
    (read_u16, read_u16_unchecked, u16, 2),
    (read_u32, read_u32_unchecked, u32, 4),
    (read_u64, read_u64_unchecked, u64, 8),
    (read_i16, read_i16_unchecked, i16, 2),
    (read_i32, read_i32_unchecked, i32, 4),
    (read_i64, read_i64_unchecked, i64, 8),
    (read_f32, read_f32_unchecked, f32, 4),
    (read_f64, read_f64_unchecked, f64, 8),
);

#[inline]
pub fn read_bytes<'a>(buf: &'a [u8], pos: &mut usize) -> PojocResult<&'a [u8]> {
    let len = read_array_len(buf, pos)?;
    let end = pos.checked_add(len).ok_or(Error::InvalidLength)?;
    let slice = buf.get(*pos..end).ok_or(Error::InvalidLength)?;
    *pos = end;
    Ok(slice)
}

#[inline]
pub fn read_fixed_bytes<const N: usize>(buf: &[u8], pos: &mut usize) -> PojocResult<[u8; N]> {
    let end = pos.checked_add(N).ok_or(Error::UnexpectedEof)?;
    let bytes = buf.get(*pos..end).ok_or(Error::UnexpectedEof)?;
    *pos = end;
    Ok(bytes.try_into().unwrap())
}

/// # Safety
/// caller must guarantee `*pos + N <= buf.len()`
#[inline]
pub unsafe fn read_fixed_bytes_unchecked<const N: usize>(buf: &[u8], pos: &mut usize) -> [u8; N] {
    let p = *pos;
    *pos = p + N;
    unsafe { *(buf.as_ptr().add(p) as *const [u8; N]) }
}

#[inline]
pub fn read_fixed_array<T: Copy + Default, F: Fn(&[u8], &mut usize) -> PojocResult<T>, const N: usize>(
    buf: &[u8],
    pos: &mut usize,
    f: F,
) -> PojocResult<[T; N]> {
    let mut arr = [T::default(); N];
    for slot in &mut arr {
        *slot = f(buf, pos)?;
    }
    Ok(arr)
}

#[inline]
pub fn read_string<'a>(buf: &'a [u8], pos: &mut usize) -> PojocResult<&'a str> {
    simdutf8::basic::from_utf8(read_bytes(buf, pos)?).map_err(|_| Error::InvalidLength)
}

#[inline]
pub fn read_tail_string<'a>(buf: &'a [u8], pos: &mut usize) -> PojocResult<&'a str> {
    let bytes = buf.get(*pos..).ok_or(Error::UnexpectedEof)?;
    *pos = buf.len();
    simdutf8::basic::from_utf8(bytes).map_err(|_| Error::InvalidLength)
}

#[inline]
pub fn tail_array_count(buf: &[u8], pos: usize, width: usize) -> PojocResult<usize> {
    let bytes = buf.len().checked_sub(pos).ok_or(Error::UnexpectedEof)?;
    if width == 0 || !bytes.is_multiple_of(width) {
        return Err(Error::InvalidLength);
    }
    Ok(bytes / width)
}

pub fn check_object_count(count: usize) -> PojocResult<()> {
    (count <= MAX_COLLECTION_ELEMENTS).then_some(()).ok_or(Error::InvalidLength)
}

pub fn tail_strings_count(buf: &[u8], pos: &mut usize, fixed: Option<usize>) -> PojocResult<usize> {
    let count = match fixed {
        Some(n) => n,
        None => read_array_len(buf, pos)?,
    };
    check_object_count(count)?;
    let rem = buf.len().checked_sub(*pos).ok_or(Error::UnexpectedEof)?;
    if count.saturating_sub(1) > rem {
        return Err(Error::UnexpectedEof);
    }
    if count == 0 && rem != 0 {
        return Err(Error::InvalidLength);
    }
    Ok(count)
}

pub fn read_tail_strings<'a>(buf: &'a [u8], pos: &mut usize) -> PojocResult<PojocVec<&'a str>> {
    let count = tail_strings_count(buf, pos, None)?;
    read_tail_strings_count(buf, pos, count)
}

pub fn read_tail_strings_count<'a>(buf: &'a [u8], pos: &mut usize, count: usize) -> PojocResult<PojocVec<&'a str>> {
    let mut values = PojocVec::new();
    for _ in 0..count.saturating_sub(1) {
        values.push(read_string(buf, pos)?);
    }
    if count != 0 {
        values.push(read_tail_string(buf, pos)?);
    }
    Ok(values)
}

pub fn read_fixed_tail_strings<'a, const N: usize>(buf: &'a [u8], pos: &mut usize) -> PojocResult<[&'a str; N]> {
    tail_strings_count(buf, pos, Some(N))?;
    let mut values = [""; N];
    if let Some((last, prefix)) = values.split_last_mut() {
        for v in prefix {
            *v = read_string(buf, pos)?;
        }
        *last = read_tail_string(buf, pos)?;
    }
    Ok(values)
}

pub fn skip_tail_strings(buf: &[u8], pos: &mut usize, fixed: Option<usize>) -> PojocResult<()> {
    let count = tail_strings_count(buf, pos, fixed)?;
    for _ in 0..count.saturating_sub(1) {
        skip_string(buf, pos)?;
    }
    *pos = buf.len();
    Ok(())
}

#[inline]
pub fn read_array_len(buf: &[u8], pos: &mut usize) -> PojocResult<usize> {
    usize::try_from(read_varint64(buf, pos)?).map_err(|_| Error::InvalidLength)
}

#[inline]
pub fn read_collection_len(buf: &[u8], pos: &mut usize, min_elem_bytes: usize) -> PojocResult<(usize, usize)> {
    let count = read_array_len(buf, pos)?;
    check_object_count(count)?;
    if min_elem_bytes > 0 && count.checked_mul(min_elem_bytes).ok_or(Error::InvalidLength)? > buf.len().saturating_sub(*pos) {
        return Err(Error::UnexpectedEof);
    }
    Ok((count, count.min(if min_elem_bytes > 0 { 4096 } else { 1024 })))
}

pub trait WireScalar: bytemuck::Pod + Copy {
    fn to_wire_le(self) -> Self;
}

macro_rules! impl_wire_scalar {
    (int: $($t:ty),+) => {$(impl WireScalar for $t { #[inline] fn to_wire_le(self) -> Self { self.to_le() } })+};
    (float: $($t:ty),+) => {$(impl WireScalar for $t { #[inline] fn to_wire_le(self) -> Self { Self::from_bits(self.to_bits().to_le()) } })+};
}
impl_wire_scalar!(int: u8, i8, u16, i16, u32, i32, u64, i64);
impl_wire_scalar!(float: f32, f64);

#[inline]
fn fix_endian<T: WireScalar>(slice: &mut [T]) {
    if !cfg!(target_endian = "little") {
        for x in slice {
            *x = x.to_wire_le();
        }
    }
}

#[inline]
pub fn read_pod_array<T: WireScalar>(buf: &[u8], pos: &mut usize) -> PojocResult<PojocVec<T>> {
    let n = read_array_len(buf, pos)?;
    read_pod_array_count(buf, pos, n)
}

#[inline]
pub fn read_tail_pod_array<T: WireScalar>(buf: &[u8], pos: &mut usize) -> PojocResult<PojocVec<T>> {
    let count = tail_array_count(buf, *pos, core::mem::size_of::<T>())?;
    read_pod_array_count(buf, pos, count)
}

#[inline]
pub fn read_pod_array_count<T: WireScalar>(buf: &[u8], pos: &mut usize, n: usize) -> PojocResult<PojocVec<T>> {
    let byte_len = n.checked_mul(core::mem::size_of::<T>()).ok_or(Error::InvalidLength)?;
    let end = pos.checked_add(byte_len).ok_or(Error::InvalidLength)?;
    let bytes = buf.get(*pos..end).ok_or(Error::UnexpectedEof)?;
    *pos = end;
    let mut v = match bytemuck::try_cast_slice::<u8, T>(bytes) {
        Ok(vals) => PojocVec::from_slice(vals),
        Err(_) if bytes.is_empty() => PojocVec::new(),
        Err(_) => {
            let mut vals = PojocVec::<T>::with_capacity(n);
            unsafe {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), vals.as_mut_ptr().cast(), byte_len);
                vals.set_len(n);
            }
            vals
        }
    };
    fix_endian(&mut v);
    Ok(v)
}

#[inline]
pub fn read_fixed_pod_array<T: WireScalar, const N: usize>(buf: &[u8], pos: &mut usize) -> PojocResult<[T; N]> {
    let end = pos.checked_add(N * core::mem::size_of::<T>()).ok_or(Error::UnexpectedEof)?;
    if end > buf.len() {
        return Err(Error::UnexpectedEof);
    }
    Ok(unsafe { read_fixed_pod_array_unchecked(buf, pos) })
}

/// # Safety
/// caller must guarantee `*pos + N * size_of::<T>() <= buf.len()`
#[inline]
pub unsafe fn read_fixed_pod_array_unchecked<T: WireScalar, const N: usize>(buf: &[u8], pos: &mut usize) -> [T; N] {
    let (p, byte_len) = (*pos, N * core::mem::size_of::<T>());
    *pos = p + byte_len;
    let mut arr = [<T as bytemuck::Zeroable>::zeroed(); N];
    unsafe {
        core::ptr::copy_nonoverlapping(buf.as_ptr().add(p), arr.as_mut_ptr().cast(), byte_len);
    }
    fix_endian(&mut arr);
    arr
}

#[derive(Debug)]
pub struct Envelope<'a> {
    pub version: u64,
    pub payload: &'a [u8],
}

#[inline]
pub fn read_envelope<'a>(
    buf: &'a [u8],
    pos: &mut usize,
    fixed_size: impl FnOnce(u64) -> PojocResult<Option<u32>>,
) -> PojocResult<Envelope<'a>> {
    let version = read_varint64(buf, pos)?;
    let len = match fixed_size(version)? {
        Some(len) => len,
        None => read_u32(buf, pos)?,
    } as usize;
    let end = pos.checked_add(len).ok_or(Error::InvalidLength)?;
    let payload = buf.get(*pos..end).ok_or(Error::InvalidLength)?;
    *pos = end;
    Ok(Envelope { version, payload })
}

pub fn read_envelope_stream(
    buf: &[u8],
    fixed_size: impl Fn(u64) -> PojocResult<Option<u32>>,
    mut f: impl FnMut(u64, &[u8]) -> PojocResult<()>,
) -> PojocResult<()> {
    let mut pos = 0;
    while pos < buf.len() {
        let env = read_envelope(buf, &mut pos, &fixed_size)?;
        f(env.version, env.payload)?;
    }
    Ok(())
}

pub fn skip_string(buf: &[u8], pos: &mut usize) -> PojocResult<()> {
    read_bytes(buf, pos)?;
    Ok(())
}
