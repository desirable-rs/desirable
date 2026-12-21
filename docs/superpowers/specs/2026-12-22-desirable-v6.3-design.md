# Desirable 6.3.0 WebSocket handshake context design

## Theme

Carry handshake identity and application state into the upgraded lifetime.

Versions 6.1 and 6.2 made WebSocket connections observable, timed, drainable,
negotiable and bounded. The callback still loses most of the HTTP request at
the upgrade boundary. A room route cannot read its captured path parameter, an
authentication middleware cannot pass a typed user identity into the socket
handler, and router state requires callers to capture a separate `Arc` in every
callback closure.

Version 6.3.0 preserves a compact handshake snapshot in `WebSocketContext`.
Existing callbacks and constructors remain compatible. No dependency or
feature-flag changes.

## Handshake metadata

`WebSocketContext` gains read-only access to the validated handshake request:

- `method()` and `uri()`;
- `path()` and `query()`;
- `headers()`, `header(name)` and `header_str(name)`;
- `params()` and `param(name)` for raw route and mount captures.

The snapshot is captured before the HTTP request is consumed by the upgrade.
It therefore includes parameters added by `Router::nest` and the final request
headers seen by the WebSocket route. The URI path is the same mount-relative
path visible to an HTTP handler at that route, with the query preserved. Raw
captures keep the same no-decoding contract as `Request::params`.

Header and extension values are not printed by `WebSocketContext`'s `Debug`
implementation. Only the connection ID, request ID, protocol, client IP, path,
readiness and shutdown state remain visible in diagnostics.

## Router state

The active `StateLayer` chain is copied into the handshake snapshot. Its maps
are already `Arc`-backed and shared by the router, so retaining it does not
duplicate application state.

`WebSocketContext::state::<T>()` follows the same inner-wins lookup as
`Request::state::<T>()`, including state inherited from parent routers. The
lookup implementation is shared with `Request` so nested and merged router
semantics cannot drift.

## Opt-in request extensions

Cloning every request extension would retain request-scoped middleware
objects, completion scopes and accounting guards for the lifetime of a
WebSocket. Version 6.3 therefore captures extensions explicitly:

```rust
WebSocketOptions::new()
  .capture_extension::<CurrentUser>()
```

`capture_extension::<T>()` requires `T: Clone + Send + Sync + 'static`, matching
the `http::Extensions` insertion contract. Repeating the same type is
idempotent. At upgrade, the configured types are cloned into an `Arc`-backed
snapshot and exposed through `WebSocketContext::extension::<T>()`.

The captured value is a clone of the value inserted before the handler runs.
Request-scoped middleware cleanup and persistence do not extend into the
upgraded connection. In particular, applications should capture an
immutable identity or authorization value rather than expecting a session
handle mutated after upgrade to be persisted by the handshake middleware.

## Compatibility

All new APIs are additive:

- `WebSocketContext` gains metadata, state and extension accessors.
- `WebSocketOptions` gains `capture_extension::<T>()`.
- Existing `Request::state` behavior and all WebSocket registration methods
  are unchanged.

The snapshot uses existing `Arc` and `Extensions` types and adds no dependency.

## Verification

Real-socket tests cover:

- route and nested-mount captures, path, query and headers;
- router state inherited through nested routers;
- authentication middleware inserting a typed value that the WebSocket
  callback reads through `WebSocketContext::extension`;
- uncaptured extensions remaining unavailable;
- HTTP/2 extended CONNECT preserving method, query and headers;
- existing lifecycle, protocol, limits, split and graceful-drain suites.

The release requires default and all-feature tests, strict Clippy, rustdoc
with warnings denied, examples test/check/Clippy, the routing oracle, Rust
1.88, package verification, advisory checks and semver checks against v6.2.0.
