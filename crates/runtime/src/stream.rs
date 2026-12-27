use crate::{
    Error, PojocResult, patch_envelope_length, read_array_len, read_u8, read_u32, read_varint64, skip_intern_table, skip_varint64,
    write_array_len, write_envelope_header,
};
use std::io::{self, BufRead, Read, Write};

pub const HYBRID_MIN_PAYLOAD_BYTES: usize = 32 * 1024;

pub fn codec_error(err: Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err)
}

fn grow_buf(buf: &mut Vec<u8>, len: usize) {
    if buf.len() < len {
        buf.resize(len, 0);
    }
}

fn read_stream_varint(input: &mut impl Read, first: u8) -> io::Result<([u8; 10], usize)> {
    let mut bytes = [0; 10];
    bytes[0] = first;
    let mut len = 1;
    while bytes[len - 1] & 0x80 != 0 && len < 10 {
        input.read_exact(&mut bytes[len..len + 1])?;
        len += 1;
    }
    Ok((bytes, len))
}

fn wire_varint(frame: &mut io::Take<&mut impl BufRead>) -> io::Result<([u8; 10], usize)> {
    if frame.limit() == 0 {
        return Err(codec_error(Error::UnexpectedEof));
    }
    let mut first = [0];
    frame.read_exact(&mut first)?;
    match read_stream_varint(frame, first[0]) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof && frame.limit() == 0 => Err(codec_error(Error::UnexpectedEof)),
        res => res,
    }
}

fn drain_frame(frame: &mut io::Take<&mut impl BufRead>) -> io::Result<()> {
    if frame.limit() != 0 {
        io::copy(frame, &mut io::sink())?;
        if frame.limit() != 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(())
}

fn reject_frame<T>(frame: &mut io::Take<&mut impl BufRead>, err: Error) -> io::Result<T> {
    drain_frame(frame)?;
    Err(codec_error(err))
}

fn read_header(
    input: &mut impl BufRead,
    max_payload_bytes: usize,
    fixed_size: &impl Fn(u64) -> PojocResult<Option<u32>>,
) -> io::Result<Option<(u64, usize)>> {
    let Some(first) = input.bytes().next().transpose()? else {
        return Ok(None);
    };
    let (vbytes, vlen) = read_stream_varint(input, first)?;
    if vlen == 10 && vbytes[9] > 1 {
        return Err(codec_error(Error::VarIntOverflow));
    }
    let version = read_varint64(&vbytes[..vlen], &mut 0).map_err(codec_error)?;
    let (plen, llen) = match fixed_size(version).map_err(codec_error)? {
        Some(len) => (len as usize, 0),
        None => {
            let mut len = [0; 4];
            input.read_exact(&mut len)?;
            (u32::from_le_bytes(len) as usize, 4)
        }
    };
    if plen > max_payload_bytes || (vlen + llen).checked_add(plen).is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "envelope payload exceeds limit"));
    }
    Ok(Some((version, plen)))
}

fn read_payload<'b>(input: &mut impl BufRead, len: usize, buf: &'b mut Vec<u8>) -> io::Result<&'b [u8]> {
    grow_buf(buf, len);
    input.read_exact(&mut buf[..len])?;
    Ok(&buf[..len])
}

pub fn serve_frames<R: BufRead, W: Write>(
    input: &mut R,
    output: &mut W,
    max: usize,
    fixed_size: impl Fn(u64) -> PojocResult<Option<u32>>,
    mut reply: impl FnMut(&mut R, &mut W, u64, usize) -> io::Result<()>,
) -> io::Result<()> {
    while let Some((ver, len)) = read_header(input, max, &fixed_size)? {
        reply(input, output, ver, len)?;
        output.flush()?;
    }
    Ok(())
}

