import type { ClientHttp2Session } from "node:http2";
import type { Readable } from "node:stream";

export const MEDIA_TYPE = "application/vnd.pojoc";
export const ACCEPT_VERSIONS = "pojoc-accept-versions";
import { BODY_LIMIT, DEADLINE, RpcError } from "@pojoc/prpc";
export { BODY_LIMIT, DEADLINE, RpcError } from "@pojoc/prpc";

export function readIncoming(incoming: Readable, deadline?: number): Promise<Buffer> {
  return new Promise((resolve, reject) => {
    let first: Buffer | undefined;
    let remaining: Buffer[] | undefined;
    let length = 0;
    let failed = false;
    const timer = deadline === undefined ? undefined
      : setTimeout(() => fail(new RpcError("request_timeout")), deadline);
    timer?.unref();

    function cleanup() {
      clearTimeout(timer);
      incoming.off("data", onData);
      incoming.off("end", onEnd);
      if (!failed) incoming.off("error", onError);
      incoming.off("close", onClose);
    }

    function fail(error: Error) {
      if (failed) return;
      failed = true;
      incoming.pause();
      cleanup();
      reject(error);
    }

    function onData(chunk: Buffer) {
      length += chunk.length;
      if (length > BODY_LIMIT) {
        fail(new RpcError("body_too_large"));
      } else if (!first) {
        first = chunk;
      } else {
        (remaining ??= [first]).push(chunk);
      }
    }

    function onEnd() {
      cleanup();
      resolve(remaining ? Buffer.concat(remaining, length) : first ?? Buffer.alloc(0));
    }

    function onError(error: Error) { fail(error); }
    function onClose() { fail(new RpcError("invalid_request")); }

    incoming.on("data", onData);
    incoming.once("end", onEnd);
    incoming.once("error", onError);
    incoming.once("close", onClose);
  });
}

// Keep the Fetch path available outside Node and for HTTPS endpoints.
const nodeHttp = typeof process === "undefined" ? undefined
  : process.getBuiltinModule?.("node:http") as typeof import("node:http") | undefined;

export function postNodeHttp(url: string, body: Uint8Array, versions: string) {
  if (!nodeHttp || !/^http:\/\//i.test(url)) return;
  const http = nodeHttp;
  const endpoint = new URL(url);
  if (endpoint.username || endpoint.password) {
    throw new TypeError("RPC endpoint URLs cannot contain credentials");
  }
  return new Promise<{ success: boolean; body: Uint8Array }>((resolve, reject) => {
    const request = http.request(endpoint, {
      method: "POST",
      headers: {
        "content-type": MEDIA_TYPE,
        "content-length": body.length,
        [ACCEPT_VERSIONS]: versions,
      },
    }, response => {
      const success = response.statusCode === 200;
      const expectedType = success ? MEDIA_TYPE : "application/json";
      const mediaType = response.headersDistinct["content-type"];
      if (mediaType?.length !== 1 || mediaType[0].toLowerCase() !== expectedType) {
        clearTimeout(timer);
        response.destroy();
        reject(new RpcError("invalid_response"));
        return;
      }
      void readIncoming(response).then(
        body => {
          clearTimeout(timer);
          resolve({ success, body });
        },
        error => {
          clearTimeout(timer);
          response.destroy();
          reject(error);
        },
      );
    });
    const timer = setTimeout(() => request.destroy(new RpcError("request_timeout")), DEADLINE);
    timer.unref();
    request.once("error", error => {
      clearTimeout(timer);
      reject(error);
    });
    request.end(body);
  });
}

const nodeHttp2 = typeof process === "undefined" ? undefined
  : process.getBuiltinModule?.("node:http2") as typeof import("node:http2") | undefined;

const sessions = new Map<string, { session: ClientHttp2Session; active: number }>();

export function postNodeHttp2(url: string, body: Uint8Array, versions: string) {
  if (!/^h2c:\/\//i.test(url)) return;
  if (!nodeHttp2) throw new TypeError("h2c requires the Node HTTP/2 transport");
  const endpoint = new URL(url.replace(/^h2c:/i, "http:"));
  if (endpoint.username || endpoint.password) {
    throw new TypeError("RPC endpoint URLs cannot contain credentials");
  }

  const http2 = nodeHttp2;
  let connection = sessions.get(endpoint.origin);
  if (!connection || connection.session.closed || connection.session.destroyed) {
    const session = http2.connect(endpoint.origin);
    connection = { session, active: 0 };
    sessions.set(endpoint.origin, connection);
    const forget = () => {
      if (sessions.get(endpoint.origin)?.session === session) sessions.delete(endpoint.origin);
    };
    session.once("error", forget);
    session.once("close", forget);
    session.once("goaway", () => { forget(); session.close(); });
    session.setTimeout(30_000, () => session.close());
  }

  const { session } = connection;
  const stream = session.request({
    ":method": "POST",
    ":path": endpoint.pathname + endpoint.search,
    "content-type": MEDIA_TYPE,
    [ACCEPT_VERSIONS]: versions,
  });
  const pooled = connection;
  if (pooled.active++ === 0) session.ref();

  return new Promise<{ success: boolean; body: Uint8Array }>((resolve, reject) => {
    const timer = setTimeout(() => {
      reject(new RpcError("request_timeout"));
      stream.close(http2.constants.NGHTTP2_CANCEL);
    }, DEADLINE);
    timer.unref();

    stream.once("response", headers => {
      const success = headers[":status"] === 200;
      const mediaType = headers["content-type"];
      if (typeof mediaType !== "string" ||
          mediaType.toLowerCase() !== (success ? MEDIA_TYPE : "application/json")) {
        reject(new RpcError("invalid_response"));
        stream.close(http2.constants.NGHTTP2_CANCEL);
        return;
      }
      void readIncoming(stream).then(
        body => resolve({ success, body }),
        error => {
          reject(error);
          stream.close(http2.constants.NGHTTP2_CANCEL);
        },
      );
    });
    stream.once("error", reject);
    stream.once("close", () => {
      clearTimeout(timer);
      if (--pooled.active === 0 && !session.destroyed) session.unref();
      reject(new RpcError("invalid_response"));
    });
    stream.end(body);
  });
}
