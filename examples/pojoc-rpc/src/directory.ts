import { readVarint } from "@pojoc/prpc";
import { decodeFrom as decodeCompactBatch, decodePayloadForVersion as decodeCompactBatchPayload, encodePayloadForVersion as encodeCompactBatchPayload, encode as encodeCompactBatch } from "../generated/compact_user_batch.ts";
import { ACCEPT_VERSIONS, BODY_LIMIT, DEADLINE, MEDIA_TYPE, postNodeHttp, postNodeHttp2, RpcError } from "./http.ts";
export { ACCEPT_VERSIONS, DEADLINE, MEDIA_TYPE, RpcError } from "./http.ts";
import { create as createTenantQuery, decodeFrom as decodeTenantQuery, decodePayloadForVersion as decodeTenantQueryPayload, encodePayloadForVersion as encodeTenantQueryPayload, encode as encodeTenantQuery } from "../generated/tenant_user_query.ts";
import type { TenantUserQuery } from "../generated/tenant_user_query.ts";
import { create as createQuery, decodeFrom as decodeQuery, decodePayloadForVersion as decodeQueryPayload, encodePayloadForVersion as encodeQueryPayload, encodeForVersion as encodeQuery } from "../generated/user_query.ts";
import type { UserQuery } from "../generated/user_query.ts";
import { decodeFrom as decodeBatch, decodePayloadForVersion as decodeBatchPayload, encodePayloadForVersion as encodeBatchPayload, encodeForVersion as encodeBatch } from "../generated/user_batch.ts";
import type { UserBatch } from "../generated/user_batch.ts";

export const ROUTE = "/rpc/v1/directory/list-users";
export const TENANT_ROUTE = "/rpc/v1/directory/list-tenant-users";
const REQUEST_VERSIONS = [1, 2];
const RESPONSE_VERSIONS = [1, 2, 3];

type DirectoryReply = {
  status: number;
  headers?: Record<string, string>;
  body: Uint8Array<ArrayBuffer> | string | null;
};

function failure(status: number, code: string): DirectoryReply {
  return { status, headers: { "content-type": "application/json" }, body: JSON.stringify({ code }) };
}

function selectResponseVersion(value: string | null): number | undefined {
  if (value === null || value.length > 256) return;
  let selected = 0;
  for (const part of value.split(",")) {
    const version = part.replace(/^[ \t]+|[ \t]+$/g, "");
    if (!/^[1-9][0-9]*$/.test(version) || Number(version) > 0xffff_ffff) return;
    const candidate = Number(version);
    if (RESPONSE_VERSIONS.includes(candidate)) selected = Math.max(selected, candidate);
  }
  return selected;
}

async function readBody(stream: ReadableStream<Uint8Array> | null, deadline?: AbortSignal) {
  const output = new Uint8Array(BODY_LIMIT);
  if (!stream) return output.subarray(0, 0);
  const reader = stream.getReader();
  let length = 0;
  const cancel = () => { void reader.cancel().catch(() => {}); };
  deadline?.addEventListener("abort", cancel);
  try {
    for (;;) {
      if (deadline?.aborted) throw new RpcError("request_timeout");
      const { done, value } = await reader.read();
      if (deadline?.aborted) throw new RpcError("request_timeout");
      if (done) return output.subarray(0, length);
      if (value.length > output.length - length) {
        cancel();
        throw new RpcError("body_too_large");
      }
      output.set(value, length);
      length += value.length;
    }
  } finally {
    deadline?.removeEventListener("abort", cancel);
    reader.releaseLock();
  }
}

function validRegion(region: string | null): boolean {
  if (region === null) return true;
  const length = new TextEncoder().encode(region).length;
  return length >= 1 && length <= 16;
}

const directoryUsers = [
  { id: 1, name: "Mira", region: "eu", tenant: "north" },
  { id: 2, name: "Kai", region: "us", tenant: "south" },
  { id: 3, name: "Sana", region: "eu", tenant: "north" },
];

function listUsers(query: Pick<UserQuery, "offset" | "limit">, region: string | null, tenantId: string | null): UserBatch {
  return {
    users: directoryUsers.filter(user =>
      (region === null || user.region === region) && (tenantId === null || user.tenant === tenantId))
      .slice(query.offset, query.offset + query.limit)
      .map(({ id, name, region }) => ({ id, name, region })),
    source: "demo",
  };
}