pub fn visit_payloads(
    input: &mut impl BufRead,
    max: usize,
    fixed_size: impl Fn(u64) -> PojocResult<Option<u32>>,
    mut visit: impl FnMut(u64, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut payload = Vec::new();
    while let Some((ver, len)) = read_header(input, max, &fixed_size)? {
        visit(ver, read_payload(input, len, &mut payload)?)?;
    }
    Ok(())
}

pub fn read_buffered_reply(
    input: &mut impl BufRead,
    payload_len: usize,
    request: &mut Vec<u8>,
    response: &mut Vec<u8>,
    transcode: impl FnOnce(&[u8], &mut Vec<u8>) -> PojocResult<()>,
) -> io::Result<usize> {
    let payload = read_payload(input, payload_len, request)?;
    response.clear();
    transcode(payload, response).map_err(codec_error)?;
    Ok(response.len())
}

pub struct ByteArrayStream {
    prefix: Vec<u8>,
    header: Vec<u8>,
    length_pos: usize,
    preserve_array_length: bool,
    reply_folded: bool,
}

impl ByteArrayStream {
    pub fn new(reply_version: u64, preserve_array_length: bool, reply_folded: bool) -> Self {
        let mut header = Vec::new();
        let length_pos = write_envelope_header(&mut header, reply_version);
        Self { prefix: Vec::new(), header, length_pos, preserve_array_length, reply_folded }
    }

    pub fn read_reply(
        &mut self,
        input: &mut impl BufRead,
        payload_len: usize,
        prefix_len: usize,
        input_folded: bool,
        response: &mut Vec<u8>,
        encode_prefix: impl FnOnce(&[u8], &mut Vec<u8>) -> PojocResult<()>,
    ) -> io::Result<usize> {
        let mut frame = input.take(payload_len as u64);
        self.prefix.resize(prefix_len + usize::from(!input_folded), 0);
        frame.read_exact(&mut self.prefix[..prefix_len])?;
        if !input_folded {
            self.prefix[prefix_len] = 0;
        }
        let payload_start = self.length_pos + 4;
        self.header.truncate(payload_start);
        if let Err(err) = encode_prefix(&self.prefix, &mut self.header) {
            return reject_frame(&mut frame, err);
        }
        if !self.reply_folded {
            let empty = self.header.pop();
            debug_assert_eq!(empty, Some(0));
        }
        let bytes = if input_folded {
            let b = frame.limit() as usize;
            if !self.reply_folded {
                write_array_len(&mut self.header, b);
            }
            b
        } else {
            let (raw, len) = wire_varint(&mut frame)?;
            let raw = &raw[..len];
            let b = match read_array_len(raw, &mut 0) {
                Ok(b) => b,
                Err(err) => return reject_frame(&mut frame, err),
            };
            if b as u64 > frame.limit() {
                return reject_frame(&mut frame, Error::UnexpectedEof);
            }
            if (b as u64) < frame.limit() {
                return reject_frame(&mut frame, Error::InvalidLength);
            }
            if !self.reply_folded {
                if self.preserve_array_length {
                    self.header.extend_from_slice(raw);
                } else {
                    write_array_len(&mut self.header, b);
                }
            }
            b
        };
        let Some(plen) = (self.header.len() - payload_start).checked_add(bytes).filter(|&n| u32::try_from(n).is_ok()) else {
            return reject_frame(&mut frame, Error::InvalidLength);
        };
        patch_envelope_length(&mut self.header, self.length_pos, plen);
        let hlen = self.header.len();
        let Some(rlen) = hlen.checked_add(bytes) else {
            return reject_frame(&mut frame, Error::InvalidLength);
        };
        grow_buf(response, rlen);
        response[..hlen].copy_from_slice(&self.header);
        frame.read_exact(&mut response[hlen..rlen])?;
        drain_frame(&mut frame)?;
        Ok(rlen)
    }
}

#[derive(Clone, Copy)]
pub enum StreamSpan {
    Fixed(usize),
    LengthPrefixed(usize),
    Varint,
    Array { slot: usize, width: usize, folded: bool, reply_folded: bool, preserve_prefix: bool },
}

pub struct HybridLayout {
    pub interned: bool,
    pub presence_bytes: usize,
    pub steps: &'static [(Option<usize>, StreamSpan)],
}

fn present(header: &[u8], bit: Option<usize>) -> bool {
    bit.is_none_or(|b| header[b / 8] & (1 << (b % 8)) != 0)
}

fn require_bytes(frame: &mut io::Take<&mut impl BufRead>, bytes: usize) -> io::Result<()> {
    if bytes as u64 > frame.limit() {
        return reject_frame(frame, Error::UnexpectedEof);
    }
    Ok(())
}

fn append_bytes(frame: &mut io::Take<&mut impl BufRead>, buf: &mut Vec<u8>, bytes: usize) -> io::Result<()> {
    require_bytes(frame, bytes)?;
    let start = buf.len();
    buf.resize(start + bytes, 0);
    frame.read_exact(&mut buf[start..])
}

fn append_field(frame: &mut io::Take<&mut impl BufRead>, buf: &mut Vec<u8>, width: usize) -> io::Result<()> {
    let (raw, len) = wire_varint(frame)?;
    let count = read_array_len(&raw[..len], &mut 0).map_err(codec_error)?;
    let bytes = count.checked_mul(width).ok_or(Error::InvalidLength).map_err(codec_error)?;
    buf.extend_from_slice(&raw[..len]);
    append_bytes(frame, buf, bytes)
}

#[derive(Default)]
struct StreamArray {
    data: Vec<u8>,
    len: usize,
    present: bool,
    padding: usize,
}

impl StreamArray {
    fn write(&mut self, output: &mut impl Write, prefix: &[u8], suffix: &[u8]) -> io::Result<()> {
        let (mut start, end) = (self.padding, self.padding + self.len);
        if prefix.len() <= self.padding {
            start -= prefix.len();
            self.data[start..self.padding].copy_from_slice(prefix);
        } else {
            output.write_all(prefix)?;
        }
        if suffix.len() <= self.padding {
            self.data[end..end + suffix.len()].copy_from_slice(suffix);
            output.write_all(&self.data[start..end + suffix.len()])
        } else {
            output.write_all(&self.data[start..end])?;
            output.write_all(suffix)
        }
    }
}

#[derive(Default)]
pub struct HybridStream {
    fields: Vec<u8>,
    arrays: Vec<StreamArray>,
    array_length: Vec<u8>,
    insertions: Vec<(usize, usize, usize)>,
}

impl HybridStream {
    fn read_fields(&mut self, frame: &mut io::Take<&mut impl BufRead>, layout: &HybridLayout) -> io::Result<()> {
        self.fields.clear();
        for a in &mut self.arrays {
            a.present = false;
        }
        if layout.interned {
            let (raw, len) = wire_varint(frame)?;
            let count = read_array_len(&raw[..len], &mut 0).map_err(codec_error)?;
            require_bytes(frame, count)?;
            self.fields.extend_from_slice(&raw[..len]);
            for _ in 0..count {
                append_field(frame, &mut self.fields, 1)?;
            }
        }
        let pstart = self.fields.len();
        append_bytes(frame, &mut self.fields, layout.presence_bytes)?;
        let pend = pstart + layout.presence_bytes;
        for &(bit, span) in layout.steps {
            if !present(&self.fields[pstart..pend], bit) {
                continue;
            }
            match span {
                StreamSpan::Fixed(n) => append_bytes(frame, &mut self.fields, n)?,
                StreamSpan::LengthPrefixed(w) => append_field(frame, &mut self.fields, w)?,
                StreamSpan::Varint => {
                    let (raw, len) = wire_varint(frame)?;
                    self.fields.extend_from_slice(&raw[..len]);
                }
                StreamSpan::Array { slot, width, folded, reply_folded, preserve_prefix } => {
                    self.read_array(frame, slot, width, folded, reply_folded, preserve_prefix)?;
                    if !folded {
                        self.fields.push(0);
                    }
                }
            }
        }
        append_bytes(frame, &mut self.fields, frame.limit() as usize)
    }

    fn read_array(
        &mut self,
        frame: &mut io::Take<&mut impl BufRead>,
        slot: usize,
        width: usize,
        folded: bool,
        reply_folded: bool,
        preserve_prefix: bool,
    ) -> io::Result<()> {
        let (raw, len) = if folded { ([0; 10], 0) } else { wire_varint(frame)? };
        let count = if folded {
            let b = frame.limit() as usize;
            if !b.is_multiple_of(width) {
                return Err(codec_error(Error::InvalidLength));
            }
            b / width
        } else {
            read_array_len(&raw[..len], &mut 0).map_err(codec_error)?
        };
        let bytes = count.checked_mul(width).ok_or(Error::InvalidLength).map_err(codec_error)?;
        require_bytes(frame, bytes)?;
        let length = if reply_folded {
            &[][..]
        } else if preserve_prefix && !folded {
            &raw[..len]
        } else {
            self.array_length.clear();
            write_array_len(&mut self.array_length, count);
            &self.array_length[..]
        };
        if self.arrays.len() <= slot {
            self.arrays.resize_with(slot + 1, StreamArray::default);
        }
        let a = &mut self.arrays[slot];
        a.len = length.len() + bytes;
        a.present = true;
        const ROOM: usize = 1024;
        a.padding = if a.len >= ROOM && a.len.checked_add(2 * ROOM).is_some() { ROOM } else { 0 };
        grow_buf(&mut a.data, a.len + 2 * a.padding);
        let bstart = a.padding + length.len();
        a.data[a.padding..bstart].copy_from_slice(length);
        frame.read_exact(&mut a.data[bstart..a.padding + a.len])
    }

    fn locate_arrays(&mut self, reply: &[u8], start: usize, layout: &HybridLayout) -> PojocResult<usize> {
        self.insertions.clear();
        let mut pos = start;
        if layout.interned {
            skip_intern_table(reply, &mut pos)?;
        }
        let header = reply.get(pos..pos + layout.presence_bytes).ok_or(Error::UnexpectedEof)?;
        pos += layout.presence_bytes;
        let mut plen = reply.len() - start;
        for &(bit, span) in layout.steps {
            if !present(header, bit) {
                continue;
            }
            let bytes = match span {
                StreamSpan::Fixed(n) => n,
                StreamSpan::LengthPrefixed(w) => read_array_len(reply, &mut pos)?.checked_mul(w).ok_or(Error::InvalidLength)?,
                StreamSpan::Varint => {
                    skip_varint64(reply, &mut pos)?;
                    continue;
                }
                StreamSpan::Array { slot, folded, .. } => {
                    let s = pos;
                    let a = self.arrays.get(slot).ok_or(Error::InvalidLength)?;
                    if !a.present || (!folded && read_u8(reply, &mut pos)? != 0) {
                        return Err(Error::InvalidLength);
                    }
                    let ph = pos - s;
                    plen = (plen - ph).checked_add(a.len).ok_or(Error::InvalidLength)?;
                    self.insertions.push((s - start, slot, ph));
                    continue;
                }
            };
            pos = pos.checked_add(bytes).filter(|&e| e <= reply.len()).ok_or(Error::UnexpectedEof)?;
        }
        u32::try_from(plen).map_err(|_| Error::InvalidLength)?;
        Ok(plen)
    }

    pub fn read_reply(
        &mut self,
        input: &mut impl BufRead,
        output: &mut impl Write,
        payload_len: usize,
        reply: &mut Vec<u8>,
        layouts: &[HybridLayout; 2],
        transcode: impl FnOnce(&[u8], &mut Vec<u8>) -> PojocResult<()>,
    ) -> io::Result<()> {
        let mut frame = input.take(payload_len as u64);
        self.read_fields(&mut frame, &layouts[0])?;
        reply.clear();
        transcode(&self.fields, reply).map_err(codec_error)?;
        let mut length_pos = 0;
        read_varint64(reply, &mut length_pos).map_err(codec_error)?;
        let mut payload_start = length_pos;
        read_u32(reply, &mut payload_start).map_err(codec_error)?;
        let plen = self.locate_arrays(reply, payload_start, &layouts[1]).map_err(codec_error)?;
        let pstart = patch_envelope_length(reply, length_pos, plen);
        if self.insertions.is_empty() {
            return output.write_all(reply);
        }
        let mut pos = 0;
        for (i, &(rel, slot, ph)) in self.insertions.iter().enumerate() {
            let off = pstart + rel;
            let suffix = if i + 1 == self.insertions.len() { &reply[off + ph..] } else { &[] };
            self.arrays[slot].write(output, &reply[pos..off], suffix)?;
            pos = off + ph;
        }
        Ok(())
    }
}
