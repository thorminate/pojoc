# pojoc-prpc

`pojoc-prpc` provides a Tokio client and server for pRPC v1 over WebSockets.
It interoperates with `@pojoc/prpc`, including the browser session client.

Method IDs are stable `u8` values. Each method advertises request and reply
schema versions independently. The handshake selects the highest shared
version in each direction. One connection can carry concurrent calls and
server events.

## Generate a typed service

Install the native `prpc` CLI from `pojoc-cli`. The resulting Rust service
uses `pojoc`, `pojoc-prpc`, and Tokio.

```sh
cargo install pojoc-cli --locked
prpc generate --target rust --out-dir src/generated schemas/directory.prpc
```

For a service named `Directory` with a `lookupUser` method, include
`generated/directory.rs` in a Rust module:

```rust,ignore
mod directory {
    include!("generated/directory.rs");
}

let client = directory::DirectoryClient::connect("ws://localhost:3000/rpc/v1/directory").await?;
let reply = client.lookup_user(&query).await?;
let summary = reply.decode()?;
```

Implement the generated `Directory` trait and pass that implementation to
`DirectoryServer::new`. The server decodes the request and encodes the
typed reply for the negotiated versions. Client and server encode into
reserved frame space. A reply retains its payload so decoded fields can
borrow from it.

Use the reply schema's `pluck!` macro to read its `seekable` fields. In this
example the `Summary` schema marks `label` and `stats.score` seekable.

```rust,ignore
use directory::schemas::user_summary;

let (label, score) = pluck_summary!(user_summary, reply: &reply, label, stats.score)?;
```

The macro uses the negotiated version and borrows directly from the reply.

Generated bindings reject downlevel encodes by default. On the client,
`lookup_user_with_downgrade` takes a predicate over the value and target
version. A server handler can override `can_downgrade_lookup_user_reply`.
Use these hooks to decide which values can be represented safely.

The Rust service generator targets WebSocket sessions. The `http_get`
annotation applies to the TypeScript HTTP adapter.

## Server

Create a `Server` with a service path and its method table. Accept TCP
connections and run `Server::serve` in a task per connection. Set
`TCP_NODELAY` on accepted TCP streams if your service favors latency for small
messages. Set `ServerOptions::origin` when a browser service expects an exact
Origin. For TLS termination in your application, pass an already accepted TLS
stream to `serve`.

Each request carries the negotiated versions, the bounded payload, and a
`Peer` for sending events. Decode with the matching generated Rust
`decode_vN`, confirm the cursor consumed the payload, then encode a reply
with the corresponding `encode_vN`. Those functions work on payloads.
The generated `encode` and `decode` functions include the standalone Pojoc
envelope.

## Client

Connect using a URL or a WebSocket upgrade request with application headers.
Enable the crate feature `tls` for `wss://` connections. Pass the method table
and use `Client::call` to encode for the selected request version.

```rust,ignore
use pojoc_prpc::{Client, ClientOptions, Error, Method};

let method = Method::new(7, &[1, 2], &[2])?;
let client = Client::connect("ws://localhost:3000/rpc/v1/echo", &[method], ClientOptions::default()).await?;
let reply = client.call(7, |version| {
    let mut body = Vec::new();
    match version {
        1 if query.region.is_some() => return Err(Error::rpc("unsupported_feature")),
        1 => user_query::encode_v1(&mut body, &query),
        2 => user_query::encode_v2(&mut body, &query),
        _ => return Err(Error::rpc("unsupported_operation")),
    }.map_err(|_| Error::rpc("invalid_request"))?;
    Ok(body)
}).await?;
```

Use `reply.version` with the generated payload decoder. An error returned by
the encoder stops the call before queueing it. Share the client with
`Arc<Client>` to issue calls from multiple tasks. Call `close` to initiate
shutdown and await `closed` to observe the session ending.

### One call at a time

Use `DirectClient` with `DirectClientOptions` for a connection owned by a
single task. Its `call` and `call_buffered` methods take `&mut self` and drive
the WebSocket in the calling task. Set `events: true` to subscribe and poll
`next_event` while idle. A canceled or timed-out call closes the connection.

### Writing directly into the frame

For larger payloads, use `Client::call_buffered`, `Server::serve_buffered`,
or `Peer::send_event_buffered` with a `PayloadBuffer`. Reserve capacity
using the generated `size_hint_vN` and pass `buffer.writer()` to
`encode_vN`. Append to the writer so it keeps its reserved header space.
pRPC fills that space after encoding and sends the resulting buffer. The
ordinary APIs accept payloads that have already been encoded.

Set `ClientOptions::on_event` to request the `prpc.events` subprotocol.
Peers that send events must agree on their schemas. Event versions are
outside the v1 handshake. An event and a call reply can arrive in either
order.

The default body limit is 4096 bytes and the client limits a connection to 64
in-flight calls. The example in `examples/pojoc-rpc` shows generated Pojoc
payloads and calls between Rust and TypeScript in both directions.
