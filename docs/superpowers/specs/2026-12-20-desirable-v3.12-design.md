# desirable 3.12.0 — Request metrics, trace correlation and shared limits

Implemented locally 2026-12-20 against 3.11.0 (`bdff696`). [Roadmap](../../../ROADMAP.md#v312--observability-that-scales).
Keep Rust 1.88, existing constructors, middleware signatures and default dependencies.
The implementation uses
`RefUnwindSafe` for shared stores and key selectors to preserve the existing
auto traits of `RateLimit` under cargo-semver-checks.

## What an operator should see

Two requests to `/tenants/7/users/1` and `/tenants/8/users/9` share one
`/tenants/:tenant/users/:id` series. If the error renderer turns the second
request into 422, the series shows one 2xx and one 4xx. A valid incoming
trace ID connects the failing request to its upstream log. A tenant quota
can cover both replicas even when requests alternate between them.

## P0 · Count the response the server returns

In `src/middleware/metrics.rs`, every propagated error increments server_errors,
a 101 reaches the catch-all branch, and unwinding skips classification and
timing. In `src/server.rs`, dispatch chooses the response after the middleware
returns. Nested routers also render errors locally. Guessing the status from
an error inside Metrics cannot account for an outer response rewrite.

1. Start a private completion scope at service dispatch, accessible through
   request extensions. Keep registration lazy. Metrics increments arrivals
   and in-flight on entry and registers its start time and state. Preserve
   one observation per middleware invocation. A layer that short-circuits
   before Metrics runs creates no observation.
2. Finish registered observations once after outermost rendering, alongside
   the existing status span field. Nested dispatch shares the scope. Record
   the returned status, including custom panic responses. Stop timing at
   response creation, excluding body transfer, SSE lifetime and upgraded IO.
   Drain registrations before callbacks. Hold no lock across await.
3. Dropping the entire service future releases gauges without inventing a
   response or duration. An outer timeout returning a response still counts
   that response. Direct Router::dispatch without a service scope retains
   local timing, classifies Err via its mapped status and propagates it.
   Direct unwinding only releases the gauge.
4. Keep MetricsSnapshot Copy and its existing fields. Preserve existing
   Prometheus names. Count 1xx in arrivals and duration only for the legacy
   snapshot. Document the corrected status and timing semantics in the
   upgrade note, including the effect on alerts and outer timeouts.

## P0 · Route metrics with bounded storage

Opt in via `Metrics::new().with_route_metrics()`. Add `route_snapshots()`
returning owned rows sorted by route. Each row contains the template,
arrivals, five response classes, completed count, duration sum in microseconds
and cumulative buckets. Return an empty vector when disabled. Keep the
existing aggregate reads atomic. Never hold a registry lock while formatting.

- Carry the registered template with the winning endpoint in both lookup
  paths in `src/router.rs`. Preserve public route table types and precedence.
  Prototype a private endpoint wrapper with a default metadata accessor
  on Endpoint, checking downstream method conflicts before adoption.
  Unannotated endpoints use a fixed `<unknown>` label. Avoid a second match.
- Compose registered mount patterns as dispatch descends. Use the deepest
  selected template for all observers. A mount stopped before child lookup
  gets its mount template. Keep merged prefixes once. HEAD fallback and
  trailing slashes use the winning registration. Use `<not_found>` and
  `<method_not_allowed>` for fallback selection regardless of returned status.
  A matched handler returning 404 retains its route.
- Attribute route arrivals at completion or cancellation when the label is
  known. Live aggregate arrivals can therefore lead the route totals.
  Cap each registry at 1,024 distinct labels plus `<overflow>`. Reuse
  existing rows after saturation. Never include captured values, raw paths,
  query strings, methods supplied by clients, trace IDs or tenant keys.
- Export separate families `desirable_route_requests_total{route}`,
  `desirable_route_responses_total{route,class}` and histogram
  `desirable_route_request_duration_seconds{route}`. Escape backslashes,
  quotes and newlines. Use inclusive bounds 0.005, 0.01, 0.025, 0.05, 0.1,
  0.25, 0.5, 1, 2.5, 5, 10 and +Inf seconds. Increment one bin per completion,
  accumulate on read. Derive +Inf and _count from the same bin snapshot.
  Convert microseconds to seconds for _sum. No route families by default.

## P1 · Opt-in TraceContext middleware

Reserve empty trace_id and parent_span_id fields on the existing request
span. Keep an explicit handle to that span so nested instrumentation cannot
redirect updates. Expose borrowed metadata via `Request::trace_context()`.

Support one version-00 traceparent with exact field lengths, lowercase hex
and nonzero trace and parent IDs. Ignore malformed, duplicate or unsupported
parents without rejecting the request. With a valid parent, record IDs and
echo the validated parent as a correlation value on successful middleware
return, preserving an explicit response header. Use the completion scope
to cover rendered errors and panics too. Do not mint a span ID or promise
automatic outbound propagation. Keep RequestId independent.

Expose tracestate only with a valid parent and baggage independently as
opaque header values. Limit each family to 8 KiB combined, dropping that
family on overflow. Never log or echo either family automatically. Document
the supported subset and use a tracing subscriber to verify recorded fields.

## P1 · Shared rate limit decisions

Keep RateLimit::new and per_second on today's local IP fast path, including
bounded eviction, missing-peer bypass and static 429 response. Add
`with_store(Arc<dyn RateLimitStore>)` and `key_by` for a synchronous
Send + Sync closure over &Request returning an optional owned key.
Use a distinct key namespace for IP and application keys. Missing custom
keys fall back to resolved client IP, then a shared anonymous bucket.
Use stable tenant or credential identifiers, never raw credentials.

Store boundary using the existing async-trait dependency:

```rust
#[async_trait::async_trait]
pub trait RateLimitStore: Send + Sync + std::panic::RefUnwindSafe {
  async fn acquire(
    &self,
    key: &RateLimitKey,
    policy: RateLimitPolicy,
  ) -> crate::AnyResult<RateLimitDecision>;
}
```

Policy carries burst capacity and refill per second. One atomic operation
refills and consumes at most one token using the store's clock. Return
Allow or Deny with a retry duration, rounded up to at least one second for
Retry-After. Use the same bounded in-memory algorithm for custom keys.
A store instance defines a quota namespace. Separate unrelated policies
using distinct store namespaces. Downstream adapters own expiry and IO
deadlines. On store error return a generic 503, skip the handler and
avoid logging keys or backend messages. Ship a shared memory example.
Redis integration and distributed deployment remain downstream.

## Delivery and release checks

| Order | Change | Evidence required before merging |
| --- | --- | --- |
| 1 | Completion scope and aggregate corrections | Extend panic_containment and observability with panic, Err mapped to 400, renderer override to 422, outer timeout, cancellation, 101 and nested error. Check exact deltas and zero residual in-flight. |
| 2 | Route identity and histograms | Test static vs parameter precedence, merge, nested captures, HEAD, 404/405, 10,000 distinct IDs in one row, overflow and escaping. Inject durations at every boundary. Parse exported samples and compare with snapshots after requests finish. |
| 3 | TraceContext | Test valid, missing, duplicate, zero, oversized and malformed headers. Verify span fields, response precedence, rendered errors and isolation across consecutive keep-alive requests. |
| 4 | Store and keys | Race two real TestServers against one shared store with a frozen clock and burst 10. Exactly 10 of 100 calls succeed, 90 return 429. Advance time to test refill. Verify tenant isolation, missing keys, 503 and unchanged local behavior. |

Use TestClient for dispatch cases and real sockets for keep-alive, upgrades
and cross-server tests. Add a compiled README recipe showing middleware
order (Metrics, TraceContext, RateLimit) so denied requests are visible.
Refresh the Metrics rustdoc that currently excludes histograms.

Compare the baseline and candidate on the same machine with
`middleware_overhead` and route benchmarks, covering no middleware,
aggregate only and route metrics. Investigate any repeatable regression
over 5% on the first two paths before release. Check allocations on the
unobserved static path. Run the [release checks](../../../ROADMAP.md#release-process)
plus CI semver, MSRV and rustdoc jobs. If scope slips, defer the store
adapter API as a unit and update the roadmap before tagging. Keep session
lifetime changes, new compression codecs and breaking API cleanup separate.

## Local release verification

On macOS arm64 the default suite passed 422 tests including 153 doctests.
All features passed 462 including 159 doctests. Both runs had zero ignored
tests. Rust 1.88 all-targets, strict Clippy, rustdoc, formatting, examples,
advisories and the 208 applicable semver checks against 3.11.0 passed.

Criterion service benchmarks used TestClient over an in-memory connection
and the same static GET on both revisions. After builds finished, the
40-sample run measured 19.87 µs plain, 20.76 µs aggregate and 20.98 µs with
route metrics. The 3.11.0 baseline measured 20.70 and 20.03 µs respectively
for the first two modes. Criterion estimated a 4.92% aggregate slowdown
and a 60-sample repeat estimated 4.37%. Both confidence intervals cross 5%.
Track the extra completion bookkeeping in future benchmarks. These timings
include client and transport work. A temporary counting allocator measured
55,000 allocations per 1,000 unobserved static requests on both revisions.
