# Desirable 6.1.0 WebSocket lifecycle design

## Theme

Make upgraded connections observable, timed and drainable.

WebSocket already supports HTTP/1.1 Upgrade, HTTP/2 extended CONNECT, split
I/O, message and write-buffer limits and `1009` overflow closure. Once the
handshake returns, however, the connection leaves the HTTP response model.
The application receives only `WebSocketConn`, has no direct access to the
server's drain or readiness tokens, must implement heartbeats itself and has
no framework metrics for the upgraded lifetime.

Version 6.1.0 adds a connection context, opt-in heartbeat and idle controls,
automatic close-code `1001` on drain, connection-level metrics and a
feature-gated WebSocket test client. Existing callback signatures and
`WebSocketLimits` remain unchanged.

## WebSocketContext

Every accepted connection carries a cheap, cloneable `WebSocketContext`:

- `connection_id()` is a random 32-character lowercase hex ID generated when
  the upgrade completes.
- `request_id()` returns the ID installed by `RequestId`, when present.
- `client_ip()` returns the proxy-aware client address captured before the
  upgrade.
- `shutdown()` returns the listener drain token.
- `is_ready()` observes the server readiness token, including the
  `drain_notice` window.

`WebSocketConn`, `WebSocketSender` and `WebSocketReceiver` expose the same
context through `context()`. The context does not keep the connection or its
metrics active gauge alive.

The connection ID is independent from the HTTP request ID. It identifies one
upgraded transport for logs and metrics while request ID preserves
correlation with the handshake.

## WebSocketOptions

Add `WebSocketOptions` as the lifecycle configuration. `WebSocketLimits`
continues to describe protocol resource bounds.

```rust
WebSocketOptions::new()
  .limits(WebSocketLimits::new().max_message_size(64 * 1024))
  .heartbeat_interval(Duration::from_secs(15))
  .idle_timeout(Duration::from_secs(45))
  .metrics(metrics.clone())
```

Defaults preserve existing behavior except for graceful drain:

- limits use `WebSocketLimits::default()`;
- heartbeat and idle timeout are disabled;
- metrics are disabled;
- `close_on_shutdown` defaults to `true`.

`heartbeat_interval` and `idle_timeout` reject zero durations at construction.
`close_on_shutdown(false)` keeps manual shutdown handling for applications
that persist connection state before closing.

Add `Router::websocket_with_options` and
`Router::websocket_with_origin_and_options`. Existing registration methods
delegate to the same implementation and keep their callback types.
`WebSocketUpgrade::on_upgrade_with_options` is the corresponding low-level
entry point.

## Heartbeat and idle timeout

The receiving half owns protocol timers. Heartbeat and idle handling run while
`recv()` is polled, including after `split()`. This matches WebSocket's
full-duplex requirement: a process that never reads cannot consume Pong
frames or notice peer closure.

Heartbeat sends an empty Ping every configured interval while the receive
future is waiting. Tungstenite handles automatic Pong replies and the
receiver flushes queued control responses as before. Every inbound frame,
including Ping, Pong and Close, refreshes the idle deadline. Data messages
and payload bytes contribute to metrics. Control frames do not inflate data
message counters.

An idle timeout sends `1008 Policy Violation` with reason `idle timeout`, marks
the close reason as `IdleTimeout`, then causes `recv()` to return `None`.
Applications that need the peer's Close frame still observe
`Some(Ok(Message::Close(..)))`. Locally initiated idle and drain closes are
terminal `None` results so common receive loops exit without trying to echo a
control frame on a closing socket.

## Graceful shutdown

When `close_on_shutdown` is enabled and the connection has a listener drain
token, a small connection-owned watcher waits for cancellation. At drain it:

1. atomically claims the one allowed local close;
2. sends `1001 Going Away` with reason `server shutting down`;
3. records `GoingAway` in connection metrics;
4. lets the callback observe the same token through
   `context.shutdown()`.

The watcher is aborted when the callback returns. Dropping it cannot leave a
background task behind. The listener still waits for the callback through the
existing connection task tracker, so `Server::drain_timeout` keeps its current
bound.

The watcher sends the close frame even when the callback is not currently
polling `recv()`. Cooperative handlers should select on
`context.shutdown()` and return promptly. The readiness token flips at the
start of a configured drain notice, while the drain token and `1001` close
fire when draining begins, preserving the existing notice semantics.

## Explicit control frames

Add matching methods on unsplit and split connections:

- `ping(payload)` sends a Ping frame.
- `pong(payload)` sends a Pong frame.
- `close_with(code, reason)` sends a Close frame with the supplied code and
  reason.

The existing `close()` keeps its current contract. It completes or initiates
the transport close without changing the default close code. All local close
paths use one atomic claim so a shutdown watcher, idle timer and callback
cannot send duplicate Close frames.

`close_reason()` reports the first recorded terminal reason:
`Normal`, `GoingAway`, `IdleTimeout`, `Policy`, `TooLarge`, `Protocol`,
`Abnormal` or `Other`.

## Connection metrics

Add a zero-dependency `WebSocketMetrics` handle, independent from HTTP
`Metrics` because upgraded IO continues after response accounting ends.

`WebSocketMetricsSnapshot` exposes:

- active and cumulative established connections;
- inbound and outbound data message counts;
- inbound and outbound data payload bytes;
- cumulative closed count and close counts by reason;
- cumulative connection duration in microseconds.

Metrics are recorded atomically. One RAII connection state decrements the
active gauge, records duration and classifies a silently dropped connection
as `Abnormal`. The metrics handle may be cloned into `WebSocketOptions` and
shared across routes.

`render_prometheus()` emits:

- `desirable_websocket_connections_total`
- `desirable_websocket_connections_active`
- `desirable_websocket_messages_total{direction="in|out"}`
- `desirable_websocket_message_bytes_total{direction="in|out"}`
- `desirable_websocket_closed_total{reason="..."}`
- `desirable_websocket_connection_duration_seconds_total`

Connection open and close events use `tracing` at debug level with connection
ID, optional request ID and client IP, duration and terminal reason. The
upgraded callback is instrumented with the handshake request span so logs
remain correlated without forcing per-connection INFO logs.

## WebSocket test client

Under the existing `websocket` feature, add `test::TestWebSocket` and helpers
on `TestServer`:

- `websocket(path)` and `websocket_with(path, headers)` use HTTP/1.1.
- `websocket_h2(path)` and `websocket_h2_with(path, headers)` use HTTP/2
  extended CONNECT.

The helper exposes handshake status and headers plus `send`, `send_text`,
`recv` and `close`. It reuses the existing `websocket` feature dependencies,
adds no test-only crate and keeps the in-memory `TestClient` HTTP/1.1-only
contract.

## Compatibility and verification

All new public APIs are additive. Existing `websocket`,
`websocket_with`, origin variants and callbacks taking `WebSocketConn` keep
compiling.

Automatic `1001` close on listener drain is a behavior change for upgraded
connections. Applications that need a custom close can opt out with
`close_on_shutdown(false)`.

Tests cover:

- connection context identity, request ID, client IP, readiness and drain;
- heartbeat Ping/Pong and idle timeout `1008` on unsplit and split
  connections;
- duplicate-close suppression across callback, timer and shutdown;
- automatic `1001` drain, opt-out and prompt callback exit;
- explicit `ping`, `pong` and `close_with`;
- metrics totals, bytes, active gauge, duration and close classification;
- HTTP/1.1 and HTTP/2 test clients;
- existing WebSocket, nesting, composition, structured log and shutdown
  suites.
