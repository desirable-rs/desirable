# Design: desirable v3.11.0 — App Composition & Error Ergonomics

**Date**: 2026-12-19
**Baseline**: 3.10.0 (`af104a0`). Implements the "v3.11" milestone in `ROADMAP.md`.
**Scope**: Non-breaking minor release. Structure a real application without
fighting the router: mount sub-applications whole, carry several typed states,
raise domain errors with a status through `?`, read proxy-aware scheme/host and
credentials, and test all of it without sockets. No new default dependencies.

---

## Goals

1. **`Router::nest(prefix, router)`** — mount a sub-application whole: its
   routes under the prefix, plus its own 404/405 handlers, middleware, error
   renderer, and state inside it.
2. **Router consistency** — `merge` returns `&mut Self` like the other
   registration methods; `Router::any(path, handler)` registers all standard
   methods.
3. **Typed state per type** — several `with_state` calls of different types
   coexist, `req.state::<T>()` resolves by type, and state survives `merge`
   and crosses `nest` with inner-wins precedence.
4. **Status-carrying errors** — raise a domain error with the status it
   deserves through `?`, without adding a new `Error` variant in 3.x.
5. **Proxy-aware request helpers** — `Request::scheme()`, `Request::host()`,
   `Request::bearer_token()`, `Request::basic_auth()`.
6. **Test tools** — a cookie jar, an in-memory `TestClient` (no socket, no
   port), and a streaming request-body helper on both test clients.

## Non-goals (deferred)

- **No new `Error` variant, no `#[non_exhaustive]`** — adding either is
  semver-major; 4.0 promotes the status error to a first-class variant. No new
  public enum variant in this release.
- **No `Router::nest` parameters/wildcards** — mount points are literal path
  prefixes (no `:param`/`*wildcard`); a mount is chosen by longest literal
  prefix.
- **No first-class TLS scheme detection** — `tls` termination in-process does
  not mark requests as `https`; TLS-terminating proxies use
  `X-Forwarded-Proto` + `trusted_proxies`.
- **No `nest` on `Router::merge` semantics rewrite** — `merge` keeps
  flattening its target (its fallbacks are still discarded, now documented as
  the difference from `nest`).
- **No `TestClient` server configuration knobs** (body limit, trusted proxies,
  TLS) — those are exercised through `TestServer::spawn_with`; the in-memory
  client uses the server's defaults.
- **No metrics/trace/rate-limit/session changes** — 3.12/3.13.
- **No new default dependencies.** CI-only tools do not count.

---

## Current state (verified in the 3.10.0 tree)

| # | Finding | Where |
|---|---------|-------|
| 1 | `Router::state` is one `Option<Arc<dyn Any>>` slot; a second `with_state` call overwrites the first, and `dispatch` inserts that single value as one extension. | `src/router.rs:95`, `src/router.rs:234-237`, `src/router.rs:891-893`, `src/request.rs:652-658` |
| 2 | `Router::merge` takes `target` by value, returns `()`, and never touches `target.state` — the target's state is silently dropped. | `src/router.rs:789-812` |
| 3 | There is no `nest`: a sub-application's routes are flattened by `merge`, which discards its 404/405 handlers, error renderer, and state. | `src/router.rs:789-812`, `tests/nesting.rs` |
| 4 | `Router` has no `any`; `at` registers one method; `merge` is the only registration-style method that still returns `()`. | `src/router.rs:375-388` |
| 5 | `Error` is `#[derive(Error)]` with a fixed status table: `status()` maps known client errors, everything else to 500; `is_server_error()` is `== INTERNAL_SERVER_ERROR`; `Error::Any` displays `any error {0:?}`. There is no status-carrying constructor. | `src/error.rs:102`, `src/error.rs:116`, `src/error.rs:163-182` |
| 6 | `Request` has `header`/`cookie`/`client_ip`, but no `scheme`/`host`/`bearer_token`/`basic_auth`. `server::dispatch` computes the client IP but stores nothing about whether the peer itself is a trusted proxy. | `src/request.rs:547-585`, `src/server.rs:202-207`, `src/server.rs:284-316` |
| 7 | `TestServer` sends `Bytes` bodies only and keeps no cookies; there is no in-memory client. `hyper::body::Incoming` has no public constructor (all constructors are `pub(crate)` in hyper 1.13.1), so a synthetic `Request` for a direct `Router::dispatch` call cannot be built outside hyper. | `src/test.rs:77-125`, `src/test.rs:156-203`; `hyper-1.13.1/src/body/incoming.rs:77-134` |
| 8 | `route_layer` middleware wraps only routes registered after it; fallbacks never run it. `dispatch` matches own routes, then computes 405/404. | `src/router.rs:826-908` |

