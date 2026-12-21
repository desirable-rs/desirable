# Desirable 5.5.0 API and composition design

## Theme

Remove repeated plumbing while keeping the framework's small surface.

The 5.4 allocation gate is in place. Version 5.5.0 freezes new protocol and
middleware features and audits the calls application code makes every day.
Every addition must replace a repeated pattern visible in the examples,
README, or tests. Existing signatures and behavior remain unchanged.

## Audit findings

- Handlers repeatedly write
  `req.state::<T>().ok_or_else(|| error_msg("missing T"))?`. Missing state is
  an internal configuration failure, so every caller creates the same 500.
- `Router::with_state` and `Router::error_handler` consume `self`, while route,
  middleware, fallback, nest, and merge methods take `&mut self`. Adding state
  or an error renderer after registering a route requires reassigning the
  router.
- Building a nested application inline needs a temporary `Router`, several
  statements, and a final `nest` call.
- `Request::header` returns `HeaderValue`, while `TestResponse::header_str`
  already exposes the common UTF-8 string view. Request IDs are available only
  through `extensions().get::<RequestIdValue>()`.
- `Response::builder().header(...)` requires manually parsing both header
  names and values even for static string literals.
- `TestClient` and `TestServer` wrap GET and POST but force PUT, PATCH, DELETE,
  and HEAD tests through the generic request method.

## Request helpers

Add three borrowed accessors:

- `Request::header_str(&self, name) -> Option<&str>` returns the first header
  value when it is visible ASCII. It mirrors `TestResponse::header_str`.
- `Request::request_id(&self) -> Option<&str>` reads the value installed by an
  earlier [`RequestId`](crate::RequestId) middleware without exposing the
  extension key.
- `Request::require_state<T>(&self) -> Result<Arc<T>>` returns shared state or
  an internal `Error::Message` containing the Rust type name for diagnostics.
  It renders as a generic 500, like other internal messages. `Request::state`
  remains the optional form.

All helpers borrow and add no allocations on the success path.

## Router configuration and nesting

Add mutable equivalents of the two consuming configuration methods:

- `Router::set_state<T>(&mut self, state: T) -> &mut Self`
- `Router::set_error_handler(&mut self, renderer) -> &mut Self`

`with_state` and `error_handler` become thin builder-style wrappers around
them, preserving existing code and semantics. Mutable configuration can be
chained directly into route registration.

Add:

```rust
Router::nest_with(&mut self, prefix: &str, configure: impl FnOnce(&mut Router)) -> &mut Self
```

It creates a fresh child router, runs the closure, and calls `Router::nest`
with that child. It therefore has exactly the same isolation as `nest`:
child fallbacks, middleware, state, error renderer, and mount captures apply
inside the prefix; the parent remains responsible outside every mount.

No closure-based merge is added because merge deliberately discards child
fallbacks and error renderers; a separate helper would blur that difference.

## Response headers

Add `ResponseBuilder::header_str(name, value) -> Self`. It forwards string
names and values to Hyper's response builder. Invalid names or values are
recorded by the builder and returned by the terminal `body` or `text` call.
The infallible `json` terminal path panics on builder errors, matching its
existing contract. Existing typed `header(HeaderName, HeaderValue)` remains
available.

## Test client verbs

Add `put`, `patch`, `delete`, and `head` to both `TestServer` and
`TestClient`:

- `put(path, body)` and `patch(path, body)` accept `impl Into<Bytes>`.
- `delete(path)` and `head(path)` send no body. Tests that need a DELETE body
  use the existing generic `request`.

The methods delegate to the same request path and cookie jar, so behavior is
identical to calling `request` directly.

## Documentation and example

Add `docs/composition.md`, compiled as a doctest, with a decision table for:

- router-wide `with` versus registration-order `route_layer`;
- `nest`, `nest_with`, and `merge`;
- state and error-renderer scope;
- startup `route_conflicts()` checks.

Update the composition example to use `nest_with`, `set_state`,
`set_error_handler`, and `require_state`. Update the README quick start and
API overview to show the new helpers without hiding the existing forms.

## Compatibility and verification

All changes are additive. `with_state`, `error_handler`, `nest`, `header`,
and the generic test request methods retain their signatures and behavior.
No dependency or feature flag is added.

Socket and in-memory tests cover successful and missing state, UTF-8 header
access, request IDs, child isolation through `nest_with`, mutable
configuration after route registration, invalid builder headers, and all new
test verbs. Doctests compile the composition guide and README snippets.
