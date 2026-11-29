use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use pojoc_prpc::{Client, ClientOptions, Error, PayloadBuffer, Server, ServerOptions};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{OnceCell, mpsc},
};
use tokio_stream::{
    StreamExt,
    wrappers::{ReceiverStream, TcpListenerStream},
};
use tonic::{Request, Response, Status, Streaming};

use crate::{
    Board, Result, Workload,
    pb::{self, request::Method, response::Message},
};

#[allow(dead_code, non_snake_case, unused_imports)]
mod codec {
    macro_rules! generated {
        ($($name:ident),*) => {$(
            mod $name { include!(concat!(env!("OUT_DIR"), "/", stringify!($name), ".rs")); }
        )*};
    }
    generated!(settings, drawing, recovery, ack, snapshot);

    use super::*;

    pub fn request_len(method: &Method) -> usize {
        match method {
            Method::Settings(_) => 2,
            Method::Submit(d) => d.data_url.len(),
            Method::Recover(_) => 4,
        }
    }

    pub fn write_request(bytes: &mut Vec<u8>, method: &Method) {
        match method {
            Method::Settings(s) => settings::encode_v1(
                bytes,
                &settings::Settings {
                    showScore: s.show_score,
                    showAnswer: s.show_answer,
                },
            ),
            Method::Submit(d) => drawing::encode_v1(
                bytes,
                &drawing::Drawing {
                    dataUrl: &d.data_url,
                },
            ),
            Method::Recover(r) => recovery::encode_v1(
                bytes,
                &recovery::Recovery {
                    studentId: r.student_id,
                },
            ),
        }
    }

    pub fn read_request(id: u8, bytes: &[u8]) -> std::result::Result<Method, Error> {
        let mut pos = 0;
        let invalid = |_| Error::rpc("invalid_request");
        let request = match id {
            0 => {
                let v = settings::decode_v1(bytes, &mut pos).map_err(invalid)?;
                Method::Settings(pb::Settings {
                    show_score: v.showScore,
                    show_answer: v.showAnswer,
                })
            }
            1 => {
                let v = drawing::decode_v1(bytes, &mut pos).map_err(invalid)?;
                Method::Submit(pb::Drawing {
                    data_url: v.dataUrl.into(),
                })
            }
            2 => {
                let v = recovery::decode_v1(bytes, &mut pos).map_err(invalid)?;
                Method::Recover(pb::Recovery {
                    student_id: v.studentId,
                })
            }
            _ => return Err(Error::rpc("unsupported_operation")),
        };
        if pos != bytes.len() {
            return Err(Error::rpc("invalid_request"));
        }
        Ok(request)
    }

    pub fn message_len(message: &Message) -> usize {
        match message {
            Message::Ack(_) => 1,
            Message::Snapshot(s) => 6 + s.data_url.len(),
            Message::Settings(_) => 2,
            Message::Drawing(d) => d.data_url.len(),
            Message::Ready(_) => unreachable!(),
        }
    }

    pub fn write_message(bytes: &mut Vec<u8>, message: &Message) {
        match message {
            Message::Ack(a) => ack::encode_v1(bytes, &ack::Ack { success: a.success }),
            Message::Snapshot(s) => snapshot::encode_v1(
                bytes,
                &snapshot::Snapshot {
                    studentId: s.student_id,
                    showScore: s.show_score,
                    showAnswer: s.show_answer,
                    dataUrl: &s.data_url,
                },
            ),
            Message::Settings(s) => settings::encode_v1(
                bytes,
                &settings::Settings {
                    showScore: s.show_score,
                    showAnswer: s.show_answer,
                },
            ),
            Message::Drawing(d) => drawing::encode_v1(
                bytes,
                &drawing::Drawing {
                    dataUrl: &d.data_url,
                },
            ),
            Message::Ready(_) => unreachable!(),
        }
    }

