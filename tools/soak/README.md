# Production soak harness

`desirable-soak` runs a real TCP server through `TestServer` and drives:

- HTTP/1.1 keep-alive connections and connection churn
- HTTP/2 cleartext multiplexed requests
- JSON request/response handling
- oversized request bodies that must return `413`
- SSE clients that disconnect after the first response bytes
- a saturated streaming scope protected by
  `ConcurrencyLimit::hold_for_streaming_body()`, including recovery after
  client disconnects and during graceful shutdown
- normal WebSocket echo traffic
- slow WebSocket consumers that exercise bounded outbound queues and timeouts

At the end it checks that:

- worker errors are zero and server errors match the deliberate stream-scope
  rejections
- the streaming scope rejects while saturated, recovers after a disconnect and
  recovers while the drain notice is active
- in-flight HTTP requests return to zero
- active WebSocket connections return to zero
- file descriptors settle within a small tolerance of the baseline
- RSS growth stays bounded after warmup
- graceful shutdown completes within five seconds

Run a short check:

```sh
cargo run --release --manifest-path tools/soak/Cargo.toml -- \
  --duration 15 --warmup 2 --connections 8 --websockets 4 \
  --output soak-summary.json
```

Run the full scheduled profile:

```sh
cargo run --release --manifest-path tools/soak/Cargo.toml -- \
  --duration 1200 --warmup 60 --connections 32 --websockets 16 \
  --output soak-summary.json
```

The tool prints a JSON summary, optionally writes it to `--output`, and exits
non-zero when an invariant fails.
