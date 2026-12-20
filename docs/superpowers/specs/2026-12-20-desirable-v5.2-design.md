# Desirable 5.2 proposal — Diagnose duplicate registrations

## User story

A service merges a new router into its API. Two handlers now register
`GET /users/:id` and `GET /users/:key`. The second wins. The first
can disappear from dispatch while both still appear in `Router::routes()`.
An application should be able to catch this in a test without starting the
server or sending a request. The same check should explain why registering
a static path twice keeps the first handler.

## Proposed public surface

```rust,ignore
let mut app = Router::new();
app.get("/users/:id", |_| async { "v1" });
app.get("/users/:key", |_| async { "v2" });

for conflict in app.route_conflicts() {
    eprintln!("{conflict}");
}
```

Start with one opt-in query, `Router::route_conflicts(&self) -> Vec<RouteConflict>`.
The returned records own their templates. Give RouteConflict private fields,
Debug and Display, and accessors for method, winning template, shadowed
template and both zero-based positions in the current `routes()` traversal.
Positions distinguish repeated identical strings. They are local to this
snapshot. A test can use `assert!(app.route_conflicts().is_empty())`.
No automatic warning, registration rejection, handler invocation or extra
work on dispatch. Do not store a second index on Router.

## Rules and implementation

Use the registry in [router.rs](../../../src/router.rs) and the same token
boundaries and edge kinds as the [matcher](../../../src/router/matcher/index.rs).
Extract a shared, private classifier before implementing comparison. Avoid
a second parser based on string replacement. Dynamic shape keys preserve
dots, slashes, empty segments, literal text and capture kinds. Only the names
of captures are discarded. Use structural keys to avoid sentinel collisions.

Walk registrations in the same order as `routes()`, keeping the actual
router scope. Compare same-method siblings in a shared table. A merge
replays registrations into that table. A nest starts a separate table,
even when the printed URL is identical. Retain the mount path for display.
Match the exact fast-map eligibility test from registration. Never infer
the fast path from a token count alone.

| Registrations in order | Expected finding |
| --- | --- |
| GET /health, GET /health | First wins in the static map |
| GET /u/:a, GET /u/:b, GET /u/:c | Two records, both pointing to the final winner |
| GET /u/:id, POST /u/:id | None |
| GET /u/:id, explicit HEAD /u/:id | None |
| GET /u/me, GET /u/:id | None, both remain reachable |
| GET /u/*tail, GET /u/:id | None, different capture kinds |
| GET /f/:a.:b, GET /f/:x.:y | Second wins |
| GET /a/:id/end, GET /a/x/:id | None, intersection alone does not establish shadowing |
| any /ping, GET /ping | One duplicate GET, no inferred methods |
| Parent and mounted child with the same effective URL | None in this version |

Group once by method and shape within each scope. Determine final winners
before emitting records in shadowed registration order. The target is work
linear in the bytes of registered templates and rendered diagnostics on
average. No pairwise path enumeration. Do not equate the absence of a
report with proof that every route is reachable. Mount collisions and
partial overlaps are explicitly out of scope.

## Ship criteria

1. Validate each positive case against the actual handler over HTTP.
   Compare route listings before and after diagnostics. Include a merged
   router, nested prefixes and repeated invocation on a borrowed router.
2. Check that numbering matches the public listing and that no handler,
   fallback, middleware or request metric runs during the query.
3. Benchmark the query at 10, 100 and 1,000 registrations. Compare existing
   registration and dispatch benchmarks with diagnostics unused. Inspect
   the code path for per-request allocations and persistent state.
4. Try the check on the composition example. If identifying winners
   requires approximating the matcher, narrow the initial diagnostic to
   cases that the implementation can prove and document the remaining gap.