---

## 1. Nesting — `Router::nest`

```rust
pub fn nest(&mut self, prefix: &str, router: Router) -> &mut Self
```

Mounts `router` as a self-contained sub-application at `prefix`.

### Semantics

- **Prefix normalization** — the same rule as `Router::prefix`: trailing
  slashes trimmed, a leading slash added; `""` or `"/"` mounts at the root.
  Prefixes may contain `:param` segments (`nest("/tenants/:id", app)`): each
  captures one non-empty segment into the request's params, visible to the
  child's handlers, middleware, and 404/405 fallbacks (a child route param of
  the same name wins). `*wildcard` has no special meaning in a mount prefix.
  Prefixes are absolute from the server root; the parent's own `prefix` does
  not shift a mount point (consistent with `merge`, which also ignores the
  parent's prefix for the target's already-built paths).
- **Own routes first, then mounts, then fallbacks.** During dispatch:
  1. If the parent has a route for the request method (including the HEAD→GET
     fallback), that route wins.
  2. Otherwise, if a mount prefix matches the request path — the boundary is
     `path == prefix` or the next character is `/` (so `/application` is not
     under `/app` and `/app-a` is not under `/app`) — the request is delegated
     to the nested app. Among several matching mounts the **longest prefix**
     (most segments) wins; at equal length literal segments beat `:param`
     segments; ties keep the first registered.
  3. Otherwise the parent's own 405 (path exists under other methods on the
     parent) and 404 fallback run as today.

  Documented rule: *under a mount prefix the parent's own routes win for a
  matching method; everything else belongs to the nested app.*
- **Path stripping.** Before delegating, the mount prefix is removed from the
  request URI's path and the query is preserved; an empty remainder becomes
  `/`. The child is a normal app rooted at `/`: `/app-a/users/42` becomes
  `/users/42`, `/app-a` becomes `/`, `/app-a/` becomes `/`. A child that
  itself calls `.prefix("/api")` keeps working — its routes were baked with
  `/api`, and the stripped path still starts with it. Nested mounts recurse
  (a child may nest another router).
- **What the child owns inside the prefix.** The child's router-wide
  middleware, `route_layer` chains, state, error renderer, and 404/405
  handlers all apply inside the mount: the child's `not_found_handler` answers
  unknown paths under the prefix, its
  `method_not_allowed_handler` produces the 405 + `Allow` from its own routes,
  and its `error_handler` renders errors and panics raised by its handlers and
  middleware. The parent's fallback handles everything outside the mount.
- **Middleware order.** Parent router-wide middleware (outer) wraps the nested
  endpoint; child router-wide middleware (inner) runs inside the child for its
  routes and fallbacks. Parent middleware sees the original request path;
  child middleware and handlers see the mount-relative path. A mount
  registered after the parent's `route_layer` is wrapped by it, exactly like
  a route registered after it (the nested endpoint is registered through
  `wrap_route_layer`).
- **State across the mount.** Parent state types stay visible inside the
  child; the child's own `with_state` types are visible too, and the child's
  value wins for the same type (section 3).
