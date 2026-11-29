use std::{collections::HashMap, time::Duration};

use bytes::Bytes;
use futures_util::SinkExt;
use tokio::{
    sync::{Semaphore, mpsc, oneshot, watch},
    time::timeout,
};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest, http::HeaderValue};

use crate::{
    DEFAULT_BODY_LIMIT, DEFAULT_TIMEOUT, EVENT_PROTOCOL, Error, Event, IN_FLIGHT, Method, Outgoing,
    PayloadBuffer, Response, Versions, masks, selected, wire,
};

pub struct ClientOptions {
    pub body_limit: usize,
    pub timeout: Duration,
    /// Invoked on the session task. Return promptly so calls can progress.
    pub on_event: Option<Box<dyn FnMut(Event) + Send + 'static>>,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            body_limit: DEFAULT_BODY_LIMIT,
            timeout: DEFAULT_TIMEOUT,
            on_event: None,
        }
    }
}

struct Call {
    method: u8,
    body: Outgoing,
    result: oneshot::Sender<Result<Bytes, Error>>,
}

type Pending = HashMap<u32, oneshot::Sender<Result<Bytes, Error>>>;

/// A multiplexed connection. Share it across tasks with `Arc<Client>`.
pub struct Client {
    selected: Bytes,
    limit: usize,
    timeout: Duration,
    calls: mpsc::Sender<Call>,
    slots: Semaphore,
    close: watch::Sender<bool>,
}

impl Client {
    /// Connect with a URL or a WebSocket request containing custom HTTP headers.
    /// Enable the crate's `tls` feature for wss URLs.
    pub async fn connect(
        request: impl IntoClientRequest,
        methods: &[Method],
        mut options: ClientOptions,
    ) -> Result<Self, Error> {
        let offered = masks(methods)?;
        let config = wire::config(options.body_limit)?;
        let mut request = request.into_client_request()?;
        let headers = request.headers_mut();
        if options.on_event.is_some() {
            headers.insert(
                "sec-websocket-protocol",
                HeaderValue::from_static(EVENT_PROTOCOL),
            );
        } else {
            headers.remove("sec-websocket-protocol");
        }
        #[cfg(not(feature = "tls"))]
        let connection = tokio_tungstenite::connect_async_with_config(request, Some(config), true);
        #[cfg(feature = "tls")]
        let connection = {
            let connector = if request.uri().scheme_str() == Some("wss") {
                use rustls::{ClientConfig, RootCertStore, crypto::ring};
                use std::sync::Arc;
                let roots =
                    RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                let config =
                    ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
                        .with_safe_default_protocol_versions()
                        .map_err(|_| Error::Configuration("no TLS protocol versions available"))?
                        .with_root_certificates(roots)
                        .with_no_client_auth();
                Some(tokio_tungstenite::Connector::Rustls(Arc::new(config)))
            } else {
                None
            };
            tokio_tungstenite::connect_async_tls_with_config(request, Some(config), true, connector)
        };
        let (mut socket, _) = timeout(options.timeout, connection)
            .await
            .map_err(|_| Error::Timeout)??;
        let selected = timeout(options.timeout, async {
            socket
                .send(Message::Binary(wire::handshake(wire::HELLO, &offered)))
                .await?;
            wire::check_ready(wire::receive(&mut socket).await?, &offered)
        })
        .await
        .map_err(|_| Error::Timeout)?;
        let selected = match selected {
            Ok(versions) => versions,
            Err(error) => {
                wire::protocol_close(&mut socket, &error, options.timeout).await;
                return Err(error);
            }
        };
        let (calls, mut queue) = mpsc::channel::<Call>(IN_FLIGHT);
        let (close, mut closing) = watch::channel(false);
        let limit = options.body_limit;
        let deadline = options.timeout;
        tokio::spawn(async move {
            let mut pending = Pending::new();
            let mut next_id = 0u32;
            loop {
                tokio::select! {
                    _ = closing.changed() => {
                        let _ = timeout(deadline, socket.close(None)).await;
                        break;
                    }
                    incoming = wire::receive(&mut socket) => {
                        let result = incoming.and_then(|bytes| {
                            dispatch(&mut pending, &mut options.on_event, bytes, limit)
                        });
                        if let Err(error) = result {
                            wire::protocol_close(&mut socket, &error, deadline).await;
                            break;
                        }
                    }
                    call = queue.recv() => {
                        let Some(call) = call else { break };
                        if call.result.is_closed() {
                            continue;
                        }
                        // Timed-out callers release their permits. Scavenge their
                        // entries only when the map reaches the in-flight cap.
                        if pending.len() == IN_FLIGHT {
                            pending.retain(|_, response| !response.is_closed());
                        }
                        let Some(id) = next_id.checked_add(1) else {
                            let _ = call.result.send(Err(Error::CallIdsExhausted));
                            continue;
                        };
                        next_id = id;
                        pending.insert(id, call.result);
                        let frame = call.body.frame(wire::CALL, Some(call.method), id);
                        if !matches!(timeout(deadline, socket.send(Message::Binary(frame))).await, Ok(Ok(()))) {
                            break;
                        }
                    }
                }
            }
        });

        Ok(Self {
            selected,
            limit,
            timeout: deadline,
            calls,
            slots: Semaphore::new(IN_FLIGHT),
            close,
        })
    }

