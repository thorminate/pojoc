# pRPC for Node TypeScript

pRPC connects typed service methods to Pojoc codecs over a binary WebSocket.
The client and server share a service definition. Each connection picks the
request and reply schema versions for every method before accepting calls.
The [Rust crate](../../crates/prpc/README.md) speaks the same WebSocket protocol.

## Install

Install pRPC and the Pojoc 0.9 compiler in a Node.js 24+ TypeScript project.
The npm package version and the WebSocket protocol version are independent.

```sh
npm install @pojoc/prpc@0.1.1
npm install -D @pojoc/cli@0.9.0
```

You can also build the pRPC tarball from a checkout.

```sh
npm --prefix packages/prpc ci
npm pack ./packages/prpc
```

## Define a service

Save this as `schemas/greeter.prpc`:

```text
service Greeter {
  unary hello(HelloRequest) -> HelloReply = 1
}

schema HelloRequest {
  version 1 {
    fields { name: string = "" }
  }
}

schema HelloReply {
  version 1 {
    fields { message: string = "" }
  }
}
```

`unary` means one request and one reply per call. The number after `=` is a
stable method ID from 0 through 255. The default service path for `Greeter`
is `/rpc/v1/greeter`. Use `service Greeter "/custom/path" { ... }` to specify
the path explicitly.

Generate the typed service and its standalone codecs:

```sh
npm install --save-dev @pojoc/cli
npm exec -- prpc generate --out-dir generated "schemas/*"
```

Globs pick up regular `.prpc` and `.pojoc` files and skip other entries.
A `.prpc` file can reference an existing schema with a top-level declaration such as
`import "./hello_reply.pojoc" as HelloReply`. Application code imports one
generated module per service. The generated codecs live beside it.

Use `prpc generate --target rust --out-dir src/generated schemas/greeter.prpc`
to generate typed Rust bindings from the same definition. See the
[Rust generator guide](../../crates/prpc/README.md#generate-a-typed-service).

You can also install the native `prpc` command with
`cargo install pojoc-cli --locked` and run it directly.

Start a server from a file that imports the definition:

```ts
import { createServer } from "node:http";
import { Greeter } from "./generated/greeter.ts";

const server = createServer();
Greeter.attach(server, {
  hello: ({ name }) => ({ message: `Hello, ${name}!` }),
});
server.listen(3000, "127.0.0.1");
```

Connect and call it from another Node process:

```ts
import { Greeter } from "./generated/greeter.ts";

const client = await Greeter.connect("ws://127.0.0.1:3000");
try {
  console.log(await client.hello({ name: "Mira" }));
} finally {
  client.connection.close();
}
```

Use `client.connection` for connection lifecycle operations. The method name
`connection` is reserved for that object, and `then` is reserved because JavaScript
would treat the client as a promise. Methods such as `close` are available.

## HTTP for individual calls

The same generated definition can also serve unary HTTP calls. Each request
includes its schema version and the acceptable reply versions, so the first
operation can run without a WebSocket handshake.

```ts
const rpc = Greeter.httpHandler({
  hello: ({ name }) => ({ message: `Hello, ${name}!` }),
});
const server = createServer((req, res) => {
  if (!rpc(req, res)) {
    res.statusCode = 404;
    res.end();
  }
});
server.listen(3000, "127.0.0.1");

const client = Greeter.client("http://127.0.0.1:3000");
console.log(await client.hello({ name: "Mira" }));
```

For method ID `1`, the client posts to `/rpc/v1/greeter/1`. The client uses
its newest allowed request version by default. Pin an older one with
`{ versions: { hello: { request: [1] } } }` when talking to older peers.
`Greeter.client(url)` opens connections on demand and pools them by default.
`Greeter.connect(url)` opens a WebSocket session immediately. Use `{ fresh: true }` to open a
new connection on each call for testing.

For hand-written services, `defineService(path, methods, { httpBodyLimit })`
sets the maximum HTTP request and reply body size in bytes. The default is
4096 bytes.

Append `http_get` to a unary declaration to opt a read-only method into HTTP
GET:

```text
unary hello(HelloRequest) -> HelloReply = 1 http_get
```

For such methods, the HTTP client uses a base64url-encoded request in the URL
for envelopes up to 512 bytes and falls back to POST for larger requests.
Use this only when the method has no side effects and its arguments can be
included in a URL. The server sends `Cache-Control: no-store` for these calls.

## Versioning

`pojocCodec` uses the generated codec's latest schema version by default.
To let it negotiate an older version, supply `versions` and a
`canDowngrade(value, version)` check. The check decides whether a value can
safely be written at that version. You can also supply a custom `Codec` for
a method with its own validation and compatibility rules.

Generated service bindings use the declared method IDs. Keep each ID
assigned to the same method. Reordering declarations or adding a method
with an unused ID keeps existing methods usable. Change the service path
if a method's wire contract breaks.

Hand-written bindings using `defineService` and `unary` remain supported.
If you supply method IDs, give every method a distinct ID. Hand-written
bindings without IDs use declaration order. The Node adapter supports one
pRPC service per HTTP server. Active calls fail if their session closes.

### Payload-only WebSocket calls

pRPC v1 uses the negotiated schema versions and the WebSocket message boundary
for request and reply payloads. Every WebSocket request and reply codec supplies
`encodePayload` and `decodePayload`. The `pojocCodec` adapter provides both
using the generated TypeScript codec. Regenerate codecs before upgrading
both peers from a prototype protocol.

For browser sessions, encode the body with
`encodePayloadForVersion(value, version)` and decode the reply with
`decodePayloadForVersion(bytes, version)` using the returned version.
HTTP uses standalone Pojoc envelopes. Server events carry their service-defined
payload bytes.

### Browser sessions with server events

Import `connectSocket` from `@pojoc/prpc/browser` for a persistent browser
session. Pass the service's request/reply version masks and an `onEvent`
callback. Use `session.call(methodId, encode)` for request/reply calls on the
same socket. The server's `attach` handlers receive a peer with
`sendEvent(eventId, bytes)`. Event IDs and their versioned codecs belong to the
service. Clients opt in with an event callback and the WebSocket subprotocol
`prpc.events`. Keep event IDs stable within a service path. The attach adapter also
accepts `origin`, `bodyLimit` and `onClose` options.

The event subprotocol advertises event support. Peers must deploy compatible
event codecs together because the handshake currently negotiates request and
reply versions only. Before deploying event schemas independently, extend the
handshake to exchange supported versions per stable event ID. Send each push
using the highest common version and suppress pushes for IDs without a common
version.
