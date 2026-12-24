# Desirable 7.0 cleanup design

## Theme

Correct API shapes that make common mistakes easy, and remove compatibility
layers that keep two ways of expressing the same behavior. This is a breaking
release; 6.x stays supported for applications that cannot migrate yet.

Version 6.8.0 is the last 6.x line. It added the missing 6.x ergonomics
(`json_with_status`, per-path limits, `Router::scope`, Redis rate limits,
structured-log hooks), which also exposed the remaining inconsistencies this
release removes.

## Scope

### Included

1. Make `Response` status explicit and remove `u16` status arguments.
2. Replace registration-order `Router::route_layer` with `Router::scope`.
3. Give `Request` one body method per representation and hide its fields.
4. Make the session handle usable without `lock().unwrap()` and remove
   lossy session string/map escape hatches.
5. Keep optional dependency types (`multer`, `tungstenite`) out of the
   framework's public error signatures.
6. Make the default error renderer use the same client-safe messages as
   `public_message()`.
7. Collapse duplicate logger constructors and remove tiny compatibility
   aliases.
8. Re-export the third-party types that already appear in public signatures
   (`Bytes`, `Cookie`, `SameSite`).

### Not included (settled decisions)

- No extractors, route macros or tower interop.
- `Router::with` remains router-wide for every route and 404/405 fallback.
- `Router::merge` / `Router::nest` scope and mount-precedence rules stay.
- `Middleware` / `Endpoint` keep dynamic dispatch.
- MSRV stays 1.88 and edition stays 2024.
- Default builds keep the 6.x dependency budget; no new default dependency.

## Breaking changes

### 1. Explicit response status

`Response::json` always returns 200, while `Response::json_with_status`
exists for every other status. That split lets an error envelope ship with
HTTP 200. `Response::with_status(u16, String)` returns text, not JSON, and
mixes `u16` with `StatusCode` throughout the response API.

7.0 makes status explicit:

```rust
impl Response {
  /// JSON response with an explicit status.
  pub fn json<T: serde::Serialize>(status: StatusCode, payload: T) -> Self;
  /// JSON response with 200 OK.
  pub fn json_ok<T: serde::Serialize>(payload: T) -> Self;
  /// Text response with an explicit status.
  pub fn text(status: StatusCode, body: impl Into<String>) -> Self;
  /// Fixed static text without body allocation.
  pub fn status_text(status: StatusCode, body: &'static str) -> Self;
  /// Redirect with an explicit status.
  pub fn redirect(status: StatusCode, url: &str) -> Result<Self>;
}
```

Removed:

- `Response::json_with_status` (replaced by `Response::json(status, payload)`)
- `Response::with_status(u16, String)` (replaced by `Response::text(status, body)`)
- `Response::redirect(u16, &str)` (now takes `StatusCode`)
- `ResponseBuilder::status_u16` (use `status(StatusCode)`)
- `IntoResponse for (u16, T)` (use `(StatusCode, T)`)
- The debug-only JSON error-envelope warning; explicit status makes it
  unnecessary.

`ResponseBuilder::json` becomes fallible (`Result<Response>`), matching
`text` and `body`: invalid headers queued by `header` / `header_str` must not
panic only on the JSON terminal path.

Migration: every `Response::json(x)` becomes `Response::json_ok(x)` (or
`Response::json(StatusCode::OK, x)`); every `json_with_status(s, x)` becomes
`json(s, x)`; status literals become `StatusCode` constants.

### 2. `Router::scope` replaces `route_layer`

`route_layer` has registration-order scope, while `with` is router-wide and
order-independent. The names look similar but mean opposite things. 6.8 added
`scope(middleware, |r| { ... })` and a debug warning on late `route_layer`
calls; 7.0 removes `route_layer` and its `route_middlewares` machinery.

```rust
let mut api = Router::new();
api.route_layer(Auth);
api.get("/users", list_users);

// 7.0
let mut api = Router::new();
api.scope(Auth, |api| {
  api.get("/users", list_users);
});
```

Routes and mounts registered inside the closure are scoped; routes before or
after it are not. Fallbacks remain router-wide only. `merge` continues to
carry a child router's router-wide middleware as a child scope.

### 3. Request body names and field encapsulation

`Request::body::<T>()` parses JSON, `body_json` is a second spelling, and raw
bytes are `bytes()`. The generic `body` name suggests raw data. 7.0 keeps
`bytes()` and renames JSON parsing to `json()`:

