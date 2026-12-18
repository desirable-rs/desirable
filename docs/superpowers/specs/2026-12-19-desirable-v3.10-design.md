# Design: desirable v3.10.0 — Failure Containment & Protocol Hardening

**Date**: 2026-12-19
**Baseline**: 3.9.0 (`0d4bce8`). Implements the "v3.10" milestone in `ROADMAP.md`.
**Scope**: Non-breaking minor release. Every request failure becomes a
response, nothing leaks on the error path, the protocol layer gains the knobs
production deployments need, and CI starts guarding the quality gates the
roadmap promised. No new default dependencies.

---

## Goals

1. **Panic containment** — a panicking handler or middleware produces a `500`
   through the normal error pipeline and leaves the connection usable.
2. **Streaming compression** — `Compression` (feature `compression`) encodes
   `Body::Streaming` responses, with the HTTP caching semantics that implies
   (`Vary`, `206`, ETag strength).
3. **Protocol knobs** — HTTP/2 keep-alive and stream limits, HTTP/1
   keep-alive.
4. **WebSocket limits** — configurable message/frame/write-buffer caps and a
   proper `1009` close when a message is too large.
5. **Shutdown-aware readiness** — `readyz` that flips to `503` *before* the
   listener closes, so load balancers stop routing during a rollout.
6. **Error-path hygiene** — `anyhow` errors stop bypassing the error renderer
   and never reach clients as raw text.
7. **Quality gates in CI** — MSRV, rustdoc, examples, semver, advisories.
8. **Compile-checked documentation** — core rustdoc and README examples are
   compiled from now on.

## Non-goals (deferred)

- **No new `Error` variant** (adding one is semver-major until 4.0): panics
  reuse `Error::Message`; a first-class variant and `#[non_exhaustive]` stay
  in the 4.0 budget. Custom statuses (`Error::status`) are 3.11.
- **No global panic hook**: the crate never calls `std::panic::set_hook`.
- **Brotli/zstd negotiation** — gzip only. (Precompressed `.br` siblings
  already serve Brotli for static files.)
- **WebSocket over HTTP/2** — 3.14, investigation-gated.
- **Metrics histograms, trace context, shared rate limiting** — 3.12.
- **Full README doctest coverage** — this release builds the mechanism and
  converts the core sections; the rest follows in later releases.
- **No new default dependencies.** CI-only tools do not count.

---

## Current state (verified in the 3.9.0 tree)

| # | Finding | Where |
|---|---------|-------|
| 1 | No `catch_unwind` anywhere. A panicking handler unwinds the connection task; the client gets no response. | `src/server.rs:895` (`conn_tracker.spawn`), `src/server.rs:204` |
| 2 | `Metrics` decrements its in-flight gauge only after the chain returns, so a panic leaks the gauge. | `src/middleware/metrics.rs:142-148` |
| 3 | `Compression` handles `Body::Full` only; streams pass through. It sends no `Vary`, and `206` passes the `is_success()` gate, so a buffered `206` would be compressed. | `src/middleware/compression.rs:107-121` |
| 4 | Only `http1_header_read_timeout` is configurable; the h2 builder gets just a timer. | `src/server.rs:901-911` |
| 5 | WebSocket sessions run on `WebSocketConfig::default()` — 64 MiB messages, 16 MiB frames, unlimited write buffer — and nothing is configurable. On overflow tungstenite only returns `Error::Capacity`; tokio-tungstenite then ends the stream. No close frame is sent. | `src/websocket.rs:144`; tungstenite 0.30 `protocol/mod.rs`; tokio-tungstenite 0.30 `lib.rs:318-325` |
| 6 | `Response::from(anyhow::Error)` renders a `500` carrying the raw error text, bypassing the error renderer. `anyhow::Error` is not `IntoResponse`, so handlers cannot return `anyhow::Result`. | `src/response.rs:470-474`, `src/into_response.rs` |
| 7 | Readiness cannot be expressed: `Request::shutdown()` flips exactly when the accept loop stops, which is also when new connections stop being accepted. | `src/server.rs:619-637` |
| 8 | rustdoc: 2 warnings. 86 of 124 rustdoc examples are `rust,ignore`; all 17 README snippets are ignored. CI runs build/test/clippy/fmt only. | `cargo doc --no-deps`; grep counts; `.github/workflows/rust.yml` |

