# Desirable 5.4.0 performance results

## Scope

The release changes the private representation of `Params`, shares route and
mount parameter names, keeps up to two matcher capture ranges inline, and
removes first-registration allocation from completion observations and logs.
Public APIs and default dependencies are unchanged.

The initial inline `Params` prototype kept one or two entries directly in the
request. It reduced matcher calls to one and two, but made `Params` 112 bytes
instead of 24. Requested bytes for a complete plain `TestClient` request rose
from 60,382 to 61,534 because the larger request appeared repeatedly in boxed
async state machines. The prototype was rejected.

The shipped representation is a 24-byte `Vec<Entry>`. The first insertion
reserves exactly two entries. Names are `Arc<str>` values shared with compiled
routes and mounts. This keeps complete-request bytes at the baseline while
removing parameter-name and tree-node allocations.

## Allocation report

Run:

```sh
cargo bench --bench allocations
```

The harness uses a const-initialized thread-local counting allocator and a
current-thread Tokio runtime. Each row is the same 5.3.0 and 5.4.0 workload.

| Case | Calls before | Calls after | Bytes before | Bytes after |
| --- | ---: | ---: | ---: | ---: |
| Static probe | 0 | 0 | 0 | 0 |
| Dynamic probe | 0 | 0 | 0 | 0 |
| Miss | 0 | 0 | 0 | 0 |
| One capture | 3 | 2 | 548 | 82 |
| Two captures | 6 | 3 | 620 | 86 |
| Wildcard | 3 | 2 | 553 | 85 |
| `TestClient` plain | 51.01 | 51.00 | 60,382.1 | 60,382.0 |
| `TestClient` parameter | 54.01 | 53.00 | 60,933.2 | 60,467.0 |
| `TestClient` aggregate metrics | 56.01 | 55.00 | 61,638.1 | 61,630.0 |
| `TestClient` route metrics | 56.01 | 55.00 | 61,638.1 | 61,630.0 |
| `TestClient` metrics 404 | not measured | 55.00 | not measured | 61,909.0 |

The small fraction in the baseline service counts came from task teardown
occasionally landing inside the final measurement window. The 5.4.0 runs
finished every connection task before reading the counter.

The new 404 case exercises the shared static `<not_found>` label and the
inline observation list. Its 55 calls match a successful observed request;
the extra requested bytes are the error response rather than observer
bookkeeping.

## End-to-end routing

Run:

```sh
cargo bench --bench routing
```

Each cell reports allocation calls per request over one persistent loopback
HTTP/1.1 connection. Counts include both client and server and are identical
at 10, 100, and 1,000 routes.

| Case | Calls before | Calls after | Bytes before | Bytes after |
| --- | ---: | ---: | ---: | ---: |
| Static | 31 | 31 | 23,078 | 23,198 |
| One capture | 34 | 33 | 23,885 | 23,539 |
| Miss | 32 | 31 | 23,373 | 23,461 |
| 405 | 37 | 36 | 23,519 | 23,599 |
| Overlap | 37 | 35 | 24,401 | 24,183 |
| Two-capture fallback | 37 | 34 | 24,219 | 23,804 |
| Nested | 42 | 40 | 26,988 | 26,174 |

Dynamic and fallback cases remove one to three allocation calls. The static
case keeps its call count and varies by 120 requested bytes; miss and 405 also
show small positive byte deltas despite one fewer call. Those layout effects
are recorded rather than hidden. Retained router bytes decreased from
48,720/128,820/826,180 to 47,819/127,019/815,379 for 10/100/1,000 routes.

Router build time and request latency vary with machine load. A quick
Criterion comparison of `service/*` reported no statistically significant
change (`p > 0.05` for all five cases), so this release makes no latency claim.

## Regression budget

`tests/performance_budgets.rs` compiles the production matcher and parameter
modules in isolation. Its allocator counts thread-locally, so parallel test
threads cannot contaminate a budget.

The test asserts zero allocations for static/dynamic probes and misses, two
for one capture, three for two captures, and two for a wildcard. It also
compares `Params` ordering, equality, replacement, and merge behavior against
`BTreeMap` over mixed updates. Wall-clock time is deliberately excluded from
CI assertions.
