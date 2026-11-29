import { once } from "node:events";
import net from "node:net";
import { setTimeout as delay } from "node:timers/promises";

export async function benchmarkLink(base, rate) {
  const bytes = { up: 0, down: 0 };
  const sockets = new Set();
  let pending = 0;
  const server = net.createServer((client) => {
    const upstream = net.connect(Number(new URL(base).port), "127.0.0.1");
    for (const socket of [upstream, client]) {
      sockets.add(socket);
      socket.setNoDelay(true);
      socket.on("error", () => {});
      socket.on("close", () => sockets.delete(socket));
    }
    async function forward(source, target, direction) {
      let due = performance.now();
      try {
        for await (const data of source) {
          pending++;
          try {
            if (!rate) {
              bytes[direction] += data.length;
              target.write(data);
              continue;
            }
            due = Math.max(due, performance.now());
            for (let offset = 0; offset < data.length; offset += 32) {
              const chunk = data.subarray(offset, offset + 32);
              due += (chunk.length * 1000) / rate;
              const wait = due - performance.now();
              if (wait > 0) await delay(wait);
              if (target.destroyed) return;
              bytes[direction] += chunk.length;
              target.write(chunk);
            }
          } finally {
            pending--;
          }
        }
      } catch {
        // Closing either side ends the benchmark connection.
      } finally {
        target.destroy();
      }
    }
    void forward(client, upstream, "up");
    void forward(upstream, client, "down");
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return {
    base: `http://127.0.0.1:${server.address().port}`,
    bytes,
    async drain() {
      if (!rate) return;
      do {
        await delay(10);
      } while (pending);
    },
    close() {
      for (const socket of sockets) socket.destroy();
      server.close();
    },
  };
}
