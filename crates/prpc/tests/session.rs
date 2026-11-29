use futures_util::{SinkExt, StreamExt};
use pojoc_prpc::{
    Client, ClientOptions, Error, Method, PayloadBuffer, Server, ServerOptions, Versions,
};
use tokio::{
    net::TcpListener,
    sync::{Notify, mpsc},
};
use tokio_tungstenite::{connect_async, tungstenite::Message};

#[tokio::test]
async fn multiplexes_calls_and_delivers_events() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/echo", listener.local_addr().unwrap());
    let release = Arc::new(Notify::new());
    let server_release = release.clone();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        stream.set_nodelay(true).unwrap();
        let server = Server::new(
            "/echo",
            &[Method::new(7, &[1], &[2]).unwrap()],
            ServerOptions::default(),
        )
        .unwrap();
        server
            .serve_buffered(stream, |request| {
                let release = server_release.clone();
                async move {
                    assert_eq!(request.method, 7);
                    assert_eq!(
                        request.versions,
                        Versions {
                            request: 1,
                            reply: 2
                        }
                    );
                    if request.payload.as_ref() == b"hold" {
                        release.notified().await;
                    } else {
                        let mut event = PayloadBuffer::with_capacity(request.payload.len());
                        event.writer().extend_from_slice(&request.payload);
                        request.peer.send_event_buffered(9, event)?;
                    }
                    let mut reply = PayloadBuffer::with_capacity(request.payload.len());
                    reply.writer().extend_from_slice(&request.payload);
                    Ok(reply)
                }
            })
            .await
            .unwrap();
    });
    let (events, mut updates) = mpsc::unbounded_channel();
    let client = Client::connect(
        url,
        &[Method::new(7, &[1, 2], &[1, 2]).unwrap()],
        ClientOptions {
            on_event: Some(Box::new(move |event| events.send(event).unwrap())),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    assert!(matches!(
        client.call(7, |_| Err(Error::rpc("unsupported_feature"))).await,
        Err(Error::Rpc(code)) if code == "unsupported_feature"
    ));
    let hold = client.call(7, |_| Ok(b"hold".to_vec()));
    let fast = async {
        let reply = client
            .call(7, |version| {
                assert_eq!(version, 1);
                Ok(b"fast".to_vec())
            })
            .await
            .unwrap();
        assert_eq!(reply.version, 2);
        assert_eq!(reply.payload.as_ref(), b"fast");
        release.notify_one();
    };
    tokio::pin!(hold);
    tokio::select! {
        _ = &mut hold => panic!("the slow call completed first"),
        _ = fast => {}
    }
    assert_eq!(hold.await.unwrap().payload.as_ref(), b"hold");
    let event = updates.recv().await.unwrap();
    assert_eq!(event.id, 9);
    assert_eq!(event.payload.as_ref(), b"fast");

    assert!(matches!(
        client.call_buffered(7, |_| {
            let mut body = PayloadBuffer::with_capacity(0);
            body.writer().clear();
            Ok(body)
        }).await,
        Err(Error::Rpc(code)) if code == "invalid_request"
    ));

    // IDs beyond 127 require multiple bytes.
    for value in 0..=128 {
        assert_eq!(
            client
                .call_buffered(7, |_| {
                    let mut body = PayloadBuffer::with_capacity(1);
                    body.writer().push(value);
                    Ok(body)
                })
                .await
                .unwrap()
                .payload
                .as_ref(),
            &[value]
        );
    }
    client.close();
    task.await.unwrap();
}

#[tokio::test]
async fn rejects_noncanonical_ids_and_prototype_handshakes() {
    for invalid in [vec![0, 3, 1, 1], vec![2, 0, 0x81, 0]] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let server = Server::new(
                "/",
                &[Method::new(0, &[1], &[1]).unwrap()],
                ServerOptions::default(),
            )
            .unwrap();
            assert!(matches!(
                server
                    .serve(stream, |_| async {
                        panic!("invalid frame reached handler")
                    })
                    .await,
                Err(Error::Protocol(_))
            ));
        });
        let (mut ws, _) = connect_async(format!("ws://{addr}/")).await.unwrap();
        if invalid[0] == 2 {
            ws.send(Message::Binary(vec![0, 1, 1, 1].into()))
                .await
                .unwrap();
            assert_eq!(
                ws.next().await.unwrap().unwrap().into_data().as_ref(),
                &[1, 1, 1, 1]
            );
        }
        ws.send(Message::Binary(invalid.into())).await.unwrap();
        let message = ws.next().await.unwrap().unwrap();
        assert!(matches!(message, Message::Close(Some(frame)) if u16::from(frame.code) == 1002));
        task.await.unwrap();
    }
}
use std::sync::Arc;

#[tokio::test]
async fn timed_out_calls_do_not_consume_later_replies() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let method = Method::new(0, &[1], &[1]).unwrap();
    let server = Server::new("/", &[method], ServerOptions::default()).unwrap();
    let release = Arc::new(Notify::new());
    let server_release = release.clone();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        stream.set_nodelay(true).unwrap();
        server
            .serve(stream, |request| {
                let release = server_release.clone();
                async move {
                    if request.payload.as_ref() == b"late" {
                        release.notified().await;
                    }
                    Ok(request.payload.to_vec())
                }
            })
            .await
            .unwrap();
    });
    let client = Client::connect(
        format!("ws://{addr}/"),
        &[method],
        ClientOptions {
            timeout: std::time::Duration::from_millis(250),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        client.call(0, |_| Ok(b"late".to_vec())).await,
        Err(Error::Timeout)
    ));
    release.notify_one();
    let response = client.call(0, |_| Ok(b"next".to_vec())).await.unwrap();
    assert_eq!(response.payload.as_ref(), b"next");
    client.close();
    client.closed().await;
    task.await.unwrap();
}
