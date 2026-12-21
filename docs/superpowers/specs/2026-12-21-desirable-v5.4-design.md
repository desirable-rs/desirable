# Desirable 5.4.0 performance design

## Theme

Measure the request path, remove avoidable allocations, and make the
allocation contract executable.

Version 5.3.0 closed resource-lifecycle gaps. Version 5.4.0 freezes new
feature work again and concentrates on the costs paid by ordinary successful
requests. The release adds no dependency, feature flag, or public API.

Timing results on one laptop are noisy and do not belong in CI assertions.
Allocation calls are deterministic on a fixed build and make a better
regression contract. Benchmarks still report timing for human comparison,
while tests enforce allocation counts.

## Baseline

`cargo bench --bench routing` on the 5.3.0 tree, with 2,000 samples after 100
warmups over one persistent HTTP/1.1 connection:

| Routes | Static | One capture | Two captures | Method miss | Nested |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | 31 | 34 | 37 | 37 | 42 |
| 100 | 31 | 34 | 37 | 37 | 42 |
| 1,000 | 31 | 34 | 37 | 37 | 42 |

Counts are allocation calls per request and include client, server, and
transport. The difference between static and dynamic requests is stable:
each captured parameter currently costs one parameter-name allocation, one
value allocation, and one `BTreeMap` node allocation. A single capture costs
three calls rather than one.

The middleware-chain benchmark already establishes that trait-object boxing
costs about 38 ns per layer on Apple Silicon. Removing it requires changing
the public `Middleware` and `Endpoint` signatures and their scoped dispatch
model. This release keeps that API.

## Parameter storage

`Params` keeps its public constructors, methods, indexing, sorted iteration,
equality, and owned `String` values. Its private representation changes from
`BTreeMap<String, String>` to a sorted `Vec<Entry>` with shared names:

- The first insertion reserves space for two entries. Most routes have one or
  two captures, so the second capture does not reallocate.
- Parameter names are `Arc<str>` values shared with compiled route and mount
  tables. `Params::insert(String, String)` converts its public input to the
  same representation.
- Matcher and mount captures clone shared route names and allocate only the
  captured value.
- `merge` keeps inner values for duplicate names and preserves ascending
  iteration.
- The matcher keeps up to two capture ranges inline; only routes with three
  or more captures allocate capture spill storage.

Route and mount compilation create one shared name per registered parameter.
Dispatch reuses it on every request. A one-parameter dynamic hit therefore
allocates one two-entry buffer and one captured value. A two-parameter hit
reuses that buffer and allocates only the second value. The collection buffer
is 80 requested bytes for two shared names and owned values.

An earlier prototype kept one or two entries inline and eliminated the
collection allocation. It made `Params` 112 bytes instead of 24 and increased
requested bytes on a complete plain request by about 1.1 KiB because the
larger request appeared repeatedly in boxed async state machines. That trade
was rejected. Keeping the 24-byte header and accepting one small collection
allocation produced lower total requested bytes.

## Completion observers

Requests with metrics or structured logging install one shared completion
boundary. The common case has one observation or one log, but the current
`Vec` allocates on the first registration.

`Pending` uses an inline first item plus spill storage for observations and
logs. Zero or one observer allocates no list storage. Multiple observers
still preserve registration and finish order.

The reserved fallback labels `<not_found>`, `<method_not_allowed>`, and
`<unknown>` use shared static `Arc<str>` values instead of allocating on every
request. Registered route templates remain shared per route. Combining a
mount prefix with a child template still allocates the combined label because
that string is request-specific.

## Benchmarks and budgets

Add `cargo bench --bench allocations`, a harness with a counting global
allocator. It reports allocation calls, requested bytes, and elapsed time for:

- static and dynamic matcher probes;
- zero-, one-, and two-capture recognition;
- a full in-memory HTTP request through `TestClient`;
- aggregate metrics, route metrics, and an observed 404.

All timing output is informational. The executable uses a current-thread
Tokio runtime so transport and handler work stay on the measured thread.

Add `tests/performance_budgets.rs` with a thread-local counting allocator, so
parallel test threads do not contaminate each other. The test compiles the
production matcher and parameter modules in isolation and asserts:

| Operation | Allocation-call budget |
| --- | ---: |
| Static route probe or miss | 0 |
| One-capture match | 2 per match: collection buffer plus value |
| Two-capture match | 3 per match: collection buffer plus two values |
| Parameter name shared by matcher | 0 name allocations |

The tests do not assert wall-clock time. The existing `routing` benchmark
remains the end-to-end allocation and latency report.

## Compatibility and verification

No public signature changes. `Params` iteration stays sorted, duplicate
insertion still replaces the previous value, nested and merged captures keep
their shadowing rules, and `Index<&str>` still returns the owned value string.

Before and after numbers use the same machine, benchmark binary, runtime, and
workload. The release records the comparison in a separate results document.
The full test matrix, Clippy, formatting, rustdoc, MSRV, examples, routing
oracle, and package checks remain required.
