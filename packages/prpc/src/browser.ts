import { runClientSession, type ClientSession } from "./session.ts";
import { BODY_LIMIT, EVENT_PROTOCOL } from "./wire.ts";

export type BrowserSession = ClientSession;

export function connectSocket(url: URL, offered: readonly number[], options: {
  bodyLimit?: number;
  onEvent?: (event: number, bytes: Uint8Array) => void;
  onClose?: () => void;
  open?: (url: URL, protocol?: string) => WebSocket;
} = {}): Promise<BrowserSession> {
  const {
    bodyLimit = BODY_LIMIT,
    onEvent,
    onClose,
    open = (url, protocol) => new WebSocket(url, protocol),
  } = options;
  if (!Number.isSafeInteger(bodyLimit) || bodyLimit < 1) {
    throw new RangeError("Invalid pRPC body limit");
  }
  if (
    offered.length < 2 ||
    offered.length > 512 ||
    offered.length % 2 ||
    offered.some((mask) => !Number.isInteger(mask) || mask < 0 || mask > 255)
  ) {
    throw new RangeError("Invalid pRPC version masks");
  }
  const socket = open(url, onEvent ? EVENT_PROTOCOL : undefined);
  socket.binaryType = "arraybuffer";
  return runClientSession(
    {
      isOpen: () => socket.readyState === 1,
      protocol: () => socket.protocol,
      send(bytes, onError) {
        try {
          socket.send(bytes);
        } catch (error) {
          onError(error);
        }
      },
      close: () => socket.close(),
      // Browsers only allow 1000 and user-defined close codes from JavaScript.
      closeProtocolError: () => socket.close(4002, "Invalid pRPC frame"),
      abortHandshake: () => socket.close(),
      listen({ onOpen, onMessage, onClose: handleClose }) {
        socket.addEventListener("open", onOpen, { once: true });
        socket.addEventListener("close", handleClose, { once: true });
        socket.addEventListener("message", (event) => {
          onMessage(event.data instanceof ArrayBuffer ? new Uint8Array(event.data) : null);
        });
      },
    },
    offered,
    { bodyLimit, onEvent, onClose },
  );
}
