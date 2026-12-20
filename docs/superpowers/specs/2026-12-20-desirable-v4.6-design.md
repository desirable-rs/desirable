# Desirable 4.6 — Framework-owned dynamic routing

Replace dynamic lookup and method probing behind the private Matcher. Keep
the public route_recognizer::Params type, static map, mount dispatch, route
labels, method fallback and trailing slash handling. No runtime fallback to
the old engine. Use its Router only as a test oracle and benchmark control.

Compile slash and dot boundaries into an ordered segment trie. Capture
names live at accepting nodes so equivalent registrations replace their
handler and names together. Rank by literal, parameter and wildcard counts.
For ties keep the earliest viable branch, including shared prefixes created
by other routes. Visit greedy continuations first. Deduplicate active nodes
at each input position to bound ambiguous paths without recursive descent.
Borrow byte ranges until the winner is known. Method probes skip captures.

Check ordered pairs and triples against 0.3.1, repeated delimiters, UTF-8,
nested tails, long misses, route metrics, HEAD and Allow over HTTP. Measure
retained bytes and dispatch against the previous engine before release.

## Compatibility evidence

The earlier segment prototype sorted equally specific patterns by their
registration ID. That failed on 16 of 10,140 ordered-pair cases. The new
index assigns IDs to trie branches. For example, registering `/a/x/other`
before `/a/:id/end` and `/a/x/:id` establishes the literal branch first.
The last handler wins for `/a/x/end` with `id=end`. Re-registering an
identical shape changes only the accepting route and capture names.

During lookup each input token advances an ordered set of states. Continuing
a capture is a self edge created before its suffix edges. When two histories
reach the same node at the same offset, every possible suffix is identical,
so only the earlier history can win. The active set is bounded by the node
count. Competing histories can copy capture ranges, but no path strings
are copied until acceptance. Nodes are stored in a flat vector so neither
matching nor dropping a deeply nested table needs recursive traversal.

Run `cargo test --lib router::matcher` and `cargo test --test route_contract`.
The differential tests compare handler ID, all parameters and method probe
results against 0.3.1. They cover 448 original cases, 10,140 ordered pairs
and 131,820 ordered triples with zero differences. A further 3,456 checks
rotate 36 competing routes over 96 paths. Additional tests cover separator
runs, UTF-8 literals, greedy splits and a 2,048-segment path.
The comparisons sample the grammar and cannot prove equivalence for all inputs.

## Measurements

Run `python3 docs/experiments/compare_dispatch.py > /tmp/dispatch.csv`.
The script now uses the shipped trie as current, the 4.5 adapter as legacy
and matchit as an experimental control. For the historical prototype
comparison use the script at tag v4.5.0. Neither control is compiled into
the framework. Each engine runs three times in rotating order with 100
warmups and 2,000 sequential loopback HTTP/1.1 requests per case. The
route count excludes fixed control routes and 16 mounted children. Build
time and retained requested heap bytes cover the complete router. Per-request
allocation calls include client and server. Results are medians on Apple
Silicon. Hit p99 is the median of three run percentiles.

| Routes | Engine | Build µs | Heap bytes | Hit calls | 404 calls | 405 calls | Hit req/s | Hit p99 µs |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | current | 75 | 48720 | 34 | 32 | 37 | 20519 | 105 |
| 10 | legacy | 79 | 77744 | 48 | 39 | 54 | 21924 | 90 |
| 10 | matchit | 72 | 60464 | 34 | 32 | 37 | 22194 | 90 |
| 100 | current | 124 | 128820 | 34 | 32 | 37 | 21674 | 93 |
| 100 | legacy | 137 | 185108 | 48 | 39 | 54 | 21588 | 94 |
| 100 | matchit | 142 | 167658 | 34 | 32 | 37 | 21953 | 94 |
| 1000 | current | 750 | 826180 | 34 | 32 | 37 | 22046 | 98 |
| 1000 | legacy | 830 | 1106072 | 48 | 39 | 54 | 21410 | 100 |
| 1000 | matchit | 1014 | 1226162 | 34 | 32 | 37 | 22006 | 91 |

The first state and first capture range are stored inline. Extra states and
ranges spill into vectors on demand. Compared with the initial trie at 1,000
routes, allocation calls fell from 37 to 34 on hits, 34 to 32 on misses,
39 to 37 on method mismatches and 48 to 44 on nested requests.

Against the 4.5 engine at 1,000 routes the final trie used 25% fewer retained
bytes and took about 10% less time to build. Dynamic hit throughput was 3%
higher and nested throughput was 3% higher (21,732 vs 21,007 requests/s).
At 10 routes the dynamic hit rate was 6% lower and p99 increased from 90 to
105 µs. The earlier run also showed different relative throughput at 1,000
routes. These runs support lower allocation costs, with no consistent latency
or throughput advantage. The 4.7 workload review should include concurrent
traffic, small tables and profiles of capture branching.
