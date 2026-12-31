# Desirable 7.3 candidate — Validation, guards and routing

An application should be able to reuse a rule across JSON, form and query
handlers without reading a body twice. The current [authentication
example](../../../examples/auth-stack/src/main.rs) checks the same credentials
in two handlers. Existing applications may rely on their own 400 responses,
so all new checks are explicit.

## Request contract

- Keep the current parsers and body limits. Add `validated_json`,
  `validated_form` and `validated_query` on Request. Each calls the existing
  parser once, then `Validate::validate(&self) -> desirable::Result<()>`
  once, returning the original typed value. A validated query is required.
  Use `validated_optional_query` to skip validation only for an absent query
  and `validated_param` for path newtypes implementing `FromStr`.
- Use `Error::validation(field, message)` for a client-safe 422. Both strings
  are static, so no raw input or serializer diagnostics are copied into
  the error. A custom renderer can match `Error::Validation` for JSON.
  This form returns the first failure. Leave database checks and authorization in
  application code. Keep existing parser errors at 400 and size limits at 413.
- Correct `InvalidParam.name` to carry the capture name on parse failure.
  Keep the default 400 body unchanged.

## Field rules

`Validation` chains nonblank text, Unicode scalar length, numeric ranges
and custom predicates including cross-field checks. Keep the first failure
per field in rule order, with stable static field, code and message strings.
Successful checks need no heap storage. `finish()` returns 422 with the
public text `validation failed` on any failure. `Error::validation_errors()`
exposes serializable details for both forms of validation and an empty list
for unrelated errors. Parsing still precedes rules. Missing required Serde
fields remain 400 unless the application supplies defaults.

## Routing contract

- `Router::methods` shares one scoped endpoint across selected methods,
  including extensions. Keep first occurrences in registration order,
  ignore empty lists and retain normal conflict checks across calls.
- Walk unique trie transitions directly. Resume the ordered search at the
  first ambiguity, including the current token and all previous capture
  ranges. Preserve greedy suffix ties, literal precedence, method probes,
  mount shadowing and byte offsets. Keep one parameter inline if the
  allocation benchmark supports the tradeoff in request size.
- Verify prefix and scope application, HEAD fallback, explicit Allow values,
  method listing and conflicts. Run the differential oracle and allocation
  budgets, then compare five runs of the allocations benchmark.

## Middleware contract

- `guard` adapts a synchronous, borrowing request check to middleware.
  It can inspect path parameters, headers, extensions and query values.
  Rejections use the active error renderer and pass back through outer
  response middleware. The downstream handler runs once on success only.
- `RequireContentType::json()` accepts application/json and nonempty
  application subtypes with a +json suffix. `form()` accepts
  application/x-www-form-urlencoded. Require one unambiguous field, parse
  parameters and compare case-insensitively. Reject missing, duplicate,
  malformed and wrong types with 415. No sniffing, body buffering or charset
  conversion. Apply via `Router::scope` to avoid filtering unrelated routes.
- Preserve existing permissive parsers, middleware ordering, global and
  router-local renderers, and default features. No new dependencies, handler
  macros, caching of request bodies or automatic schema discovery.

## Acceptance

Exercise the existing permissive paths alongside the opt-in helpers. Cover
valid data, Unicode, whitespace, range boundaries, ordered field errors,
missing fields and queries, invalid types, cross-field failures,
body limits, field privacy, duplicate headers, scoped fallbacks, nested
renderers and outer response headers. Use real sockets for media-type and
body behavior. Run default and all-feature tests, Clippy, formatting and
the README doctests. Route-method metrics stay deferred as described in
the [original 7.x plan](2026-12-28-desirable-v7.x-design.md).

## Local routing measurements

Measured on an Apple M1 Pro, macOS arm64, rustc 1.101.0. The baseline
was 7.2.0 (`0600439`) with the initial validation and guard changes,
before changing the matcher, parameter storage and method registration.
Both runs used the same [allocation harness](../../../benches/allocations.rs),
release profile and default features. Run this from the repository root
on each revision and take the median of the five per-operation averages.

```sh
for i in 1 2 3 4 5; do cargo bench --bench allocations || exit 1; done
```

The first three rows run 20,000 probes per sample. The next three run
10,000 matches each. The static probe exercises the trie directly.
Normal static dispatch also has a separate exact-match map.

| Matcher input | Before ns | After ns | Allocations before → after | Requested bytes before → after |
| --- | ---: | ---: | ---: | ---: |
| Probe `/health` | 180.0 | 66.3 | 0 → 0 | 0 → 0 |
| Probe `/items/42` | 353.2 | 100.4 | 0 → 0 | 0 → 0 |
| Miss `/missing` | 107.5 | 58.1 | 0 → 0 | 0 → 0 |
| `/items/42` | 429.3 | 145.8 | 2 → 1 | 82 → 2 |
| `/teams/acme/items/42` | 859.1 | 324.4 | 3 → 3 | 86 → 86 |
| `/files/a/b/c` | 755.9 | 214.9 | 2 → 1 | 85 → 5 |

