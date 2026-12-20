# desirable 3.14.0 — Static files, downloads and real-time streams

Baseline v3.13.0. Preserve Rust 1.88 and the default dependency graph.

## Delivery contracts

1. Body and Response adapt owned Send + AsyncRead readers with bounded reads
   and forward IO errors. Downloads use a single leaf name, a quoted ASCII
   fallback and UTF-8 filename* per [RFC 6266](https://www.rfc-editor.org/rfc/rfc6266).
2. ServeDir accepts one normal index filename. Use that name throughout
   opening, cache selection and MIME lookup. Extend unknown types via
   optional mime-guess. Keep established types and charset parameters.
   Evaluate strong If-Match before If-Unmodified-Since, then If-None-Match
   and GET/HEAD date validators before Range. Compare dates at whole-second
   precision. Limit reads to the selected byte range. Follow
   [RFC 9110 section 13](https://www.rfc-editor.org/rfc/rfc9110#section-13).
3. Sse::with_replay creates a shared in-memory topic. Sequence IDs and a
   bounded ring belong to that topic. Snapshot missed messages and attach
   live delivery under one lock. Start live on absent or invalid cursors.
   Replay retained events after a valid cursor. Disconnect lagging receivers
   so they can reconnect. Heartbeat comments consume no IDs. End forwarding
   on disconnect, shutdown or publisher drop.
4. Split WebSocket connections into independently owned reader and writer
   halves. Preserve message limits and close code 1009. Hyper exposes
   Protocol, enable_connect_protocol and upgraded IO for HTTP/2. Gate
   [RFC 8441](https://www.rfc-editor.org/rfc/rfc8441) support on a real
   HTTP/2 extended CONNECT exchange and concurrent frame IO. Keep the
   HTTP/1.1 handshake intact.

## Acceptance

Exercise reader errors, download escaping, conditional precedence, partial
reads, compressed representations, index containment, replay gaps, live
delivery and heartbeats. Test HTTP/1.1 and HTTP/2 on sockets. Run default,
all-feature and isolated optional feature checks plus the release gates.

## Local verification

Default tests passed 449 cases including 157 doctests. All features passed
491 including 163 doctests. Neither run ignored any tests. Standalone
mime-guess passed 11 static hosting tests. Standalone websocket passed both
socket tests, including HTTP/2 settings advertisement and extended CONNECT
over cleartext loopback. Proxy and browser interoperability remain untested.

All 208 applicable semver checks against v3.13.0 passed. Formatting, strict
Clippy, Rust 1.88, strict rustdoc, examples, dependency advisories and local
package verification passed. The default dependency set is unchanged.