    pub fn read_message(id: u8, event: bool, bytes: &[u8]) -> Result<Message> {
        let mut pos = 0;
        let value = match (event, id) {
            (false, 2) => {
                let v = snapshot::decode_v1(bytes, &mut pos)?;
                Message::Snapshot(pb::Snapshot {
                    student_id: v.studentId,
                    show_score: v.showScore,
                    show_answer: v.showAnswer,
                    data_url: v.dataUrl.into(),
                })
            }
            (false, _) => Message::Ack(pb::Ack {
                success: ack::decode_v1(bytes, &mut pos)?.success,
            }),
            (true, 0) => {
                let v = settings::decode_v1(bytes, &mut pos)?;
                Message::Settings(pb::Settings {
                    show_score: v.showScore,
                    show_answer: v.showAnswer,
                })
            }
            (true, 1) => Message::Drawing(pb::Drawing {
                data_url: drawing::decode_v1(bytes, &mut pos)?.dataUrl.into(),
            }),
            _ => return Err("unknown event ID".into()),
        };
        if pos != bytes.len() {
            return Err("trailing Pojoc bytes".into());
        }
        Ok(value)
    }
}

const BODY_LIMIT: usize = 128 * 1024;

fn methods() -> [pojoc_prpc::Method; 3] {
    std::array::from_fn(|id| pojoc_prpc::Method::new(id as u8, &[1], &[1]).unwrap())
}

pub enum Kind {
    Prpc,
    Grpc,
}

pub enum Session {
    Prpc {
        client: Client,
        buffered: bool,
        updates: mpsc::Receiver<pojoc_prpc::Event>,
    },
    Grpc {
        tx: mpsc::Sender<pb::Request>,
        rx: Streaming<pb::Response>,
        id: u32,
    },
}

impl Session {
    async fn connect(kind: &Kind, addr: SocketAddr, buffered: bool) -> Result<Self> {
        match kind {
            Kind::Prpc => {
                let (tx, updates) = mpsc::channel(16);
                let client = Client::connect(
                    format!("ws://{addr}/board"),
                    &methods(),
                    ClientOptions {
                        body_limit: BODY_LIMIT,
                        on_event: Some(Box::new(move |event| {
                            tx.try_send(event).expect("one pending event")
                        })),
                        ..Default::default()
                    },
                )
                .await?;
                Ok(Self::Prpc {
                    client,
                    buffered,
                    updates,
                })
            }
            Kind::Grpc => {
                let channel = tonic::transport::Endpoint::from_shared(format!("http://{addr}"))?
                    .tcp_nodelay(true)
                    .connect()
                    .await?;
                let (tx, requests) = mpsc::channel(16);
                let mut rx = pb::board_client::BoardClient::new(channel)
                    .session(ReceiverStream::new(requests))
                    .await?
                    .into_inner();
                assert_eq!(
                    rx.message().await?.and_then(|x| x.message),
                    Some(Message::Ready(true))
                );
                Ok(Self::Grpc { tx, rx, id: 0 })
            }
        }
    }

    pub async fn call(&mut self, method: Method) -> Result<Message> {
        match self {
            Self::Prpc {
                client, buffered, ..
            } => {
                let id = match method {
                    Method::Settings(_) => 0,
                    Method::Submit(_) => 1,
                    Method::Recover(_) => 2,
                };
                let len = codec::request_len(&method);
                let response = if *buffered {
                    client
                        .call_buffered(id, |_| {
                            let mut body = PayloadBuffer::with_capacity(len);
                            codec::write_request(body.writer(), &method);
                            Ok(body)
                        })
                        .await?
                } else {
                    client
                        .call(id, |_| {
                            let mut body = Vec::with_capacity(len);
                            codec::write_request(&mut body, &method);
                            Ok(body)
                        })
                        .await?
                };
                assert_eq!(response.version, 1);
                codec::read_message(id, false, &response.payload)
            }
            Self::Grpc { tx, rx, id } => {
                *id += 1;
                tx.send(pb::Request {
                    id: *id,
                    method: Some(method),
                })
                .await?;
                let response = rx.message().await?.ok_or("gRPC stream closed")?;
                assert_eq!(response.id, *id);
                response.message.ok_or_else(|| "missing reply".into())
            }
        }
    }

