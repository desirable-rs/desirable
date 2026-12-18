# desirable v3.11.0 Implementation Plan

**Goal:** mount sub-applications whole (`Router::nest`), carry several typed
states, raise status-carrying domain errors through `?`, read proxy-aware
scheme/host and credentials, and upgrade the test tools (cookie jar,
in-memory `TestClient`, streaming request bodies) — all additive.

**Spec:** `docs/superpowers/specs/2026-12-19-desirable-v3.11-design.md`

**Constraints:** Rust 2024 / MSRV 1.88, no new default dependencies,
non-breaking minor release. Run `cargo fmt`,
`cargo clippy --all-targets --all-features -- -D warnings`, `cargo test`,
`cargo test --all-features`, `RUSTDOCFLAGS=-D warnings cargo doc --no-deps`,
`cargo +1.88.0 check --all-features --all-targets`, the `examples` workspace
check + clippy, and `cargo semver-checks --all-features --baseline-rev v3.10.0`.

Tasks run in this order; each one is green before the next starts.

---

## Task 1: Typed state per type

**Files:** `src/router.rs`, `src/request.rs`

- [x] `Router`: new private `states: Arc<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>`;
      `with_state` inserts by `TypeId` (same type replaces) and keeps
      updating the public `state` slot.
- [x] `request.rs`: `pub(crate) struct StateLayer { states, outer }` (Clone).
- [x] `dispatch`: when `!self.states.is_empty()`, insert a `StateLayer` whose
      `outer` is the existing layer; keep inserting the legacy `state` slot.
- [x] `Request::state::<T>()`: walk `StateLayer`s inner→outer by `TypeId`,
      then fall back to the legacy extension.
- [x] `merge`: add the target's state types the parent does not define
      (parent wins); copy the legacy slot when the parent's is empty.
- [x] Update docs for `with_state`, `state`, `merge`, `Request::state`.

## Task 2: Status-carrying errors

**Files:** `src/error.rs`

- [x] Private `StatusError { status, message }` (`Display` = message,
      `std::error::Error`); `Error::with_status(status, message) -> Error`
      wraps it in `Error::Any`.
- [x] `Error::status()` downcasts `Error::Any` to `StatusError`; everything
      else stays 500.
- [x] `is_server_error()` → `self.status().is_server_error()`.
- [x] `Error::Any` display: `#[error("any error {0:?}")]` → `#[error("{0}")]`.
- [x] Docs: `with_status`, `status`, `is_server_error`, module docs; runnable
      doctest on `with_status`.

## Task 3: Nesting — `Router::nest`

**Files:** `src/router.rs`, `src/server.rs`

- [x] `Router` gains `nested: Vec<Mount>` (`Mount { prefix, endpoint }`).
- [x] `nest(&mut self, prefix, router) -> &mut Self`: normalize prefix via a
      shared `normalize_prefix` (reuse in `prefix()`), build `NestedEndpoint`,
      wrap with `wrap_route_layer`, push `Mount`.
- [x] `dispatch`: own match → longest matching mount (boundary-checked, first
      registered on ties) → own 405/404. Mounts run through
      `Next { endpoint, middlewares: &self.middlewares }`; no parent
      `RouterPrefixLen` for a mount.
- [x] `NestedEndpoint::call`: strip the mount prefix from the URI path
      (query preserved; empty → `/`), `catch_panic(child.dispatch(req,
      remote_addr))`, render `Err` via `child.render_error`, log + render a
      panic via `child.render_panic(error::panic_error(msg))`.
- [x] `server.rs`: `catch_panic` and `panic_message` become `pub(crate)`.
- [x] Docs: `nest` runnable doctest; `merge` doc notes the difference.

## Task 4: Router consistency — chainable `merge`, `any`

**Files:** `src/router.rs`

- [x] `merge(&mut self, target: Router) -> &mut Self`.
- [x] `any(&mut self, route, dest) -> &mut Self`: box once, `wrap_route_layer`,
      register under the nine standard methods
      (GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS, TRACE, CONNECT).
- [x] Docs: `merge`, `any` runnable doctests.

## Task 5: Proxy-aware request helpers

**Files:** `src/request.rs`, `src/server.rs`

- [x] `server::dispatch`: insert `TrustedPeer(peer is in trusted_proxies)`
      when `remote_addr` is present.
- [x] `request.rs`: `pub(crate) struct TrustedPeer(pub(crate) bool)`.
- [x] `Request::scheme() -> &'static str`, `host() -> Option<&str>`,
      `bearer_token() -> Option<&str>`, `basic_auth() -> Option<(String, String)>`
      with the trust gating and leftmost-value rules of the design.
