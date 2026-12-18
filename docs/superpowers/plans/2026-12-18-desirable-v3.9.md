# desirable v3.9.0 Implementation Plan

**Goal:** Finish static-hosting cache policy, prefix-aware fallback resolution,
Router chaining ergonomics, and testing/streaming documentation.

**Spec:** `docs/superpowers/specs/2026-12-18-desirable-v3.9-design.md`

**Constraints:** Rust 2024 / MSRV 1.88, no new default dependencies, non-breaking
minor release. Run `cargo fmt`, `cargo clippy --all-targets --all-features -- -D warnings`,
`cargo test`, `cargo test --all-features`, and examples workspace check.

---

## Task 1: ServeDir cache rules (core)

**Files:** `src/fs.rs`

- [ ] Add `CacheRule` (pattern string + pre-parsed `HeaderValue`) and wildcard
  matching with specificity:
  - exact match beats wildcard;
  - more literal characters beats fewer;
  - later registration wins ties;
  - default `cache_control` applies when no rule matches.
- [ ] Add builder methods:
  - `ServeDir::cache_control_for(pattern, value) -> Self`
  - `ServeDir::immutable_assets() -> Self` (sugar for `assets/*`)
- [ ] Add `cache_rules: Vec<CacheRule>` to `ServeDir`.
- [ ] Refactor `try_serve_file_with_cache` and `common_headers` to take the
  selected `Option<&HeaderValue>` / cache policy + relative path. Ensure the
  selected policy is computed from the actual served relative file (including
  `index.html` directory resolution and fallback) and applied to 200/206/304/412/416.
- [ ] Keep `ServeFile` behavior unchanged (default `cache_control` only).
- [ ] Ensure precompressed sibling selection still uses the logical relative
  path for policy lookup.

**Tests (in `tests/static_spa.rs` or new `tests/serve_dir_cache.rs`):**

- [ ] Default rule on normal file.
- [ ] `cache_control_for("assets/*", immutable)` on nested asset.
- [ ] Exact `index.html` rule when SPA fallback serves `index.html`.
- [ ] Directory index (`docs/index.html`) rule selection.
- [ ] `304 Not Modified` keeps the selected `Cache-Control`.
- [ ] Precompressed sibling uses logical path rule.
- [ ] `immutable_assets()` convenience.
- [ ] Unit tests for matching/precedence and bad header panic.

Run: `cargo test --test static_spa` (and cache test target if split).
Expected: all pass.

---

## Task 2: Prefix-aware fallback resolution for ServeDir

**Files:** `src/router.rs`, `src/request.rs`, `src/fs.rs`

- [ ] In `Router::dispatch`, when using 404/405 fallback and `self.prefix`
  matches the request path at a segment boundary, insert a private extension
  containing the prefix-stripped relative path.
- [ ] In `ServeDir::call` root/fallback mode, read that extension before falling
  back to `req.path().trim_start_matches('/')`. Route-mounted `*file` mode is
  unchanged.
- [ ] Keep traversal checks on the relative path; `..` still yields `403`.
- [ ] Keep `Request::path()` unchanged for handlers/middleware.

**Tests:**

- [ ] `prefix("/app")` + fallback `ServeDir` serves `/app/app.js` from
  `dist/app.js` and `/app/dashboard` from `dist/index.html`.
- [ ] `/app/../secret` returns `403`.
- [ ] `/application` is not treated as under `/app`.

Run: `cargo test --test static_spa`.
Expected: all pass, including existing prefix/fallback tests.

---

## Task 3: Router registration method chaining

**Files:** `src/router.rs`, `tests/router_middleware.rs`

- [ ] Change `&mut self` registration methods to return `&mut Self`:
  `at`, `get`, `post`, `put`, `patch`, `delete`, `head`, `options`, `trace`,
  `connect`, `with`, `route_layer`, `fallback`, `method_not_allowed`,
  `websocket` (cfg feature).
- [ ] Do not add `#[must_use]`; keep consuming builders (`prefix`,
  `with_state`, `error_handler`) unchanged.
- [ ] Update rustdoc to explain consuming config builders vs chainable
  registration methods.
- [ ] Add/compile example chain:

```rust
let mut app = Router::new().with_state(db);
app
    .with(Auth)
    .get("/api/me", me)
    .fallback(ServeDir::new(dist).fallback("index.html"));
```

**Tests:**

- [ ] Integration test using `TestServer` verifying a chained router still
  applies middleware to routes + fallback and serves the fallback correctly.
- [ ] `cargo test --test router_middleware`.

---

## Task 4: Docs & examples

**Files:** `src/body.rs`, `src/test.rs`, `README.md`

- [ ] Expand `BodySender` docs:
  - `send` awaits capacity (backpressure) and is cancellation-safe;
  - returns `Err` when the response body receiver is dropped (client disconnect);
  - loop should `break` on `Err`;
  - use `Request::shutdown()` / `Sse` for graceful shutdown awareness.
- [ ] Expand `src/test.rs` module docs with a `TestServer` example covering
  middleware, `request_with` headers, and `spawn_with` server config.
- [ ] Add README snippets:
  - `ServeDir::cache_control_for` / `immutable_assets()`;
  - `TestServer` with auth middleware and `request_with`;
  - confirm SSE/shutdown snippet matches 3.8 APIs.

---

## Task 5: Version, changelog, roadmap, verification

**Files:** `Cargo.toml`, `CHANGELOG.md`, `ROADMAP.md`

- [ ] Bump version to `3.9.0`.
- [ ] Add `[3.9.0]` CHANGELOG section (Added / Changed / Tests).
- [ ] Add 3.9.0 row to ROADMAP "Released" table.
- [ ] Run final gates:
  - `cargo fmt --check`
  - `cargo clippy --all-targets --all-features -- -D warnings`
  - `cargo test`
  - `cargo test --all-features`
  - `cd examples && cargo check --workspace --all-targets`

---

## Order & checkpoints

1. Task 1 (cache rules) — checkpoint: cache tests pass.
2. Task 2 (prefix fallback) — checkpoint: SPA tests pass.
3. Task 3 (chaining) — checkpoint: router tests + clippy pass.
4. Task 4 (docs) — checkpoint: rustdoc snippets compile/ignored as appropriate.
5. Task 5 (version/gates) — checkpoint: full suite green.
