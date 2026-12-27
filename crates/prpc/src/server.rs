use crate::{
    DEFAULT_BODY_LIMIT, DEFAULT_TIMEOUT, EVENT_PROTOCOL, Error, IN_FLIGHT, Method, Outgoing, PayloadBuffer, Versions, masks, selected, wire,
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt, stream::FuturesUnordered};
use std::{collections::HashSet, future::Future, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::mpsc,
};
use tokio_tungstenite::{
    accept_hdr_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{Request as Upgrade, Response as UpgradeResponse},
        http::{HeaderValue, Response as HttpResponse, StatusCode},
    },
};

pub struct ServerOptions {
    pub body_limit: usize,
    pub timeout: Duration,
    pub origin: Option<HeaderValue>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self { body_limit: DEFAULT_BODY_LIMIT, timeout: DEFAULT_TIMEOUT, origin: None }
    }
}

#[derive(Clone)]
pub struct Peer {
    subscribed: bool,
    limit: usize,
    events: mpsc::Sender<Bytes>,
}

impl Peer {
    pub fn events_enabled(&self) -> bool {
        self.subscribed
    }
    pub fn send_event(&self, id: u8, payload: &[u8]) -> Result<(), Error> {
        self.queue_event(Some(payload.len()), || wire::concat(&[wire::EVENT, id], payload))
    }
    pub fn send_event_buffered(&self, id: u8, payload: PayloadBuffer) -> Result<(), Error> {
        self.queue_event(payload.len(), || wire::finish_buffered(payload.0, &[wire::EVENT, id]))
    }
    fn queue_event(&self, len: Option<usize>, frame: impl FnOnce() -> Bytes) -> Result<(), Error> {
        if self.events.is_closed() {
            return Err(Error::Closed);
        }
        if !self.subscribed {
            return Ok(());
        }
        if len.is_none_or(|n| n > self.limit) {
            return Err(Error::rpc("invalid_event"));
        }
        let permit = self.events.try_reserve().map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => Error::EventQueueFull,
            mpsc::error::TrySendError::Closed(_) => Error::Closed,
        })?;
        permit.send(frame());
        Ok(())
    }
    pub async fn closed(&self) {
        self.events.closed().await;
    }
}

pub struct Request {
    pub method: u8,
    pub versions: Versions,
    pub payload: Bytes,
    pub peer: Peer,
}

pub struct Server {
    path: String,
    masks: Vec<u8>,
    options: ServerOptions,
}

impl Server {
    pub fn new(path: impl Into<String>, methods: &[Method], options: ServerOptions) -> Result<Self, Error> {
        let path = path.into();
        if !path.starts_with('/') || path.contains(['?', '#']) {
            return Err(Error::Configuration("expected an absolute service path"));
        }
        wire::config(options.body_limit)?;
        Ok(Self { path, masks: masks(methods)?, options })
    }

    pub async fn serve<S, H, F>(&self, stream: S, handle: H) -> Result<(), Error>
    where
        S: AsyncRead + AsyncWrite + Unpin,
        H: Fn(Request) -> F,
        F: Future<Output = Result<Vec<u8>, Error>>,
    {
        self.serve_with(stream, |req| {
            let fut = handle(req);
            async move { fut.await.map(Outgoing::Plain) }
        })
        .await
    }

    pub async fn serve_buffered<S, H, F>(&self, stream: S, handle: H) -> Result<(), Error>
    where
        S: AsyncRead + AsyncWrite + Unpin,
        H: Fn(Request) -> F,
        F: Future<Output = Result<PayloadBuffer, Error>>,
    {
        self.serve_with(stream, |req| {
            let fut = handle(req);
            async move { fut.await.map(Outgoing::Buffered) }
        })
        .await
    }