---

## 1. Panic containment

### Decision: an always-on guard at the service boundary

The guard lives in `server::dispatch`, around the instrumented
`router.dispatch` future — not in an opt-in middleware.

- A panic is already contained to the connection task today (tokio catches it
  at the task boundary), so the process does not crash either way. The only
  change is that the client receives a `500` and the connection stays usable.
- There is nothing to configure and nothing to forget. An opt-in middleware
  would protect only the apps that read this changelog entry.
- `Router::dispatch` (public, used directly by tests) keeps propagating
  panics: the guard sits at the server boundary only, so handler-level tests
  still see real panics.

```rust
use std::future::FutureExt as _;

let fut = router.dispatch(req.into(), remote_addr);
let outcome = std::panic::AssertUnwindSafe(fut.instrument(span.clone()))
  .catch_unwind()
  .await;
let response = match outcome {
  Ok(Ok(resp)) => resp,
  Ok(Err(err)) => router.render_error(err),
  Err(payload) => {
    let msg = panic_message(payload.as_ref()); // &str / String / "non-string panic payload"
    tracing::error!(panic = %msg, "request handler panicked");
    router.render_panic(error::panic_error(msg))
  }
};
// Span completion (http.status, http.duration_ms) is recorded for all three outcomes.
```

### Semantics

- **Error type**: `Error::Message { msg: "panic: <payload>" }`. `Error::status()`
  maps it to `500` with the generic body; custom renderers
  (`set_error_handler`, `Router::error_handler`) receive it like any other
  error.
- **Logging**: one structured `error!` event with a `panic` field. The default
  renderer's generic "handler failed" line is skipped for this path through a
  crate-private `Router::render_panic` (router renderer if set, otherwise the
  default policy without its log line). The standard panic hook still prints
  message, location, and backtrace to stderr; the crate never installs a hook.
- **Span**: `http.status = 500` and `http.duration_ms` are recorded.
- **`Metrics`**: the in-flight gauge becomes a drop guard
  (`InFlight(Arc<MetricsState>)`), so unwinding through the chain restores it.
  The `500` is rendered outside the chain, so it is **not** attributed to the
  status-class counters — recorded as a known limitation until metrics v2
  (3.12) can observe panics directly.
- **Mutex poisoning** stays per request: a panic while holding
  `req.session().lock()` poisons that request's handle only. The same
  request's `SessionLayer` persistence then fails on `.expect(...)`, which the
  guard turns into the same `500`.
- **Not covered** (documented): panics while polling a *response body*
  (headers are already sent; the connection closes as today), panics in
  user-spawned tasks, and WebSocket session callbacks (separate tasks).
- **`panic = "abort"`**: in a consumer's profile `catch_unwind` never returns;
  the process aborts as the consumer chose. Stated in the docs.

### Tests — `tests/panic_containment.rs`

1. Raw keep-alive socket: `GET /panic` → `HTTP/1.1 500`, body
   `internal server error`, panic text absent; then `GET /ok` on the **same
   connection** → `200`.
2. Panic in middleware before `next.run` and after `next.run` → `500`.
3. `Router::error_handler` renderer applies (JSON envelope, `500`).
4. `Metrics`: after a panicking request the snapshot shows `in_flight == 0`.
5. Unit: `panic_message` for `&'static str`, `String`, and non-string payloads.
6. The e2e tests install a no-op panic hook for their duration and restore the
   previous hook afterwards, so the panic report does not pollute test output.

---

## 2. Streaming compression

### Eligibility