- **Error boundary.** The nested endpoint awaits the child's dispatch and
  renders at the child boundary: `Err(err)` → `child.render_error(err)`, a
  panic → logged once (`error!(panic = %msg, "request handler panicked")`) and
  `child.render_panic(error::panic_error(msg))`. The parent's middleware
  therefore sees a normal `Ok(response)` — a 500 — around the child.
  `Router::dispatch` itself keeps propagating panics for the top-level router;
  the capture sits at the nested service boundary, mirroring the server's
  own boundary for the top-level app.

### Implementation sketch

```rust
struct Mount {
  prefix: String,
  endpoint: Arc<DynEndpoint>, // NestedEndpoint, wrapped by route_layer if active
}

struct NestedEndpoint {
  prefix: String, // normalized; "" for a root mount
  router: Arc<Router>,
}
```

`Router` gains `nested: Vec<Mount>`. `nest` builds `NestedEndpoint`, wraps it
with `self.wrap_route_layer(...)`, and pushes `Mount`. `dispatch` gains the
"own match → mount match → 405/404" selection; a mounted endpoint is run
through the same `Next { endpoint, middlewares: &self.middlewares }` as any
route (so parent middleware wraps it). `NestedEndpoint::call` strips the
prefix from `req.inner.uri_mut()` (`path_and_query` rebuilt from the stripped
path plus the original query), clones `remote_addr`, and runs
`catch_panic(child.dispatch(req, remote_addr))`. `catch_panic` and
`panic_message` move from private helpers to `pub(crate)` in `server.rs`.
The parent's `RouterPrefixLen` extension is not inserted for a mount (the
child inserts its own for its own `prefix` and fallbacks).

### Tests

- `nest` routes under the prefix; boundary cases: `/app-a`, `/app-a/`,
  `/app-a/x`, `/app-ab` (not captured), `/application` (not captured).
- Child middleware runs for child routes and child 404; not for parent routes.
  Parent middleware runs for everything, including nested requests.
- Child 404/405 handlers apply inside the prefix; parent's fallback and 405
  apply outside. The child's `Allow` lists only the child's methods.
- Two SPAs: `/app-a` and `/app-b`, each `ServeDir` + `fallback("index.html")`;
  unknown `/app-a/deep/link` → A's `index.html`; `/app-b/...` → B's; `/other`
  → parent's fallback.
- Child error renderer renders child handler errors and child panics; parent
  renderer for parent handlers/middleware. Child state visible; parent state
  visible inside the child; child's same-type value wins.
- `nest` under the parent's `route_layer`: layer wraps nested requests.
- Query preserved after stripping (`/app-a/search?q=1` sees `/search` and
  `q=1`). Nested-in-nested mounts. Longest-prefix mount selection
  (`/api` vs `/api/v2`). Explicit parent route for the same method wins over
  the mount.
- HEAD→GET fallback inside a child.

---

## 2. Router consistency — chainable `merge`, `Router::any`

```rust
pub fn merge(&mut self, target: Router) -> &mut Self
pub fn any(&mut self, route: &str, dest: impl Endpoint) -> &mut Self
```

- **`merge`** returns `&mut Self`, like every other registration method since
  3.9.0. The target's state types are merged with parent-wins precedence
  (section 3). The target's 404/405 handlers remain discarded — the documented
  difference from `nest`. The target's nested mounts (`nest`) are carried
  over too, still wrapped in the target's middleware scope, appended after
  this router's own mounts (identical prefixes keep the parent's mount).
- **`any`** registers the same handler for the nine standard methods:
  `GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS, TRACE, CONNECT`. The handler
  is boxed once and the shared `Arc` is registered under each method (same
  route-layer wrapping as `at`; `self.prefix` applies as with `at`). Custom
  extension methods are not covered — register those with `at`. Because every
  standard method is registered, an `any` route never produces a 405 for
  those methods.

### Tests

