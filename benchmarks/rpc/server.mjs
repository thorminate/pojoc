import { transports } from "./transports.mjs";

// Each transport runs these handlers in its own process.
const peers = new Set();
let settings = { showScore: false, showAnswer: false };
let drawing = { dataUrl: "" };

function update(kind, value, sender) {
  peers.add(sender);
  for (const peer of peers) {
    if (peer !== sender) peer.send({ kind, value });
  }
  return { success: true };
}

const handlers = {
  settings(value, peer) {
    settings = value;
    return update("settings", value, peer);
  },
  submit(value, peer) {
    drawing = value;
    return update("submit", value, peer);
  },
  recover({ studentId }, peer) {
    peers.add(peer);
    return { studentId, ...settings, ...drawing };
  },
};

const transport = transports[process.argv[2]];
if (!transport) throw new Error("Expected a benchmark transport");
const port = await transport.serve(handlers, (peer) => peers.delete(peer));
console.log("Ready", port);
