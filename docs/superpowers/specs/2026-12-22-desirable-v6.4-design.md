# Desirable 6.4.0 WebSocket outbound queue design

## Theme

Give every upgraded connection an independent, bounded delivery lane.

Version 6.2 added cloneable senders and an opt-in send timeout. Concurrent
producers still compete for one writer mutex, and every producer waits for the
actual socket write. A room broadcast therefore needs an external queue per
connection to avoid one slow peer delaying every other peer. Automatic Pong and
Close flushes also wait behind queued data writes.

Version 6.4.0 moves each connection's writer into a dedicated task with a
bounded data queue, a separate control lane and a non-blocking `try_send` API.
Existing `send`, `send_text`, `ping`, `pong`, `close` and `close_with`
signatures remain compatible. No dependency or feature-flag changes.

## Per-connection writer

At upgrade time the framework creates one writer task that owns the
`SplitSink`. Producers no longer lock the sink directly.

- Data messages enter a bounded FIFO queue.
- Ping, Pong and receiver-driven flushes enter a separate control queue
  selected first by the writer.
- Explicit Close frames and transport close commands enter the ordered data
  queue, so already queued application messages finish before the connection
  closes while new data is rejected after close starts.
- `send()` enqueues a message and awaits its completion.
- `try_send()` enqueues without waiting and returns immediately.

The data queue capacity is configured by
`WebSocketOptions::outbound_queue_capacity`, defaulting to 64. Zero is rejected
at construction. The control queue is framework-managed and bounded.

Control priority cannot interrupt a transport write already in progress. It
does ensure a completed data write is not followed by another queued data
write while a Pong, Ping or automatic flush is waiting.

## Backpressure and errors

`WebSocketSender::try_send` and `WebSocketConn::try_send` return
`Result<(), WebSocketTrySendError>`.

`WebSocketTrySendError` has two non-exhaustive variants:

- `Full(Message)` returns the rejected message when the bounded data queue is
  full.
- `Closed(Message)` returns the message when the connection is already closing
  or its writer has stopped.

The message is returned so broadcast loops can log, count or replace it
without cloning beforehand. `try_send_text` is the string convenience form.

`send()` retains its existing backpressure contract: it waits for queue space
and for the actual write. Existing senders keep compiling and now benefit from
the isolated writer task.

## Send timeout

The existing `WebSocketOptions::send_timeout` deadline covers the complete
`send()` operation:

1. waiting for data or control queue capacity;
2. waiting behind earlier messages;
3. writing and flushing the frame.

If queue admission exceeds the deadline, the caller marks the connection as
timed out and returns `ErrorKind::TimedOut`. If the writer reaches the deadline
during a write, it marks the connection once, returns the same error to the
waiting caller and exits, dropping the sink and waking a blocked receiver.

Fire-and-forget `try_send` has no caller waiting for completion. Its queued
write uses the configured send timeout at the writer; failure closes the
connection as abnormal so the receiver does not remain blocked on a dead
transport.

## Metrics and accounting

Outbound message and byte counters are recorded by the writer after a data
frame is written, so both `send` and `try_send` use the same accounting.

`WebSocketMetrics::outbound_queue_full()` counts rejected `try_send` calls and
`render_prometheus()` emits:

`desirable_websocket_outbound_queue_full_total`

`WebSocketMetricsSnapshot` remains unchanged to preserve source compatibility.

## Compatibility and verification

All public additions are additive. The existing `WebSocketSender` and
`WebSocketConn` send methods retain their signatures. The writer drains both
channels after their senders drop and exits when both are empty and closed.
The shutdown watcher retains the connection state until its ordered Close
frame completes, preserving graceful drain and RAII connection metrics.

Tests cover:

- FIFO delivery through `try_send`;
- queue-full rejection returning the original message;
- closed rejection after a local close;
- broadcast fan-out across independent connection queues;
- send timeout across queue admission and blocked transport writes;
- control frames and automatic Pong/Close flushes;
- existing lifecycle, protocol, context, limits and graceful-drain suites;
- full default/all-feature tests, strict Clippy, rustdoc, Rust 1.88, examples,
  routing oracle, package, advisory and semver checks against v6.3.0.
