# Dependency review after 4.2.0

2026-12-20 · [baseline cfce0f0](https://github.com/desirable-rs/desirable/tree/v4.2.0)

## Decision

Keep the public router, isolate its dynamic matcher, and evaluate a private
replacement. Keep the existing backend in 4.x until compatibility is measured.
Prefer a maintained matcher if it can represent the supported grammar without
a second matching engine. If full syntax compatibility is required, prototype
a small framework-owned matcher. A public router rewrite would duplicate
working dispatch, scope and middleware logic.

## Maintenance signals

Inspected the local all-feature Cargo resolution including development and
target-specific packages. The 30 direct normal dependencies (including optional
features) and two development dependencies map to 28 GitHub repositories.
None were archived at review time. Of 207 resolved external package entries,
33 had no release in the cached registry index since 2025-01-01. These include
three direct packages. The older entries mapped to 27 repositories, none
archived. The cutoff is a triage heuristic. A repository push can be unrelated
to a release. Absence of activity alone cannot establish abandonment.

| Dependency | Registry and GitHub observations | Recommendation |
| --- | --- | --- |
| [route-recognizer](https://github.com/http-rs/route-recognizer) | [0.3.1](https://crates.io/crates/route-recognizer/0.3.1) released 2021-10-25, last push 2022-06-24 | Highest priority. Isolate the matcher and freeze behavior before migrating. |
| [serde_urlencoded](https://github.com/nox/serde_urlencoded) | [0.7.1](https://crates.io/crates/serde_urlencoded/0.7.1) released 2022-01-17, last push 2024-08-13 | Keep current form and query semantics. Compare [serde_html_form](https://docs.rs/serde_html_form/latest/serde_html_form/) if repeated keys are needed. Test empty optional numbers, duplicate scalars, sequences, plus signs, percent decoding and 400 mapping. Its sequence and empty-value behavior differs. Avoid writing a Serde deserializer. |
| [mime_guess](https://github.com/abonander/mime_guess) | [2.0.5](https://crates.io/crates/mime_guess/2.0.5) released 2024-06-29, last push 2025-09-12 | Optional fallback after the built-in table. Keep it isolated. Add common omissions locally with fixtures. Avoid owning a second complete MIME database. |
| [multer](https://github.com/rwf2/multer) | Stable 3.1.0 dates to 2024, [4.0.0-rc.1](https://crates.io/crates/multer/4.0.0-rc.1) appeared 2026-11-24 | Active release work. Wait for stable. Check public MultipartField and Error::Multipart types, streaming limits and MSRV before a major upgrade. |

The other 28 direct packages have recent releases in this index. For indirect
dependencies, update the owning dependency first. For example, cast enters via
Criterion, fnv via h2, and untrusted via rustls/ring. Keep TLS and cryptographic
primitives upstream. The [release audit](https://github.com/desirable-rs/desirable/actions/runs/50603857367)
and local offline cargo-deny advisory check passed. These checks cover known
advisories and do not certify ongoing maintenance.

Repeat with `cargo metadata --all-features --format-version 1`, direct edges
from the root node, registry release dates and GitHub archived/pushed_at
metadata. Use `cargo tree --all-features -i NAME` to confirm ownership.
Recheck quarterly or on archive, advisory, compatibility issue or blocked upgrade.

## Routing experiment

[Router](../src/router.rs) owns method dispatch, static fast paths, merged
and nested scopes, HEAD fallback, 405 generation and trailing slash handling.
[Request](../src/request.rs) exposes route_recognizer::Params in both the public
params field and params() return type. Replacing that concrete type is a major
change even if similarly named methods remain. A type alias to the existing
type still requires the old dependency.

The [standalone probe](experiments/route_matchers.rs) compares
[route-recognizer 0.3.1](https://docs.rs/route-recognizer/0.3.1/route_recognizer/)
and [matchit 0.9.2](https://docs.rs/matchit/0.9.2/matchit/) without modifying
the project manifest. It produced identical output on the local stable compiler
and Rust 1.88. Eight of thirteen hand-translated cases agreed, including
simple parameters, terminal named tails, encoded separators and empty tails.
Five differences need explicit policy.

| Existing pattern | Current behavior | Translated matchit result |
| --- | --- | --- |
| `/a/*b/c` | Captures `x/y` from `/a/x/y/c` | Rejects a nonterminal catch-all |
| `/file/:stem.:ext` | Captures both parts of index.html | Rejects two parameters in one segment |
| `/a/*` | No named capture | Synthetic name needs filtering |
| `/teams/:id/:id` | Last value wins | Returns two captures |
| `/u/:id` then `/u/:key` | Second registration wins in the dynamic matcher | Rejects conflicting pattern |

Run from the repository root in a disposable directory.

```sh
probe=$(mktemp -d)
cargo new --quiet --edition 2024 --name compare_routes "$probe/probe"
cp docs/experiments/route_matchers.rs "$probe/probe/src/main.rs"
printf '\nroute-recognizer = "=0.3.1"\nmatchit = "=0.9.2"\n' >> "$probe/probe/Cargo.toml"
cargo +1.88.0 run --quiet --manifest-path "$probe/probe/Cargo.toml"
```

This tests the engines directly. It does not measure framework performance
or how frequently applications rely on each syntax.

## Migration gates

1. **4.x, behavior first.** Add framework socket tests for the five differences,
   static versus parameter precedence, overlapping mounts, duplicate registration,
   trailing slash, HEAD, 405 Allow, route labels and capture shadowing. Keep the
   current public Params type. Isolate lookup and method probing internally.
2. **Prototype outside the default build.** Compare a matchit adapter with a
   private compiled segment matcher. Keep literal dispatch in the existing map.
   For a custom implementation use bounded iterative state traversal for middle
   wildcards and materialize captures only for the winner. Measure allocations
   from the current parameter cloning and repeated method probes. Avoid dual
   production backends and silent reinterpretation of unsupported patterns.
3. **Decide from evidence.** Require zero unexplained differences on the
   contract suite and generated route/path pairs. Compare registration time,
   memory, throughput and p99 on 10, 100 and 1,000 routes for hits, misses,
   405s and overlapping patterns. Reject unbounded backtracking. Keep the
   current engine if neither candidate justifies ongoing maintenance.
4. **Next major only if needed.** Introduce framework-owned path parameters,
   retain typed param helpers, document iteration and duplicate-name rules,
   and remove the dependency after downstream migration tests. No 5.0 date
   or backend selection follows from this audit.

## Follow-up during 4.3 development

The [production adapter](../src/router/matcher.rs) keeps the existing engine.
It takes ownership of captured parameters. Dispatch can move them directly
into a request without outer captures. [HTTP contract tests](../tests/route_contract.rs)
pin the five differences above and static precedence, trailing slash, HEAD,
405 and percent-encoded values.

The [experimental segment index](experiments/segment_probe.rs) is not linked
into the framework. It walks literal and parameter edges iteratively and
evaluates ambiguous suffixes with a finite table. Only the winner produces a
capture map. The first prototype grouped by the first segment alone and
scanned every pattern under a common prefix. It was rejected after the
1,000-route shared-prefix case fell to about 30,000 lookups per second.

Reuse the disposable manifest from the earlier probe.

```sh
cp docs/experiments/segment_index.rs "$probe/probe/src/segment_index.rs"
cp docs/experiments/segment_probe.rs "$probe/probe/src/main.rs"
cargo +1.88.0 run --quiet --release --manifest-path "$probe/probe/Cargo.toml"
```

The segment index matched the baseline handler and captures for 448 generated
paths over one fixed table. This limited sample cannot establish equivalence.
The microbenchmark uses 10, 100 and 1,000 dynamic routes, 500 warmup lookups
and 4,000 timed lookups per case. One in five lookups misses. Each successful
lookup reads the id capture. The table shows one local release run with
1,000 registrations. Throughput is millions of lookups per second. Each cell
gives throughput followed by observed p99 in nanoseconds.

| Pattern family | route-recognizer 0.3.1 | matchit 0.9.2 | Segment index |
| --- | ---: | ---: | ---: |
| /rN/:id | 1.99 / 583 | 11.90 / 292 | 7.96 / 125 |
| /api/rN/:id | 1.58 / 750 | 15.04 / 84 | 6.38 / 167 |
| /api/:tenant/rN/:id | 1.09 / 1292 | 12.89 / 84 | 4.79 / 250 |

Registration for the shared literal family took 267, 442 and 218 microseconds
respectively. These timings include clock overhead and the matchit build
includes pattern translation. The prototype borrows pattern strings. The
current engine returns owned parameters. The benchmark excludes HTTP,
adapter conversion, peak memory and method probing. The numbers favor
matchit on common syntax but leave the five semantic gaps unresolved.
Do not select a production backend from these measurements alone.

## Follow-up during 4.4 development

The 4.3 timings above used borrowed registration data. The shared segment
index now owns registration strings so it can run inside the HTTP server.
The standalone comparison still agreed on all 448 cases. See the
[dispatch comparison](superpowers/specs/2026-12-20-desirable-v4.4-design.md)
for measurements and the limits of the candidate adapters.

## Decision during 4.5 development

Keep the existing matcher. The [ordered-pair probe and three-round HTTP comparison](superpowers/specs/2026-12-20-desirable-v4.5-design.md)
found different handler selections in both alternatives. The 448 cases above
use a single registration order and do not establish equivalence.

## Follow-up during 4.6 development

The [framework-owned matcher](superpowers/specs/2026-12-20-desirable-v4.6-design.md)
preserves the branch ordering missed by the original prototype. Production
uses route-recognizer only for the public Params type. Its Router is confined
to differential tests and an isolated benchmark. A major release can remove
the dependency once downstream parameter migration has been tested.

## 5.0 follow-up

The [parameter migration](migration-5.md) removes route-recognizer from
desirable's dependency graph, including development targets. The isolated
reference tests now run with
`cargo test --manifest-path tests/route_oracle/Cargo.toml --target-dir target/route-oracle`.
Use `DESIRABLE_ROUTE_LAST_SEED=4095` for the extended comparison, or
`DESIRABLE_ROUTE_SEED=42` to replay one seed. The historical HTTP benchmark
adapter copies 0.3.1 captures into the new Params type. Use the original
release tags to reproduce the 4.x timings without that conversion.
