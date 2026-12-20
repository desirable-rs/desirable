# Desirable 5.2 — Route diagnostics and representation selection

Ship the previously proposed 5.2, 5.3 and 5.4 milestones together. The
[conflict design](2026-12-20-desirable-v5.2-design.md) governs diagnostics.
Use shared pattern tokens, keep static paths exact, compare registrations
within one router and report zero-based positions in routes() order.

Response::vary(HeaderName) appends a field only when absent across all Vary
values. Preserve wildcard, opaque values and existing CORS field boundaries.
Compression keeps its combined form for valid fields. Header handling follows
[RFC 9110 §12.5.5](https://www.rfc-editor.org/rfc/rfc9110.html#section-12.5.5).

Request::preferred_media_type returns a borrowed concrete offer. Match all
Accept lines using [RFC 9110 §12.5.1](https://www.rfc-editor.org/rfc/rfc9110.html#section-12.5.1).
Missing Accept allows the first valid offer. Present but empty or entirely
invalid fields select nothing. Skip malformed ranges, treating malformed
weights on identifiable ranges as zero. More specific ranges take precedence
for each offer. Matching parameters increase specificity. Duplicate ties take
the lowest weight, then highest effective weight across offers wins, with
offer order breaking ties. Match charset case-insensitively and preserve
other parameter values. Do not infer suffix wildcards. Application code
selects a fallback or 406 and adds Vary even on refusal.

No new dependency or default response policy. Exercise both JSON/HTML and
JSON/text examples, all header combinations, merged and nested routing,
HEAD, 304, refusal, CORS with compression in both orders and 4.x differential
tests. Measure diagnostics separately from registration and request handling.

## Usage and verification

The [composition demo](../../../examples/composition/src/main.rs) offers
JSON first for both endpoints. A browser can select HTML on an item and
a command-line client can request plain text for the ping counter. With
`Accept: application/json;q=0, */*;q=1`, the specific exclusion wins and the
second offer is selected. The example returns 406 when all offers are refused.
Every negotiated response carries Vary, including the refusal. The cache
helper uses the normalized spelling of HeaderName. Field names compare
case-insensitively. The parser processes ranges incrementally and stores
the offered representations rather than the entire parsed Accept list.

```sh
cargo test --all-features --test negotiation --test route_conflicts
cargo test --manifest-path examples/composition/Cargo.toml
cargo bench --bench benchmarks -- route_conflicts --warm-up-time 1 --measurement-time 2 --sample-size 20
cargo bench --bench routing
```

On Apple Silicon, one diagnostic query over 10, 100 and 1,000 distinct
dynamic registrations plus one duplicate took approximately 7.3 µs,
67 µs and 783 µs respectively (Criterion estimates, 20 samples each).
The query allocates temporary grouping data only when requested.
The separate 1,000-route HTTP loopback run used 34 allocation calls
for a dynamic hit, 32 for a miss and 37 for a method mismatch, counting
both endpoints. Retained router heap was 826,180 bytes. Those counts
match the earlier routing measurements. The query benchmark excludes
registration and the request benchmark does not run diagnostics.