| Condition | `Body::Full` | `Body::Streaming` (new) |
|-----------|--------------------------|--------------------------|
| Client accepts `gzip` | yes | yes |
| Status `2xx`, **except `206`** | yes | yes |
| No `Content-Encoding` on the response | yes | yes |
| Compressible `Content-Type` | yes | yes, and never `text/event-stream` |
| Minimum size | body length ≥ 256 B | exact size known and < 256 B → skip; unknown size → compress |

`text/event-stream` is skipped because a gzip stream buffers: compressing SSE
would delay events instead of saving meaningful bandwidth.

### HTTP semantics added on both paths

- **`Vary: Accept-Encoding`** on every compressed response, merged into an
  existing `Vary` (one header, all tokens). Today the middleware sends none,
  so a shared cache can hand the gzip variant to a client that never asked for
  it.
- **`206 Partial Content` is never compressed.** A range addresses the coded
  representation; encoding the slice afterwards yields gzip(range), not
  range(gzip), and `Content-Range` would disagree with `Content-Length`. (A
  buffered `206` is compressed today — a latent bug.)
- **A strong `ETag` becomes weak when the body is encoded**: `"x"` → `W/"x"`.
  Otherwise `If-Range: "x"` makes the server return a raw-bytes range to a
  client holding the gzip representation. `If-None-Match` uses weak
  comparison, so `304` validation is unaffected.

### Streaming design: a poll-based `GzipBody`

No task, no pipe per response — the encoder only runs when hyper asks for the
next frame, which keeps backpressure exact. This matches the crate's existing
hand-rolled bodies (`ChannelBody`, `PollStream`).

```
GzipBody { inner: Body, encoder: Option<GzipEncoder<Sink>>, sink: Sink, state }
Sink: in-memory AsyncWrite that is always ready (Vec<u8>)
state: Streaming | Closing | Done

poll_frame, in a loop:
  1. sink has bytes        → return up to 64 KiB as one data frame
  2. Streaming             → poll inner:
       Some(Ok(data))      → encoder.poll_write until the chunk is consumed
       Some(Ok(other))     → ignored (trailers are not forwarded)
       Some(Err(e))        → Done; return Err(e)
       None                → Closing
       Pending             → encoder.poll_flush (sync flush into the sink), back to 1
  3. Closing               → encoder.poll_shutdown (writes the gzip trailer) → Done
  4. Done                  → None
```

- **Flush policy**: one sync flush whenever the inner body has no more data
  ready. Each burst reaches the client without waiting for the stream to end,
  and back-to-back chunks are still compressed together (ratio preserved).
- **Headers**: set `Content-Encoding: gzip` and `Vary`, remove `Content-Length`,
  weaken a strong `ETag`. `size_hint` reports unknown, so hyper switches to
  chunked encoding (HTTP/1) or DATA frames (HTTP/2).
- **HEAD** is handled by hyper: same headers as GET, body suppressed.
- **Mid-stream failure**: headers are already sent, so an encoder error becomes
  a body error and hyper truncates the response. The client sees an incomplete
  gzip stream, never silent corruption.
- Per-response opt-out (both paths, already true today): a response that
  carries any `Content-Encoding`, e.g. `identity`, is skipped.

Rejected alternative: a spawned task feeding `GzipEncoder<DuplexStream>` and a
`ReaderStream` on the other end. Simpler to write, but it costs a task and a
pipe per streamed response and needs explicit cancellation on client
disconnect.

### Public API (non-breaking)

```rust
pub struct Compression;                       // unchanged unit struct = defaults (now includes streaming)
pub struct CompressionBuilder { streaming: bool }
impl Compression {
  pub fn new() -> Self;                       // unchanged
  pub fn builder() -> CompressionBuilder;
}
impl CompressionBuilder {
  pub fn streaming(self, yes: bool) -> Self;  // false restores the 3.9 pass-through
  pub fn build(self) -> ConfiguredCompression;
}
```

