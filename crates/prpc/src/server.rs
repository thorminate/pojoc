use std::{
    collections::HashSet,
    future::{Future, poll_fn},
    time::Duration,
};

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt, stream::FuturesUnordered};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::mpsc,
    time::timeout,
};
use tokio_tungstenite::{
    accept_hdr_async_with_config,
    tungstenite::{
        Message,
        handshake::server::{Request as Upgrade, Response as UpgradeResponse},
        http::{HeaderValue, Response as HttpResponse, StatusCode},
    },
};

use crate::{
    DEFAULT_BODY_LIMIT, DEFAULT_TIMEOUT, EVENT_PROTOCOL, Error, IN_FLIGHT, Method, Outgoing,
    PayloadBuffer, Versions, masks, selected, wire,
};

pub struct ServerOptions {
    pub body_limit: usize,
    /// Deadline for each handshake and WebSocket write.
    pub timeout: Duration,
    /// Exact browser Origin allowed to upgrade, if configured.
    pub origin: Option<HeaderValue>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            body_limit: DEFAULT_BODY_LIMIT,
            timeout: DEFAULT_TIMEOUT,
            origin: None,
        }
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

    /// Queue an event for a subscribed peer. A full queue returns an error
    /// immediately so a handler can send events without blocking its session.
    pub fn send_event(&self, id: u8, payload: &[u8]) -> Result<(), Error> {
        self.queue_event(Some(payload.len()), || {
            let mut frame = Vec::with_capacity(2 + payload.len());
            frame.extend([wire::EVENT, id]);
            frame.extend_from_slice(payload);
            frame.into()
        })
    }

    /// Queue an event with reserved header space, avoiding a payload copy.
    pub fn send_event_buffered(&self, id: u8, payload: PayloadBuffer) -> Result<(), Error> {
        self.queue_event(payload.len(), || wire::event_buffered(id, payload.0))
    }

    fn queue_event(&self, len: Option<usize>, frame: impl FnOnce() -> Bytes) -> Result<(), Error> {
        if self.events.is_closed() {
            return Err(Error::Closed);
        }
        if !self.subscribed {
            return Ok(());
        }
        if len.is_none_or(|len| len > self.limit) {
            return Err(Error::rpc("invalid_event"));
        }
        // Reserve a slot before allocating the frame.
        let permit = self.events.try_reserve().map_err(|error| match error {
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

/// Configuration for accepting pRPC v1 sessions on an existing listener.
pub struct Server {
    path: String,
    masks: Vec<u8>,
    options: ServerOptions,
}

impl Server {
    pub fn new(
        path: impl Into<String>,
        methods: &[Method],
        options: ServerOptions,
    ) -> Result<Self, Error> {
        let path = path.into();
        if !path.starts_with('/') || path.contains(['?', '#']) {
            return Err(Error::Configuration("expected an absolute service path"));
        }
        wire::config(options.body_limit)?;
        Ok(Self {
            path,
            masks: masks(methods)?,
            options,
        })
    }

    /// Serve one connection until it closes. Run this future in a task for
    /// each accepted stream. The handler returns a bounded Pojoc reply.
    pub async fn serve<S, H, F>(&self, stream: S, handle: H) -> Result<(), Error>
    where
        S: AsyncRead + AsyncWrite + Unpin,
        H: Fn(Request) -> F,
        F: Future<Output = Result<Vec<u8>, Error>>,
    {
        self.serve_with(stream, |request| {
            let reply = handle(request);
            async move { reply.await.map(Outgoing::Plain) }
        })
        .await
    }

    /// Serve a connection whose handlers encode replies with reserved header space.
    pub async fn serve_buffered<S, H, F>(&self, stream: S, handle: H) -> Result<(), Error>
    where
        S: AsyncRead + AsyncWrite + Unpin,
        H: Fn(Request) -> F,
        F: Future<Output = Result<PayloadBuffer, Error>>,
    {
        self.serve_with(stream, |request| {
            let reply = handle(request);
            async move { reply.await.map(Outgoing::Buffered) }
        })
        .await
    }

    #[allow(clippy::result_large_err)] // Tungstenite's HTTP upgrade callback owns its error response.
    async fn serve_with<S, H, F>(&self, stream: S, handle: H) -> Result<(), Error>
    where
        S: AsyncRead + AsyncWrite + Unpin,
        H: Fn(Request) -> F,
        F: Future<Output = Result<Outgoing, Error>>,
    {
        let mut subscribed = false;
        let config = wire::config(self.options.body_limit)?;
        let deadline = self.options.timeout;
        let mut socket = timeout(
            deadline,
            accept_hdr_async_with_config(
                stream,
                |request: &Upgrade, mut response: UpgradeResponse| {
                    if request.uri().path() != self.path {
                        return Err(HttpResponse::builder()
                            .status(StatusCode::NOT_FOUND)
                            .body(None)
                            .unwrap());
                    }
                    if self
                        .options
                        .origin
                        .as_ref()
                        .is_some_and(|origin| request.headers().get("origin") != Some(origin))
                    {
                        return Err(HttpResponse::builder()
                            .status(StatusCode::FORBIDDEN)
                            .body(None)
                            .unwrap());
                    }
                    subscribed = request
                        .headers()
                        .get_all("sec-websocket-protocol")
                        .iter()
                        .any(|header| {
                            header.to_str().is_ok_and(|protocols| {
                                protocols
                                    .split(',')
                                    .any(|value| value.trim() == EVENT_PROTOCOL)
                            })
                        });
                    if subscribed {
                        response.headers_mut().insert(
                            "sec-websocket-protocol",
                            HeaderValue::from_static(EVENT_PROTOCOL),
                        );
                    }
                    Ok(response)
                },
                Some(config),
            ),
        )
        .await
        .map_err(|_| Error::Timeout)??;

        let (events, mut queued_events) = mpsc::channel::<Bytes>(IN_FLIGHT);
        let peer = Peer {
            subscribed,
            limit: self.options.body_limit,
            events,
        };
        let result = async {
            let hello = timeout(deadline, wire::receive(&mut socket)).await.map_err(|_| Error::Timeout)??;
            let versions = wire::negotiate(&hello, &self.masks)?;
            let send = |frame| Message::Binary(frame);
            timeout(deadline, socket.send(send(wire::handshake(wire::READY, &versions)))).await.map_err(|_| Error::Timeout)??;
            let mut pending = HashSet::new();
            let mut handlers = FuturesUnordered::new();
            // Keep the first active handler in the session future. Only
            // overlapping calls need an allocated FuturesUnordered entry.
            let primary: Option<F> = None;
            tokio::pin!(primary);
            let mut primary_id = None;

            loop {
                let frame = tokio::select! {
                    incoming = wire::receive(&mut socket) => {
                        let incoming = incoming?;
                        let [wire::CALL, method, body @ ..] = incoming.as_ref() else {
                            return Err(Error::Protocol("expected a call"));
                        };
                        let (id, offset) = wire::call_id(body)?;
                        if pending.contains(&id) {
                            return Err(Error::Protocol("duplicate in-flight call ID"));
                        }
                        let payload = incoming.slice(offset + 2..);
                        let code = if pending.len() >= IN_FLIGHT {
                            "too_many_calls"
                        } else if payload.len() > peer.limit {
                            "body_too_large"
                        } else if let Some(versions) = selected(&versions, *method) {
                            pending.insert(id);
                            let future = handle(Request { method: *method, versions, payload, peer: peer.clone() });
                            if primary_id.is_none() {
                                primary.set(Some(future));
                                primary_id = Some(id);
                            } else {
                                handlers.push(async move { (id, future.await) });
                            }
                            continue;
                        } else {
                            "unsupported_operation"
                        };
                        failure(id, code, peer.limit)
                    }
                    response = poll_fn(|cx| primary.as_mut().as_pin_mut().unwrap().poll(cx)), if primary_id.is_some() => {
                        let id = primary_id.take().unwrap();
                        primary.set(None);
                        pending.remove(&id);
                        reply_frame(id, response, peer.limit)
                    }
                    Some((id, response)) = handlers.next(), if !handlers.is_empty() => {
                        pending.remove(&id);
                        reply_frame(id, response, peer.limit)
                    }
                    Some(event) = queued_events.recv() => event,
                };
                timeout(deadline, socket.send(send(frame))).await.map_err(|_| Error::Timeout)??;
            }
        }.await;
        queued_events.close();
        match result {
            Err(Error::Closed) => Ok(()),
            Err(error) => {
                wire::protocol_close(&mut socket, &error, deadline).await;
                Err(error)
            }
            Ok(never) => Ok(never),
        }
    }
}

fn reply_frame(id: u32, response: Result<Outgoing, Error>, limit: usize) -> Bytes {
    match response {
        Ok(body) if body.len().is_some_and(|len| len <= limit) => {
            body.frame(wire::RESULT, None, id)
        }
        Ok(_) => failure(id, "invalid_response", limit),
        Err(Error::Rpc(code)) => failure(id, &code, limit),
        Err(_) => failure(id, "internal_error", limit),
    }
}

fn failure(id: u32, code: &str, limit: usize) -> Bytes {
    let bytes = if code.len() <= limit {
        code.as_bytes()
    } else {
        &b"internal_error"[..limit.min("internal_error".len())]
    };
    wire::frame(wire::FAILURE, None, id, bytes)
}
