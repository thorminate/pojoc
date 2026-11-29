//! Tokio client and server for the pRPC v1 WebSocket protocol.
//!
//! A request or reply is a Pojoc payload bounded by its WebSocket message.
//! The caller supplies a codec for the schema version selected for each direction.

mod client;
mod direct;
mod server;
mod wire;

pub use bytes::Bytes;
pub use client::{Client, ClientOptions};
pub use direct::{DirectClient, DirectClientOptions};
pub use server::{Peer, Request, Server, ServerOptions};
pub use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use std::time::Duration;
use thiserror::Error;

pub const DEFAULT_BODY_LIMIT: usize = 4096;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const IN_FLIGHT: usize = 64;
pub(crate) const EVENT_PROTOCOL: &str = "prpc.events";

/// An outgoing payload with space reserved for its pRPC header. Its writer
/// can be passed to a generated Pojoc `encode_vN` function.
pub struct PayloadBuffer(Vec<u8>);

impl PayloadBuffer {
    /// Reserve space for the header and approximately `payload_capacity` bytes.
    pub fn with_capacity(payload_capacity: usize) -> Self {
        let mut bytes = Vec::with_capacity(wire::MAX_HEADER + payload_capacity);
        bytes.resize(wire::MAX_HEADER, 0);
        Self(bytes)
    }

    /// Append payload bytes. Preserve the prefix already in this vector.
    pub fn writer(&mut self) -> &mut Vec<u8> {
        &mut self.0
    }

    fn len(&self) -> Option<usize> {
        self.0
            .starts_with(&[0; wire::MAX_HEADER])
            .then(|| self.0.len() - wire::MAX_HEADER)
    }
}

pub(crate) enum Outgoing {
    Plain(Vec<u8>),
    Buffered(PayloadBuffer),
}

impl Outgoing {
    fn len(&self) -> Option<usize> {
        match self {
            Self::Plain(bytes) => Some(bytes.len()),
            Self::Buffered(buffer) => buffer.len(),
        }
    }

    fn frame(self, kind: u8, method: Option<u8>, id: u32) -> Bytes {
        match self {
            Self::Plain(bytes) => wire::frame(kind, method, id, &bytes),
            Self::Buffered(PayloadBuffer(bytes)) => wire::frame_buffered(kind, method, id, bytes),
        }
    }
}

#[derive(Debug, Error)]
pub enum Error {
    #[error("invalid pRPC configuration: {0}")]
    Configuration(&'static str),
    #[error("invalid pRPC frame: {0}")]
    Protocol(&'static str),
    #[error("pRPC connection closed")]
    Closed,
    #[error("pRPC request timed out")]
    Timeout,
    #[error("pRPC event queue is full")]
    EventQueueFull,
    #[error("pRPC call IDs exhausted")]
    CallIdsExhausted,
    #[error("pRPC error: {0}")]
    Rpc(String),
    #[error("pRPC WebSocket: {0}")]
    WebSocket(#[source] Box<tokio_tungstenite::tungstenite::Error>),
}

impl From<tokio_tungstenite::tungstenite::Error> for Error {
    fn from(error: tokio_tungstenite::tungstenite::Error) -> Self {
        Self::WebSocket(Box::new(error))
    }
}

impl Error {
    pub fn rpc(code: impl Into<String>) -> Self {
        Self::Rpc(code.into())
    }
}

/// Supported request and reply schema versions for a stable method ID.
#[derive(Clone, Copy, Debug)]
pub struct Method {
    id: u8,
    request: u8,
    reply: u8,
}

impl Method {
    /// Versions are in 1..=8. An empty list disables the corresponding direction.
    pub fn new(id: u8, request: &[u8], reply: &[u8]) -> Result<Self, Error> {
        Ok(Self {
            id,
            request: version_mask(request)?,
            reply: version_mask(reply)?,
        })
    }
}

fn version_mask(versions: &[u8]) -> Result<u8, Error> {
    versions.iter().try_fold(0, |mask, version| {
        if (1..=8).contains(version) {
            Ok(mask | (1 << (version - 1)))
        } else {
            Err(Error::Configuration("schema version must be in 1..=8"))
        }
    })
}

fn masks(methods: &[Method]) -> Result<Vec<u8>, Error> {
    let highest = methods
        .iter()
        .map(|method| method.id)
        .max()
        .ok_or(Error::Configuration("at least one method is required"))?;
    let mut seen = [false; 256];
    let mut masks = vec![0; (usize::from(highest) + 1) * 2];
    for method in methods {
        let index = usize::from(method.id);
        if std::mem::replace(&mut seen[index], true) {
            return Err(Error::Configuration("duplicate method ID"));
        }
        masks[index * 2] = method.request;
        masks[index * 2 + 1] = method.reply;
    }
    Ok(masks)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Versions {
    pub request: u8,
    pub reply: u8,
}

fn selected(table: &[u8], method: u8) -> Option<Versions> {
    let i = usize::from(method) * 2;
    match table.get(i..i + 2)? {
        &[request, reply] if request != 0 && reply != 0 => Some(Versions { request, reply }),
        _ => None,
    }
}

/// A reply payload and its negotiated schema version.
#[derive(Debug)]
pub struct Response {
    pub version: u8,
    pub payload: Bytes,
}

/// A server event. The application determines the schema of its payload.
#[derive(Debug)]
pub struct Event {
    pub id: u8,
    pub payload: Bytes,
}
