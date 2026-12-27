# Desirable 7.x design and delivery plan

**Proposed 2026-12-28** · [Roadmap](../../../ROADMAP.md#release-plan) ·
[7.0 migration](../../migration-7.md) · [Compatibility policy](../../upgrading.md)

A 7.0 application should be able to take a patch without changing its
handlers. For longer-term work, consider two workloads. An SSE subscription
may outlive its handler by hours. A short request can split the same path
once per configured limit rule. These need different tests and controls.

Only the two runtime fixes in the patch below are already on `main`.
All later APIs, names and budgets are proposals. The sequence indicates
priority, with no calendar commitment or reserved version numbers.

## 7.0.1 — Protect existing applications

**Ship independently of feature work.** Review the delta from `v7.0.0`,
including `f564e7c`. Give the release an upgrade note covering both changes.

| Case | Expected result | Verification still needed before release |
| --- | --- | --- |
| A client splits Cookie fields | Request, session and CSRF lookups scan fields in order. The first matching pair wins and base64 padding survives. | Add an HTTP/2 socket case with an unrelated first field, a signed cookie in the next field and a later duplicate. Check the authenticated identity and the CSRF success and rejection paths. |
| A response producer sends empty chunks or one large chunk | Empty chunks preserve the stream. Input work per poll and data per output frame are capped at 64 KiB. | Extend socket coverage with a delayed producer, client disconnect and upstream failure. Successful payloads must decode byte for byte. An upstream error must terminate the stream without a valid completion trailer. |
| A path override contains a middle wildcard | `/api/pay/*/notify` already matches zero or more intermediate segments. | Correct the conflicting final-wildcard-only rustdoc in the router and middleware. Pin zero, one and multiple segments in public tests. Keep parser and precedence unchanged. |

Start with [request helpers](../../../tests/request_helpers.rs),
[session lifetime](../../../tests/session_lifetime.rs), [CSRF](../../../tests/security.rs),
[compression](../../../tests/compression.rs) and the
[private gzip tests](../../../src/middleware/compression.rs). Keep the 1 MiB
seeded input case. Its pending-output assertion measures bytes left after
handing off a frame. The caller's input allocation, encoder state and socket
buffers are outside that measurement.

Before tagging, synchronize all four tracked workspace lockfiles and run
the [release checks](../../../AGENTS.md). Keep the ignored root lockfile local.

## 7.1 — Limit active HTTP response streams

**Decision to validate.** An application with one pool slot and an open
SSE feed should be able to reject a second subscription before starting its
producer. Today [ConcurrencyLimit](../../../src/middleware/concurrency_limit.rs)
releases the slot at response creation. The existing
[HTTP/2 handoff test](../../../tests/concurrency.rs) protects that default.

### Proposed contract

Add a consuming builder method `ConcurrencyLimit::hold_for_streaming_body()`.
Install it with `Router::scope` around resource-intensive routes. A separate
pool can protect ordinary handlers. Clones share capacity, and the existing
skip rules, rejection renderer and retry hint apply to both modes.

| Event | Default mode | Opt-in mode |
| --- | --- | --- |
| Admitted request | Acquire before downstream execution | Same |
| Pool exhausted | Immediate 503 with configured Retry-After and no-store | Same, no producer started |
| Full response, HEAD, bodyless status or upgrade | Release at handoff | Same |
| Streaming response, including SSE or file transfer | Release at handoff | Transfer the existing permit into the response body |
| Handler failure, cancellation, unwind or timeout | Release when the future ends | Same |
| End of stream, body error, reset or drop | No permit held | Release exactly once, including bodies never polled |

Use an owned semaphore permit only on the opt-in path. Wrap the existing
`Body::Streaming` payload privately, forward data and trailers, and preserve
`size_hint` and `is_end_stream`. A body known to be finished at handoff
needs no guard. Cover end-of-stream signalled on the last frame as well as
a later EOF. The lifetime ends at the wrapped body boundary. Network
delivery, detached producer tasks and upgraded WebSocket connections have
separate lifetimes. Existing HTTP latency metrics still end at handoff.

### Delivery and acceptance

1. Add paired default and opt-in socket tests before implementing the guard.
   With capacity one, keep a body open, check a second request and confirm a
   health route outside the scope stays live. Assert the handler call count.
2. Exercise HTTP/1.1 disconnect and HTTP/2 stream reset on a shared connection.
   After server-side drop, the next request must succeed. Use notifications
   to coordinate the test and a deadline to detect leaked permits.
3. Cover empty bodies, trailers, errors, timeout, HEAD, 204, 304 and upgrades.
   With compression enabled, test both middleware orders. Document that
   a limiter outside compression wraps the encoded stream.
4. Add a bounded SSE example to [deployment guidance](../../deployment.md).
   Extend the existing soak with a saturated stream scope and verify recovery
   during shutdown. Keep default handoff and allocation tests green.

If a scoped example cannot demonstrate a benefit over the current handler
limit, defer the builder. Never extend slot lifetimes by default.

## 7.2 — Reduce the cost of per-path limits

[Pattern::matches](../../../src/middleware/path_rule.rs) currently collects
path segments into a fresh vector for each candidate. A single dispatch can
select body, timeout and rate policies, then check middleware exclusions.
The first optimization is local to one rule selection.

### Baseline and acceptance

On `0e45e04` with rustc 1.101.0, `aarch64-apple-darwin`, an early match
and a miss had the same allocation counts. Each cell below is per call to
`PathRules::select`, averaged over 1,000 calls. The counter measures bytes
requested from the allocator, excluding setup and the rest of HTTP dispatch.

| Candidate rules | Allocation calls | Bytes requested |
| ---: | ---: | ---: |
| 0 | 0 | 0 |
| 1 | 1 | 64 |
| 16 | 16 | 1,024 |
| 128 | 128 | 8,192 |

Reproduce from the repository root using the existing allocation counter.
The last two output columns are totals over the 1,000 calls.

```sh
(
  set -eu
  out=$(mktemp -d)
  trap 'rm -f "$out/probe.rs" "$out/probe"; rmdir "$out"' EXIT
  {
    sed -n '/^use std::/p; /^#\[derive(Clone, Copy, Default)\]/,/^static ALLOCATOR:/p' tests/performance_budgets.rs
    printf '#[path = "%s/src/middleware/path_rule.rs"] mod policy;\n' "$PWD"
    cat <<'RS'
fn main() {
  for n in [0, 1, 16, 128] {
    let mut rules = policy::PathRules::default();
    for i in 0..n { rules.insert(&format!("/api/{i}/:id"), i); }
    for path in ["/api/0/42", "/api/miss/42"] {
      let (_, counts) = measure(|| {
        for _ in 0..1000 { black_box(rules.select(black_box(path))); }
      });
      println!("{n} {path} {} {}", counts.calls, counts.bytes);
    }
  }
}
RS
  } > "$out/probe.rs"
  rustc --edition=2024 -O -A dead_code "$out/probe.rs" -o "$out/probe"
  "$out/probe"
)
```

1. Extend the baseline with late hits and wildcard backtracking. Use the
   same paths and toolchain on both revisions. For the three-segment probe
   above target at most one allocation per selection, including 128 rules.
2. Split the path once per nonempty rule set and pass borrowed segments to
   candidate matchers. Keep the empty case allocation-free. Reuse across
   different middleware only if the path and mount context are unchanged.
3. Compare the winning source pattern **and** value against the 7.0 behavior.
   Rate-limit keys include the source pattern, so changing it can silently
   reset or merge quotas. Keep existing namespace strings byte-identical.
4. Extend [allocation budgets](../../../tests/performance_budgets.rs) and
   [middleware measurements](../../../benches/middleware_overhead.rs).
   For a fixed path, allocations for segmentation must stay constant as
   candidates rise from 1 to 128. Report elapsed-time distributions separately.
   If measurement shows no useful gain, retain the tests and drop the rewrite.

### Matching contracts to preserve

| Consumer | Input and wildcard | Winning rule |
| --- | --- | --- |
| Middleware overrides and exclusions | Nonempty URL segments. `:name` matches one, `*` may span zero or more segments anywhere. | No wildcard first, then more literal bytes, then later registration |
| [Static cache rules](../../../src/fs.rs) | Relative served filename after index or SPA fallback. A star can occur within a filename and span slashes. | Exact first, then more literal characters, then later registration |
| Router dispatch | Request method and path, with separate route and mount matching | Preserve the [route contract](../../../tests/route_contract.rs) and isolated differential suite |

Include repeated slashes, percent-encoded segments, Unicode literals, ties,
prefixed routers, merged policies and nested mounts. A path rewritten by
middleware must never reuse segments from a previous URI. Leave the cache
grammar and routing index untouched. A compatible internal win may ship
earlier in a patch without waiting for a dedicated minor release.

## 7.3 — Distinguish methods in route metrics, if needed

**Entry criterion.** Obtain an application query that current route totals
and structured logs cannot answer economically. One candidate is the 5xx
ratio of POST versus GET on the same registered template. Keep this item
deferred if there is no such query.

- Add an opt-in method breakdown with a separate snapshot type and new
  Prometheus counter families. Preserve existing [Metrics](../../../src/middleware/metrics.rs)
  output and public `RouteSnapshot` struct literals. Do not multiply the
  existing histogram series for a query that only needs counters.
- Capture the method at metrics entry. HEAD stays HEAD even when served by
  GET. Normalize extension methods to one `OTHER` value. Use the final route
  template or reserved fallback from [Completion](../../../src/middleware/completion.rs).
  Never use raw paths, query strings, request IDs or arbitrary method tokens.
- Budget at most 1,024 distinct route-method pairs plus one shared overflow
  row **per registry**. With one requests counter and five response classes
  per row, the maximum is 6,150 additional series. Count cancellations as
  arrivals only. Keep the existing aggregate and route-only budgets independent.
- Verify opt-out output against a 7.0 fixture. Exercise nested routes, 404,
  405, rendered errors, cancellation and more than 1,024 distinct pairs.
  Check that pair totals including overflow reconcile with aggregate arrivals
  after all requests finish. Publish a working query and scrape-size comparison.

## Compatibility and release decisions

Each candidate is reviewed against its previous stable tag, with the
[7.0 API decisions](2026-12-25-desirable-v7.0-design.md) as the long-term
baseline. Keep Rust 1.88, edition 2024, existing feature defaults and the
signed session fixtures. No proposal requires a new default dependency.
Use the [repository release sequence](../../../ROADMAP.md#release-process)
and the [CI matrix](../../../.github/workflows/rust.yml). Record the actual
checks and upgrade notes for each version when it is prepared.

Keep `Body::Full` and `Body::Streaming` usable by downstream pattern matches.
Hiding public variants or reinterpreting existing patterns would need a
separate major-version decision and migration evidence. HTTP/3, Tower
interop, handler macros and built-in authentication remain outside this
plan under the [existing scope decisions](../../../ROADMAP.md#settled-decisions).
