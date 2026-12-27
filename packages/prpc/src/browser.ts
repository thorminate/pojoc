import { runClientSession, type ClientSession } from "./session.ts";
import { assertBodyLimit, assertMasks, BODY_LIMIT, EVENT_PROTOCOL } from "./wire.ts";

export type BrowserSession = ClientSession;

export function connectSocket(
  url: URL,
  offered: readonly number[],
  options: {
    bodyLimit?: number;
    onEvent?: (event: number, bytes: Uint8Array) => void;
    onClose?: () => void;
    open?: (url: URL, protocol?: string) => WebSocket;
  } = {},
): Promise<BrowserSession> {
  const {
    bodyLimit = BODY_LIMIT,
    onEvent,
    onClose,
    open = (u, p) => new WebSocket(u, p),
  } = options;
  assertBodyLimit(bodyLimit);
  assertMasks(offered);
  const socket = open(url, onEvent ? EVENT_PROTOCOL : undefined);
  socket.binaryType = "arraybuffer";
  return runClientSession(
    {
      isOpen: () => socket.readyState === 1,
      protocol: () => socket.protocol,
      send(bytes, onError) {
        try {
          socket.send(bytes);
        } catch (e) {
          onError(e);
        }
      },
      close: () => socket.close(),
      closeProtocolError: () => socket.close(4002, "Invalid pRPC frame"),
      abortHandshake: () => socket.close(),
      listen({ onOpen, onMessage, onClose: handleClose }) {
        socket.addEventListener("open", onOpen, { once: true });
        socket.addEventListener("close", handleClose, { once: true });
        socket.addEventListener("message", (e) => {
          onMessage(e.data instanceof ArrayBuffer ? new Uint8Array(e.data) : null);
        });
      },
    },
    offered,
    { bodyLimit, onEvent, onClose },
  );
}
