# Desirable 4.1 — Bound work at the handler boundary

An HTTP/2 connection can run many handlers. A requests-per-second budget also
allows work to accumulate when handlers slow down. Bound the number of active
downstream futures independently of either mechanism.

## Contract

Install `ConcurrencyLimit::new(n)` with the usual router middleware methods.
Reject invalid capacities at construction. Cloning shares a semaphore across
scopes. Construct separate instances for isolated pools. Each installation
acquires once, so avoid installing a shared instance twice along one path.

Use a borrowed Tokio permit and a single nonblocking acquisition. No waiter
queue, spawned tasks, counters, or new dependencies. Keep the permit on the
future's stack until return, unwind or cancellation. The lifetime ends before
body transmission and upgraded sessions. Detached tasks need their own bounds.

On saturation return a normal 503 response with a static body, no-store and
Retry-After of one second. Allow a Duration override, rounded up to whole
seconds with saturation. Prepare headers once. Outer middleware still sees the
response. Show how to leave health checks outside the protected scope.

## Acceptance

Use synchronized socket tests for N+1 rejection and recovery, independent and
shared scopes, HTTP/2 multiplexing and cancellation, open streams, timeout,
panic and error. Compare in-memory requests with and without the middleware on
the same runtime. Run default and all-feature suites, MSRV and API checks.

## Local measurement

Run `cargo bench --bench middleware_overhead -- request_admission --warm-up-time 1 --measurement-time 3 --sample-size 30`.
One sequential GET per iteration via TestClient, current-thread Tokio,
optimized build. Both groups use the same in-memory HTTP transport.

| Router | Time per request (estimate and interval) | Requests/s |
| --- | --- | --- |
| Plain | 23.96 µs (22.71–25.49) | 41,730 |
| Limit of 16 | 23.77 µs (22.90–24.83) | 42,062 |

The intervals overlap. This run cannot resolve a throughput difference.
It exercises uncontended admission only. It does not measure network
capacity or tail latency under overload.
