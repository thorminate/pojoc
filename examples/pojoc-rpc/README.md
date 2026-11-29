# pRPC

pRPC is a prototype RPC framework using Pojoc. This example implements
`directory.listUsers` and `directory.listTenantUsers` in Rust (Axum) and
TypeScript (Node.js). Each can run as the client or the server. Cargo
generates the codecs from the shared schemas.

## Run it

From this directory, with Cargo and Node.js 24 or newer, build the
[local pRPC package](../../packages/prpc/README.md) before running the example:

```sh
npm ci --prefix ../../packages/prpc
npm run build --prefix ../../packages/prpc
npm ci
npm test
```

The test starts both servers on loopback, calls each from the other language,
and checks mixed schema versions, accepted and rejected downgrades, and HTTP
error responses. The example is a standalone Cargo workspace.

To try a call from a Rust client to a TypeScript server:

```sh
npm run build
node src/server.ts 3000
```

In a second terminal in this directory:

```sh
cargo run --locked -- call http://127.0.0.1:3000 2 1 eu
```

The two numbers select request version 2 and advertise response version 1.
You should get Mira and Sana with an empty `source`. Try `1 1` without a region
for an unfiltered v1 call, or `1 1 eu` to see `unsupported_feature`.

To go in the other direction, start the Rust server with
`cargo run --locked -- serve 3000`, then run:

```sh
node --input-type=module -e 'import {callListUsers} from "./src/directory.ts"; console.log(await callListUsers("http://127.0.0.1:3000", {region: "eu"}, 2, [1]));'
```

## Wire protocol

### Node HTTP/2

Start the Node adapter in cleartext HTTP/2 mode for local or internal use:

```sh
npm run build
node src/server.ts 3000 --http2
```

Then call the TypeScript binding with an `h2c://` URL. Calls to the same
origin reuse one HTTP/2 session.

```ts
const page = await callListUsers("h2c://127.0.0.1:3000", { region: "eu" }, 2, [1, 2]);
```

The default server mode and the Rust example use HTTP/1.1. For HTTPS at the
edge, a reverse proxy can terminate TLS and forward requests to pRPC.

### Binary WebSocket sessions

```sh
npm ci
npm run build
node src/server.ts 3000 --ws
```

```ts
import { connectDirectorySession } from "./src/session.ts";

const session = await connectDirectorySession("ws://127.0.0.1:3000/rpc/v1/session");
try {
  const page = await session.listUsers({ region: "eu" });
  console.log(page.users);
} finally {
  session.connection.close();
}
```

The Node client and server exchange binary HELLO and READY messages once per
connection and select request and reply versions independently for each
operation. An operation with no shared version in either direction is
unavailable on that session. A session using request schema v1 still rejects calls that need the
v2 region filter before sending them.

A pRPC v1 call carries a one-byte message kind, a one-byte operation ID,
an unsigned varint call ID, and the Pojoc payload. A successful reply
carries the message kind, call ID, and payload. A failure carries the
message kind, call ID, and UTF-8 error code. Call IDs let one connection
carry concurrent requests. A dropped connection fails pending calls.

### HTTP request and response

- Clients send a `POST` with `Content-Type: application/vnd.pojoc` and exactly
  one complete request envelope. The route selects the request schema.

  | Route | Request schema and versions |
  | --- | --- |
  | `/rpc/v1/directory/list-users` | `UserQuery` v1 or v2 |
  | `/rpc/v1/directory/list-tenant-users` | `TenantUserQuery` v1 |

  The `v1` in the path is the protocol version. The envelope version is
  local to the selected schema, so both request schemas can have a v1.
- The required `Pojoc-Accept-Versions` header lists the response schema versions
  the caller accepts. It is a comma-separated list of positive decimal
  32-bit unsigned integers, with optional spaces or tabs around each value.
  Leading zeroes and empty values are invalid. The joined header value may
  be at most 256 bytes. A server selects the highest version it can write
  from the list before invoking the operation.
- Success is `200 OK` with `Content-Type: application/vnd.pojoc` and exactly
  one complete `UserBatch` envelope. The envelope carries the selected
  response version. Clients check it against their offer.
- Protocol failures on the operation return `application/json` with a
  `{"code":"…"}` body. Each side limits body reads to 4 KiB. The current
  operations can send response versions 1, 2, and 3.

| Status | Code |
| --- | --- |
| 400 | `invalid_response_versions`, `invalid_request` |
| 406 | `unsupported_response_version` |
| 408 | `request_timeout` |
| 413 | `body_too_large` |
| 415 | `unsupported_media_type` |
| 422 | `unsupported_request_version` |
| 500 | `invalid_response` |

### Compatibility rules for `listUsers`

`UserQuery` v2 adds an optional `region` filter. An omitted region means an
unfiltered query in both versions. The client rejects a v1 call with a region
locally as `unsupported_feature`. The bindings validate a present region as
1 to 16 UTF-8 bytes. The handler filters before applying offset and limit.

`UserBatch` v2 adds an informational `source` label. The operation allows
v1 responses to omit it. The v2 decoder fills it in as an empty string when
reading v1. Version 3 keeps the same values and encodes user IDs as
`varint32`. The bindings use the separate `CompactUserBatch` codec for version
3 and preserve the original fixed-width IDs in versions 1 and 2.

### Tenant-scoped requests

`TenantUserQuery` requires a nonempty `tenant_id`. This changes the meaning of
the call, so it has its own route and request schema. Both operations use
`UserBatch` for replies. Try the tenant operation with either server running:

```sh
cargo run --locked -- call-tenant http://127.0.0.1:3000 north
```

From TypeScript, call `callListTenantUsers(url, { tenant_id: "north" })`.
The request schema has one version, and the client accepts all three response
versions by default.

## Rust pRPC v1 over WebSockets

The Rust binary also serves a pRPC v1 endpoint backed by the generated
`UserQuery` codecs. Method 7 accepts request schema v1, responds in v2, and
sends an event to peers that subscribe.

```sh
cargo run --locked -- serve-ws 3000
cargo run --locked -- call-ws ws://127.0.0.1:3000/rpc/v1/echo
```

`npm test` verifies a TypeScript browser-session client against the Rust
server and the Rust client against the TypeScript server.