Keeping one parameter inline increases the size of values carrying
`Params`. Across 200 in-memory TestClient requests per sample, requested
bytes per plain request rose from 60,365 to 60,557 with 52 allocations.
For `/items/42` the allocation count fell from 54 to 53 and requested
bytes rose from 60,450 to 60,562. The metrics cases requested 240–256
additional bytes each. These figures count allocation requests across
the harness, including client and server, and do not measure peak memory.
Plain and single-parameter service times were around 33 µs in both
versions. No network throughput or ambiguous-path speedup is inferred.

[Allocation budgets](../../../tests/performance_budgets.rs) enforce the
capture and probe counts. The [differential suite](../../../tests/route_oracle/differential.rs)
checks ambiguous paths against the legacy matcher.

## Dispatch and middleware follow-up

- A scoped observer must receive the matched template and final rendered
  status even when it is the only middleware. Check errors, panic cleanup,
  trace echo, merged routes and unrelated requests. Keep one completion
  boundary per request and preserve cancellation and tracing semantics.
- Reduce the amount of request state stored across awaits. Keep public
  middleware and endpoint signatures, lazy dispatch and panic containment.
  Reuse the peer address across mounts. Build the 405 Allow header in one
  buffer and preserve extension methods, ordering and custom 405 handlers.
- Share one borrowed segmentation across router-level body, timeout and
  quota rules before middleware runs. Keep up to eight nonempty segments
  inline. Longer paths may allocate once. Never reuse segments across
  middleware calls, URI rewrites or mount boundaries. Preserve the exact
  source string in rate-limit keys and the last-wins rule for ties.
- Compare five runs of the allocation and loopback routing benchmarks
  with the same harness before and after. Verify allocation budgets, policy
  selection equivalence and the isolated routing oracle.

### Dispatch results

The baseline for this second comparison includes the matcher and inline
parameter work above. Both versions used the same expanded allocation
harness, Rust toolchain and host. The scope-only regression tests failed
on the baseline with an `<unknown>` label and a missing 500 observation.
The fix remembers middleware attached to registered endpoints. Trees
with no middleware skip completion tracking, including nested trees.
A router with any scoped middleware still prepares completion tracking
for the whole tree, even when a particular route is outside the scope.

Run the following at the repository root on each version. For comparing
network timings, also alternate the two compiled routing binaries five
times on the same machine, running the baseline first in each pair.

```sh
for bench in allocations routing; do
  for i in 1 2 3 4 5; do
    cargo bench --bench "$bench" || exit 1
  done
done
```

The [routing harness](../../../benches/routing.rs) uses one HTTP/1.1
loopback connection, 100 warmups and 2,000 measured requests per case.
The table reports medians of the five alternating runs for the 1,000-route
configuration with 16 mounts and no middleware. Allocation figures cover
both ends of the connection. Each cell shows before → after.

| Case | Allocations/request | Requested bytes/request | p50 µs | p99 µs | Requests/s |
| --- | ---: | ---: | ---: | ---: | ---: |
| Static | 26 → 22 | 22,853 → 20,517 | 32.50 → 31.71 | 63.67 → 52.96 | 29,524 → 30,846 |
| Parameter | 27 → 23 | 23,130 → 20,794 | 32.79 → 32.04 | 63.67 → 53.58 | 29,115 → 30,331 |
| 404 | 26 → 22 | 23,132 → 20,796 | 33.17 → 32.67 | 60.75 → 55.83 | 28,847 → 29,308 |
| 405 | 31 → 26 | 23,270 → 21,187 | 33.71 → 33.42 | 63.25 → 62.08 | 28,474 → 28,927 |
| Overlap | 29 → 25 | 23,774 → 21,438 | 33.29 → 32.88 | 61.50 → 56.17 | 29,189 → 28,921 |
| Fallback | 29 → 25 | 23,491 → 21,155 | 32.58 → 32.25 | 53.42 → 54.00 | 29,954 → 30,237 |
| Nested | 35 → 27 | 26,005 → 22,165 | 34.25 → 34.33 | 56.54 → 63.96 | 27,838 → 27,909 |

Allocation counts and requested bytes repeated across both run orders.
Timing was more variable. Nested p99 rose in the alternating test and
was nearly unchanged in separate batches (68.38 → 68.04 µs). Overlap
throughput also varied in direction. These measurements support a
reduction in allocation work. They do not establish a general latency
or throughput improvement.

The allocation harness measures each policy path 20,000 times per run
against `/teams/:team/*/items/:id`. Median time on `/teams/acme/items/42`
fell from 130.2 to 84.6 ns, with zero allocations after the change.
The deeper `/teams/acme/a/b/c/d/e/f/g/h/items/42` fell from 288.7 to
224.9 ns and retained one 192-byte allocation. In the separate TestClient
cases, a plain request still made 52 allocations with 1,680 fewer bytes
requested. Selecting all three router overrides on `/items/42` reduced
allocations from 61 to 57 and requested bytes from 61,018 to 59,210.
The latter case measures override selection without executing limiters.