```rust
let user: User = req.json().await?;       // was req.body() / req.body_json()
let raw = req.bytes().await?;            // unchanged
let form: Login = req.form().await?;      // unchanged
let pairs = req.form_pairs().await?;      // unchanged
```

Fields `Request::inner`, `Request::params`, and `Request::remote_addr` become
private. Accessors:

- `req.params()` (existing)
- `req.remote_addr() -> Option<&SocketAddr>` (new)
- `req.hyper() -> &HyperRequest` / `req.hyper_mut() -> &mut HyperRequest`
  (replaces `req.inner` and the `&mut self` `Request::inner()` method)
- `Request::into_parts(self)` returns `(HyperRequest, Params, Option<Arc<SocketAddr>>)`
  for tests and middleware that need ownership.

`Request::new(HyperRequest, remote_addr)` stays for tests. `Request::cookie`
and `Response::set_cookie` keep the same behavior, but `Cookie` and `SameSite`
are re-exported at the crate root so applications do not need a direct
`cookie` dependency.

### 4. Session handle and session data

`req.session()` currently returns a handle that dereferences to
`Mutex<Session>`, forcing `req.session().lock().unwrap()` everywhere and
leaking a poisoned lock as a panic. `Session::get_str` returns raw JSON
storage for values inserted through `insert` (for example `"\"v\""` for an
inserted string), while `data_mut` bypasses serialization.

7.0 makes `SessionHandle` a direct facade:

```rust
req.session().insert("user_id", 42)?;
let uid: Option<i32> = req.session().get("user_id")?;
req.session().destroy();
req.session().regenerate_id();
```

- `SessionHandle` no longer implements `Deref<Target = Mutex<Session>>`;
  its methods lock internally and recover a poisoned lock rather than
  panicking.
- Remove `Session::get_str`, `Session::remove_str`, `Session::data`, and
  `Session::data_mut`. Use typed `get::<String>` / `remove::<String>` or
  `insert` / `remove`. `Session::with` exposes a scoped mutable view for
  bulk operations.
- `Session::get` / `insert` / `remove` return `std::result::Result<_, SessionError>`
  (handlers still use `?` because `Error::Session` implements `From`).
  `SessionError::Serialization` is actually used; `NotFound` and `KeyNotFound`
  are removed.
- `SessionConfig::try_new(signing_key)` and `SessionManager::try_new(config)`
  return a typed `SessionConfigError` instead of panicking on a short key or
  returning `&'static str` for reserved cookie prefixes/`__Host-` violations.
  `SessionConfig::new` and `SessionManager::new` remain panicking convenience
  constructors for static configuration.
- `SessionConfig` fields stay public for this release; making the config
  opaque conflicts with the existing builder/getter naming and is deferred.

`SessionData` keeps its fields and serialized format; existing cookies remain
compatible.

### 5. Optional dependency boundaries

With `multipart` enabled, `MultipartField` is a `multer::Field` type alias,
its methods return `multer::Error`, and `Error::Multipart` wraps
`multer::Error`. Applications must know the optional dependency's API to name
or match errors. The same problem exists for `tungstenite::Error` in
WebSocket callbacks.

7.0 makes both errors framework-owned:

- `desirable::multipart::MultipartField` is a wrapper around the parser field
  with `name`, `file_name`, `content_type() -> Option<&str>`, `headers`,
  `index`, `chunk`, `bytes`, `text`, and `text_with_charset`. `chunk`,
  `bytes`, and `text` return `crate::Result`; body-limit failures map to
  `Error::BodyTooLarge` (413), other parse failures to `Error::Multipart`
  wrapping an opaque `MultipartError`. `multer` no longer appears in public
  signatures or docs.
- `WebSocketError` is a non-exhaustive framework error implementing
  `std::error::Error` (`Closed`, `Timeout`, `Capacity`, `Protocol`, `Io`,
  `Other` plus helper predicates). `WebSocketSender`, `WebSocketReceiver`,
  `WebSocketConn`, and `TestWebSocket` use it instead of `tungstenite::Error`.
  `Message`, `CloseFrame`, and `CloseCode` stay re-exported through
  `desirable::websocket`.
- Feature flags and private dependencies are unchanged.

Migration: `field.bytes().await?` keeps working for handlers returning
`desirable::Result`; matching `multer::Error` or `tungstenite::Error` changes
to the framework error types. `field.content_type()` changes from
`Option<&mime::Mime>` to `Option<&str>`.

### 6. Client-safe default error bodies

