import { once } from "node:events";
import { createServer } from "node:http";
import type { IncomingMessage, ServerResponse } from "node:http";
import { constants, createServer as createHttp2Server } from "node:http2";
import type { Http2ServerRequest, Http2ServerResponse, ServerHttp2Session } from "node:http2";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { handleDirectoryRequest } from "./directory.ts";
import { attachDirectorySessions, SESSION_PATH } from "./session.ts";
import { ACCEPT_VERSIONS, DEADLINE, readIncoming } from "./http.ts";

async function handleRequest(
  incoming: IncomingMessage | Http2ServerRequest,
  outgoing: ServerResponse | Http2ServerResponse,
) {
  const h2 = "stream" in incoming;
  try {
    const path = incoming.url?.split("?", 1)[0] ?? "";
    const type = h2 ? incoming.headers["content-type"] : incoming.headersDistinct["content-type"];
    const mediaType = typeof type === "string" ? type : type?.length === 1 ? type[0] : null;
    const versions = h2 ? incoming.headers[ACCEPT_VERSIONS] : incoming.headersDistinct[ACCEPT_VERSIONS];
    const reply = await handleDirectoryRequest(
      path, incoming.method, mediaType,
      Array.isArray(versions) ? versions.join(", ") : versions ?? null,
      () => readIncoming(incoming, DEADLINE),
    );
    if (h2) {
      outgoing.sendDate = false;
    } else if (reply.status === 408 || reply.status === 413) {
      outgoing.setHeader("connection", "close");
    }
    outgoing.statusCode = reply.status;
    if (reply.headers) {
      for (const name in reply.headers) outgoing.setHeader(name, reply.headers[name]);
    }
    // A rejected upload can still be in flight. Stop only that stream after
    // sending the HTTP response.
    const stopUpload = h2 && !incoming.complete
      ? () => incoming.stream.close(constants.NGHTTP2_NO_ERROR)
      : undefined;
    if (reply.body === null) outgoing.end(stopUpload);
    else outgoing.end(reply.body, stopUpload);
  } catch {
    if (!outgoing.headersSent) outgoing.statusCode = 500;
    outgoing.end();
  }
}

export async function startServer(port: number, protocol: "http1" | "http2" | "ws" = "http1") {
  const sessions = new Set<ServerHttp2Session>();
  const server = protocol === "http2" ? createHttp2Server(handleRequest) : createServer(handleRequest);
  const webSockets = protocol === "ws" ? attachDirectorySessions(server as ReturnType<typeof createServer>) : undefined;
  if (protocol === "http2") {
    server.on("session", (session: ServerHttp2Session) => {
      sessions.add(session);
      session.once("close", () => sessions.delete(session));
    });
  }
  server.listen(port, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (address === null || typeof address === "string") throw new Error("Expected a TCP address");
  const scheme = protocol === "http2" ? "h2c" : protocol === "ws" ? "ws" : "http";
  return {
    server,
    url: `${scheme}://127.0.0.1:${address.port}${protocol === "ws" ? SESSION_PATH : ""}`,
    async close() {
      const closed = once(server, "close");
      for (const socket of webSockets?.clients ?? []) socket.terminate();
      webSockets?.close();
      server.close();
      for (const session of sessions) session.close();
      await closed;
    },
  };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { url } = await startServer(Number(process.argv[2] ?? "3000"),
    process.argv[3] === "--http2" ? "http2" : process.argv[3] === "--ws" ? "ws" : "http1");
  console.log(url);
}
