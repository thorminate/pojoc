use std::{collections::VecDeque, time::Duration};

use bytes::Bytes;
use futures_util::SinkExt;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

use crate::{
    DEFAULT_BODY_LIMIT, DEFAULT_TIMEOUT, Error, Event, IN_FLIGHT, IntoClientRequest, Method,
    Outgoing, PayloadBuffer, Response, Versions,
    client::{Socket, connect_socket},
    selected, wire,
};

pub struct DirectClientOptions {
    pub body_limit: usize,
    /// Deadline for a handshake, call, or close.
    pub timeout: Duration,
    /// Subscribe to server events and make them available via `next_event`.
    pub events: bool,
}

impl Default for DirectClientOptions {
    fn default() -> Self {
        Self {
            body_limit: DEFAULT_BODY_LIMIT,
            timeout: DEFAULT_TIMEOUT,
            events: false,
        }
    }
}

/// A pRPC connection driven by the calling task, with one outstanding call.
///
/// Poll `next_event` to receive pushes while idle. Events that arrive before a
/// reply are queued up to the session limit. A canceled or timed-out call
/// closes the connection. Use [crate::Client] to multiplex calls.
pub struct DirectClient {
    socket: Option<Socket>,
    selected: Bytes,
    next_id: u32,
    options: DirectClientOptions,
    events: VecDeque<Event>,
}

impl DirectClient {
    pub async fn connect(
        request: impl IntoClientRequest,
        methods: &[Method],
        options: DirectClientOptions,
    ) -> Result<Self, Error> {
        let (socket, selected) = connect_socket(
            request,
            methods,
            options.body_limit,
            options.timeout,
            options.events,
        )
        .await?;
        Ok(Self {
            socket: Some(socket),
            selected,
            next_id: 0,
            options,
            events: VecDeque::new(),
        })
    }

    pub fn versions(&self, method: u8) -> Option<Versions> {
        selected(&self.selected, method)
    }

    pub async fn call(
        &mut self,
        method: u8,
        encode: impl FnOnce(u8) -> Result<Vec<u8>, Error>,
    ) -> Result<Response, Error> {
        self.call_with(method, |version| encode(version).map(Outgoing::Plain))
            .await
    }

    pub async fn call_buffered(
        &mut self,
        method: u8,
        encode: impl FnOnce(u8) -> Result<PayloadBuffer, Error>,
    ) -> Result<Response, Error> {
        self.call_with(method, |version| encode(version).map(Outgoing::Buffered))
            .await
    }

    async fn call_with(
        &mut self,
        method: u8,
        encode: impl FnOnce(u8) -> Result<Outgoing, Error>,
    ) -> Result<Response, Error> {
        if self.socket.is_none() {
            return Err(Error::Closed);
        }
        let version = self
            .versions(method)
            .ok_or_else(|| Error::rpc("unsupported_operation"))?;
        let body = encode(version.request)?;
        if body.len().ok_or_else(|| Error::rpc("invalid_request"))? > self.options.body_limit {
            return Err(Error::rpc("body_too_large"));
        }
        let id = self.next_id.checked_add(1).ok_or(Error::CallIdsExhausted)?;
        self.next_id = id;
        let frame = body.frame(wire::CALL, Some(method), id);

        // A dropped future drops the socket even if it sent only part of the call.
        let mut socket = self.socket.take().ok_or(Error::Closed)?;
        let result = timeout(self.options.timeout, async {
            socket.send(Message::Binary(frame)).await?;
            loop {
                match wire::incoming(wire::receive(&mut socket).await?, self.options.body_limit)? {
                    wire::Incoming::Reply(reply_id, reply) if reply_id == id => return Ok(reply),
                    wire::Incoming::Reply(_, _) => {
                        return Err(Error::Protocol("unexpected reply ID"));
                    }
                    wire::Incoming::Event(event) if self.options.events => {
                        if self.events.len() == IN_FLIGHT {
                            return Err(Error::EventQueueFull);
                        }
                        self.events.push_back(event);
                    }
                    wire::Incoming::Event(_) => return Err(Error::Protocol("unexpected event")),
                }
            }
        })
        .await
        .map_err(|_| Error::Timeout)?;
        match result {
            Ok(reply) => {
                self.socket = Some(socket);
                Ok(Response {
                    version: version.reply,
                    payload: reply?,
                })
            }
            Err(error) => {
                wire::protocol_close(&mut socket, &error, self.options.timeout).await;
                Err(error)
            }
        }
    }

    /// Wait for a server push. Safe to cancel while waiting for the next event.
    pub async fn next_event(&mut self) -> Result<Event, Error> {
        let socket = self.socket.as_mut().ok_or(Error::Closed)?;
        if !self.options.events {
            return Err(Error::Configuration("server events are disabled"));
        }
        if let Some(event) = self.events.pop_front() {
            return Ok(event);
        }
        let error = match wire::receive(socket)
            .await
            .and_then(|bytes| wire::incoming(bytes, self.options.body_limit))
        {
            Ok(wire::Incoming::Event(event)) => return Ok(event),
            Ok(wire::Incoming::Reply(_, _)) => Error::Protocol("unexpected reply"),
            Err(error) => error,
        };
        if let Some(mut socket) = self.socket.take() {
            wire::protocol_close(&mut socket, &error, self.options.timeout).await;
        }
        Err(error)
    }

    pub async fn close(mut self) -> Result<(), Error> {
        if let Some(mut socket) = self.socket.take() {
            timeout(self.options.timeout, socket.close(None))
                .await
                .map_err(|_| Error::Timeout)??;
        }
        Ok(())
    }
}
