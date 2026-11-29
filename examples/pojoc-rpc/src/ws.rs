use pojoc_prpc::{
    Client, ClientOptions, Error, Method, PayloadBuffer, Request, Server, ServerOptions,
};
use tokio::sync::oneshot;

use pojoc_rpc_example::user_query::{self, UserQuery};

const PATH: &str = "/rpc/v1/echo";
const METHOD: u8 = 7;
const EVENT: u8 = 9;

pub fn server() -> Result<Server, Error> {
    Server::new(
        PATH,
        &[Method::new(METHOD, &[1], &[2])?],
        ServerOptions::default(),
    )
}

pub async fn echo(request: Request) -> Result<PayloadBuffer, Error> {
    let mut position = 0;
    let input = user_query::decode_v1(&request.payload, &mut position)
        .map_err(|_| Error::rpc("invalid_request"))?;
    if position != request.payload.len() {
        return Err(Error::rpc("invalid_request"));
    }
    let reply = UserQuery {
        region: Some("São Paulo"),
        ..input
    };
    let mut body = PayloadBuffer::with_capacity(user_query::size_hint_v2(&reply));
    user_query::encode_v2(body.writer(), &reply).map_err(|_| Error::rpc("invalid_response"))?;
    if request.peer.events_enabled() {
        let mut event = PayloadBuffer::with_capacity(user_query::size_hint_v2(&reply));
        user_query::encode_v2(event.writer(), &reply)
            .map_err(|_| Error::rpc("invalid_response"))?;
        request.peer.send_event_buffered(EVENT, event)?;
    }
    Ok(body)
}

pub async fn call(url: &str) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let (send, receive) = oneshot::channel();
    let mut send = Some(send);
    let client = Client::connect(
        url,
        &[Method::new(METHOD, &[1, 2], &[2])?],
        ClientOptions {
            on_event: Some(Box::new(move |event| {
                if event.id == EVENT
                    && let Some(send) = send.take()
                {
                    let _ = send.send(event.payload);
                }
            })),
            ..Default::default()
        },
    )
    .await?;
    let response = client
        .call_buffered(METHOD, |version| {
            let value = UserQuery {
                offset: 42,
                limit: 4,
                ..UserQuery::default()
            };
            let mut bytes = PayloadBuffer::with_capacity(8);
            match version {
                1 => user_query::encode_v1(bytes.writer(), &value),
                2 => user_query::encode_v2(bytes.writer(), &value),
                _ => return Err(Error::rpc("unsupported_operation")),
            }
            .map_err(|_| Error::rpc("invalid_request"))?;
            Ok(bytes)
        })
        .await?;
    let payload = tokio::time::timeout(pojoc_prpc::DEFAULT_TIMEOUT, receive).await??;
    if response.version != 2 || response.payload != payload {
        return Err(Error::rpc("invalid_response").into());
    }
    let value = user_query::decode_v2(&response.payload, &mut 0)?;
    client.close();
    Ok(serde_json::to_value(value)?)
}