    pub fn versions(&self, method: u8) -> Option<Versions> {
        selected(&self.selected, method)
    }

    /// Encode for the selected request schema. An encoder error, including a
    /// rejected downgrade, aborts the call before any bytes are queued.
    pub async fn call(
        &self,
        method: u8,
        encode: impl FnOnce(u8) -> Result<Vec<u8>, Error>,
    ) -> Result<Response, Error> {
        self.call_with(method, |version| encode(version).map(Outgoing::Plain))
            .await
    }

    /// Encode a request with reserved space for its header, avoiding a payload copy.
    pub async fn call_buffered(
        &self,
        method: u8,
        encode: impl FnOnce(u8) -> Result<PayloadBuffer, Error>,
    ) -> Result<Response, Error> {
        self.call_with(method, |version| encode(version).map(Outgoing::Buffered))
            .await
    }

    async fn call_with(
        &self,
        method: u8,
        encode: impl FnOnce(u8) -> Result<Outgoing, Error>,
    ) -> Result<Response, Error> {
        if self.calls.is_closed() || *self.close.borrow() {
            return Err(Error::Closed);
        }
        let _slot = self
            .slots
            .try_acquire()
            .map_err(|_| Error::rpc("too_many_calls"))?;
        let version = self
            .versions(method)
            .ok_or_else(|| Error::rpc("unsupported_operation"))?;
        let body = encode(version.request)?;
        if body.len().ok_or_else(|| Error::rpc("invalid_request"))? > self.limit {
            return Err(Error::rpc("body_too_large"));
        }
        let (result, response) = oneshot::channel();
        timeout(self.timeout, async {
            self.calls
                .send(Call {
                    method,
                    body,
                    result,
                })
                .await
                .map_err(|_| Error::Closed)?;
            let payload = response.await.map_err(|_| Error::Closed)??;
            Ok(Response {
                version: version.reply,
                payload,
            })
        })
        .await
        .map_err(|_| Error::Timeout)?
    }

    pub fn close(&self) {
        let _ = self.close.send(true);
    }

    pub async fn closed(&self) {
        self.calls.closed().await;
    }
}

fn dispatch(
    pending: &mut Pending,
    on_event: &mut Option<Box<dyn FnMut(Event) + Send + 'static>>,
    bytes: Bytes,
    limit: usize,
) -> Result<(), Error> {
    match bytes.as_ref() {
        [wire::EVENT, id, payload @ ..] if payload.len() <= limit => {
            let callback = on_event
                .as_mut()
                .ok_or(Error::Protocol("unexpected event"))?;
            callback(Event {
                id: *id,
                payload: bytes.slice(2..),
            });
        }
        [kind @ (wire::RESULT | wire::FAILURE), body @ ..] => {
            let (id, offset) = wire::call_id(body)?;
            let payload = bytes.slice(offset + 1..);
            if payload.len() > limit {
                return Err(Error::Protocol("reply exceeds body limit"));
            }
            let result = if *kind == wire::FAILURE {
                let code = std::str::from_utf8(&payload)
                    .map_err(|_| Error::Protocol("invalid error code"))?;
                Err(Error::rpc(code))
            } else {
                Ok(payload)
            };
            if let Some(sender) = pending.remove(&id) {
                let _ = sender.send(result);
            }
        }
        _ => return Err(Error::Protocol("expected a reply or event")),
    }
    Ok(())
}
