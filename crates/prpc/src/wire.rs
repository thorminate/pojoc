use crate::Error;
use bytes::{Buf, Bytes};
use futures_util::{SinkExt, StreamExt};
use std::{future::Future, time::Duration};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{
    Message,
    protocol::{CloseFrame, WebSocketConfig, frame::coding::CloseCode},
};

pub(crate) const HELLO: u8 = 0;
pub(crate) const READY: u8 = 1;
pub(crate) const CALL: u8 = 2;
pub(crate) const RESULT: u8 = 3;
pub(crate) const FAILURE: u8 = 4;
pub(crate) const EVENT: u8 = 5;
const PROTOCOL_VERSION: u8 = 1;
const MAX_HANDSHAKE: usize = 514;
pub(crate) const MAX_HEADER: usize = 7;

pub(crate) async fn timed<T, E: Into<Error>>(deadline: Duration, fut: impl Future<Output = Result<T, E>>) -> Result<T, Error> {
    tokio::time::timeout(deadline, fut).await.map_err(|_| Error::Timeout)?.map_err(Into::into)
}

pub(crate) fn concat(a: &[u8], b: &[u8]) -> Bytes {
    let mut out = Vec::with_capacity(a.len() + b.len());
    out.extend_from_slice(a);
    out.extend_from_slice(b);
    out.into()
}

pub(crate) fn finish_buffered(mut bytes: Vec<u8>, header: &[u8]) -> Bytes {
    let start = MAX_HEADER - header.len();
    bytes[start..MAX_HEADER].copy_from_slice(header);
    let mut out = Bytes::from(bytes);
    out.advance(start);
    out
}

pub(crate) fn config(limit: usize) -> Result<WebSocketConfig, Error> {
    if limit == 0 {
        return Err(Error::Configuration("body limit must be positive"));
    }
    let size = limit.checked_add(7).ok_or(Error::Configuration("body limit is too large"))?.max(MAX_HANDSHAKE);
    Ok(WebSocketConfig::default().read_buffer_size(size.min(16 * 1024)).max_message_size(Some(size)).max_frame_size(Some(size)))
}

pub(crate) fn handshake(kind: u8, versions: &[u8]) -> Bytes {
    concat(&[kind, PROTOCOL_VERSION], versions)
}

pub(crate) fn negotiate(hello: &[u8], masks: &[u8]) -> Result<Vec<u8>, Error> {
    match hello {
        [HELLO, PROTOCOL_VERSION, offered @ ..] if (2..=512).contains(&offered.len()) && offered.len() % 2 == 0 => {
            Ok(offered.iter().enumerate().map(|(i, o)| 8 - (o & masks.get(i).copied().unwrap_or(0)).leading_zeros() as u8).collect())
        }
        _ => Err(Error::Protocol("invalid HELLO")),
    }
}

pub(crate) fn check_ready(ready: Bytes, offered: &[u8]) -> Result<Bytes, Error> {
    match ready.as_ref() {
        [READY, PROTOCOL_VERSION, chosen @ ..] if chosen.len() == offered.len() => {
            if chosen.iter().zip(offered).any(|(&v, &m)| v > 8 || (v != 0 && m & (1 << (v - 1)) == 0)) {
                return Err(Error::Protocol("unsupported selection"));
            }
            Ok(ready.slice(2..))
        }
        _ => Err(Error::Protocol("invalid READY")),
    }
}

fn write_header(hdr: &mut [u8; MAX_HEADER], kind: u8, method: Option<u8>, mut id: u32) -> usize {
    hdr[0] = kind;
    let mut end = 1;
    if let Some(m) = method {
        hdr[end] = m;
        end += 1;
    }
    while id >= 128 {
        hdr[end] = id as u8 | 128;
        end += 1;
        id >>= 7;
    }
    hdr[end] = id as u8;
    end + 1
}

pub(crate) fn frame(kind: u8, method: Option<u8>, id: u32, payload: &[u8]) -> Bytes {
    let mut hdr = [0; MAX_HEADER];
    let len = write_header(&mut hdr, kind, method, id);
    concat(&hdr[..len], payload)
}

pub(crate) fn frame_buffered(kind: u8, method: Option<u8>, id: u32, bytes: Vec<u8>) -> Bytes {
    let mut hdr = [0; MAX_HEADER];
    let len = write_header(&mut hdr, kind, method, id);
    finish_buffered(bytes, &hdr[..len])
}

pub(crate) fn call_id(bytes: &[u8]) -> Result<(u32, usize), Error> {
    let mut value = 0;
    for (i, &b) in bytes.iter().take(5).enumerate() {
        if (i == 4 && b > 15) || b == 0 {
            break;
        }
        value |= u32::from(b & 127) << (i * 7);
        if b < 128 {
            return Ok((value, i + 1));
        }
    }
    Err(Error::Protocol("invalid call ID"))
}

pub(crate) async fn receive<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) -> Result<Bytes, Error> {
    loop {
        match socket.next().await {
            Some(Ok(Message::Binary(b))) => return Ok(b),
            Some(Ok(Message::Ping(_))) => socket.flush().await?,
            Some(Ok(Message::Pong(_))) => {}
            Some(Ok(Message::Close(_))) | None => {
                let _ = socket.flush().await;
                return Err(Error::Closed);
            }
            Some(Ok(_)) => return Err(Error::Protocol("expected a binary message")),
            Some(Err(e)) => return Err(e.into()),
        }
    }
}

pub(crate) async fn protocol_close<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>, error: &Error, deadline: Duration) {
    if matches!(error, Error::Protocol(_) | Error::Timeout) {
        let _ = tokio::time::timeout(deadline, socket.close(Some(CloseFrame { code: CloseCode::Protocol, reason: "".into() }))).await;
    }
}