    pub async fn event(&mut self, start: Instant) -> Result<(Message, Duration)> {
        let value = match self {
            Self::Prpc { updates, .. } => {
                let event = updates.recv().await.ok_or("pRPC event channel closed")?;
                codec::read_message(event.id, true, &event.payload)?
            }
            Self::Grpc { rx, .. } => {
                let event = rx.message().await?.ok_or("gRPC event stream closed")?;
                assert_eq!(event.id, 0);
                event.message.ok_or("missing event")?
            }
        };
        Ok((value, start.elapsed()))
    }
}

struct GrpcBoard {
    board: Arc<Board>,
    next_peer: AtomicU64,
}

#[tonic::async_trait]
impl pb::board_server::Board for GrpcBoard {
    type SessionStream = ReceiverStream<std::result::Result<pb::Response, Status>>;
    async fn session(
        &self,
        input: Request<Streaming<pb::Request>>,
    ) -> std::result::Result<Response<Self::SessionStream>, Status> {
        let mut input = input.into_inner();
        let board = self.board.clone();
        let peer = self.next_peer.fetch_add(1, Ordering::Relaxed);
        let mut events = board.events.subscribe();
        let (tx, rx) = mpsc::channel(16);
        tx.send(Ok(pb::Response {
            id: 0,
            message: Some(Message::Ready(true)),
        }))
        .await
        .map_err(|_| Status::internal("closed response queue"))?;
        let event_tx = tx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = event_tx.closed() => break,
                    event = events.recv() => {
                        let Ok((sender, event)) = event else { break };
                        if sender != peer && event_tx.send(Ok(pb::Response { id: 0, message: Some(event) })).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        tokio::spawn(async move {
            while let Ok(Some(request)) = input.message().await {
                let Some(method) = request.method else { break };
                let reply = board.call(peer, method);
                if tx
                    .send(Ok(pb::Response {
                        id: request.id,
                        message: Some(reply),
                    }))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Response::new(ReceiverStream::new(rx)))
    }
}

async fn start_prpc(listener: TcpListener, board: Arc<Board>, buffered: bool) -> Result<()> {
    let server = Arc::new(Server::new(
        "/board",
        &methods(),
        ServerOptions {
            body_limit: BODY_LIMIT,
            ..Default::default()
        },
    )?);
    for peer in 0.. {
        let (socket, _) = listener.accept().await?;
        socket.set_nodelay(true)?;
        let board = board.clone();
        let server = server.clone();
        tokio::spawn(async move {
            let listening = OnceCell::new();
            let handle = |request: pojoc_prpc::Request| {
                let board = &board;
                let listening = &listening;
                async move {
                    listening.get_or_init(|| async {
                        let socket = request.peer.clone();
                        let mut events = board.events.subscribe();
                        tokio::spawn(async move {
                            loop {
                                tokio::select! {
                                    _ = socket.closed() => break,
                                    event = events.recv() => {
                                        let Ok((sender, event)) = event else { break };
                                        if sender != peer {
                                            let id = if matches!(event, Message::Settings(_)) { 0 } else { 1 };
                                            let len = codec::message_len(&event);
                                            let result = if buffered {
                                                let mut body = PayloadBuffer::with_capacity(len);
                                                codec::write_message(body.writer(), &event);
                                                socket.send_event_buffered(id, body)
                                            } else {
                                                let mut body = Vec::with_capacity(len);
                                                codec::write_message(&mut body, &event);
                                                socket.send_event(id, &body)
                                            };
                                            if result.is_err() { break; }
                                        }
                                    }
                                }
                            }
                        });
                    }).await;
                    let method = codec::read_request(request.method, &request.payload)?;
                    Ok::<_, Error>(board.call(peer, method))
                }
            };
            let result = if buffered {
                server
                    .serve_buffered(socket, |request| {
                        let reply = handle(request);
                        async move {
                            let value = reply.await?;
                            let mut body = PayloadBuffer::with_capacity(codec::message_len(&value));
                            codec::write_message(body.writer(), &value);
                            Ok(body)
                        }
                    })
                    .await
            } else {
                server
                    .serve(socket, |request| {
                        let reply = handle(request);
                        async move {
                            let value = reply.await?;
                            let mut body = Vec::with_capacity(codec::message_len(&value));
                            codec::write_message(&mut body, &value);
                            Ok(body)
                        }
                    })
                    .await
            };
            if let Err(error) = result {
                eprintln!("pRPC server: {error}");
            }
        });
    }
    Ok(())
}

#[derive(Default)]
pub struct Link {
    up: AtomicU64,
    down: AtomicU64,
}

impl Link {
    pub fn bytes(&self) -> (u64, u64) {
        (
            self.up.load(Ordering::Relaxed),
            self.down.load(Ordering::Relaxed),
        )
    }
}

async fn pump(
    mut source: impl AsyncReadExt + Unpin,
    mut target: impl AsyncWriteExt + Unpin,
    count: &AtomicU64,
) -> std::io::Result<()> {
    let mut bytes = [0u8; 16 * 1024];
    loop {
        let n = source.read(&mut bytes).await?;
        if n == 0 {
            return target.shutdown().await;
        }
        count.fetch_add(n as u64, Ordering::Relaxed);
        target.write_all(&bytes[..n]).await?;
    }
}

async fn proxy(listener: TcpListener, backend: SocketAddr, count: Arc<Link>) -> Result<()> {
    loop {
        let (mut peer, _) = listener.accept().await?;
        peer.set_nodelay(true)?;
        let count = count.clone();
        tokio::spawn(async move {
            let mut backend = TcpStream::connect(backend).await?;
            backend.set_nodelay(true)?;
            let (from_peer, to_peer) = peer.split();
            let (from_backend, to_backend) = backend.split();
            tokio::try_join!(
                pump(from_peer, to_backend, &count.up),
                pump(from_backend, to_peer, &count.down)
            )?;
            Ok::<_, std::io::Error>(())
        });
    }
}

pub(super) async fn start(
    kind: Kind,
    buffered: bool,
    count: Option<Arc<Link>>,
) -> Result<Workload> {
    let board = Arc::new(Board::new());
    let server = TcpListener::bind("127.0.0.1:0").await?;
    let backend = server.local_addr()?;
    match kind {
        Kind::Prpc => {
            tokio::spawn(start_prpc(server, board, buffered));
        }
        Kind::Grpc => {
            let incoming = TcpListenerStream::new(server).map(|stream| {
                let socket = stream?;
                socket.set_nodelay(true)?;
                Ok::<_, std::io::Error>(socket)
            });
            tokio::spawn(
                tonic::transport::Server::builder()
                    .add_service(pb::board_server::BoardServer::new(GrpcBoard {
                        board,
                        next_peer: AtomicU64::new(0),
                    }))
                    .serve_with_incoming(incoming),
            );
        }
    }
    let addr = if let Some(count) = count {
        let link = TcpListener::bind("127.0.0.1:0").await?;
        let addr = link.local_addr()?;
        tokio::spawn(proxy(link, backend, count));
        addr
    } else {
        backend
    };
    let mut teacher = Session::connect(&kind, addr, buffered).await?;
    let mut student = Session::connect(&kind, addr, buffered).await?;
    for peer in [&mut teacher, &mut student] {
        assert_eq!(
            peer.call(Method::Recover(pb::Recovery { student_id: 1 }))
                .await?,
            Message::Snapshot(pb::Snapshot {
                student_id: 1,
                ..Default::default()
            })
        );
    }
    Ok(Workload {
        teacher,
        student,
        index: [0; 3],
    })
}
