# Design: desirable v3.9.0 — Static Hosting Policy & DX Polish

**Date**: 2026-12-18
**Scope**: Non-breaking minor release. Finish the remaining static-hosting feedback,
make Router registration ergonomic to chain, and improve testing/streaming docs.
No new default dependencies.

---

## Goals

1. **Fine-grained `Cache-Control` for `ServeDir`** — default policy, per-path /
   wildcard overrides, and SPA fallback aware selection.
2. **Prefix-aware root/fallback static serving** — `Router::prefix("/app")` +
   `ServeDir` fallback resolves paths relative to the router prefix.
3. **Consistent chaining on Router registration methods** — `&mut self`
   registration methods return `&mut Self` without breaking existing callers.
4. **Documentation and test cookbook** — `BodySender` send/cancel semantics,
   `TestServer` examples for middleware/auth/SPA, and README coverage.

## Non-goals (deferred)

- No `mime_guess` / optional MIME feature — the static table stays dependency-free.
- No consuming-builder rewrite of `Router` (would be breaking); keep consuming
  config builders (`prefix`, `with_state`, `error_handler`) and `&mut self`
  registration methods, but make the latter chainable.
- No SSE `Last-Event-ID` replay/resume API, HTTP/3, or streaming compression.
- No new default dependencies.

---

## 1. ServeDir fine-grained cache policy

### Current state

`ServeOptions` holds one `cache_control: Option<HeaderValue>`; every file in a
`ServeDir` gets the same header. Users work around this by mounting multiple
`ServeDir`s for `/assets/*file` and the root fallback.

### Public API

```rust
ServeDir::new(dist)
    .cache_control("no-cache") // default for unmatched files
    .cache_control_for("assets/*", "public, max-age=31536000, immutable")
    .cache_control_for("index.html", "no-cache, no-store, must-revalidate")
    .immutable_assets() // sugar: cache_control_for("assets/*", immutable)
```

- `cache_control(value)` — existing method, remains the default policy.
- `cache_control_for(pattern, value)` — adds a pattern-scoped override.
  - Patterns are relative to the `ServeDir` root, forward-slash separated.
  - Wildcard `*` matches any sequence (including `/`); no additional dependency.
  - Header value is parsed at construction, same fail-fast rule as
    `cache_control`.
- `immutable_assets()` — convenience for the common `assets/*` →
  `public, max-age=31536000, immutable` rule.

### Matching semantics

- Rules are matched against the **actually served relative file path**, after
  directory-index resolution and fallback selection:
  - `/dashboard` → fallback `index.html` uses the `index.html` rule, not a
    `/dashboard` rule.
  - `/docs/` serving `docs/index.html` uses the `docs/index.html` rule.
  - Precompressed siblings use the logical file's path (e.g. `app.js`), not
    `app.js.br`.
- Precedence:
  1. Exact rule (no `*`) wins over wildcard rules.
  2. Among wildcards, the rule with more literal characters wins.
  3. Ties go to the later-registered rule.
  4. Default `cache_control` applies when no rule matches.
- The selected header applies uniformly to every file response variant:
  `200`, `206`, `304`, `412`, `416` (through the shared header builder).
- Selection is borrowed (`Option<&HeaderValue>`); no per-request allocation
  beyond what path matching needs.

### Internal changes

- Add `CacheRule { pattern, header }` and a small wildcard matcher/specificity
  helper in `src/fs.rs`.
- `ServeDir` stores `cache_rules: Vec<CacheRule>`; `ServeFile` keeps default-only.
- Refactor `try_serve_file_with_cache` / `common_headers` to receive the
  selected `Option<&HeaderValue>` (or a cache selector + relative path) instead
  of reading `options.cache_control` directly.
- Determine the served relative path inside the shared helper from the
  `index_fallback` flag (`path.join("index.html")` when a directory index was
  served), so both route-mounted and fallback modes share one policy path.

### Tests

- Unit: pattern matching (`assets/*`, `*.js`, exact), precedence, bad header
  panic, invalid pattern handling.
- E2E (`tests/static_spa.rs` or new `tests/serve_dir_cache.rs`):
  - default policy on a normal file;
  - wildcard rule on nested assets;
  - exact `index.html` rule applied when SPA fallback serves `index.html`;
  - directory index rule (`docs/index.html`);
  - `304 Not Modified` carries the same selected `Cache-Control`;
  - precompressed `.br`/`.gz` sibling uses the logical path's rule;
  - `immutable_assets()` convenience.

