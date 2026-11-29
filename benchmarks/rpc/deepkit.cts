import { createServer } from "node:http";
import { once } from "node:events";
import {
  rpc,
  RpcKernel,
  RpcKernelConnection,
  RpcWebSocketClient,
} from "@deepkit/rpc";
import { RpcWebSocketServer } from "@deepkit/rpc-tcp";
import { Observable, Subject } from "rxjs";

interface Settings {
  showScore: boolean;
  showAnswer: boolean;
}
interface Drawing {
  dataUrl: string;
}
interface Recovery {
  studentId: number;
}
interface Snapshot extends Settings, Drawing, Recovery {}
interface Ack {
  success: boolean;
}

type Update =
  | { kind: "ready" }
  | { kind: "settings"; value: Settings }
  | { kind: "submit"; value: Drawing };

interface Peer {
  send(update: Exclude<Update, { kind: "ready" }>): void;
}
interface Handlers {
  settings(input: Settings, peer: Peer): Ack;
  submit(input: Drawing, peer: Peer): Ack;
  recover(input: Recovery, peer: Peer): Snapshot;
}
let handlers: Handlers;
let disconnect: (peer: Peer) => void;

@rpc.controller("board")
class BoardController {
  private updates = new Subject<Update>();
  private peer: Peer = { send: (update) => this.updates.next(update) };

  constructor(connection: RpcKernelConnection) {
    void connection.onClose.then(() => {
      disconnect(this.peer);
      this.updates.complete();
    });
  }

  @rpc.action()
  events(): Observable<Update> {
    return new Observable((subscriber) => {
      subscriber.next({ kind: "ready" });
      return this.updates.subscribe(subscriber);
    });
  }

  @rpc.action() settings(input: Settings): Ack {
    return handlers.settings(input, this.peer);
  }
  @rpc.action() submit(input: Drawing): Ack {
    return handlers.submit(input, this.peer);
  }
  @rpc.action() recover(input: Recovery): Snapshot {
    return handlers.recover(input, this.peer);
  }
}

export async function serveDeepkit(
  methods: Handlers,
  onClose: (peer: Peer) => void,
) {
  handlers = methods;
  disconnect = onClose;
  const kernel = new RpcKernel();
  kernel.registerController(BoardController);
  const server = createServer();
  new RpcWebSocketServer(kernel, "127.0.0.1:0").start({
    server,
    port: undefined,
    perMessageDeflate: false,
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (typeof address !== "object" || address === null)
    throw new Error("Missing Deepkit address");
  return address.port;
}

export async function openDeepkit(
  base: string,
  onEvent: (event: Update) => void,
) {
  const url = new URL(base);
  url.protocol = "ws:";
  const client = new RpcWebSocketClient(url.href);
  const controller = client.controller<BoardController>("board");
  try {
    const events = await controller.events();
    const { promise, resolve, reject } = Promise.withResolvers<void>();
    const subscription = events.subscribe({
      next: (event) => (event.kind === "ready" ? resolve() : onEvent(event)),
      error: reject,
      complete: () => reject(new Error("Deepkit event subscription ended")),
    });
    const timer = setTimeout(
      () => reject(new Error("Deepkit event subscription timed out")),
      5000,
    );
    try {
      await promise;
    } finally {
      clearTimeout(timer);
    }
    return {
      call(method: keyof Handlers, input: never) {
        return controller[method](input);
      },
      close() {
        subscription.unsubscribe();
        client.disconnect();
      },
    };
  } catch (error) {
    client.disconnect();
    throw error;
  }
}
