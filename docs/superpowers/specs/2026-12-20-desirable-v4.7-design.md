# Desirable 4.7 — Matcher hardening

Keep the 4.x API, grammar, registration order and Params type. Exercise
generated overlapping patterns against the 0.3.1 oracle with replayable
seeds and bounded inputs. Check both method probes and handler captures.
Keep long ambiguous paths away from the legacy oracle.

Measure the same HTTP mix over persistent, independent connections before
and after optimizing. Include route precedence, per-client captures, greedy
splits, misses, HEAD and 405. Use bounded timeouts so a stalled client fails
the run. Report registration, allocations, throughput and p99 separately.
Do not make CI depend on machine-specific throughput. No new dependency.

## Implementation

Trie literal nodes have one incoming edge. Only parameter and wildcard nodes
can be reached from both their parent and their self edge on the same token.
Keep the first arrival for such nodes. For up to four active states, scan
the existing output buffer (at most three edges per input state). Above that
threshold use the existing hash set to avoid quadratic membership checks.
This changes only lookup scratch space. The table and registration are unchanged.

## Reproduction

```sh
cargo test --lib generated_routes_match_legacy_dispatch
DESIRABLE_ROUTE_SEED=42 cargo test --lib generated_routes_match_legacy_dispatch
DESIRABLE_ROUTE_LAST_SEED=4095 cargo test --lib generated_routes_match_legacy_dispatch
cargo test --test routing_load
cargo bench --bench routing
cargo bench --bench routing_load
```

The normal test covers seeds 0 through 255. The longer local run used 0
through 4095, each with 12 registrations and 24 paths. All 98,304 comparisons
agreed on handler ID, full capture map and method-probe presence. Reuse the
same rand version and architecture for SmallRng seed replay. The generated
cases include anonymous captures, duplicate names, mixed separators, Unicode,
encoded slashes and competing tails. This is randomized differential testing
with bounded inputs. It does not cover arbitrary HTTP byte streams.

## Mixed HTTP/1.1 load

The integration test and benchmark share a loopback workload. Each client
uses one persistent TCP connection with one outstanding request. Cases rotate
through a competing literal prefix, parameter fallback, a greedy wildcard
with dotted filename, HEAD, POST returning 405 and a missing path. We check
response status, successful bodies, HEAD suppression and Allow. The test
runs 16 clients on four Tokio workers. The benchmark uses the same runtime
size, with a barrier after 24 warmups and 1,200 timed requests per client.

For comparison, build the same benchmark in a disposable copy with
`src/router/matcher/index.rs` from v4.6.0. Run the binaries in old, new,
new, old order. Each invocation runs three rounds. The table shows medians
of six samples per configuration on Apple Silicon, with old → new values.
Percentiles are per-round percentiles. Each version completed 885,600 timed
requests across those runs. Setup and shutdown are excluded.

| Generated routes | Clients | Requests/s | p50 µs | p99 µs |
| ---: | ---: | ---: | ---: | ---: |
| 10 | 1 | 22631 → 23231 | 41 → 40 | 90 → 79 |
| 10 | 8 | 56354 → 56774 | 136 → 135 | 244 → 248 |
| 10 | 32 | 67240 → 67830 | 471 → 468 | 700 → 690 |
| 100 | 1 | 22958 → 23251 | 40 → 40 | 87 → 81 |
| 100 | 8 | 57077 → 56688 | 135 → 136 | 236 → 242 |
| 100 | 32 | 67142 → 66427 | 470 → 473 | 711 → 758 |
| 1000 | 1 | 22696 → 23002 | 41 → 40 | 84 → 88 |
| 1000 | 8 | 56630 → 57080 | 136 → 136 | 242 → 236 |
| 1000 | 32 | 65195 → 66957 | 473 → 472 | 799 → 712 |

At 32 clients, p99 improved for 1,000 routes and rose for 100 routes.
Throughput differences were within 3% across the nine configurations.
These short synthetic runs do not establish a general speedup.

The separate single-connection allocator benchmark measured 38 → 37 calls
and 24,445 → 24,401 requested bytes on the overlapping hit with 1,000 routes.
The other six cases retained their allocation counts. These counts include
both the client and server. The 1,000-route table retained 826,180 bytes
in both runs. An initial sequential timing comparison showed large swings
even for static hits, so the timing table uses the paired runs above.
