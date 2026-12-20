# Upgrade from desirable 3.14 to 4.0

Keep Rust 1.88 or later. Change the dependency to `desirable = "4"` when
4.0 is published. The feature names stay the same.

## Router and response access

| 3.x access | 4.0 replacement |
| --- | --- |
| Set `router.prefix` | `Router::new().prefix("/api")` before registering routes |
| Inspect `router.prefix` | `router.path_prefix()` |
| Push to `router.middlewares` | `router.with(middleware)` or `router.route_layer(middleware)` for subsequent routes only |
| Count global middleware | `router.middleware_count()` |
| Write to `router.routes` | `router.at(method, path, handler)` |
| Read `router.routes` | Iterate `router.routes()` for `(&Method, String)` pairs |
| Assign fallback fields | `router.fallback(handler)` and `router.method_not_allowed(handler)` |
| Assign `router.state` or read the bare type-erased extension | `Router::new().with_state(value)` and `req.state::<T>()` |
| Read or write `response.inner` | `as_inner()`, `as_inner_mut()`, or `headers()` and `headers_mut()` |
| Move or construct the underlying response | `response.into_inner()` and `Response::from(http_response)` |

The route iterator includes merged and nested registrations with their path
parameters. It omits implicit HEAD handling and fallbacks. Duplicate registrations
can appear. The order does not specify which handler wins. Remove any custom
implementation of the hidden `Endpoint::desirable_route_template` hook. The
router now owns this metadata.

## Errors and pattern matching

Add a wildcard arm to matches on `Error`, `SessionError`, `Body`,
`ConnectionPhase`, `RateLimitKey` and `RateLimitDecision`. These enums can grow
in minor releases. Use `Error::with_status` as before. Custom renderers matching
`Error::Any` must now handle `Error::Status { status, message }` separately or
read `err.status()`. Keep internal 5xx messages out of client responses.

## Sessions

Use `desirable::session::OffsetDateTime` for `SessionData.created`,
`SessionData.accessed`, both session getters and the access time in
`SessionStore::refresh`. Replace `Utc::now()` with `OffsetDateTime::now_utc()`
and `now.signed_duration_since(start).num_seconds()` with
`(now - start).whole_seconds()`. Store TTLs still use `std::time::Duration`.

Existing 3.14 signed JSON cookies retain RFC 3339 timestamps. Keep the same
key and expiration settings. Custom stores using a native chrono database
binding need a time-compatible binding or explicit conversion.

## Static files and TLS

The existing builder methods remain available. To reuse one policy, clone
a `ServeOptions` and pass it to both endpoints with `with_options`. This
replaces cache, compression and ETag settings. Apply individual overrides
afterwards. Directory index, fallback and per-path rules survive replacement.

The TLS helper keeps its byte-slice API. PEM parsing now uses rustls pki-types.
Match the returned I/O error kind instead of relying on parser error strings.