    #[allow(clippy::result_large_err)]
    async fn serve_with<S, H, F>(&self, stream: S, handle: H) -> Result<(), Error>
    where
        S: AsyncRead + AsyncWrite + Unpin,
        H: Fn(Request) -> F,
        F: Future<Output = Result<Outgoing, Error>>,
    {
        let (mut subscribed, deadline) = (false, self.options.timeout);
        let config = wire::config(self.options.body_limit)?;
        let reject = |s| Err(HttpResponse::builder().status(s).body(None).unwrap());
        let mut socket = wire::timed(
            deadline,
            accept_hdr_async_with_config(
                stream,
                |req: &Upgrade, mut res: UpgradeResponse| {
                    if req.uri().path() != self.path {
                        return reject(StatusCode::NOT_FOUND);
                    }
                    if self.options.origin.as_ref().is_some_and(|o| req.headers().get("origin") != Some(o)) {
                        return reject(StatusCode::FORBIDDEN);
                    }
                    subscribed = req
                        .headers()
                        .get_all("sec-websocket-protocol")
                        .iter()
                        .any(|h| h.to_str().is_ok_and(|p| p.split(',').any(|v| v.trim() == EVENT_PROTOCOL)));
                    if subscribed {
                        res.headers_mut().insert("sec-websocket-protocol", HeaderValue::from_static(EVENT_PROTOCOL));
                    }
                    Ok(res)
                },
                Some(config),
            ),
        )
        .await?;

        let (events, mut queued_events) = mpsc::channel::<Bytes>(IN_FLIGHT);
        let peer = Peer { subscribed, limit: self.options.body_limit, events };
        let result = async {
            let hello = wire::timed(deadline, wire::receive(&mut socket)).await?;
            let versions = wire::negotiate(&hello, &self.masks)?;
            wire::timed(deadline, socket.send(Message::Binary(wire::handshake(wire::READY, &versions)))).await?;
            let (mut pending, mut handlers) = (HashSet::new(), FuturesUnordered::new());
            loop {
                let frame = tokio::select! {
                    incoming = wire::receive(&mut socket) => {
                        let incoming = incoming?;
                        let [wire::CALL, method, body @ ..] = incoming.as_ref() else {
                            return Err(Error::Protocol("expected a call"));
                        };
                        let (id, off) = wire::call_id(body)?;
                        if pending.contains(&id) {
                            return Err(Error::Protocol("duplicate in-flight call ID"));
                        }
                        let payload = incoming.slice(off + 2..);
                        let code = if pending.len() >= IN_FLIGHT {
                            "too_many_calls"
                        } else if payload.len() > peer.limit {
                            "body_too_large"
                        } else if let Some(versions) = selected(&versions, *method) {
                            pending.insert(id);
                            let fut = handle(Request { method: *method, versions, payload, peer: peer.clone() });
                            handlers.push(async move { (id, fut.await) });
                            continue;
                        } else {
                            "unsupported_operation"
                        };
                        failure(id, code, peer.limit)
                    }
                    Some((id, resp)) = handlers.next(), if !handlers.is_empty() => {
                        pending.remove(&id);
                        match resp {
                            Ok(body) if body.len().is_some_and(|n| n <= peer.limit) => body.frame(wire::RESULT, None, id),
                            Ok(_) => failure(id, "invalid_response", peer.limit),
                            Err(Error::Rpc(c)) => failure(id, &c, peer.limit),
                            Err(_) => failure(id, "internal_error", peer.limit),
                        }
                    }
                    Some(event) = queued_events.recv() => event,
                };
                wire::timed(deadline, socket.send(Message::Binary(frame))).await?;
            }
        }
        .await;
        queued_events.close();
        match result {
            Err(Error::Closed) => Ok(()),
            Err(e) => {
                wire::protocol_close(&mut socket, &e, deadline).await;
                Err(e)
            }
            Ok(never) => Ok(never),
        }
    }
}

fn failure(id: u32, code: &str, limit: usize) -> Bytes {
    let bytes = if code.len() <= limit { code.as_bytes() } else { &b"internal_error"[..limit.min(14)] };
    wire::frame(wire::FAILURE, None, id, bytes)
}