function prepareDirectoryRequest(
  path: string,
  method: string | undefined,
  mediaType: string | null,
  versions: string | null,
): DirectoryReply | { tenantOperation: boolean; responseVersion: number } {
  if (path !== ROUTE && path !== TENANT_ROUTE) return { status: 404, body: null };
  if (method !== "POST") return { status: 405, headers: { allow: "POST" }, body: null };
  if (mediaType?.toLowerCase() !== MEDIA_TYPE) return failure(415, "unsupported_media_type");
  const responseVersion = selectResponseVersion(versions);
  if (responseVersion === undefined) return failure(400, "invalid_response_versions");
  if (responseVersion === 0) return failure(406, "unsupported_response_version");
  return { tenantOperation: path === TENANT_ROUTE, responseVersion };
}

export async function serveDirectory(request: Request): Promise<Response> {
  const reply = await handleDirectoryRequest(
    new URL(request.url).pathname, request.method, request.headers.get("content-type"),
    request.headers.get(ACCEPT_VERSIONS), () => readBody(request.body, AbortSignal.timeout(DEADLINE)),
  );
  return new Response(reply.body, reply);
}

export async function handleDirectoryRequest(
  path: string,
  method: string | undefined,
  mediaType: string | null,
  versions: string | null,
  readRequest: () => Promise<Uint8Array>,
): Promise<DirectoryReply> {
  const prepared = prepareDirectoryRequest(path, method, mediaType, versions);
  if ("status" in prepared) return prepared;
  const { tenantOperation, responseVersion } = prepared;
  let bytes: Uint8Array;
  try {
    bytes = await readRequest();
  } catch (error) {
    if (error instanceof RpcError && error.code === "body_too_large") return failure(413, error.code);
    if (error instanceof RpcError && error.code === "request_timeout") return failure(408, error.code);
    return failure(400, "invalid_request");
  }

  let batch: UserBatch;
  try {
    const { value: version } = readVarint(bytes);
    if (version !== 1n && (tenantOperation || version !== 2n)) {
      return failure(422, "unsupported_request_version");
    }
    batch = tenantOperation
      ? listTenantUsers(decodeTenantRequest(bytes))
      : listDirectoryUsers(decodeListUsersRequest(bytes));
  } catch {
    return failure(400, "invalid_request");
  }

  try {
    // The contract allows the informational source label to be omitted in v1.
    const reply = encodeDirectoryReply(batch, responseVersion);
    if (reply.length > BODY_LIMIT) return failure(500, "invalid_response");
    return { status: 200, headers: { "content-type": MEDIA_TYPE }, body: reply };
  } catch {
    return failure(500, "invalid_response");
  }
}

export function decodeListUsersRequest(bytes: Uint8Array, payloadVersion?: number) {
  if (payloadVersion !== undefined) {
    const value = decodeQueryPayload(bytes, payloadVersion);
    if (!validRegion(value.region)) throw new RpcError("invalid_request");
    return value;
  }
  const frame = decodeQuery(bytes);
  if (frame.offset !== bytes.length || !validRegion(frame.value.region)) {
    throw new RpcError("invalid_request");
  }
  return frame.value;
}

export function decodeTenantRequest(bytes: Uint8Array, payloadVersion?: number) {
  if (payloadVersion !== undefined) return decodeTenantQueryPayload(bytes, payloadVersion);
  const frame = decodeTenantQuery(bytes);
  if (frame.offset !== bytes.length) throw new RpcError("invalid_request");
  return frame.value;
}

export function listDirectoryUsers(query: UserQuery) {
  return listUsers(query, query.region, null);
}

export function listTenantUsers(query: TenantUserQuery) {
  return listUsers(query, null, query.tenant_id);
}

export function encodeDirectoryReply(batch: UserBatch, version: number, payloadOnly = false) {
  if (payloadOnly) return version === 3 ? encodeCompactBatchPayload(batch, version) : encodeBatchPayload(batch, version);
  return version === 3 ? encodeCompactBatch(batch) : encodeBatch(batch, version);
}