`ConfiguredCompression` implements `Middleware`; `Compression` delegates to
the same code with default settings. `Compression` stays a unit struct so
`Compression::new()` and existing call sites are untouched. Type names are
working names.

### Tests — `tests/compression.rs` (feature `compression`)

1. Streamed `text/plain` (many 1 KiB chunks) with `Accept-Encoding: gzip` →
   `Content-Encoding: gzip`, no `Content-Length`, body gunzips to the original.
2. Same stream without `Accept-Encoding` → untouched, exact `Content-Length`.
3. `text/event-stream` stream → not compressed.
4. Stream with a known exact size below 256 B → not compressed.
5. `Vary: Accept-Encoding` on compressed buffered and streaming responses;
   merges with an existing `Vary: Origin`.
6. `206` from a handler and a `ServeDir` range → never compressed,
   `Content-Range` intact.
7. Strong `ETag` weakened on a compressed response; weak ETag untouched.
8. `Compression::builder().streaming(false).build()` → streams pass through.
9. Empty and single-chunk streams produce valid gzip (trailer written).
10. Client disconnect mid-stream: the producer's `BodySender::send` returns
    `Err` and nothing is left running.

---

## 3. HTTP/2 and HTTP/1 knobs

```rust
Server::http2_keep_alive(interval: Duration, timeout: Duration)  // hyper defaults: disabled / 20 s
Server::http2_max_concurrent_streams(max: u32)                   // hyper default: 200
Server::http1_keep_alive(yes: bool)                              // hyper default: true
```

- Why these three: a stream cap bounds per-connection fan-out; h1 keep-alive
  off is the standard mitigation when a client pool misbehaves; h2 keep-alive
  detects dead peers while a request is in flight.
- **h2 keep-alive semantics (corrected during implementation):** hyper pings
  only while the connection is quiet and has an *open stream* — the PING is
  how a long-running request (long-poll, slow handler, slow response body)
  learns its peer is gone. hyper-util's auto builder has no
  `keep_alive_while_idle`, so an idle h2 connection with no streams receives
  no PINGs; idle-connection reaping stays the upstream client's keep-alive
  and the proxies' business. The docs and CHANGELOG describe the knob this
  way.
- They map one-to-one onto hyper-util's auto builder (`keep_alive_interval`,
  `keep_alive_timeout`, `max_concurrent_streams`, `keep_alive`), which the
  connection task already configures per connection.
- Internal: three `Option` fields on `Server`, copied into `ConnConfig`.

### Tests

- Unit (`src/server.rs`): each builder method stores its value.
- e2e h1 keep-alive off: raw socket — first response carries
  `Connection: close` and the socket reaches EOF.
- e2e h2 (`tests/protocol_knobs.rs`, zero dependencies, raw frames): open a
  TCP connection, send the HTTP/2 preface plus an empty SETTINGS frame (the
  auto builder detects h2c), answer SETTINGS with ACKs and PINGs with PONGs,
  and parse server frame headers (9 bytes: length, type, flags, stream id):
  - with `http2_max_concurrent_streams(7)` the server's SETTINGS frame
    (type `0x4`) carries identifier `0x3` with value 7, and a default server
    does not advertise 7;
  - with `http2_keep_alive(100 ms, 5 s)`, open a stream whose handler stays
    pending (a channel body answered after 1.5 s) and send no further
    frames: a PING frame (type `0x6`) arrives within 2 s; without the knob
    none arrives in 400 ms on the same open quiet stream.

---

## 4. WebSocket limits

```rust
pub struct WebSocketLimits { /* private */ }
impl WebSocketLimits {
  pub fn new() -> Self   // tungstenite defaults: 64 MiB message, 16 MiB frame, unlimited write buffer
  pub fn max_message_size(self, bytes: usize) -> Self;
  pub fn max_frame_size(self, bytes: usize) -> Self;
  pub fn max_write_buffer_size(self, bytes: usize) -> Self;
}

Router::websocket_with(route, limits, callback)   // websocket(route, callback) == websocket_with(route, WebSocketLimits::new(), callback)
WebSocketUpgrade::on_upgrade_with(limits, req, callback)   // on_upgrade unchanged
```