The default renderer currently sends `err.to_string()` for every 4xx, which
includes parser diagnostics, while custom renderers use
`Error::public_message()`. 7.0 makes the default use `public_message()` too:
4xx responses keep explicit `Error::with_status` messages, framework parse
errors become short safe text (`bad request`, `request body too large`,
`unsupported media type`), and 5xx remains `internal server error`. Full
diagnostics stay in logs/`Display`.

`set_error_handler` moves from first-write-wins `OnceLock` to a replaceable
global renderer, with `clear_error_handler()` for tests and embedded apps.
Existing one-time startup use is unaffected.

### 7. Duplicate constructors and small aliases

Removed in 7.0:

| 6.x | 7.0 |
| --- | --- |
| `Router::route_layer(m)` | `Router::scope(m, \|r\| { ... })` |
| `Server::run_graceful(router)` | `Server::run(router)` or `run_with_shutdown` |
| `ServeDir::spa_fallback(name)` | `ServeDir::fallback(name)` |
| `Sse::with_replay(n)` | `SseReplay::new(n)` |
| `StructuredLogger` + `HookedStructuredLogger` | one `StructuredLogger`; `Logger::structured().on_response(hook)` |
| `Logger::structured_on_response(hook)` | `Logger::structured().on_response(hook)` |
| `SessionHandle::Deref<Target = Mutex<Session>>` | direct `SessionHandle` methods |
| `Response::json_with_status` | `Response::json(status, payload)` |
| `Response::with_status` | `Response::text(status, body)` |

`StructuredLogger` remains `Clone` (not `Copy`) because the hook is an `Arc`.
Plain `Logger` stays for quick logging, but `Logger::structured()` is the
documented production form.

### 8. Canonical re-exports

Public signatures already mention types from optional/default dependencies.
7.0 adds crate-root re-exports so callers do not need direct dependencies:

```rust
use desirable::{Bytes, Cookie, SameSite};
use desirable::{AllowedMethods, BodyLimitValue, ClientIp};
```

Existing module paths remain valid for unaffected types.

## Technical debt resolved in the same release

- Remove `route_middlewares` / `route_middlewares_arc` and the debug warning
  after deleting `route_layer`.
- Remove `warn_on_error_envelope` and its debug JSON parse now that status is
  explicit in `Response::json`.
- Remove duplicate `SESSION_ID_LENGTH` constants and centralize session
  config validation in `SessionConfigError`.
- Move the process-global strong-ETag cache in `fs` behind a bounded
  per-`ServeOptions`/process cache (private implementation; no signature
  change).
- Deduplicate `TestServer` / `TestClient` request verbs behind an internal
  shared request helper; their public APIs stay the same.
- Mark `docs/articles/*` as historical; keep `README.md`, `docs/*.md` and
  compiled migration guides current.
- Fix the stale ROADMAP deferred entry that says Redis rate-limit backends
  stay downstream despite the 6.8 `redis` feature.

Follow-ups deliberately left out of 7.0: `Metrics` method labels, `ServeDir`
cache-pattern grammar unification with router path patterns, and an opaque
`Body` representation. Each is additive or can wait for its own design.

## Migration guide and compatibility

Add `docs/migration-7.md`, compiled as a doctest during implementation, with
the mechanical mappings above and before/after examples for JSON envelopes,
router scopes, sessions, multipart and WebSocket callbacks. Link it from
`docs/upgrading.md` and the README's upgrade note. Add
`docs/migration-7.md` to the published package include list.

No 6.x deprecation shims are added. 6.8.0 remains the migration source. The
major release is allowed to break only through the explicit
`cargo semver-checks --release-type major` CI path against `v6.8.0`.

## Acceptance

1. `cargo fmt --check` and
   `cargo clippy --all-targets --all-features -- -D warnings`.
2. Default and all-feature tests plus doctests, including the new migration
   guide.
3. `cargo doc --no-deps --all-features` with `RUSTDOCFLAGS=-D warnings`.
4. Rust 1.88 MSRV, examples workspace check/tests/clippy.
5. `cargo semver-checks --all-features --baseline-rev v6.8.0 --release-type major`
   and `cargo deny --all-features --offline check advisories`.
6. No public signature mentions `multer::Error`, `tungstenite::Error`, or
   `u16` status arguments; `Response::json` requires an explicit status;
   `Router::route_layer` is absent; `Request` fields are private.
7. Existing signed session cookies, routing precedence, `Router::with`
   scoping, and default server behavior other than the documented 4xx body
   text and `set_error_handler` replacement are unchanged.
