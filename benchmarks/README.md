# Benchmarks

These suites run against the compiler and pRPC package from this checkout.
Both emit JSON. Generated codecs, dependencies, and local results are ignored.

Start from the repository root with Rust and Node.js 24 or newer.

```sh
cargo build --locked -p pojoc-cli
```

Generation uses `target/debug/pojoc` by default. Set `POJOC_BIN` to the
absolute path of an existing compiler if needed.

## TypeScript codecs

Install `flatc` (tested with 25.12.19) and the Cap’n Proto compiler
`capnp` (tested with 0.9.2). Install Bun if you want the Bun comparison.

```sh
cd benchmarks/codecs
npm ci
npm run generate
npm run --silent bench
bun bench.mjs
```

Each codec carries the same `u32` ID and string in a single Player or a
batch of 128 players. The suite compares Pojoc’s engine-specific and portable
output with protobuf.js, FlatBuffers, Cap’n Proto (packed and unpacked),
MessagePack, and UTF-8 JSON. It verifies every input before timing.

- Encode and decode are reported separately in nanoseconds per operation.
  Each encode produces an independent buffer. Full decode materializes both
  fields in every record.
- `readId` starts from encoded bytes and reads one Player ID. Codecs without
  a field accessor in this harness use full decode.
- `meanBytes` counts the bytes each codec returns, including any native
  framing. JSON is measured as UTF-8 bytes.

Timings are medians over 15 rounds with rotated codec order. For repeated
runs, use a fresh process and set `BENCH_RUN` to the run number. The default
corpus spreads IDs across the unsigned 32-bit range. Use small sequential IDs
to see how ID distribution affects sizes.

```sh
BENCH_SMOKE=1 node bench.mjs
BENCH_SMALL_IDS=1 BENCH_SIZE_ONLY=1 BENCH_PROFILE=portable node bench.mjs
```

## RPC transports

From the repository root:

```sh
cargo build --locked -p pojoc-cli
npm --prefix packages/prpc ci
npm --prefix packages/prpc run build
cd benchmarks/rpc
npm ci
npm run generate
npm run --silent bench
npm run --silent bench -- --shaped
```

The suite uses the pRPC v1 browser session client under Node, Socket.IO 4.8.1
over WebSockets, a bidirectional gRPC stream, and Deepkit WebSockets with an
event subscription. Each transport runs the same in-memory handlers in a
separate process. Two connected peers exercise settings updates, 6.4 KB
drawings, and recovery snapshots. Settings and drawing timings include
delivery of the update to the other peer as well as the caller’s reply.

The JSON includes p50 and p95 latency in milliseconds and median traffic
in bytes, split by direction. A loopback TCP proxy counts transport data from
both peers. The counts include protocol framing and exclude TCP/IP headers
and connection setup. The shaped mode limits each connection to approximately
4 KiB/s per direction.

This workload is modeled on Classroom Q&A. It sends the same logical update
through each transport. The app-specific benchmark uses Classroom’s
historical Socket.IO server and its full snapshots, so its results describe
a different workload.

Use `--smoke` for one checked sample per workload and transport. Set
`BENCH_WARMUP`, `BENCH_REPEATS`, and `BENCH_BATCH` to change sampling.

## Rust RPC transports

With `protoc` installed, run from the repository root:

```sh
cargo run --locked --release --manifest-path benchmarks/rust-rpc/Cargo.toml
```

This runner uses `pojoc-prpc` and Tonic with the same schemas and in-memory
workloads as the RPC suite above. Both clients and servers use Rust, with
two persistent connections per transport on loopback. The pRPC client uses
`DirectClient` and the Tonic client uses a bidirectional stream. Each
settings or drawing sample waits for the caller's reply and the other
peer's update.
The JSON reports median and p95 completion latency in nanoseconds and median
peer delivery latency on direct loopback connections. A separate pass replays
the same workload through a TCP proxy to count median payload bytes. TCP/IP
headers and session setup are outside the measured bytes.

Run in fresh processes and alternate `BENCH_START=0` and `BENCH_START=1`
to swap the initial transport order. Set `BENCH_DRAWING_REPEATS=24000`
for a 96 KB drawing. `BENCH_ROUNDS`, `BENCH_BATCH`, and `BENCH_WARMUP`
control the number of samples.
Set `BENCH_BUFFERED=1` to use the Rust pRPC APIs that write directly into
the transport frame.
