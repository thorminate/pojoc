import { request as httpRequest } from "node:http";
import type { IncomingMessage, RequestOptions, ServerResponse } from "node:http";
import { request as httpsRequest } from "node:https";
import type { Codec } from "./index.ts";
import { BODY_LIMIT, DEADLINE, RpcError, rpcError } from "./wire.ts";

const MIME = "application/vnd.pojoc";
const MAX_GET_PAYLOAD = 512;
const ACCEPT_VERSIONS = "pojoc-accept-versions";
type Invoke = (bytes: Uint8Array, reqVer: number, resVer: number) => Uint8Array | Promise<Uint8Array>;

function hasHeader(msg: IncomingMessage, name: string, expected: string) {
  const value = msg.headersDistinct[name];
  return value?.length === 1 && value[0].toLowerCase() === expected;
}

function readBody(
  incoming: IncomingMessage,
  onBody: (body: Buffer) => void,
  onFailure: (error: RpcError) => void,
  bodyLimit: number,
  deadline = true,
) {
  let first: Buffer | undefined;
  let chunks: Buffer[] | undefined;
  let length = 0;
  let settled = false;
  const timer = deadline ? setTimeout(() => fail("request_timeout"), DEADLINE) : undefined;
  timer?.unref();
  function fail(code: string) {
    if (settled) return;
    settled = true;
    clearTimeout(timer);
    incoming.pause();
    onFailure(new RpcError(code));
  }
  incoming.on("data", (chunk: Buffer) => {
    if (settled) return;
    length += chunk.length;
    if (length > bodyLimit) fail("body_too_large");
    else if (!first) first = chunk;
    else (chunks ??= [first]).push(chunk);
  });
  incoming.once("end", () => {
    if (settled) return;
    settled = true;
    clearTimeout(timer);
    onBody(chunks ? Buffer.concat(chunks, length) : first ?? Buffer.alloc(0));
  });
  incoming.once("error", () => fail("invalid_frame"));
  incoming.once("close", () => fail("invalid_frame"));
}

function replyVersion(header: string[] | undefined, supported: number) {
  const text = header?.length === 1 ? header[0] : header?.join(",");
  if (!text || text.length > 256) return undefined;
  if (text.length === 1) {
    const v = text.charCodeAt(0) - 48;
    return v < 1 || v > 9 ? undefined : supported & (1 << (v - 1)) ? v : 0;
  }
  let selected = 0;
  for (const part of text.split(",")) {
    const val = part.replace(/^[ \t]+|[ \t]+$/g, "");
    const v = Number(val);
    if (!/^[1-9][0-9]*$/.test(val) || v > 0xffff_ffff) return undefined;
    if (v <= 8 && supported & (1 << (v - 1))) selected = Math.max(selected, v);
  }
  return selected;
}

export function httpHandler(
  path: string,
  masks: number[],
  methods: ReadonlyMap<number, Invoke>,
  get: ReadonlySet<number>,
  bodyLimit: number,
) {
  const prefix = path.replace(/\/$/, "") + "/";
  const routes = new Map([...methods].map(([id, handle]) => [prefix + id, { id, handle }] as const));
  return (incoming: IncomingMessage, outgoing: ServerResponse): boolean => {
    const url = incoming.url ?? "";
    const query = url.indexOf("?");
    const route = routes.get(query === -1 ? url : url.slice(0, query));
    if (!route) return false;
    const { id, handle } = route;
    outgoing.sendDate = false;
    const reject = (status: number, code: string) => {
      outgoing.statusCode = status;
      outgoing.setHeader("content-type", "application/json");
      outgoing.end(JSON.stringify({ code }));
    };
    const allowGet = get.has(id);
    const fromUrl = incoming.method === "GET" && allowGet;
    if (fromUrl) outgoing.setHeader("cache-control", "no-store");
    if (incoming.method !== "POST" && !fromUrl) {
      outgoing.setHeader("allow", allowGet ? "GET, POST" : "POST");
      reject(405, "unsupported_method");
      return true;
    }
    if (!fromUrl && !hasHeader(incoming, "content-type", MIME)) {
      reject(415, "unsupported_media_type");
      return true;
    }
    const selected = replyVersion(incoming.headersDistinct[ACCEPT_VERSIONS], masks[id * 2 + 1]);
    if (!selected) {
      reject(selected === 0 ? 406 : 400, selected === 0 ? "unsupported_response_version" : "invalid_response_versions");
      return true;
    }
    const responseVersion: number = selected;
    const send = (body: Uint8Array) => {
      try {
        if (body.length > bodyLimit || body[0] !== responseVersion) throw new RpcError("invalid_response");
        outgoing.setHeader("content-type", MIME);
        outgoing.end(body);
      } catch {
        reject(500, "invalid_response");
      }
    };
    const fail = (error: unknown) => {
      const code = rpcError(error, "internal_error").code;
      reject(code === "invalid_request" ? 400 : 500, code);
    };
    const execute = (bytes: Uint8Array) => {
      const ver = bytes[0];
      if (ver === undefined || ver >= 128) return reject(400, "invalid_request");
      if (ver < 1 || ver > 8 || !(masks[id * 2] & (1 << (ver - 1)))) {
        return reject(422, "unsupported_request_version");
      }
      try {
        const reply = handle(bytes, ver, responseVersion);
        if (reply instanceof Promise) void reply.then(send, fail);
        else send(reply);
      } catch (e) {
        fail(e);
      }
    };
    if (fromUrl) {
      const enc = query !== -1 && url.startsWith("?p=", query) ? url.slice(query + 3) : "";
      if (
        !enc ||
        enc.length > Math.ceil((Math.min(MAX_GET_PAYLOAD, bodyLimit) * 4) / 3) ||
        !/^[A-Za-z0-9_-]+$/.test(enc) ||
        enc.length % 4 === 1 ||
        incoming.headers["transfer-encoding"] ||
        Number(incoming.headers["content-length"] ?? "0") !== 0
      ) {
        reject(400, "invalid_request");
      } else {
        const body = Buffer.from(enc, "base64url");
        if (body.length > bodyLimit) reject(413, "body_too_large");
        else execute(body);
      }
      return true;
    }
    readBody(
      incoming,
      execute,
      (error) => {
        if (error.code === "body_too_large" || error.code === "request_timeout") {
          outgoing.setHeader("connection", "close");
        }
        reject(error.code === "body_too_large" ? 413 : error.code === "request_timeout" ? 408 : 400, error.code);
      },
      bodyLimit,
    );
    return true;
  };
}

