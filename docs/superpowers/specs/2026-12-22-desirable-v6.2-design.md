# Desirable 6.2.0 WebSocket negotiation and delivery design

## Theme

Make WebSocket applications safe to compose and safe to share.

Version 6.1.0 gave every upgraded connection a lifecycle: identity, timers,
metrics, close reasons and graceful drain. Two application-level gaps remain.
The server cannot negotiate a WebSocket subprotocol, and one slow peer can
hold the shared writer indefinitely. A split connection also cannot be cloned
for multiple producer tasks without application-side locking.

Version 6.2.0 adds server-preference subprotocol negotiation, an opt-in send
timeout, cloneable split senders and a send-timeout counter. Existing
WebSocket callbacks, registration methods and default behavior remain
compatible. No dependency or feature flag changes.

## Subprotocol negotiation

`WebSocketOptions::subprotocols` configures the protocols a route accepts.
Values are RFC 6455 HTTP tokens. Invalid or duplicate entries panic at
configuration time, matching the existing fail-fast origin and duration
configuration.

The server preference order is the configured order. For example,
`subprotocols(["chat.v2", "chat.v1"])` selects `chat.v2` when the client offers
both. Client order does not override server policy.

Negotiation rules:

- With no configured protocols, valid client offers are ignored and no
  `Sec-WebSocket-Protocol` response header is emitted.
- With configured protocols, the first configured token also offered by the
  client is selected and echoed in the handshake response.
- A configured list with no matching client offer fails the handshake with
  `400 Bad Request`.
- Malformed `Sec-WebSocket-Protocol` request headers fail with `400`.
- HTTP/1.1 Upgrade and HTTP/2 extended CONNECT use the same rules.

`WebSocketContext::protocol()` exposes the selected token. The low-level
`WebSocketUpgrade::on_upgrade_with_options` path applies the same negotiation
as `Router::websocket_with_options` and its origin-aware variant.

## Send timeout and terminal wake-up

`WebSocketOptions::send_timeout` bounds the complete wait for a write,
including waiting for the shared writer lock and flushing to the transport.
The default is disabled, preserving 6.1 behavior. A zero duration is rejected
at construction.

When a send exceeds the configured timeout:

1. the pending write future is cancelled and its writer lock is released;
2. the connection enters its closing state;
3. a terminal cancellation token wakes a receiver blocked in `recv()`;
4. `send_timeout` increments the connection metric;
5. the operation returns `tungstenite::Error::Io` with `ErrorKind::TimedOut`.

The terminal close reason is `Abnormal` because no peer close handshake can be
guaranteed after a blocked transport write. The close reason, duration and
active-connection accounting still flow through the existing connection RAII
state.

This timeout is also applied to heartbeat Pings, automatic Pong/Close flushes
and locally initiated close frames. The terminal token is checked by
`recv()`, so a writer timeout does not leave the receiving half waiting on a
transport that can no longer be used.

## Cloneable split senders

`WebSocketSender` becomes `Clone`. Clones share the same writer and connection
state, so any clone can send control frames or initiate close and every clone
observes the same terminal state. Cloning avoids forcing applications to wrap
the sender in their own `Arc<Mutex<_>>` when several tasks produce messages.

The unsplit `WebSocketConn` remains single-owner. Applications that need
fan-in or fan-out call `split()` first.

## Metrics

`WebSocketMetrics::send_timeouts()` reports cumulative timed-out writes, and
`render_prometheus()` emits:

`desirable_websocket_send_timeouts_total`

`WebSocketMetricsSnapshot` is unchanged because adding a public field to an
existing constructible struct would be a breaking API change. Timed-out
connections continue to appear in the existing `closed` and `abnormal_closes`
counters.

## Verification

The release requires the full default and all-feature test matrix, strict
Clippy, rustdoc with warnings denied, examples workspace test/check/Clippy,
the routing oracle, Rust 1.88, package verification, advisory checks and
semver checks against v6.1.0.

Real-socket tests cover:

- HTTP/1.1 and HTTP/2 subprotocol selection and response headers;
- server preference, missing matches and malformed client offers;
- selected protocol visibility through `WebSocketContext`;
- cloned sender tasks sharing one connection;
- a client that stops reading until the bounded send times out;
- receiver wake-up, `ErrorKind::TimedOut`, metrics and abnormal close
  accounting;
- existing lifecycle, split, limits and graceful-drain suites.