export async function callListUsers(
  baseUrl: string,
  input: Partial<UserQuery>,
  requestVersion: number,
  responseVersions: readonly number[],
): Promise<UserBatch> {
  return callDirectory(baseUrl, ROUTE, encodeListUsersRequest(input, requestVersion), responseVersions);
}

export function encodeListUsersRequest(input: Partial<UserQuery>, requestVersion: number, payloadOnly = false) {
  if (!REQUEST_VERSIONS.includes(requestVersion)) throw new RpcError("unsupported_request_version");
  const query = createQuery(input);
  if (requestVersion === 1 && query.region !== null) throw new RpcError("unsupported_feature");
  if (!validRegion(query.region)) throw new RpcError("invalid_request");
  try {
    return payloadOnly ? encodeQueryPayload(query, requestVersion) : encodeQuery(query, requestVersion);
  } catch {
    throw new RpcError("invalid_request");
  }
}

export async function callListTenantUsers(
  baseUrl: string,
  input: Pick<TenantUserQuery, "tenant_id"> & Partial<TenantUserQuery>,
  responseVersions: readonly number[] = RESPONSE_VERSIONS,
): Promise<UserBatch> {
  return callDirectory(baseUrl, TENANT_ROUTE, encodeTenantRequest(input), responseVersions);
}

export function encodeTenantRequest(input: Pick<TenantUserQuery, "tenant_id"> & Partial<TenantUserQuery>, payloadOnly = false) {
  try {
    const value = createTenantQuery(input);
    return payloadOnly ? encodeTenantQueryPayload(value, 1) : encodeTenantQuery(value);
  } catch {
    throw new RpcError("invalid_request");
  }
}

async function callDirectory(
  baseUrl: string,
  route: string,
  bytes: Uint8Array<ArrayBuffer>,
  responseVersions: readonly number[],
): Promise<UserBatch> {
  const versions = responseVersions.join(",");
  if (!responseVersions.length || versions.length > 256 ||
      !responseVersions.every(version => RESPONSE_VERSIONS.includes(version))) {
    throw new RpcError("invalid_response_versions");
  }

  const url = baseUrl.replace(/\/+$/, "") + route;
  const nativeCall = postNodeHttp2(url, bytes, versions) ?? postNodeHttp(url, bytes, versions);
  const { success, body } = await (nativeCall ?? postFetch(url, bytes, versions));
  if (!success) {
    let error: { code?: unknown } | null;
    try {
      error = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(body));
    } catch {
      throw new RpcError("invalid_response");
    }
    throw new RpcError(typeof error?.code === "string" ? error.code : "invalid_response");
  }

  return decodeDirectoryReply(body, responseVersions);
}

export function decodeDirectoryReply(body: Uint8Array, responseVersions: readonly number[], payloadVersion?: number): UserBatch {
  try {
    if (payloadVersion !== undefined) {
      if (!responseVersions.includes(payloadVersion) || readVarint(body).value > 32n) throw new RpcError("invalid_response");
      return payloadVersion === 3 ? decodeCompactBatchPayload(body, payloadVersion) : decodeBatchPayload(body, payloadVersion);
    }
    const { value: version, offset } = readVarint(body);
    // All UserBatch versions have a four-byte payload size and begin with the
    // collection count. Check it before handing the frame to the codec.
    if (!responseVersions.some(accepted => BigInt(accepted) === version) ||
        readVarint(body, offset + 4).value > 32n) {
      throw new RpcError("invalid_response");
    }
    const frame = version === 3n ? decodeCompactBatch(body) : decodeBatch(body);
    if (frame.offset !== body.length) throw new RpcError("invalid_response");
    return frame.value;
  } catch {
    throw new RpcError("invalid_response");
  }
}


async function postFetch(url: string, bytes: Uint8Array<ArrayBuffer>, versions: string) {
  const response = await fetch(url, {
    method: "POST",
    headers: { "content-type": MEDIA_TYPE, [ACCEPT_VERSIONS]: versions },
    body: bytes,
    redirect: "manual",
    signal: AbortSignal.timeout(DEADLINE),
  });
  const success = response.status === 200;
  const expectedType = success ? MEDIA_TYPE : "application/json";
  if (response.headers.get("content-type")?.toLowerCase() !== expectedType) {
    await response.body?.cancel();
    throw new RpcError("invalid_response");
  }
  return { success, body: await readBody(response.body) };
}
