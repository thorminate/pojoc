import type { Server } from "node:http";
import { defineService, unary } from "@pojoc/prpc";
import {
  decodeDirectoryReply, decodeListUsersRequest, decodeTenantRequest, encodeDirectoryReply,
  encodeListUsersRequest, encodeTenantRequest, listDirectoryUsers, listTenantUsers,
} from "./directory.ts";

export const SESSION_PATH = "/rpc/v1/session";

const response = {
  versions: [1, 2, 3],
  encode: (value: Parameters<typeof encodeDirectoryReply>[0], version: number) => encodeDirectoryReply(value, version),
  encodePayload: (value: Parameters<typeof encodeDirectoryReply>[0], version: number) => encodeDirectoryReply(value, version, true),
  decodePayload: (bytes: Uint8Array, version: number) => decodeDirectoryReply(bytes, [version], version),
  decode: (bytes: Uint8Array, version: number) => decodeDirectoryReply(bytes, [version]),
};

const directory = defineService(SESSION_PATH, {
  listUsers: unary({
    versions: [1, 2],
    encode: (input: Parameters<typeof encodeListUsersRequest>[0], version: number) => encodeListUsersRequest(input, version),
    decode: bytes => decodeListUsersRequest(bytes),
    encodePayload: (input, version) => encodeListUsersRequest(input, version, true),
    decodePayload: decodeListUsersRequest,
  }, response),
  listTenantUsers: unary({
    versions: [1],
    encode: (input: Parameters<typeof encodeTenantRequest>[0]) => encodeTenantRequest(input),
    decode: bytes => decodeTenantRequest(bytes),
    encodePayload: input => encodeTenantRequest(input, true),
    decodePayload: decodeTenantRequest,
  }, response),
});

export function attachDirectorySessions(server: Server) {
  return directory.attach(server, { listUsers: listDirectoryUsers, listTenantUsers });
}

export async function connectDirectorySession(url: string, options: {
  listUsersRequest?: 1 | 2;
  response?: 1 | 2 | 3;
} = {}) {
  const request = options.listUsersRequest === undefined ? undefined : [options.listUsersRequest];
  const response = options.response === undefined ? undefined : [options.response];
  const client = await directory.connect(url, {
    versions: { listUsers: { request, response }, listTenantUsers: { response } },
  });
  return {
    listUsers: (input: Parameters<typeof client.listUsers>[0] = {}) => client.listUsers(input),
    listTenantUsers: client.listTenantUsers,
    connection: client.connection,
  };
}