- `app.merge(sub).get(...)` chains.
- `any` answers GET/POST/PUT/PATCH/DELETE/OPTIONS/TRACE/CONNECT and HEAD with
  the same handler; a `:param`/`*wildcard` path works; `prefix` + `any`.
- Custom method still 404/405-appropriate for plain routes (unchanged).

---

## 3. Typed state per type

```rust
app.get("/a", |req: Request| async move {
  let db = req.state::<DbPool>();
  let cfg = req.state::<Config>();
  // ...
});
```

- `Router` keeps its public `state: Option<Arc<dyn Any + Send + Sync>>` field
  (compatibility: it still holds the most recent `with_state` value, and a
  value assigned to it directly keeps working). A private
  `states: Arc<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>` is added.
- `with_state<T>(state)` inserts by `TypeId::of::<T>()`. Different types
  coexist; calling it again with the same type replaces the value.
- **Injection**: `dispatch` inserts a `StateLayer` extension
  (`{ states: Arc<HashMap<..>>, outer: Option<Arc<StateLayer>> }`, `Clone`)
  when the router has typed states, with `outer` pointing at a layer already
  on the request (a parent's, when nested). The legacy single-slot extension
  `Arc<dyn Any + Send + Sync>` is still inserted from the public `state`
  field, so existing code that reads it directly keeps working.
- **Lookup**: `Request::state::<T>()` walks the `StateLayer` chain
  inner-to-outer by `TypeId`, then falls back to the legacy extension. Child
  overrides parent for the same type; parent types remain visible inside a
  nested child.
- **`merge`**: the target's state types are added for types the parent does
  not already define (parent wins on a type conflict); the target's legacy
  slot is copied only when the parent's legacy slot is empty. A merged
  sub-router's state is therefore visible to its handlers.
- **`nest`**: the child dispatch inserts its own layer over the parent's;
  no copying, no conflicts.
- `Request::state` docs, `Router::with_state` docs and `Router::merge` docs are
  updated (the old `with_state` note "the child's state is discarded on merge"
  goes away).

### Tests

- Two `with_state` calls of different types on one router → both resolvable
  from one handler.
- Same type twice → the later value wins.
- `merge`: sub-router's state visible to merged handlers; same-type parent
  value wins; different types both present.
- `nest`: child handler sees the child's type and the parent's type; the
  child's same-type value wins. Legacy `router.state = Some(...)` still
  resolves through `req.state::<T>()`.

---

## 4. Status-carrying errors

The roadmap's working name `Error::status(StatusCode, "msg")` collides with
the existing accessor `Error::status(&self) -> StatusCode` — a Rust type can
only have one `status` item. The constructor is named **`with_status`**; the
accessor keeps its name and now reads the carried status back.

```rust
impl Error {
  /// An error that renders with `status` and `message` through the error
  /// pipeline. `message` reaches the client for non-5xx statuses (the default
  /// renderer uses it as the body and logs nothing); 5xx statuses keep the
  /// generic body and are logged like any server error. Custom renderers
  /// receive it like any other `Error` and read `err.status()` back.
  pub fn with_status(status: hyper::StatusCode, message: impl Into<String>) -> Self;
}
```

- **Representation in 3.x** — a private `StatusError { status, message }`
  (`Display` = `message`, `std::error::Error`) wrapped in
  `Error::Any(anyhow::Error::new(StatusError { .. }))`. No new enum variant:
  adding one to a public exhaustive enum is semver-major and is in the 4.0
  budget. 4.0 promotes it to a first-class variant.
- **`Error::status(&self)`** reads `StatusError` back through
  `Error::Any(err).downcast_ref::<StatusError>()`; every other `Error::Any`
  stays `500`.
- **`is_server_error()`** becomes `self.status().is_server_error()` (any 5xx),
  so a custom `with_status(503, "db down")` keeps the generic body — with
  its own `503` status, not a flattened `500` — and is logged; 4xx messages
  reach the client as the body, not logged as errors. (Existing variants
  only produce 400/413/415/500, so their behavior is unchanged; the default
  renderer now uses `with_status_code(err.status(), ..)` for a non-500 5xx.)
- **Display** — `Error::Any` changes from `#[error("any error {0:?}")]` to
  `#[error("{0}")]`: a status error displays as its message (`"email taken"`),
  and any other anyhow error displays its message instead of its debug
  representation. Server errors still never expose it to clients.
- Statuses in the 1xx–3xx range are passed through as-is (the default renderer
  treats everything non-5xx with the message body); 4xx/5xx is the intended
  use.

### Tests

- Default renderer: `Err(Error::with_status(CONFLICT, "email taken"))?` → 409
  with body `email taken`; `with_status(NOT_FOUND, ..)` → 404.
- 5xx: `with_status(SERVICE_UNAVAILABLE, "secret")` → 503 with the generic
  `internal server error` body, no leak.
- Custom renderer (`Router::error_handler` and `set_error_handler`): sees
  `err.status() == 409` and `err.to_string() == "email taken"`.
- `Error::Any` Display for a plain anyhow error prints its message.

---

## 5. Proxy-aware request helpers

The server marks whether the immediate peer is a trusted proxy by inserting a
`TrustedPeer(bool)` extension when the connection has a peer address
(`trusted_proxies` non-empty and the peer matches one of the networks);
requests constructed manually and Unix-socket peers are untrusted. All
forwarded headers are ignored unless the peer is trusted.

```rust
impl Request {
  /// "http" or "https". Honors X-Forwarded-Proto (first comma-separated
  /// value) only from a trusted proxy; falls back to the absolute-form URI
  /// scheme, then "http".
  pub fn scheme(&self) -> &'static str;

  /// host[:port]. Honors X-Forwarded-Host (first value) only from a trusted
  /// proxy; falls back to the Host header, then the URI authority.
  pub fn host(&self) -> Option<&str>;

  /// The token from `Authorization: Bearer <token>` (scheme case-insensitive,
  /// token trimmed, empty → None).
  pub fn bearer_token(&self) -> Option<&str>;

  /// (username, password) from `Authorization: Basic base64(user:pass)`.
  /// Missing colon, invalid base64, non-UTF-8, or another scheme → None.
  pub fn basic_auth(&self) -> Option<(String, String)>;
}
```

- `X-Forwarded-Proto` values other than `http`/`https` (case-insensitive) fall
  through to the default; the return type stays `&'static str` ("http" or
  "https" only).
- `X-Forwarded-Host`/`X-Forwarded-Proto` lists take the **leftmost** value
  (the client-facing one, added by the first proxy); `X-Forwarded-For` keeps
  its existing right-to-left walk.
- `basic_auth` accepts standard base64 with or without padding and splits at
  the first `:` (empty passwords are allowed: `user:` → `("user", "")`).
- Parsing only — policy (rejecting, challenging) stays in middleware.

### Tests

- Untrusted peer: `X-Forwarded-Proto: https` and `X-Forwarded-Host: evil` are
  ignored → `scheme() == "http"`, `host()` is the `Host` header.
- Trusted peer (`trusted_proxies(["127.0.0.0/8"])` in `TestServer::spawn_with`):
  forwarded proto/host honored; `"https, http"` → `"https"`;
  `"ftp"` → falls back to `"http"`; host falls back to `Host` when the header
  is absent.
- `bearer_token`: exact, case-insensitive scheme, surrounding spaces, empty
  token → None, other scheme → None.
- `basic_auth`: `user:pass`, `user:` (empty password), `:pass`, missing
  colon → None, junk base64 → None, unpadded base64 accepted, non-Basic
  scheme → None.

---

## 6. `TestServer` upgrades

### 6.1 Cookie jar (opt-in on both test clients)

```rust
impl TestServer {
  /// Enables the cookie jar: every Set-Cookie is stored and replayed on
  /// requests that carry no explicit Cookie header. Off by default.
  pub fn cookie_jar(self) -> Self;
  /// The stored value for `name`, if any.
  pub fn cookie(&self, name: &str) -> Option<String>;
  /// Drops every stored cookie.
  pub fn clear_cookies(&self);
}
```

- A small `Jar { enabled, entries: Vec<(String, String)> }` behind a
  `Mutex`; no new dependency (first `name=value` pair before `;`).
- Recording: every response's `Set-Cookie` headers are stored when the jar is
  enabled; a repeated name replaces the value; `Max-Age` wins over
  `Expires`; an empty value, a non-positive `Max-Age`, or a past `Expires`
  deletes the entry, and expired entries are dropped lazily.
- Replay: a request with an explicit `Cookie` header (any header list entry
  named `cookie`, case-insensitive) sends only what the caller passed; a
  request without one gets `Cookie: a=b; c=d`.
- Off by default keeps existing `TestServer` tests byte-for-byte unchanged.

### 6.2 In-memory client — `TestClient`

**Finding that shapes the design.** `hyper::body::Incoming` has no public
constructor in hyper 1.13.1 (all constructors are `pub(crate)`), so no
`Request` can be built outside a hyper connection and a direct in-memory
`Router::dispatch` call is impossible without changing `Request`'s public
type. The in-memory client therefore runs the **real server path** over an
in-process pipe: a `tokio::io::duplex` pair, a `hyper_util` auto server
connection (`serve_connection_with_upgrades`, the same builder the accept
loop uses) serving a `Svc::for_test` on one end, and a hyper HTTP/1.1 client
connection on the other. No socket, no port, no listener;
`Svc → server::dispatch → Router::dispatch` runs unchanged (body limit,
extensions, span, panic containment included).

```rust
pub struct TestClient { /* router, cookie jar */ }

impl TestClient {
  pub fn new(router: Router) -> Self;                         // no await: nothing to bind
  pub fn cookie_jar(self) -> Self;
  pub fn cookie(&self, name: &str) -> Option<String>;
  pub fn clear_cookies(&self);
  pub async fn get(&self, path: &str) -> TestResponse;
  pub async fn post(&self, path: &str, body: impl Into<Bytes>) -> TestResponse;
  pub async fn request(&self, method: &str, path: &str, body: Option<Bytes>) -> TestResponse;
  pub async fn request_with(&self, method: &str, path: &str,
                            headers: &[(&str, &str)], body: Option<Bytes>) -> TestResponse;
  pub async fn request_stream(&self, method: &str, path: &str,
                              headers: &[(&str, &str)], body: crate::Body) -> TestResponse;
}
```

- Lives in `desirable::test` next to `TestServer`; the same request-builder
  and response-collection helpers are shared by both. `TestClient` is
  `Clone` (clones share the router and the cookie jar, so one client can be
  moved into several tasks); it speaks HTTP/1.1 only and uses the server
  defaults, so raw malformed-request tests and WebSocket upgrades remain a
  `TestServer` concern.
- `TestServer` keeps `addr()`/`url()`/`spawn`/`spawn_with` and gains the jar
  plus `request_stream`.
- The in-memory service (`Svc`) presents the loopback peer `127.0.0.1` (so
  `client_ip()` resolves and `trusted_proxies` can mark it trusted) and is
  configured per client with `body_limit(n)`, `no_body_limit()`, and
  `trusted_proxies([..])` (defaults: 2 MiB body limit, no trusted proxies,
  fresh never-cancelled shutdown/readiness tokens). Connection-level knobs
  (timeouts, connection caps, TLS) stay a `TestServer` concern.
- A response always resolves; connection errors are test bugs and panic like
  `TestServer`'s.

### 6.3 Streaming request-body helper

```rust
server.request_stream("POST", "/upload", &[("content-type", "application/octet-stream")], body).await
```

- Takes a `desirable::Body` — `Body::channel(cap)` and `Body::stream(...)`
  both work. Chunks are written as they are produced (chunked
  transfer-encoding; no `Content-Length`), so a producer can sleep between
  chunks or stop early.
- Typical use: create `(sender, body) = Body::channel(4)`, spawn the
  producer, await `request_stream`. `Content-Type` defaults to
  `application/octet-stream` when no header is given, as with `post`.
- Available on `TestServer` and `TestClient`.

### Tests

- Cookie jar: login sets a cookie, next request without headers carries it;
  explicit `Cookie` header overrides; `Max-Age=0` / empty value deletes;
  `clear_cookies`; `cookie(name)`; two cookies joined in one header; jar off
  by default sends nothing.
- `TestClient`: GET/POST/request_with; headers reach the handler; state and
  middleware behave as under `TestServer`; 404; a panicking handler yields a
  500 through `Server::dispatch`'s containment.
- `request_stream` on both clients: three chunks arrive in order at a handler
  draining `body_stream()`; total length matches; handler-visible path and
  body correct.

---

## Behavior changes (upgrade notes)

1. `Error::Any` now displays the inner error's message (`{0}`) instead of its
   debug representation.
2. `Error::is_server_error()` covers every 5xx, so a `with_status` 5xx keeps
   the generic body and is logged.
3. `Router::merge` returns `&mut Self`; statement-position callers are
   unaffected.
4. `Router::with_state` no longer overwrites a state of a different type; all
   types coexist. Same-type calls still replace, as before.
5. `Router::merge` no longer discards the target's state: types the parent
   does not define become available (parent wins on a conflict).
6. `TestServer` behavior is unchanged unless `cookie_jar()` is enabled.

---

## Acceptance criteria

- `cargo fmt --check` passes.
- `cargo clippy --all-targets --all-features -- -D warnings` passes.
- `cargo test` and `cargo test --all-features` pass.
- `RUSTDOCFLAGS=-D warnings cargo doc --no-deps` passes.
- `cargo check --all-features --all-targets` passes on Rust 1.88.
- `cargo semver-checks --all-features --baseline-rev v3.10.0` reports no
  breaking changes.
- The `examples` workspace compiles and is clippy-clean.
- The ignored-doc budget (`tests/doc_ratchet.rs`) still holds at 62; new docs
  are runnable doctests.
- A nested SPA under `/app-a` serves its own `index.html` for unknown paths
  while the parent's fallback handles everything else.
- A merged sub-router's state is visible to its handlers.
- `Err(Error::with_status(..))` produces that status under both the default
  and a custom error renderer.
- No new default dependencies; version is `3.11.0`.

## Implementation order

1. Typed state (foundation for `merge` and `nest`): `StateLayer`, router
   state map, `Request::state` walk, `merge` carry.
2. Status-carrying errors: `with_status`, `StatusError`, `status()`,
   `is_server_error()`, `Error::Any` display.
3. Nesting: `Mount`/`NestedEndpoint`, dispatch selection, URI stripping,
   shared `catch_panic` helpers.
4. Router consistency: chainable `merge`, `any`.
5. Proxy-aware request helpers: `TrustedPeer`, `scheme`/`host`/`bearer_token`/
   `basic_auth`.
6. Test tools: jar + shared request plumbing, `TestClient`, `request_stream`.
7. Docs: README, CHANGELOG, ROADMAP, version bump, plan checkboxes.
8. Verification sweep.

## Files touched (expected)

| File | Change |
|------|--------|
| `src/router.rs` | `nested` mounts, `NestedEndpoint`, `nest`, `any`, chainable `merge` + state merge, dispatch ordering, `StateLayer` insert, docs |
| `src/request.rs` | `StateLayer`, `TrustedPeer`, `state()` walk, `scheme`/`host`/`bearer_token`/`basic_auth`, docs |
| `src/error.rs` | `with_status`, `StatusError`, `status()`, `is_server_error()`, `Error::Any` display, docs |
| `src/server.rs` | `TrustedPeer` insert, `catch_panic`/`panic_message` → `pub(crate)`, `Svc::for_test` |
| `src/test.rs` | cookie jar, `TestClient`, `request_stream`, shared request plumbing, docs |
| `src/lib.rs` | `test` module docs (no new root re-exports needed) |
| `tests/composition.rs` (new) | nest, merge, any, typed state e2e |
| `tests/error_status.rs` (new) | `with_status` default/custom renderers, 5xx masking, Display |
| `tests/request_helpers.rs` (new) | scheme/host trust gating, bearer/basic parsing |
| `tests/test_client.rs` (new) | cookie jar, `TestClient`, `request_stream` |
| `README.md` | nest, any, typed state, `Error::with_status`, request helpers, test tools |
| `CHANGELOG.md`, `ROADMAP.md`, `Cargo.toml` | 3.11.0 entry, Released row, version bump |
| `docs/superpowers/specs/2026-12-19-desirable-v3.11-design.md`, `docs/superpowers/plans/2026-12-19-desirable-v3.11.md` | this design and the plan |

## Follow-up extensions (landed in the same release)

Five items were added after the first implementation pass, before release:

1. **Parameterized mount prefixes** — `:param` segments in `nest` prefixes,
   with params merged into the request (`MountPattern`, `path_segments`,
   longest/literal/first specificity).
2. **Cookie jar expiry** — `Max-Age` precedence over `Expires`, a past
   `Expires` deletes, and expired entries are purged lazily.
3. **`TestClient` configuration** — `body_limit(n)`, `no_body_limit()`,
   `trusted_proxies([..])`, and a loopback peer (`127.0.0.1`) so
   `client_ip()` and proxy trust behave like `TestServer`.
4. **`examples/composition`** — two nested SPAs, an API sub-router with its
   own state and JSON error renderer, a `:id` mount parameter, a merged
   router, and `Error::with_status` (with a `TestClient` test).
5. **All remaining doc examples compile** — the 62 `rust,ignore` blocks under
   `src/` and the 9 README snippets converted to `rust`/`rust,no_run`
   (feature-gated README blocks behind hidden `#[cfg(feature = "..")]`
   modules); `tests/doc_ratchet.rs` scans `src/` + `README.md` with budget 0;
   `TestResponse::header_str` added alongside.

---

## Risks and open questions

1. **`merge` return type `()` → `&mut Self`** is technically a signature
   change. 3.9.0 shipped the same change for `at`/`get`/`with`/`fallback`/...
   in a minor; `cargo-semver-checks` against v3.10.0 settles whether the
   gate flags it (record the outcome in the changelog; the roadmap directs
   the change either way).
2. **URI rewriting for mounts** must keep the query and never produce an
   invalid path: the stripped remainder is always `/` or a suffix starting
   with `/` of an already-valid path, so `PathAndQuery::from_maybe_shared`
   cannot fail; a defensive error path maps to `Error::Any` anyway.
3. **Nested panic rendering** catches at the child boundary so the child's
   error handler applies; parent middleware then sees an `Ok(500 response)`
   rather than an unwind. Documented as the nested error boundary.
4. **`Incoming` unconstructible** forces the duplex+hyper design for
   `TestClient`; per-request overhead (one duplex, one handshake, two tasks)
   is acceptable for tests, and it is the only way to run the real `Svc` path
   without a socket.
5. **State layers** add one small `StateLayer` insertion per request only for
   routers that define typed state; the public `state` field and the legacy
   extension stay for compatibility.
6. **Cookie jar parsing** only needs the first `name=value` pair and the
   `Max-Age` attribute; attributes are otherwise ignored (no domain/path
   scoping — a test client is a single origin).
7. **`nest` precedence when the parent also registers the same path** — the
   parent's route wins for that method; documented and tested rather than
   merged into an error.