- **Defaults do not change** (no behavior change); the docs recommend tighter
  values per application.
- **Close `1009` on overflow** — new behavior in `WebSocketConn::recv`:
  when tungstenite returns `Err(Capacity(MessageTooLong { .. }))`, the
  connection sends `Close(1009, "message too big")`, flushes it, and then
  returns the error to the handler exactly as before. Today neither
  tungstenite nor tokio-tungstenite writes a close frame, so the client only
  sees a dropped TCP connection.
  The Sink half of `WebSocketStream` remains usable after a read error (only
  the Stream half is ended — tokio-tungstenite `lib.rs:318-325`), so the close
  frame can be written. The e2e test is the proof; if tungstenite refuses the
  write mid-frame, the fallback is today's behavior (drop) and the docs say so.
- `WebSocketLimits` → `WebSocketConfig` mapping is private to `websocket.rs`.

### Tests — `tests/websocket_limits.rs` (feature `websocket`)

1. `max_message_size(1024)`: a 4 KiB text message from the client → the client
   receives `Close` with code `1009`; the handler's `recv()` yields
   `Err(Capacity(..))`.
2. Default limits: a 4 KiB message echoes (existing behavior unchanged).
3. Unit: `WebSocketLimits` → `WebSocketConfig` field mapping.

---

## 5. Shutdown-aware readiness

### Why "flip at shutdown" is not enough

`Request::shutdown()` flips at the same instant the accept loop stops: new
connections are refused and hyper closes kept-alive connections right after
their current request. A `readyz` that only answers `503` at that moment is
practically unobservable. The useful signal flips **before** the listener
closes, giving load balancers time to drain their routes.

### Design

```rust
pub struct Health { /* private */ }            // implements Endpoint
Health::live()      // 200 "ok" always                         (liveness)
Health::ready()     // 200 "ok" while ready, 503 "shutting down" once unready
Server::drain_notice(Duration)                 // default: none
Request::is_ready() -> bool                    // for custom readiness checks
```

Both `Health` responses are `text/plain` with `Cache-Control: no-store`.
Router-wide middleware applies to them like to any route.

Three tokens replace today's single one:

| Token | Visible as | Cancelled when |
|-------|------------|----------------|
| `trigger` | `Server::shutdown_token()` | the shutdown sequence starts (signal or programmatic cancel) |
| `unready` | `Request::is_ready()` | with `trigger` (child token) |
| `stop` | `Request::shutdown()`, accept loop, connection tasks | after the drain notice, or immediately when none is configured |

```
shutdown trigger (Ctrl+C / SIGTERM / run_with_shutdown signal / shutdown_token().cancel())
  │
  ├─ trigger.cancel()        unready flips: readyz → 503, req.is_ready() == false
  │                          still accepting and serving
  ├─ wait drain_notice       (skipped when not configured)
  │
  ├─ stop.cancel()           accept loop exits, req.shutdown() fires, hyper graceful_shutdown()
  └─ tracker.wait() ≤ drain_timeout                                    (unchanged)
```

- **Serve loop**: the accept-loop future is pinned once. On `trigger` (or the
  signal, which cancels `trigger` itself) the loop keeps being polled for the
  notice period; if it fails during the notice that error is kept. Then
  `stop` is cancelled and the loop is driven to completion.
- **`Request::shutdown()` now means "the server is draining"**, not "a shutdown
  was requested". Without a drain notice the two coincide exactly, so existing
  long-poll/SSE code is unaffected. With a notice, in-flight long-poll handlers
  keep running while load balancers drain — which is the point.
- Programmatic `shutdown_token().cancel()` runs the same sequence, so one
  configured shutdown order applies regardless of how it starts.
