use crate::{Error, Event};
use bytes::{Buf, Bytes};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

pub(crate) const HELLO: u8 = 0;
pub(crate) const READY: u8 = 1;
pub(crate) const CALL: u8 = 2;
pub(crate) const RESULT: u8 = 3;
pub(crate) const FAILURE: u8 = 4;
pub(crate) const EVENT: u8 = 5;
const PROTOCOL_VERSION: u8 = 1;
const MAX_HANDSHAKE: usize = 514;
pub(crate) const MAX_HEADER: usize = 7;

pub(crate) fn config(limit: usize) -> Result<WebSocketConfig, Error> {
    if limit == 0 {
        return Err(Error::Configuration("body limit must be positive"));
    }
    let size = limit
        .checked_add(7)
        .ok_or(Error::Configuration("body limit is too large"))?
        .max(MAX_HANDSHAKE);
    Ok(WebSocketConfig::default()
        .read_buffer_size(size.min(16 * 1024))
        .max_message_size(Some(size))
        .max_frame_size(Some(size)))
}

pub(crate) fn handshake(kind: u8, versions: &[u8]) -> Bytes {
    let mut bytes = Vec::with_capacity(2 + versions.len());
    bytes.extend([kind, PROTOCOL_VERSION]);
    bytes.extend_from_slice(versions);
    bytes.into()
}

pub(crate) fn negotiate(hello: &[u8], masks: &[u8]) -> Result<Vec<u8>, Error> {
    match hello {
        [HELLO, PROTOCOL_VERSION, offered @ ..]
            if (2..=512).contains(&offered.len()) && offered.len() % 2 == 0 =>
        {
            Ok(offered
                .iter()
                .enumerate()
                .map(|(i, offer)| {
                    8 - (offer & masks.get(i).copied().unwrap_or(0)).leading_zeros() as u8
                })
                .collect())
        }
        _ => Err(Error::Protocol("invalid HELLO")),
    }
}

pub(crate) fn check_ready(ready: Bytes, offered: &[u8]) -> Result<Bytes, Error> {
    match ready.as_ref() {
        [READY, PROTOCOL_VERSION, chosen @ ..] if chosen.len() == offered.len() => {
            if chosen
                .iter()
                .zip(offered)
                .any(|(&v, &mask)| v > 8 || (v != 0 && mask & (1 << (v - 1)) == 0))
            {
                return Err(Error::Protocol("unsupported selection"));
            }
            Ok(ready.slice(2..))
        }
        _ => Err(Error::Protocol("invalid READY")),
    }
}

fn write_header(header: &mut [u8; MAX_HEADER], kind: u8, method: Option<u8>, mut id: u32) -> usize {
    header[0] = kind;
    let mut end = 1;
    if let Some(method) = method {
        header[end] = method;
        end += 1;
    }
    while id >= 128 {
        header[end] = id as u8 | 128;
        end += 1;
        id >>= 7;
    }
    header[end] = id as u8;
    end + 1
}

pub(crate) fn frame(kind: u8, method: Option<u8>, id: u32, payload: &[u8]) -> Bytes {
    let mut header = [0; MAX_HEADER];
    let len = write_header(&mut header, kind, method, id);
    let mut bytes = Vec::with_capacity(len + payload.len());
    bytes.extend_from_slice(&header[..len]);
    bytes.extend_from_slice(payload);
    bytes.into()
}

pub(crate) fn frame_buffered(kind: u8, method: Option<u8>, id: u32, mut bytes: Vec<u8>) -> Bytes {
    let mut header = [0; MAX_HEADER];
    let len = write_header(&mut header, kind, method, id);
    let start = MAX_HEADER - len;
    bytes[start..MAX_HEADER].copy_from_slice(&header[..len]);
    let mut bytes = Bytes::from(bytes);
    bytes.advance(start);
    bytes
}

pub(crate) fn event_buffered(id: u8, mut bytes: Vec<u8>) -> Bytes {
    let start = MAX_HEADER - 2;
    bytes[start..MAX_HEADER].copy_from_slice(&[EVENT, id]);
    let mut bytes = Bytes::from(bytes);
    bytes.advance(start);
    bytes
}

pub(crate) fn call_id(bytes: &[u8]) -> Result<(u32, usize), Error> {
    let mut value = 0;
    for (i, &byte) in bytes.iter().take(5).enumerate() {
        if (i == 4 && byte > 15) || byte == 0 {
            // A terminal zero is either a zero ID or a redundant group.
            break;
        }
        value |= u32::from(byte & 127) << (i * 7);
        if byte < 128 {
            return Ok((value, i + 1));
        }
    }
    Err(Error::Protocol("invalid call ID"))
}

pub(crate) enum Incoming {
    Reply(u32, Result<Bytes, Error>),
    Event(Event),
}

pub(crate) fn incoming(bytes: Bytes, limit: usize) -> Result<Incoming, Error> {
    match bytes.as_ref() {
        [EVENT, id, payload @ ..] if payload.len() <= limit => Ok(Incoming::Event(Event {
            id: *id,
            payload: bytes.slice(2..),
        })),
        [kind @ (RESULT | FAILURE), body @ ..] => {
            let (id, offset) = call_id(body)?;
            let payload = bytes.slice(offset + 1..);
            if payload.len() > limit {
                return Err(Error::Protocol("reply exceeds body limit"));
            }
            let result = if *kind == FAILURE {
                let code = std::str::from_utf8(&payload)
                    .map_err(|_| Error::Protocol("invalid error code"))?;
                Err(Error::rpc(code))
            } else {
                Ok(payload)
            };
            Ok(Incoming::Reply(id, result))
        }
        _ => Err(Error::Protocol("expected a reply or event")),
    }
}

pub(crate) async fn receive<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
) -> Result<Bytes, Error> {
    loop {
        match socket.next().await {
            Some(Ok(Message::Binary(bytes))) => return Ok(bytes),
            Some(Ok(Message::Ping(_))) => socket.flush().await?,
            Some(Ok(Message::Pong(_))) => {}
            Some(Ok(Message::Close(_))) => {
                let _ = socket.flush().await;
                return Err(Error::Closed);
            }
            Some(Ok(_)) => return Err(Error::Protocol("expected a binary message")),
            Some(Err(error)) => return Err(error.into()),
            None => return Err(Error::Closed),
        }
    }
}

pub(crate) async fn protocol_close<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    error: &Error,
    deadline: std::time::Duration,
) {
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
    if matches!(error, Error::Protocol(_) | Error::Timeout) {
        let _ = tokio::time::timeout(
            deadline,
            socket.close(Some(CloseFrame {
                code: CloseCode::Protocol,
                reason: "".into(),
            })),
        )
        .await;
    }
}