- [x] Docs: runnable doctests for all four (via `TestServer`).

## Task 6: Test tools — cookie jar, `TestClient`, `request_stream`

**Files:** `src/test.rs`, `src/server.rs`

- [x] `server.rs`: `Svc::for_test(router: Arc<Router>) -> Svc` (default body
      limit, no proxies, no peer, fresh tokens).
- [x] `test.rs`: internal `Jar { enabled, entries }` behind `Mutex`;
      `cookie_jar(self) -> Self`, `cookie(name)`, `clear_cookies()` on both
      clients; record `Set-Cookie` (first `name=value`; delete on empty value
      or `Max-Age<=0`); replay as `Cookie: a=b; c=d` unless the caller passes
      an explicit `Cookie` header.
- [x] Shared request builder + response collector over `crate::Body`;
      `TestServer::request*` keeps its signatures and behavior.
- [x] `TestClient` in `desirable::test`: `new(router)` (sync), `get`, `post`,
      `request`, `request_with`, `request_stream`; in-memory transport via
      `tokio::io::duplex` + hyper HTTP/1.1 server connection with `Svc::for_test`
      + hyper client connection.
- [x] `TestServer::request_stream` and `TestClient::request_stream`
      (`body: crate::Body`).
- [x] Docs: module docs + runnable doctests for the jar, `TestClient`, and
      `request_stream`.

## Task 7: Tests (new integration suites)

**Files:** `tests/composition.rs`, `tests/error_status.rs`,
`tests/request_helpers.rs`, `tests/test_client.rs` (all new)

- [x] `composition.rs`: nest boundaries/trailing slash/query/nested-in-nested/
      longest prefix; child middleware, 404/405, error renderer, panics, state;
      two SPAs; parent route wins; `route_layer` over a mount; `merge` chain;
      `merge` state; `any` across all nine methods; typed state (two types,
      same-type replace, legacy slot).
- [x] `error_status.rs`: default renderer 409/404/503; custom router renderer
      and `set_error_handler`; `?` propagation; `Error::Any` display.
- [x] `request_helpers.rs`: untrusted vs trusted scheme/host; comma lists;
      fallbacks; bearer/basic parsing edge cases.
- [x] `test_client.rs`: cookie jar on both clients (store/replay/override/
      delete/clear/off-by-default); `TestClient` GET/POST/request_with/state/
      404/panic-500; `request_stream` multi-chunk upload on both clients.

## Task 8: Version bump and docs

**Files:** `Cargo.toml`, `CHANGELOG.md`, `README.md`, `ROADMAP.md`, design doc

- [x] `Cargo.toml` → `3.11.0`.
- [x] `CHANGELOG.md`: `[3.11.0] - 2026-12-19` with upgrade notes, Added /
      Changed / Fixed / Tests, compare link `v3.10.0...v3.11.0`.
- [x] `README.md`: nest, any/merge chaining, typed state, `Error::with_status`,
      request helpers, `TestClient`/cookie jar/streaming helper (compile-checked
      snippets where practical).
- [x] `ROADMAP.md`: Released row for 3.11.0, re-measured gap table, condense
      the v3.11 section, dependency count stays 25.
- [x] Design doc corrections if the implementation differs.

## Follow-up pass (same release)

- [x] Parameterized mount prefixes (`nest("/tenants/:id", ..)`): `MountPattern`,
      param capture into the child's handlers/fallbacks, longest/literal/first
      specificity, unit + e2e tests.
- [x] Cookie jar expiry: `Max-Age` precedence, past `Expires` deletes, lazy
      purge; unit + e2e tests.
- [x] `TestClient` knobs: `body_limit`, `no_body_limit`, `trusted_proxies`,
      loopback peer; tests.
- [x] `examples/composition` demo (+ examples README entry) and a smoke run.
- [x] Convert all 62 remaining `src/` `rust,ignore` blocks; ratchet budget 0.
- [x] Convert the 9 README snippets too (feature-gated ones behind hidden
      `#[cfg(feature = "..")]` modules); ratchet scans `src/` + `README.md`.
- [x] `TestResponse::header_str`; `Request::params` / cookie-jar doc notes;
      `examples/composition` shares one `build_app` between main and its test.

## Final verification

- [x] `cargo fmt --check`
- [x] `cargo clippy --all-targets --all-features -- -D warnings`
- [x] `cargo test`, `cargo test --all-features`
- [x] `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps`
- [x] `cargo +1.88.0 check --all-features --all-targets`
- [x] `examples/`: `cargo check --workspace --all-targets`, clippy
- [x] `cargo semver-checks --all-features --baseline-rev v3.10.0`
- [x] `cargo deny --all-features check advisories`