- `TestServer` uses the signal path and keeps working; with a notice,
  `TestServer::shutdown` simply takes that much longer.

### Tests — `tests/readiness.rs`

1. `drain_notice(300 ms)`: after the signal, `GET /readyz` → `503` and
   `GET /` → `200` (still serving); after the notice new connections are
   refused and the server task completes.
2. `Health::live()` → `200` during the notice; both responses carry
   `Cache-Control: no-store`.
3. `req.is_ready()` is `false` during the notice; `req.shutdown()` is **not**
   yet cancelled during the notice (a long-poll handler keeps running) and is
   cancelled once draining starts.
4. Programmatic `shutdown_token().cancel()` with a notice: same sequence.
5. No notice: `readyz` is `200` before the signal and the existing
   `shutdown_signal.rs` behavior is unchanged.

---

## 6. Error-path hygiene

- **`impl From<anyhow::Error> for Response`** goes through the error pipeline:
  `render_error(Error::Any(e))`. Clients get the generic `500`; the global
  custom renderer is consulted; the error is logged. Today the response body
  is `e.to_string()`.
- **New `impl IntoResponse for anyhow::Error`** returning `Err(Error::Any(self))`.
  Handlers can return `anyhow::Result<T>`; the error reaches the router
  boundary, so the router-local renderer applies exactly as for `crate::Result`.
  This is additive — the impl was impossible downstream (local trait, foreign
  type) and handlers returning `anyhow::Result<Response>` do not compile today.
- `Error::Message` stays `500`; custom statuses arrive in 3.11 without a new
  variant.

### Tests

- Unit (`src/response.rs`): `Response::from(anyhow!("secret"))` has body
  `internal server error`; a global custom renderer is still invoked.
