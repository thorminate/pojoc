use pojoc_prpc::{Client, ClientOptions, Error, Method, Peer, Server, ServerOptions};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::net::TcpListener;

mod directory {
    include!("generated/directory.rs");
}
use directory::{
    Directory, DirectoryClient, DirectoryServer, PATH,
    schemas::{
        ping::Ping,
        query::{self, Query},
        user_summary::{self, Stats, Summary},
    },
};

struct Handler;

impl Directory for Handler {
    async fn lookup_user<'a>(&'a self, value: Query<'a>, peer: Peer) -> Result<Summary<'a>, Error> {
        peer.send_event(9, value.label.as_bytes())?;
        Ok(Summary {
            label: value.label,
            region: value.region,
            stats: Stats { score: 9 },
            detail: "complete",
        })
    }

    fn can_downgrade_lookup_user_reply(&self, value: &Summary<'_>, target: u8) -> bool {
        target == 1 && value.region.is_none()
    }

    async fn ping<'a>(&'a self, value: Ping, _: Peer) -> Result<Ping, Error> {
        Ok(value)
    }
}

async fn listener() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}{PATH}", listener.local_addr().unwrap());
    (listener, url)
}

#[tokio::main]
async fn main() {
    let safe = Query {
        label: "São Paulo",
        region: None,
    };
    let unsafe_query = Query {
        region: Some("Brasil"),
        ..safe
    };
    let (tcp, url) = listener().await;
    let task = tokio::spawn(async move {
        let server = Arc::new(DirectoryServer::new(Handler, ServerOptions::default()).unwrap());
        loop {
            let (stream, _) = tcp.accept().await.unwrap();
            let server = server.clone();
            tokio::spawn(async move { server.serve(stream).await.unwrap() });
        }
    });
    if std::env::args().nth(1).as_deref() == Some("serve") {
        println!("{url}");
        task.await.unwrap();
        return;
    }

    let (events, mut updates) = tokio::sync::mpsc::unbounded_channel();
    let client = DirectoryClient::connect_with(
        url.as_str(),
        ClientOptions {
            on_event: Some(Box::new(move |event| events.send(event).unwrap())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let reply = client.lookup_user(&unsafe_query).await.unwrap();
    assert_eq!(reply.version(), 2);
    assert_eq!(
        pluck_summary!(user_summary, reply: &reply, label).unwrap(),
        safe.label
    );
    assert_eq!(
        pluck_summary!(user_summary, reply: &reply, region, label).unwrap(),
        (Some("Brasil"), safe.label)
    );
    assert_eq!(
        pluck_summary!(user_summary, reply: &reply, stats.score).unwrap(),
        9
    );
    assert_eq!(
        pluck_summary!(user_summary, reply: &reply, stats.score, label).unwrap(),
        (9, safe.label)
    );
    let result = reply.decode().unwrap();
    assert_eq!(result.label, safe.label);
    assert_eq!(result.region, Some("Brasil"));
    let event = updates.recv().await.unwrap();
    assert_eq!(event.id, 9);
    assert_eq!(event.payload.as_ref(), safe.label.as_bytes());
    let ping = client.ping(&Ping { value: 53 }).await.unwrap();
    assert_eq!(ping.version(), 1);
    assert_eq!(ping.decode().unwrap().value, 53);

    let old_reply = Client::connect(
        url.as_str(),
        &[Method::new(7, &[2], &[1]).unwrap()],
        ClientOptions::default(),
    )
    .await
    .unwrap();
    let send = |request: &Query<'_>| {
        let mut bytes = Vec::new();
        query::encode_payload_for_version(&mut bytes, request, 2).unwrap();
        Ok(bytes)
    };
    assert!(matches!(old_reply.call(7, |_| send(&unsafe_query)).await,
        Err(Error::Rpc(code)) if code == "unsupported_feature"));
    let reply = old_reply.call(7, |_| send(&safe)).await.unwrap();
    assert_eq!(reply.version, 1);
    let result = user_summary::decode_payload(1, &reply.payload).unwrap();
    assert_eq!(result.label, safe.label);
    assert_eq!(result.region, None);

    let (tcp, url) = listener().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let old_server = tokio::spawn(async move {
        let (socket, _) = tcp.accept().await.unwrap();
        let server = Server::new(
            PATH,
            &[Method::new(7, &[1], &[1]).unwrap()],
            ServerOptions::default(),
        )
        .unwrap();
        server
            .serve(socket, |request| {
                let count = &count;
                async move {
                    count.fetch_add(1, Ordering::Relaxed);
                    let input = query::decode_payload(1, &request.payload).unwrap();
                    let mut bytes = Vec::new();
                    user_summary::encode_payload_for_version(
                        &mut bytes,
                        &Summary {
                            label: input.label,
                            region: None,
                            stats: Stats { score: 9 },
                            detail: "complete",
                        },
                        1,
                    )
                    .unwrap();
                    if input.label == "corrupt" {
                        *bytes.last_mut().unwrap() = 0xff;
                    }
                    Ok(bytes)
                }
            })
            .await
            .unwrap();
    });
    let old_client = DirectoryClient::connect(url.as_str()).await.unwrap();
    assert!(
        matches!(old_client.lookup_user(&safe).await, Err(Error::Rpc(code)) if code == "unsupported_feature")
    );
    let allow = |query: &Query<'_>, version| version == 1 && query.region.is_none();
    assert!(
        matches!(old_client.lookup_user_with_downgrade(&unsafe_query, allow).await,
        Err(Error::Rpc(code)) if code == "unsupported_feature")
    );
    let reply = old_client
        .lookup_user_with_downgrade(&safe, allow)
        .await
        .unwrap();
    assert_eq!(reply.version(), 1);
    assert_eq!(reply.decode().unwrap().label, safe.label);
    assert_eq!(
        pluck_summary!(user_summary, reply: &reply, region, label).unwrap(),
        (None, safe.label)
    );
    assert_eq!(calls.load(Ordering::Relaxed), 1);

    let corrupt = Query {
        label: "corrupt",
        ..safe
    };
    let reply = old_client
        .lookup_user_with_downgrade(&corrupt, allow)
        .await
        .unwrap();
    assert!(reply.decode().is_err());
    assert_eq!(
        pluck_summary!(user_summary, reply: &reply, stats.score, label).unwrap(),
        (9, "corrupt")
    );

    old_client.close();
    old_server.await.unwrap();
    client.close();
    client.closed().await;
    old_reply.close();
    task.abort();
}