export function httpClientMethod<I, R>(
  endpoint: URL,
  requestCodec: Codec<unknown, I>,
  responseCodec: Codec<R>,
  requests: readonly number[],
  responses: readonly number[],
  fresh: boolean | undefined,
  allowGet: boolean | undefined,
  bodyLimit = BODY_LIMIT,
): (input: I) => Promise<R> {
  if ((endpoint.protocol !== "http:" && endpoint.protocol !== "https:") || endpoint.username || endpoint.password) {
    throw new TypeError("Expected an HTTP(S) endpoint without credentials");
  }
  const request = endpoint.protocol === "https:" ? httpsRequest : httpRequest;
  const options: RequestOptions = {
    protocol: endpoint.protocol,
    hostname: endpoint.hostname.replace(/^\[|\]$/g, ""),
    port: endpoint.port || undefined,
    path: endpoint.pathname + endpoint.search,
    method: "POST",
    agent: fresh ? false : undefined,
  };
  const version = requests.at(-1);
  const offer = responses.join(",");
  const accepted = new Set(responses);
  return async (input) => {
    if (version === undefined || !responses.length) throw new RpcError("unsupported_operation");
    let bytes: Uint8Array;
    try {
      bytes = requestCodec.encode(input, version);
      if (bytes[0] !== version) throw new RpcError("invalid_request");
    } catch (e) {
      throw rpcError(e, "invalid_request");
    }
    if (bytes.length > bodyLimit) throw new RpcError("body_too_large");
    const get = allowGet && bytes.length <= MAX_GET_PAYLOAD;
    return new Promise<R>((resolve, reject) => {
      const reqOpts = get
        ? {
            ...options,
            method: "GET",
            path: options.path + "?p=" + Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength).toString("base64url"),
            headers: { [ACCEPT_VERSIONS]: offer },
          }
        : {
            ...options,
            headers: { "content-type": MIME, "content-length": bytes.length, [ACCEPT_VERSIONS]: offer },
          };
      const call = request(reqOpts, (incoming) => {
        const ok = incoming.statusCode === 200;
        if (!hasHeader(incoming, "content-type", ok ? MIME : "application/json")) {
          clearTimeout(timeout);
          incoming.destroy();
          return reject(new RpcError("invalid_response"));
        }
        readBody(
          incoming,
          (body) => {
            clearTimeout(timeout);
            try {
              if (!ok) {
                const code = JSON.parse(body.toString("utf8"))?.code;
                throw new RpcError(typeof code === "string" ? code : "invalid_response");
              }
              const ver = body[0];
              if (!accepted.has(ver)) throw new RpcError("invalid_response");
              resolve(responseCodec.decode(body, ver));
            } catch (e) {
              reject(rpcError(e, "invalid_response"));
            }
          },
          (error) => {
            clearTimeout(timeout);
            incoming.destroy();
            reject(error);
          },
          bodyLimit,
          false,
        );
      });
      const timeout = setTimeout(() => call.destroy(new RpcError("request_timeout")), DEADLINE);
      timeout.unref();
      call.once("error", (e) => {
        clearTimeout(timeout);
        reject(e);
      });
      call.end(get ? undefined : bytes);
    });
  };
}
