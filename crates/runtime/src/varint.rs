use crate::error::{Error, PojocResult};

#[inline]
pub fn write_varint64(buf: &mut Vec<u8>, mut value: u64) {
    while value > 0x7F {
        buf.push((value as u8) | 0x80);
        value >>= 7;
    }
    buf.push(value as u8);
}

#[inline]
pub fn write_varint32(buf: &mut Vec<u8>, value: u32) {
    write_varint64(buf, value as u64);
}

macro_rules! define_varint {
    ($read:ident, $slow:ident, $skip:ident, $ty:ty, $max_len:literal, $last_max:literal) => {
        #[cold]
        #[inline(never)]
        fn $slow(first: u8, buf: &[u8], pos: &mut usize) -> PojocResult<$ty> {
            let (mut res, mut shift) = ((first & 0x7F) as u64, 7u32);
            for i in 1..$max_len {
                let b = *buf.get(*pos).ok_or(Error::UnexpectedEof)?;
                *pos += 1;
                if i == $max_len - 1 && b > $last_max {
                    return Err(Error::VarIntOverflow);
                }
                res |= ((b & 0x7F) as u64) << shift;
                if b & 0x80 == 0 {
                    return Ok(res as $ty);
                }
                shift += 7;
            }
            Err(Error::VarIntOverflow)
        }

        #[inline]
        pub fn $read(buf: &[u8], pos: &mut usize) -> PojocResult<$ty> {
            let first = *buf.get(*pos).ok_or(Error::UnexpectedEof)?;
            *pos += 1;
            if first & 0x80 != 0 {
                return $slow(first, buf, pos);
            }
            Ok(first as $ty)
        }

        #[inline]
        pub fn $skip(buf: &[u8], pos: &mut usize) -> PojocResult<()> {
            for i in 0..$max_len {
                let b = *buf.get(*pos).ok_or(Error::UnexpectedEof)?;
                *pos += 1;
                if i == $max_len - 1 && b > $last_max {
                    return Err(Error::VarIntOverflow);
                }
                if b & 0x80 == 0 {
                    return Ok(());
                }
            }
            Err(Error::VarIntOverflow)
        }
    };
}
define_varint!(read_varint64, read_varint64_slow, skip_varint64, u64, 10, 1);
define_varint!(read_varint32, read_varint32_slow, skip_varint32, u32, 5, 0x0f);

#[inline]
pub fn varint64_size(n: u64) -> usize {
    (64 - n.leading_zeros() as usize).max(1).div_ceil(7)
}

#[inline]
pub fn varint_size(n: usize) -> usize {
    varint64_size(n as u64)
}