- e2e (`tests/nesting.rs` or the panic suite's file): a handler returning
  `anyhow::Result<Response>` under `Router::error_handler` → the custom JSON
  `500`.

---

## 7. Quality gates in CI

`.github/workflows/rust.yml` gains jobs; the existing `build` job is unchanged.

| Job | Runs | Purpose |
|-----|------|---------|
| `msrv` | `dtolnay/rust-toolchain@1.88`; `cargo check --all-features --all-targets` | the declared MSRV stays true (fall back to `--lib --tests` if a dev-dependency needs a newer toolchain) |
| `docs` | `RUSTDOCFLAGS=-D warnings cargo doc --no-deps` | rustdoc stays warning-free |
| `examples` | in `examples/`: `cargo check --workspace --all-targets`, `cargo clippy --workspace --all-targets -- -D warnings` | the example workspace compiles and stays clean |
| `semver-checks` | `cargo semver-checks`; baseline = latest `v*` tag on pushes to `main`, the PR base on pull requests; `fetch-depth: 0` | an accidental breaking change fails CI |
| `audit` | `cargo deny check advisories --all-features` (`EmbarkStudios/cargo-deny-action@v2`, `deny.toml`) | known vulnerabilities in the dependency tree fail CI; unmaintained/yanked only warn |

Plus `.github/dependabot.yml`: `cargo` (root and `examples/`) and
`github-actions` (weekly).

`deny.toml` sets `unmaintained = "none"` because `chrono` (sessions,
RUSTSEC-2026-0543) and `rustls-pemfile` (feature `tls`, RUSTSEC-2025-0134)
carry unmaintained advisories today; both migrations are recorded in
`ROADMAP.md` (`chrono` → `time` changes the public `SessionData.created`
field → 4.0 budget; `rustls-pemfile` is internal → 3.x candidate pool).

- The semver job guards signatures, not semantics (the 3.8 `Router::with`
  change is invisible to it). For this release every change is additive: new
  methods, types, and impls.
- The two rustdoc warnings: `src/session/data.rs:26` links `[`Session`]`, not
  in scope → `[`crate::Session`]`; `src/error.rs:10` links `[`Error`]`, which
  is ambiguous with the `thiserror::Error` derive macro in scope →
  `[`enum@Error`]`.
- Action versions are pinned at implementation time to the current majors.

---

## 8. Compile-checked documentation

### Mechanism

- Rustdoc examples move from `rust,ignore` to `rust` (runs) or `rust,no_run`
  (compiles only — for snippets that bind a port). Setup the reader does not
  need is hidden with `# ` lines; behavior is asserted through `TestServer`.
- README snippets are compiled without changing the rendered crate docs, via a
  doctest-only module:

  ```rust
  #[cfg(doctest)]
  #[doc = include_str!("../README.md")]
  mod readme {}
  ```

- Snippets are rewritten to be complete: every handler they call is defined,
  and `app` is created in the snippet when that is part of the lesson. Hidden
  lines are reserved for imports and `#[tokio::main]` wrappers.

### Scope for this release

| Target | `rust,ignore` today | Goal |
|--------|---------------------|------|
| `src/lib.rs` | 2 | runnable |
| `src/kernel.rs` | 3 | runnable (`TestServer` round-trip for `Endpoint` / `Middleware`) |
| `src/router.rs` | 12 | runnable or `no_run` |
| `src/fs.rs` | 6 | runnable with a temp directory |
| `README.md` | 17 | quick start (`no_run`) plus 8 snippets compiled: handlers, routing, built-in middleware (the `Compression` line sits behind a hidden `#[cfg(feature = "compression")]` so the block compiles with and without the feature), typed state, static files, SSE, graceful shutdown (`no_run`), testing. The other 9 (uploads, WebSocket, TLS, sessions, server-side sessions, trusted proxies, security, server capabilities, observability) stay ignored for now |

Result: `src` drops from 86 ignored blocks to 62 — the 23 converted here plus
the compression module example converted with its rewrite; `request.rs` (17),
`response.rs` (11), `error.rs` (5) and the rest follow in later releases. A
ratchet test (`tests/doc_ratchet.rs`) counts `rust,ignore` blocks under `src/`
and fails above a budget of 62, so the count only goes down.

The doctest-only module was verified on the current toolchain: README snippets
run as doctests, `rust,ignore` blocks stay ignored, and a broken snippet
fails `cargo test --doc`. Doctests pass with default features (70 passed,
68 ignored) and with `--all-features` (73 passed, 71 ignored: 62 under `src/`
plus the 9 ignored README snippets).

Two toolchain findings shaped the conversion:

- **Merged doctest bundles compile as plain libraries**, so a visible
  `#[test]` / `#[tokio::test]` function is cfg'd out before it is even
  type-checked. The testing snippet therefore shows a plain `async fn` (the
  prose notes it carries `#[tokio::test]` in a real test module) and a hidden
  `#[tokio::main]` calls it, so its assertions actually run.
- **Closure parameters cannot be inferred through the generic `Endpoint`
  impl.** The 3.9 docs showed `|req| async { .. }`, which never compiled;
  examples now write `|req: Request| async move { .. }` (the `async move` is
  needed on edition 2024 because the block otherwise borrows `req`).

### Guardrail

The `docs` CI job plus `cargo test --doc` (part of `cargo test`) fail when a
snippet stops compiling — the class of rot that 3.0.1 had to fix by hand.

---

## Behavior changes (upgrade notes)

1. A panicking handler or middleware returns `500` and the connection stays
   usable (was: connection dropped without a response).
2. `Compression` gzips streaming responses, sends `Vary: Accept-Encoding`,
   never compresses `206`, and weakens strong ETags on encoded responses.
   Opt-out: `Compression::builder().streaming(false)`.
3. `Response::from(anyhow::Error)` no longer returns the error text.
4. `WebSocketConn::recv` sends `1009` before surfacing a size-limit error.
5. With `Server::drain_notice`, `Request::shutdown()` fires when draining
   starts rather than when the shutdown signal arrives. Without a notice
   nothing changes.

---

## Acceptance criteria

- `cargo fmt --check` passes.
- `cargo clippy --all-targets --all-features -- -D warnings` passes.
- `cargo test` and `cargo test --all-features` pass.
- `RUSTDOCFLAGS=-D warnings cargo doc --no-deps` passes.
- `cargo check --all-features --all-targets` passes on Rust 1.88.
- `cargo semver-checks` against `v3.9.0` reports no breaking changes.
- The `examples` workspace compiles and is clippy-clean.
- No new default dependencies; version is `3.10.0`.

## Implementation order

1. CI gates and the two rustdoc fixes — they protect everything after.
2. Error-path hygiene (smallest, isolated).
3. Panic containment and the `Metrics` drop guard.
4. Protocol knobs.
5. WebSocket limits.
6. Streaming compression.
7. Readiness and drain notice.
8. Documentation conversion.
9. Version bump, `CHANGELOG.md`, `README.md`, `ROADMAP.md`.

## Files touched (expected)

| File | Change |
|------|--------|
| `src/server.rs` | panic guard + `render_panic` path; h1/h2 knobs in `ConnConfig`; `trigger` / `unready` / `stop` tokens; `drain_notice`; serve-loop restructure |
| `src/request.rs` | `ReadinessSignal` extension, `Request::is_ready()` |
| `src/middleware/metrics.rs` | in-flight drop guard |
| `src/middleware/compression.rs` | streaming `GzipBody`, `Vary` / `206` / ETag rules, builder |
| `src/health.rs` (new) | `Health` endpoint |
| `src/websocket.rs`, `src/router.rs` | `WebSocketLimits`, `websocket_with`, `on_upgrade_with`, `1009` handling |
| `src/response.rs`, `src/into_response.rs` | anyhow error-path fixes |
| `src/error.rs`, `src/session/data.rs` | rustdoc link fixes |
| `src/lib.rs`, `src/kernel.rs`, `src/router.rs`, `src/fs.rs` | compile-checked examples; re-exports; doctest-only README module |
| `.github/workflows/rust.yml`, `.github/dependabot.yml`, `deny.toml` | new jobs, dependency updates, advisory config |
| `README.md` | compile-checked snippets; panic, readiness, WebSocket limits, compression notes |
| `examples/websocket/src/main.rs` | demonstrate limits |
| `tests/panic_containment.rs`, `tests/compression.rs`, `tests/protocol_knobs.rs`, `tests/websocket_limits.rs`, `tests/readiness.rs`, `tests/doc_ratchet.rs` | new e2e suites and the ignored-docs budget test |
| `CHANGELOG.md`, `ROADMAP.md`, `Cargo.toml` | 3.10.0 entry, `Released` row, version bump; unused direct `mime` dependency removed (26 → 25 default dependencies) |

## Risks and open questions

1. **Close `1009` after a capacity error** relies on tungstenite accepting a
   write while the oversized frame is half-read. Settled by the e2e test;
   fallback is the current drop.
2. **`GzipBody` flush/shutdown ordering** — async-compression rejects
   `poll_flush` after `poll_shutdown` ("Flush after close"), so the state
   machine never flushes in `Closing`/`Done`. Pinned by the gunzip round-trip
   tests, including empty and single-chunk streams.
3. **Streaming compression is on by default.** `Content-Length` disappears
   from streamed responses and CPU is spent per request for uncompressed
   static files. Chosen for consistency (a client that advertises gzip gets
   gzip) with an explicit opt-out; flagged as an upgrade note.
4. **`Metrics` does not count guard-rendered `500`s.** Accepted for this
   release; resolved with metrics v2 in 3.12.
5. **Advisory job noise**: unmaintained-crate warnings in dev-dependencies
   would fail builds for no user-visible reason, so only vulnerabilities
   block.
6. **README doctests** add compile time to `cargo test --doc`. Small, and it
   replaces a manual review that has already failed once.