---

## 2. Prefix-aware Router fallback for ServeDir

### Problem

`Router::prefix("/app")` bakes the prefix into registered routes, but the
fallback endpoint receives the full request path. Mounting
`Router::new().prefix("/app").fallback(ServeDir::new(dist))` would resolve
`/app/...` inside `dist` as `dist/app/...`.

### Design

- When `Router::dispatch` selects the 404/405 fallback, if the router has a
  prefix and the request path matches it at a segment boundary
  (`path == prefix` or `path.starts_with(prefix + "/")`), insert a private
  request extension carrying the relative path with the prefix stripped.
- `ServeDir` root/fallback mode checks that extension first, otherwise falls
  back to the full request path (current behavior). Route-mounted `*file`
  matching is unchanged.
- Request/user-visible `req.path()` stays unchanged.
- Traversal checks still run on the relative path (`..` → `403`).

### Tests

- `prefix("/app").fallback(ServeDir::new(dist).fallback("index.html"))`:
  - `/app/app.js` serves `dist/app.js`;
  - `/app/dashboard` serves `dist/index.html`;
  - `/app/../secret` receives `403`;
  - `/application` does not incorrectly strip `/app`.

---

## 3. Router registration chaining

- Make `&mut self` registration/mutator methods return `&mut Self`:
  `at`, `get`, `post`, `put`, `patch`, `delete`, `head`, `options`, `trace`,
  `connect`, `with`, `route_layer`, `fallback`, `method_not_allowed`,
  `websocket`.
- Existing statement-style calls remain source-compatible; no `#[must_use]`
  on these so existing ignored calls don't warn.
- Keep consuming configuration builders (`prefix`, `with_state`,
  `error_handler`) as-is. Document the split:
  - configuration builders consume `self` and return `Self`;
  - registration/middleware methods borrow `&mut self` and return `&mut Self`,
    so a router variable can be configured fluently:
    ```rust
    let mut app = Router::new().with_state(db);
    app
        .with(Auth)
        .get("/api/me", me)
        .fallback(ServeDir::new(dist).fallback("index.html"));
    ```
- Add rustdoc examples for chained registration and fallback.

### Tests

- Compile/runtime test that a fluent chain registers middleware, routes, and
  fallback with the expected behavior.

---

## 4. Documentation & test cookbook

- `src/body.rs`: expand `BodySender` docs — `send` waits for channel capacity,
  returns `Err` once the response body is dropped (client disconnect), is
  cancellation-safe, and how to combine with `Request::shutdown()` or `Sse`.
- `src/test.rs`: expand module docs with a realistic `TestServer` example:
  middleware + header auth via `request_with`, `spawn_with` for server config,
  and asserting headers/status. Keep zero new dependencies.
- `README.md`:
  - add `ServeDir::cache_control_for` snippet in static files section;
  - add a `TestServer` middleware/auth example in Testing section;
  - ensure `Sse` / shutdown docs match 3.8 behavior.
- `CHANGELOG.md` / `ROADMAP.md`: add 3.9.0 section/row; version bump in
  `Cargo.toml`.

---

## Acceptance criteria

- `cargo fmt --check` passes.
- `cargo clippy --all-targets --all-features -- -D warnings` passes.
- `cargo test` and `cargo test --all-features` pass.
- Existing `examples` workspace compiles (`cargo check --workspace --all-targets`).
- No new default dependencies; version is `3.9.0`.

## Files touched (expected)

| File | Change |
|------|--------|
| `src/fs.rs` | cache rules/matcher, cache-aware header selection, prefix-relative path |
| `src/router.rs` | `&mut Self` returns, fallback relative-path extension |
| `src/request.rs` | private extension type if needed for fallback relative path |
| `src/body.rs` | `BodySender` docs |
| `src/test.rs` | `TestServer` docs/examples |
| `tests/static_spa.rs` / new cache test file | cache policy + prefix fallback tests |
| `tests/router_middleware.rs` | chaining test |
| `README.md`, `CHANGELOG.md`, `ROADMAP.md`, `Cargo.toml` | docs/version |
