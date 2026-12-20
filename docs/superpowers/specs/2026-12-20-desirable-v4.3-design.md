# 4.3 — Request-started tasks and graceful shutdown

Expose one operation, Request::spawn_tracked(future). Return Tokio's JoinHandle
for observing the result, panic or explicit abort. A dropped handle leaves
the task in its listener's tracker. No new scheduler, queue or dependencies.
TestClient and direct dispatch without a server reject work. TestServer uses
the real listener path. Surface a typed SpawnError supporting propagation with
`?`. Draining maps to 503 and missing server context to 500.

Bind the runtime and tracker once per listener. The notice period still accepts
work. The drain token is the admission cutoff. Reserve a tracker token before
the final synchronous cancellation check. A successful check precedes drain
and has already reserved a slot. A failed check drops the future without
polling it. Closing the tracker alone would allow late additions. The same
deadline covers connections, upgraded sessions and tracked work. Timeout ends
waiting and does not abort tasks. A caller retaining the handle can abort.
Signal cancellation even if the listening future itself is dropped.

Test real sockets, notice, independent listeners, deterministic ordering on
both sides of the cutoff, retained requests, timeout, panic, abort and normal
completion. Keep the routing experiments separate from the production backend.
