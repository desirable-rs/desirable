# Desirable 4.4 — Routing contracts and measurement

Keep the existing engine, public parameter type and registration grammar.
Freeze precedence over registration permutations, mounts, shadowed captures,
encoded data, UTF-8, HEAD and Allow. HTTP tests use wire-encoded paths.
Exercise raw UTF-8 directly at the matcher boundary.

Measure requests over a persistent loopback HTTP/1.1 connection on a dedicated
current-thread runtime. Include client and server allocation calls and requested
bytes, warm connections before sampling and validate status and response data.
Record hit, miss, method mismatch and nested workloads. Keep candidate adapters
in disposable copies outside the production build. Measure common syntax only.

Avoid building parameter maps for losing mounts and avoid probing a failed
method twice. Preserve middleware-visible original paths and revalidate the
prefix after middleware may have rewritten the URI. No new default dependencies.
Require the full feature matrix, Rust 1.88, advisory, API and packaging checks.

## Results

Run from the repository root with Cargo and Python 3.

```sh
cargo bench --bench routing
python3 docs/experiments/compare_dispatch.py > /tmp/dispatch.csv
```

Each case uses 100 warmups and 2,000 sequential requests at 10, 100 and
1,000 dynamic routes. Counts include the client and server. Requested bytes
include reallocations and do not measure peak or retained memory.

The same benchmark ran before editing the 4.3 router and again after the
4.4 changes. Results below use 1,000 routes. The nested request selects the
last of 16 mounts sharing a prefix.

| Case | Allocation calls before → after | Requested bytes before → after | p50 µs before → after |
| --- | ---: | ---: | ---: |
| Static | 31 → 31 | 23078 → 23078 | 35.8 → 42.9 |
| Dynamic | 48 → 48 | 24471 → 24471 | 42.0 → 50.9 |
| 404 | 62 → 39 | 25553 → 23695 | 41.3 → 43.7 |
| 405 | 70 → 54 | 26189 → 24653 | 44.7 → 44.1 |
| Nested | 146 → 61 | 41492 → 27728 | 44.3 → 44.3 |

A separate run used disposable builds of the optimized router. Each cell
reports allocation calls per request and p50 in µs at 1,000 routes.

| Case | Current | Segment index | matchit 0.9.2 |
| --- | ---: | ---: | ---: |
| Static | 31 / 43.0 | 31 / 43.0 | 31 / 42.8 |
| Dynamic | 48 / 43.4 | 35 / 43.1 | 34 / 45.6 |
| 404 | 39 / 43.7 | 32 / 43.6 | 32 / 45.0 |
| 405 | 54 / 43.8 | 38 / 44.2 | 37 / 46.8 |
| Nested | 61 / 42.3 | 45 / 44.1 | 44 / 47.4 |

Allocation counts repeated across runs. Static and dynamic medians rose
in the first comparison, and the unchanged dynamic lookup varied by 7.5 µs
between optimized runs. These single runs cannot establish a speedup.
Repeat under controlled load before drawing latency conclusions. Candidate
adapters cover only the benchmark grammar. The five compatibility gaps in
the [dependency review](../../dependency-review-4.2.md) still need separate
validation before selecting a replacement.
