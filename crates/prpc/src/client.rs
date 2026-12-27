use crate::{
    DEFAULT_BODY_LIMIT, DEFAULT_TIMEOUT, EVENT_PROTOCOL, Error, Event, IN_FLIGHT, Method, Outgoing, PayloadBuffer, Response, Versions,
    masks, selected, wire,
};
use bytes::Bytes;
use futures_util::SinkExt;
use std::{collections::HashMap, time::Duration};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest, http::HeaderValue};

pub struct ClientOptions {
    pub body_limit: usize,
    pub timeout: Duration,
    pub on_event: Option<Box<dyn FnMut(Event) + Send + 'static>>,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self { body_limit: DEFAULT_BODY_LIMIT, timeout: DEFAULT_TIMEOUT, on_event: None }
    }
}

struct Call {
    method: u8,
    body: Outgoing,
    result: oneshot::Sender<Result<Bytes, Error>>,
}

type Pending = HashMap<u32, oneshot::Sender<Result<Bytes, Error>>>;

pub struct Client {
    selected: Bytes,
    limit: usize,
    timeout: Duration,
    calls: mpsc::Sender<Call>,
    slots: Semaphore,
    close: watch::Sender<bool>,
}

impl Client {
    pub async fn connect(request: impl IntoClientRequest, methods: &[Method], mut options: ClientOptions) -> Result<Self, Error> {
        let offered = masks(methods)?;
        let config = wire::config(options.body_limit)?;
        let mut request = request.into_client_request()?;
        if options.on_event.is_some() {
            request.headers_mut().insert("sec-websocket-protocol", HeaderValue::from_static(EVENT_PROTOCOL));
        } else {
            request.headers_mut().remove("sec-websocket-protocol");
        }
        #[cfg(not(feature = "tls"))]
        let conn = tokio_tungstenite::connect_async_with_config(request, Some(config), true);
        #[cfg(feature = "tls")]
        let conn = {
            let connector = (request.uri().scheme_str() == Some("wss"))
                .then(|| {
                    use rustls::{ClientConfig, RootCertStore, crypto::ring};
                    use std::sync::Arc;
                    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                    ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
                        .with_safe_default_protocol_versions()
                        .map_err(|_| Error::Configuration("no TLS protocol versions available"))
                        .map(|b| tokio_tungstenite::Connector::Rustls(Arc::new(b.with_root_certificates(roots).with_no_client_auth())))
                })
                .transpose()?;
            tokio_tungstenite::connect_async_tls_with_config(request, Some(config), true, connector)
        };
        let (mut socket, _) = wire::timed(options.timeout, conn).await?;
        let selected = match wire::timed(options.timeout, async {
            socket.send(Message::Binary(wire::handshake(wire::HELLO, &offered))).await?;
            wire::check_ready(wire::receive(&mut socket).await?, &offered)
        })
        .await
        {
            Ok(v) => v,
            Err(e) => {
                wire::protocol_close(&mut socket, &e, options.timeout).await;
                return Err(e);
            }
        };
        let (calls, mut queue) = mpsc::channel::<Call>(IN_FLIGHT);
        let (close, mut closing) = watch::channel(false);
        let (limit, deadline) = (options.body_limit, options.timeout);
        tokio::spawn(async move {
            let (mut pending, mut next_id) = (Pending::new(), 0u32);
            loop {
                tokio::select! {
                    _ = closing.changed() => {
                        let _ = tokio::time::timeout(deadline, socket.close(None)).await;
                        break;
                    }
                    incoming = wire::receive(&mut socket) => {
                        if let Err(e) = incoming.and_then(|b| dispatch(&mut pending, &mut options.on_event, b, limit)) {
                            wire::protocol_close(&mut socket, &e, deadline).await;
                            break;
                        }
                    }
                    call = queue.recv() => {
                        let Some(call) = call else { break };
                        if call.result.is_closed() { continue; }
                        if pending.len() == IN_FLIGHT {
                            pending.retain(|_, r| !r.is_closed());
                        }
                        let Some(id) = next_id.checked_add(1) else {
                            let _ = call.result.send(Err(Error::CallIdsExhausted));
                            continue;
                        };
                        next_id = id;
                        pending.insert(id, call.result);
                        let frame = call.body.frame(wire::CALL, Some(call.method), id);
                        if wire::timed(deadline, socket.send(Message::Binary(frame))).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Ok(Self { selected, limit, timeout: deadline, calls, slots: Semaphore::new(IN_FLIGHT), close })
    }

    pub fn versions(&self, method: u8) -> Option<Versions> {
        selected(&self.selected, method)
    }

    pub async fn call(&self, method: u8, encode: impl FnOnce(u8) -> Result<Vec<u8>, Error>) -> Result<Response, Error> {
        self.call_with(method, |v| encode(v).map(Outgoing::Plain)).await
    }

    pub async fn call_buffered(&self, method: u8, encode: impl FnOnce(u8) -> Result<PayloadBuffer, Error>) -> Result<Response, Error> {
        self.call_with(method, |v| encode(v).map(Outgoing::Buffered)).await
    }

    async fn call_with(&self, method: u8, encode: impl FnOnce(u8) -> Result<Outgoing, Error>) -> Result<Response, Error> {
        if self.calls.is_closed() || *self.close.borrow() {
            return Err(Error::Closed);
        }
        let _slot = self.slots.try_acquire().map_err(|_| Error::rpc("too_many_calls"))?;
        let ver = self.versions(method).ok_or_else(|| Error::rpc("unsupported_operation"))?;
        let body = encode(ver.request)?;
        if body.len().ok_or_else(|| Error::rpc("invalid_request"))? > self.limit {
            return Err(Error::rpc("body_too_large"));
        }
        let (result, response) = oneshot::channel();
        wire::timed(self.timeout, async {
            self.calls.send(Call { method, body, result }).await.map_err(|_| Error::Closed)?;
            let payload = response.await.map_err(|_| Error::Closed)??;
            Ok::<_, Error>(Response { version: ver.reply, payload })
        })
        .await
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
            on_event.as_mut().ok_or(Error::Protocol("unexpected event"))?(Event { id: *id, payload: bytes.slice(2..) });
        }
        [kind @ (wire::RESULT | wire::FAILURE), body @ ..] => {
            let (id, off) = wire::call_id(body)?;
            let payload = bytes.slice(off + 1..);
            if payload.len() > limit {
                return Err(Error::Protocol("reply exceeds body limit"));
            }
            let res = if *kind == wire::FAILURE {
                let code = std::str::from_utf8(&payload).map_err(|_| Error::Protocol("invalid error code"))?;
                Err(Error::rpc(code))
            } else {
                Ok(payload)
            };
            if let Some(tx) = pending.remove(&id) {
                let _ = tx.send(res);
            }
        }
        _ => return Err(Error::Protocol("expected a reply or event")),
    }
    Ok(())
}
