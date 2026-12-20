# Desirable 5.0 — Own the path parameter API

Remove route-recognizer from the framework manifest, including development
targets. Keep the 4.7 segment trie and dispatch rules. Request::params and
the public field now use desirable::Params. Explicit old type annotations
require a major release. Keep insert(String, String), find, borrowed indexing,
ordered borrowed iteration and typed request helpers. Empty names remain
anonymous in the matcher. Repeated names and nested shadowing keep the last
value. Move owned captures between routing scopes.

Retain the old engine only in isolated comparisons outside the framework
dependency graph. Run them in CI. Check a downstream application against
the packaged crate, nested HTTP dispatch, explicit iterator types, missing
keys, duplicate keys and iteration order. Compare against v4.7.0, exercise
the MSRV, examples and package, and document migration before release.

## Migration checks

- A standalone consumer ran a real HTTP request against v4.7.0. After
  switching to the unpacked 5.0 crate, replacing the Params and Iter imports
  and dropping its direct route-recognizer dependency, the same application
  ran unchanged. Its dependency tree no longer included route-recognizer.
- A helper returning `&route_recognizer::Params` from `req.params()` failed
  to compile against 5.0 with E0308. The forced minor-version API audit
  passed 208 checks without detecting this nominal type change. The
  downstream compiler result is why this migration requires a major version.
- The [consumer test](../../../tests/params.rs) covers nested duplicate
  names, anonymous wildcards, encoded values, typed reads, indexing and
  borrowed iteration. The [migration guide](../../migration-5.md) ships in
  the package and its Rust example runs as a doctest.
- The isolated reference crate imports the production source files. Run
  `DESIRABLE_ROUTE_LAST_SEED=4095 cargo test --manifest-path tests/route_oracle/Cargo.toml --target-dir target/route-oracle`
  for the extended differential run. CI uses the shorter seed range.
- The 1,000-route nested HTTP benchmark used 42 allocation calls per
  request across three runs, down from 44 in the 4.7 measurement. Both
  endpoints are counted. The legacy control in the comparison script now
  pays a conversion cost and is unsuitable for historical timing comparisons.
