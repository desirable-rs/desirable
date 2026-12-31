# Roadmap

This document tracks what has been delivered, what is planned next, what is
deliberately deferred, and the reasoning behind each decision. Anything marked
**deferred** is a conscious trade-off for the framework's lightweight
positioning — not an oversight. Each deferred item is worth its own design
round when a real need arrives.

Last updated 2027-01-01. Released baseline [7.3.0](CHANGELOG.md#730---2027-01-01).

## Release plan

### 7.x — Bound work without changing application defaults

The [validation and routing milestone](docs/superpowers/specs/2027-01-01-desirable-v7.3-design.md)
shipped in 7.3.0: applications can reuse rules across request formats and
reject unsupported media types before the handler runs. Existing parsers keep
their defaults.

| Target | Priority | User outcome | Decision |
| --- | --- | --- | --- |
| 7.0.1 | P0 | Keep sessions across split Cookie fields and stream gzip through empty or large chunks | Released |
| 7.1.0 | P1 | Keep a concurrency slot while a download or SSE body is active | Released |
| 7.2.0 | P1 | Avoid repeated path splitting across policy rules | Released; path split once per rule selection |
| 7.3.0 | P1 | Report field errors, share handlers across methods and speed up route matching | Released |
| Later | P2 | Distinguish reads and writes on the same route in Prometheus | Deferred pending a concrete dashboard query |

These are planning targets. The [7.x design and acceptance criteria](docs/superpowers/specs/2026-12-28-desirable-v7.x-design.md)
define what would justify each change. Fixes can ship independently.
Use the next appropriate version for accepted work if a proposal is deferred.
Keep the 7.0 public API, default feature set and existing wire formats usable
throughout 7.x.

### Milestone details

[5.1.0](https://github.com/desirable-rs/desirable/releases/tag/v5.1.0)
passed [CI](https://github.com/desirable-rs/desirable/actions/runs/50636018066).
See the [parameter migration guide](docs/migration-5.md) for 4.x applications.

Version 5.2 combines startup diagnostics, cache variation and representation
selection in one additive release. The [composition application](examples/composition/src/main.rs)
exercises all three APIs with the default feature set.

| Target | Priority | User outcome | Decision |
| --- | --- | --- | --- |
| 5.1.0 | P0 | Choose client-facing text in custom error responses | Released |
| 5.2.0 | P1 | Diagnose duplicate routes and serve cache-aware representations | Released |
| 5.3.0 | P0 | Finish resource lifetimes on failure paths | Released |
| 5.4.0 | P1 | Measure and protect hot-path performance | Released |
| 5.5.0 | P2 | Make the public API and documentation more coherent | Released |
| 5.6.0 | P2 | Validate the production deployment story | Released |
| 6.0.0 | Demand-gated | Remove APIs only when concrete breakage buys real simplicity | Released |
| 6.1.0 | P1 | Operate long-lived WebSocket connections in production | Released |
| 6.2.0 | P1 | Negotiate WebSocket protocols and bound slow writers | Released |
| 6.3.0 | P1 | Carry authenticated identity and app state into WebSocket callbacks | Released |
| 6.4.0 | P1 | Isolate WebSocket delivery with bounded per-connection queues | Released |
| 6.5.0 | P1 | Reduce request hot-path overhead to the first framework tier | Released |
| 6.6.0 | P1 | Make performance and production stability reproducible | Released |
| 6.7.0 | P1 | Act on real-application API ergonomics feedback | Released |
| 6.8.0 | P1 | Act on multi-replica limits, scoping and observability feedback | Released |
| 7.0.0 | P0 | Correct misleading APIs and remove compatibility layers | Released |

### 5.1.0 — Client-facing errors

The [original composition example](https://github.com/desirable-rs/desirable/blob/v5.0.0/examples/composition/src/main.rs)
serialized the full diagnostic text in a custom JSON renderer. The default
renderer already masks 5xx errors. [The design](docs/superpowers/specs/2026-12-20-desirable-v5.1-design.md)
adds a borrowed `Error::public_message()` for opt-in custom responses.
Explicit 4xx messages are application-controlled. A real-socket test covers
a nested API returning a conflict, a parse failure, an upstream failure,
a panic and a successful follow-up.

### 5.2.0 — Route diagnostics and representation selection

[Combined design and measurements](docs/superpowers/specs/2026-12-20-desirable-v5.2-release.md)
and [conflict test matrix](docs/superpowers/specs/2026-12-20-desirable-v5.2-design.md).

- `Router::route_conflicts()` explains which duplicate handlers win within
  a registration table. Calling it is optional. It shares the matcher grammar
  and leaves dispatch unchanged.
- `Response::vary()` adds a request field without duplicating existing names.
  CORS and compression use the same membership rule across repeated Vary
  lines. Compression preserves opaque values.
- `Request::preferred_media_type()` chooses from the application's offers.
  The handler controls rendering, 406 policy and cache variation. See
  [socket tests](tests/negotiation.rs) for exclusions, repeated fields,
  HEAD, 304 and both middleware orders.

### 5.3.0 — Failure-path resource ownership

**Released 2026-12-21**
[Design](docs/superpowers/specs/2026-12-21-desirable-v5.3-design.md).
This release froze new feature work and made failure paths finish what they
start:

- Unix listeners distinguish stale sockets from active sockets and unrelated
  filesystem objects, and remove only the socket they created.
- `save_body_to` commits a complete temporary file and preserves the previous
  destination on read, limit, write, rename, or cancellation failure.
- Streaming request bodies drain a bounded suffix after crossing the body
  limit, keeping the `413` and HTTP/1.1 connection reusable when the client has
  finished sending.
- TLS handshakes observe listener shutdown instead of retaining permits for
  the full handshake timeout.
- SSE replay pumps are owned by the listener task scope.
- Seeded adversarial routing, cancellation, and connection-churn tests extend
  the reliability baseline.

### 5.4.0 — Measured request-path allocations

**Released 2026-12-21**
[Design](docs/superpowers/specs/2026-12-21-desirable-v5.4-design.md) and
[measurements](docs/superpowers/specs/2026-12-21-desirable-v5.4-release.md).

- Replace the parameter tree with a compact sorted vector that reserves two
  entries and shares route/mount names as `Arc<str>`.
- Keep up to two matcher capture ranges inline, removing spill allocation for
  common one- and two-capture routes.
- Keep the first completion observation and structured log inline and share
  reserved fallback labels.
- Add `cargo bench --bench allocations` plus thread-local allocation budgets
  in `tests/performance_budgets.rs`; wall-clock timing stays out of CI.
- Keep the public middleware traits unchanged. The measured per-layer boxing
  cost does not justify a breaking redesign.

### 5.5.0 — API and composition ergonomics

**Released 2026-12-21**
[Design](docs/superpowers/specs/2026-12-21-desirable-v5.5-design.md).

- Add `Request::require_state`, `Request::header_str`, and
  `Request::request_id` to remove repeated extension and missing-state
  plumbing while preserving the optional forms.
- Add mutable `Router::set_state` and `Router::set_error_handler`, plus
  closure-based `Router::nest_with` with the same isolation as `nest`.
- Add `ResponseBuilder::header_str` for string-like header construction whose
  validation errors surface through the terminal body method.
- Add `put`, `patch`, `delete`, and `head` helpers to both test clients.
- Add a doctested composition guide and update the composition example and
  README to use the new helpers.

### 5.6.0 — Production deployment and fail-closed sessions

**Released 2026-12-21**
[Design](docs/superpowers/specs/2026-12-21-desirable-v5.6-design.md).

- Add `FallibleSessionStore`, `SessionManager::with_fallible_store` and the
  fallible persistence and revocation methods while retaining the existing
  `SessionStore` contract.
- Make `SessionLayer` fail closed with generic `503` responses on load, save,
  refresh and revocation failures. A load failure runs no handler, and
  protected output or false success cookies are discarded when persistence
  cannot be confirmed.
- Expand the authentication stack into a runnable production reference with
  separate migration, bootstrap and serving commands, Redis session and quota
  adapters, dependency probes, protected metrics, blocking password work,
  request and connection limits and graceful drain settings.
- Add [deployment](docs/deployment.md) and [upgrade](docs/upgrading.md)
  guides, an unprivileged container image, opt-in Compose services and
  examples-workspace tests in CI.
- Make the token-bucket unit tests deterministic instead of depending on
  wall-clock sleep scheduling.

### 6.0.0 — One fail-closed session contract

**Released 2026-12-21**
[Design](docs/superpowers/specs/2026-12-21-desirable-v6.0-design.md) and
[migration guide](docs/migration-6.md).

- Unify `SessionStore` around result-returning load, save, refresh and remove
  operations. Remove `FallibleSessionStore` and
  `SessionManager::with_fallible_store`.
- Make `persist_session` and `revoke_session` return framework results.
  Remove their infallible and `try_*` compatibility pairs.
- Make fail-closed backend handling the default for every server-side
  session. Preserve cookie format, rolling expiration, fixation defense and
  middleware ordering.
- Update the README, deployment, upgrade, Redis adapter and authentication
  reference documentation.
- Let CI accept an explicit major semver check while keeping same-major API
  compatibility checks strict.

### 6.1.0 — Production WebSocket lifecycle

**Released 2026-12-22**
[Design](docs/superpowers/specs/2026-12-21-desirable-v6.1-design.md).

- Add `WebSocketContext` with connection identity, request correlation,
  proxy-aware client IP and access to listener readiness and drain signals.
- Add `WebSocketOptions` for resource limits, automatic heartbeats, idle
  expiry, connection metrics and graceful drain behavior. Existing WebSocket
  registration APIs and callback signatures remain compatible.
- Send `1001 Going Away` when a listener drains, with an opt-out for
  applications that persist state and choose their own close code.
- Add explicit Ping, Pong and close-code controls, terminal close reasons and
  atomic duplicate-close suppression across callbacks, timers and shutdown.
- Add connection-lifetime `WebSocketMetrics` with Prometheus output, plus
  HTTP/1.1 and HTTP/2 extended-CONNECT helpers on `TestServer`.
- Update the WebSocket example with production lifecycle controls and a
  `/metrics` endpoint.

### 6.2.0 — WebSocket negotiation and bounded delivery

**Released 2026-12-22**
[Design](docs/superpowers/specs/2026-12-22-desirable-v6.2-design.md).

- Add server-preference subprotocol negotiation for HTTP/1.1 Upgrade and
  HTTP/2 extended CONNECT, with strict validation and `400` rejection for
  missing or malformed offers.
- Expose the negotiated protocol through `WebSocketContext::protocol()` and
  the WebSocket test client.
- Add an opt-in send timeout covering writer-lock wait and transport flush.
  Timed-out writes wake blocked receivers, close as abnormal and increment a
  dedicated metric.
- Make `WebSocketSender` cloneable for multi-task producers sharing one split
  connection.
- Add send-timeout Prometheus accounting and update the README, deployment
  guide and WebSocket example.

### 6.3.0 — WebSocket handshake context

**Released 2026-12-22**
[Design](docs/superpowers/specs/2026-12-22-desirable-v6.3-design.md).

- Preserve validated handshake method, URI, mount-relative path, query,
  headers and route captures in `WebSocketContext`.
- Share `Request::state` lookup semantics through
  `WebSocketContext::state::<T>()`, including nested-router state inheritance.
- Add opt-in `WebSocketOptions::capture_extension::<T>()` for authentication
  middleware identities and other cloneable application values.
- Keep request-scoped middleware objects from being retained unless explicitly
  captured, and keep headers, query values and extensions out of `Debug`.
- Preserve the existing `WebSocketContext` unwind-safety auto traits.

### 6.4.0 — WebSocket outbound queues

**Released 2026-12-22**
[Design](docs/superpowers/specs/2026-12-22-desirable-v6.4-design.md).

- Move each connection's writer into a dedicated task with a bounded data
  queue and a priority control lane for Ping, Pong and automatic flushes.
- Add `WebSocketOptions::outbound_queue_capacity`, defaulting to 64, and keep
  Close frames ordered after already queued application messages.
- Add non-blocking `try_send` and `try_send_text` methods that return the
  original message through `WebSocketTrySendError` when full or closed.
- Extend `send_timeout` to queue admission, waiting behind earlier messages
  and the transport write.
- Add `WebSocketMetrics::outbound_queue_full()` and Prometheus accounting for
  rejected non-blocking sends.
- Update the README, deployment guide and WebSocket example.

### 6.5.0 — Request hot-path performance

**Released 2026-12-23**

- Elide request span creation, instrumentation and timing when no tracing
  dispatcher has been initialized.
- Collapse internal server lifecycle, proxy and task state into one request
  extension while preserving public `ClientIp` and `BodyLimitValue` behavior.
- Share shutdown and readiness tokens through one listener `Arc` instead of
  cloning and dropping locked `CancellationToken` handles per request.
- Skip `catch_unwind` polling wrappers in `panic = "abort"` builds while
  retaining containment in unwind builds.
- Use startup-owned fixed-state fast hash maps for routes, matcher literal
  branches and typed state.
- Local instruction-count comparisons put the request path in the first
  framework tier, about 7% above `warp` and 12% above raw Hyper, with roughly
  11% to 12% fewer instructions than 6.4.0.

### 6.6.0 — Verifiable production performance and resilience

**Released 2026-12-23**
[Design](docs/superpowers/specs/2026-12-23-desirable-v6.6-design.md).

- Commit the cross-framework comparison workspace with pinned framework
  versions, identical response validation, raw RPS/p99/instruction results and
  README table generation.
- Add a real-socket soak harness covering HTTP/1.1, HTTP/2, SSE disconnects,
  oversized bodies, WebSocket churn and slow consumers.
- Gate pull requests with response equivalence, a short soak and fuzz-target
  compilation. Run long soak and fuzz workloads on schedules.
- Add `SECURITY.md` and a threat model covering trust boundaries, untrusted
  inputs, existing mitigations and audit focus.
- Keep the published crate free of harness dependencies and preserve the
  public API.

### 6.7.0 — Application feedback ergonomics

**Released 2026-12-24**

- Add `Response::json_with_status` and `Response::status_text`; clarify the
  fixed-200 behavior of `Response::json` and the text content type of
  `Response::with_status`.
- Add `Router::body_limit_for` and `Router::timeout_for` per-path overrides so
  router-wide limits can allow larger uploads and longer timeouts without
  splitting routers; `BodyLimit::for_path` and `Timeout::for_path` provide the
  middleware-level equivalent. Multiple limit/timeout layers combine with the
  smallest limit / shortest deadline.
- Render `BodyLimit`, `Timeout`, `Csrf`, `RateLimit` and `ConcurrencyLimit`
  rejections through the active error renderer when installed, preserving
  default plain-text responses otherwise.
- Add `Request::bytes`, `Request::query_required`, multipart field error
  mapping to `413`, and `test::MultipartBody` with
  `post_multipart`/`request_multipart` helpers.
- Document the `AppError` JSON envelope pattern, JSON 404/405 fallbacks,
  multipart field methods, and custom health handlers.

### 6.8.0 — Multi-replica limits, scoping and observability

**Released 2026-12-25**

- Add path exemptions and per-path policies to `RateLimit` and
  `ConcurrencyLimit` (`except`, `skip_paths`, `for_path`, `Router::rate_limit_for`),
  with pattern wildcards allowed anywhere (`/api/pay/*/notify`) and namespaced
  rate-limit buckets per override.
- Add `StoreErrorPolicy` / `RateLimit::on_store_error` and `429` quota headers.
- Add the optional `redis` feature with `RedisRateLimitStore` and
  `RateLimit::with_redis`.
- Add `Router::scope` and a debug-build `route_layer` misuse warning.
- Add `Request::form_pairs`, `TestClient::with_peer` and form request helpers,
  `StructuredLogger::on_response` / `AccessResponse`, and a debug-build warning
  when `Response::json` sends an error-shaped envelope with status 200.
- Document multi-replica Redis rate limits, router scopes and the new helpers.

### 7.0.0 — Correctness cleanup

**Released 2026-12-25**
[Design](docs/superpowers/specs/2026-12-25-desirable-v7.0-design.md) ·
[Migration guide](docs/migration-7.md).

Correct APIs where the 6.x shape makes the wrong call the easiest call, and
remove compatibility layers that duplicate one behavior.

| Area | 7.0 change |
| --- | --- |
| Explicit response status | `Response::json(status, payload)` + `json_ok(payload)`; remove `json_with_status`, `with_status(u16, ..)`, `status_u16`, `(u16, T)` responses; `ResponseBuilder::json` returns `Result` |
| Router middleware | Remove registration-order `route_layer`; use `Router::scope(mw, \|r\| { ... })` |
| Request surface | Rename JSON parsing to `Request::json()`; remove `body_json`/`body::<T>`; make `inner`/`params`/`remote_addr` private with accessors and `into_parts()` |
| Sessions | `SessionHandle` manages locking internally. Remove `get_str`/`remove_str`/`data`/`data_mut`. Report configuration errors through `SessionConfigError` |
| Optional dependency errors | Wrap `multer` and `tungstenite` errors in framework types (`MultipartError`, `WebSocketError`) |
| Error rendering | Default renderer uses `Error::public_message()`; replaceable global `set_error_handler` + `clear_error_handler()` |
| Duplicate aliases | Remove `Server::run_graceful`, `ServeDir::spa_fallback`, `Sse::with_replay`; one `StructuredLogger` |
| Canonical exports | Re-export `Bytes`, `Cookie`, `SameSite`, `AllowedMethods`, `BodyLimitValue`, `ClientIp` |

Technical debt cleaned in this release: delete `route_layer` storage/state,
delete the debug JSON-envelope warning, consolidate session validation and ID
constants, move the static-file strong-ETag cache behind a bounded private
cache, deduplicate test-client request verbs, update `docs/articles` as
historical and fix the stale Redis deferred note.

The [7.x plan](#release-plan) evaluates method labels and keeps the static
cache and middleware pattern languages distinct. Making the public `Body`
variants private would require a major release.

### 7.0.1 — Split cookie and gzip streaming fixes

**Released 2026-12-28**
[Design and acceptance criteria](docs/superpowers/specs/2026-12-28-desirable-v7.x-design.md#701--protect-existing-applications).

- Read split `Cookie` header fields in order across request, session and CSRF
  lookups; the first matching pair wins and base64 padding survives.
- Skip empty gzip input frames, bound input work per poll and output per frame
  at 64 KiB, and terminate errored streams without a valid completion trailer.
- Add HTTP/2 split-cookie, delayed/failing stream and middle-wildcard public
  tests, and correct wildcard rustdoc.

### 7.1.0 — Streaming body concurrency slots

**Released 2026-12-28**
[Design and acceptance criteria](docs/superpowers/specs/2026-12-28-desirable-v7.x-design.md#71--limit-active-http-response-streams).

- Add opt-in `ConcurrencyLimit::hold_for_streaming_body()`; a streaming body
  owns the existing permit and releases it exactly once at end, error, reset
  or drop while full responses, HEAD, bodyless statuses and upgrades still
  release at handoff.
- Cover HTTP/1.1 disconnects, HTTP/2 resets, trailers, failures, timeouts,
  compression order and upgrades over real sockets.
- Document bounded SSE deployment and extend the soak harness with a
  saturated stream scope that recovers after disconnect and during shutdown.

### 7.2.0 — Single-split path policy matching

**Released 2026-12-28**
[Design and acceptance criteria](docs/superpowers/specs/2026-12-28-desirable-v7.x-design.md#72--reduce-the-cost-of-per-path-limits).

- Split a request path once per non-empty per-path rule selection and match
  every candidate against borrowed segments; empty rule sets stay
  allocation-free and 1, 16 and 128 rules cost one allocation per selection.
- Preserve winning rule sources, values and rate-limit namespaces, with
  differential tests for repeated slashes, percent-encoded and Unicode
  segments, ties, prefixed/merged/nested routers and URI rewrites.
- Extend allocation budgets and `middleware_overhead` timings for path-policy
  selection and per-path body-limit dispatch.

### 7.3.0 — Validation, guards and routing

**Released 2027-01-01** · [Design and acceptance criteria](docs/superpowers/specs/2027-01-01-desirable-v7.3-design.md)

- Share `Validate` rules across JSON, forms, queries and typed path captures.
  Collect ordered field errors with `Validation`. Preserve 400 and 413
  responses and expose rule failures as 422.
- Register a shared endpoint with `Router::methods`. Match unambiguous paths
  directly and store the first named parameter inline.
- Apply `RequireContentType` or a custom `guard` to selected routes without
  consuming a body. Use the active error renderer for rejections.
- Record final status and template for scoped observers, including merged
  routes. Skip completion bookkeeping for trees without middleware.
- Reduce dispatch future sizes and reuse borrowed path segments across
  body-limit, timeout and rate-limit overrides on each router.
- Correct `InvalidParam.name` for path parsing failures while retaining
  the default error text.

### Later — Method-level metrics

Method-level metrics remain deferred: no concrete dashboard query in the 7.x
review justified the extra opt-in series (up to 6,150 additional series per
registry). Revisit with an actual query and scrape measurements before adding
method counters.

### Later — demand-gated simplification

Further breaking changes beyond 7.0 remain demand-gated. Each change must
identify the real application problem it removes or the maintenance cost it
lowers.

## Previous design decisions

### 4.0.1 — Respect refused encodings

[Design](docs/superpowers/specs/2026-12-20-desirable-v4.0.1-design.md).
In 4.0.0 [dynamic gzip](src/middleware/compression.rs) and
[precompressed files](src/fs.rs) used prefix matching on a single field.
Both now use the [shared parser](src/encoding.rs).

Socket regressions cover dynamic gzip and precompressed files, including
repeated fields, explicit refusals, wildcards, weights, validators, HEAD and
ranges. Identity remains the fallback when no supported coding is acceptable.

### 4.1.0 — Bound concurrent handlers

Connection limits do not bound simultaneous HTTP/2 requests. Rate limiting
controls arrival rate while slow handlers can still accumulate.

[Design and measurements](docs/superpowers/specs/2026-12-20-desirable-v4.1-design.md).
The opt-in `ConcurrencyLimit` shares capacity across clones. A saturated
scope returns 503 with Retry-After immediately. Slots cover downstream
execution through response handoff. [Socket tests](tests/concurrency.rs)
exercise shared pools, isolation, errors, timeouts, panic, HTTP/2 reset
and long-lived response bodies.

### 4.2.0 — Structured access logs

[Design](docs/superpowers/specs/2026-12-20-desirable-v4.2-design.md).
`Logger::structured()` shares the completion boundary with metrics. Access
events use route templates and the final response code, with a separate
cancellation outcome. Request ID logging requires explicit opt-in.
[Socket tests](tests/structured_logs.rs) cover rendered errors, privacy,
timeouts, overload, retained requests, HTTP/2 resets and WebSocket upgrades.

### 4.3.0 — Track background work through shutdown

[Design](docs/superpowers/specs/2026-12-20-desirable-v4.3-design.md).
`Request::spawn_tracked` admits work until drain starts and returns a Tokio
join handle. [Socket tests](tests/tracked_tasks.rs) cover task outcomes,
cooperative shutdown, deadline expiry, listener cancellation and multiple
listeners. The README demonstrates one bounded cache cleanup job.

### 4.4.0 — Routing contracts and measurement

The [contract tests](tests/route_contract.rs) cover registration order,
nested shadowing, URI rewriting and wire encoding. The [HTTP measurements](docs/superpowers/specs/2026-12-20-desirable-v4.4-design.md)
show fewer allocation calls for misses, method mismatches and mounts.
Both experimental matchers reduced allocations on dynamic routes. Neither
showed a consistent latency advantage in the initial run.

### 4.5.0 — Backend decision

The [ordered-pair comparison](docs/superpowers/specs/2026-12-20-desirable-v4.5-design.md)
found different winning handlers in both alternatives. Version 4.5 kept
route-recognizer and added regression tests for ambiguous dispatch.

### 4.6.0 — Framework-owned matching

The [ordered segment trie](docs/superpowers/specs/2026-12-20-desirable-v4.6-design.md)
preserves branch ordering and greedy capture splits. The old engine remains
a test reference. Production uses only its public Params type.

### 4.7.0 — Matcher hardening

The [matcher hardening report](docs/superpowers/specs/2026-12-20-desirable-v4.7-design.md)
covers reproducible differential tests, mixed traffic over concurrent HTTP
connections and reduced allocation for overlapping routes. Registration and
the public parameter type remain unchanged. The synthetic workload still
needs validation against application traffic.

### 5.0.0 — Own path parameters

The [design](docs/superpowers/specs/2026-12-20-desirable-v5.0-design.md)
and [migration guide](docs/migration-5.md) cover the public type change.
Keep the old matcher isolated in a standalone test crate. Existing routes,
typed parameter access and middleware dispatch keep their behavior.

## Release gates and scope

- Keep Rust 1.88 and edition 2024. Compare against the previous stable tag.
  Require source-compatible APIs throughout 7.x and document behavior
  corrections in the release's upgrade note.
- Before implementation, write a milestone design in `docs/superpowers/specs/`
  covering public behavior, failure modes, compatibility and test cases.
  Add real-socket regressions and usage examples with each feature.
- Apply the [release process](#release-process) plus MSRV, docs with warnings
  denied, advisory checks, package verification and the affected feature alone.
  Keep the signed 3.14 cookie fixture in the regression suite.
- Patch confirmed regressions promptly without waiting for the next feature.
  Directory listing, HTTP/3, Tower interop and backend integrations remain
  subject to the [deferred decisions](#deferred-still-conscious-trade-offs).

## Released

| Version | Theme | Delivered |
|---------|-------|-----------|
| 1.1.0 | Dependencies + infrastructure | 21 crates upgraded (rand 0.9 migration), graceful shutdown (Ctrl+C), CORS middleware, Logger middleware, `Response::set_header`/`with_header` |
| 1.2.0 | Developer experience | `Response::json` without `'static` bounds (returns `Response` directly — **breaking**), `Response::builder()`, `query_or_default()`, `body_json()`, `param_str()`, `IntoResponse` for `serde_json::Value` |
| 1.3.0 | Security + correctness | `ServeDir` path-traversal protection (403), default 404 status fix, `405 + Allow` semantics, static-file `Content-Type` detection, `form()` parsing, `header()`/`cookie()` accessors, `Response::html()`, RequestId middleware |
| 1.4.0 | Routing maturity | Router nesting (`prefix()` + `merge()` with scoped middleware), HEAD→GET fallback with body stripping, directory `index.html`, cookie API (`set_cookie`/`remove_cookie`/`append_header`), Timeout middleware, **fix**: `merge()` no longer drops parent routes of shared methods |
| 1.5.0 | Production operations | Connection draining with configurable timeout (`TaskTracker` + hyper `graceful_shutdown`), `try_bind()`, `run_with_shutdown()`, TCP_NODELAY, static-file `ETag`/`Last-Modified`/`304` |
| 1.6.0 | Semantics + protection | Error→status mapping (400/413/500), 5xx bodies no longer leak internals, static-file 404, BodyLimit middleware (413, incl. chunked via `Limited`), RateLimit middleware (429 + Retry-After, per-IP token buckets), connection-error logging |
| 1.7.0 | DX completion | Typed app state (`with_state` + `req.state::<T>()`), SIGTERM graceful shutdown, trailing-slash tolerance, process-wide `set_error_handler()`, `Next::run` error propagation |
| 1.8.0 | Session automation | `SessionLayer` middleware (load-from-cookie, auto `Set-Cookie` only when modified, tamper resilience), `Request::session()` handle |
| 1.7.1 | Docs only | README refresh (badges, compile-verified quick start, middleware overview) |
| 1.9.0 | Performance + architecture | Zero-alloc dispatch, cookie-padding truncation fix (security), single-open static files, `session.rs` split into a directory module, content-type constant unification |
| 1.10.0 | Middleware hot paths | Cors precomputed header values, borrowing session-cookie lookup, no redundant stat for static files, wrapper-free routes without middleware, allocation-free RequestId generation |
| 2.0.0 | Streaming bodies | Concrete `Body` enum (`Full` / `Streaming`), `Body::stream` + `Body::channel` (SSE-capable), static files stream by default with exact `Content-Length`; `utils` removed |
| 2.1.0 | Content negotiation & caching | `Compression` middleware (feature-gated gzip), precompressed `.gz`/`.br` static assets, `Cache-Control` config, `Session::destroy()` with deletion-cookie integration, CI `--all-features` coverage |
| 2.2.0 | Static files & proxy environments | Single-range requests (206/416 + If-Range), strong SHA-256 ETag option with caching, `trusted_proxies` + `Request::client_ip()` (rightmost-untrusted X-Forwarded-For), RateLimit keyed on resolved client IP |
| 2.3.0 | WebSocket | `Router::websocket` + `WebSocketConn`/`WebSocketUpgrade` behind the `websocket` feature (tokio-tungstenite); hyper `Upgraded` bridged to tokio IO for tungstenite |
| 2.4.0 | Server capabilities | Unix domain socket servers (`bind_unix`), `run_tcp_listener` for pre-bound listeners, multi-listener deployments with shared shutdown, `http1_header_read_timeout` slow-loris protection |
| 2.5.0 | TLS + HTTP/2 | `tls` feature: rustls acceptor with ALPN h2/h1 negotiation (e2e-verified h2 over TLS), PEM config helper; `tls` dependency subtree isolated behind the feature |
| 2.5.1 | Security patch | Session expiry enforced server-side (cookies replayable past `max_age`); rate-limit map eviction hardened against flush attacks |
| 2.6.0 | HTTP semantics | Malformed JSON/urlencoded bodies map to 400 (typed errors preserved through the `Result` boundary), chunked 413, `Router::head()` routes reachable, method-gated Range/304 (412 for other methods), dir-index MIME |
| 2.7.0 | Operational hardening | Fatal accept errors no longer orphan in-flight connections (drain runs either way, transient errors retried), bounded shutdown-aware TLS handshakes, WS sessions tracked by graceful shutdown, declared MSRV 1.88, CI/Jenkins test coverage fixed |
| 2.7.1 | Docs only | Documentation aligned with behavior (error status mapping, header read timeout default, rate-limit keying, session doctest) |
| 2.8.0 | Hot-path allocations & syscalls | Zero-alloc cookie lookup (parse only the match), fewer static-file syscalls (redundant `metadata`/`fstat` removed, `ServeDir` base resolved once), builder-time `HeaderValue` parsing (`Cache-Control`), precomputed deletion cookie, allocation-free 429, zero-copy fixed-text responses, single-pass `Cow`/`Bytes` responses |
| 2.8.1 | Negotiation allocations | Allocation-free `Accept-Encoding`/content-type case-insensitive matching in static serving and the gzip middleware; CHANGELOG link/tag backfill (v1.0.0–v1.2.0) |
| 2.9.0 | Routing algorithmics | O(1) static-route fast path in front of the linear pattern tables, explicit `Router::head()` routes made reachable (HEAD table consulted before the GET fallback), axum-style static-over-param precedence, streaming strong-ETag hashing (no whole-file buffer) |
| 3.0.0 | Breaking convergence | Internal types de-pubbed (`Svc`, `dispatch`), dead `Request::mk_request` removed; trait-redesign declined on benchmark evidence (~38 ns/layer); extractor decision finalized (no extractors, no macros); MSRV 1.88 / edition 2024 confirmed |
| 3.0.1 | Docs only | README refreshed for 3.x (version refs, MSRV, dependency count, missing capability sections); 5 zero-argument handler closures fixed in doc examples |
| 3.1.0 | Focused examples | Six one-feature runnable demos (SSE, sessions, static files, middleware tour, WebSocket, TLS) — compile-verified, smoke-tested, clippy-clean examples workspace; `examples/README.md` index |
| 3.2.0 | Safe defaults & testability | Default 2 MiB request-body limit (configurable, middleware overrides) — **behavior change**; `desirable::test` module (`TestServer`/`TestResponse`/`raw_request`, zero deps); per-request `tracing` span with method/path/request-id; `Server::max_connections` fail-fast cap |
| 3.3.0 | Server-side sessions | `SessionStore` trait + built-in zero-dep `MemorySessionStore`: cookie carries only the signed session ID, enabling real revocation, unbounded session size, and restart invalidation; `read_session` became async (**breaking**); Redis/DB stores via the object-safe trait |
| 3.4.0 | Uploads & request streaming | `RequestBodyStream` (`body_stream`/`save_body_to`) with limit enforcement; streaming `multipart/form-data` parsing behind the `multipart` feature (multer), semantic error mapping (415/400/413); `example-uploads` |
| 3.5.0 | Dep refresh + connection hygiene | Dependency majors migrated (rand 0.10, hmac 0.13, sha2 0.11, base64 0.23, tokio-tungstenite 0.30); bounded drain of unread bodies on 413 so error responses survive connection close instead of being destroyed by a TCP reset |
| 3.6.0 | Production security suite | `Csrf` middleware (double-submit cookie, constant-time compare), `SecurityHeaders` middleware (nosniff/frame-options/HSTS/CSP, pre-parsed), session-fixation defense (store-mode `regenerate_id` auto-revokes the pre-login entry) |
| 3.7.0 | Observability | Request span completed with `http.status`/`http.duration_ms` (zero-config full record); zero-dep `Metrics` middleware (status-class counters, in-flight gauge, duration sum) with snapshot API + Prometheus text output |
| 3.8.0 | Middleware + shutdown + SPA | `Router::with` back to router-wide semantics (all routes + 404/405, merge scopes preserved) + explicit `route_layer` + `fallback`/`method_not_allowed` setters + per-router `error_handler`; connection-error classification + `Server::shutdown_token()`/`Request::shutdown()`/`on_connection_error`; `ServeDir::fallback` SPA hosting + `Router::fallback` root resolution + public `resolve_within` + MIME completion; `Sse`/`Response::event_stream` helper |
| 3.9.0 | Static policy + DX polish | `ServeDir::cache_control_for` per-path/wildcard cache rules + `immutable_assets()`; prefix-aware fallback static resolution; chainable Router registration methods; `BodySender`/`TestServer`/README docs and cache/prefix/chaining tests |
| 3.10.0 | Failure containment & protocol hardening | Always-on panic containment (500 + keep-alive connection survives, span status/duration recorded, `Metrics` in-flight drop guard); `anyhow::Error` through the error pipeline; streaming gzip (bounded-chunk `GzipBody`, `Vary: Accept-Encoding`, `206`/SSE skips, strong ETag weakened, `Compression::builder().streaming(false)` opt-out); `http2_keep_alive`/`http2_max_concurrent_streams`/`http1_keep_alive`; `WebSocketLimits` + `Router::websocket_with` + `1009` close on overflow; `Health::live()`/`Health::ready()`, `Request::is_ready()`, `Server::drain_notice`; CI gates (msrv/docs/examples/semver-checks/audit) + dependabot; 24 core doctest conversions, README doctests, ignored-doc ratchet; unused `mime` dependency removed |
| 3.11.0 | App composition & error ergonomics | `Router::nest(prefix, router)` mounts sub-apps whole (routes, middleware, 404/405, error renderer, state; mount-relative paths, query preserved, `:param` mount captures, longest/most-specific prefix wins); chainable `Router::merge` carrying target state and nested mounts; `Router::any` across the nine standard methods; per-type state (`with_state` × N coexisting, `state::<T>()` by type, inner-wins layers); `Error::with_status(status, msg)` through `?` inside `Error::Any` (+ `Error::Any` shows the inner message, `is_server_error()` covers all 5xx); `Request::scheme()`/`host()` trust-gated on trusted proxies, `bearer_token()`/`basic_auth()`; `TestClient` in-memory over a duplex pipe with loopback peer + `body_limit`/`no_body_limit`/`trusted_proxies`, opt-in cookie jar on both test clients (`Max-Age`/`Expires`), `request_stream` chunked uploads; `examples/composition`; all 62 remaining `src/` doc blocks converted (ignored-doc budget 0) |
| 3.12.0 | Observability and shared quotas | Final response accounting, bounded route metrics and Prometheus histograms, TraceContext, custom rate limit keys and shared RateLimitStore |
| 3.13.0 | Session lifetime and browser policies | Sliding renewal, idle expiry, store TTL and cleanup, cookie prefix validation, origin-aware CSRF, dynamic CORS, isolation headers and pre-bound TestServer listeners |
| 3.14.0 | Static hosting and real-time streams | Reader bodies, UTF-8 downloads, static preconditions and indexes, optional MIME detection, SSE replay and heartbeats, split WebSocket IO and HTTP/2 extended CONNECT |
| 4.0.0 | API cleanup and dependency migrations | Private router and response storage, route introspection, extensible enums, explicit HTTP errors, shared static options, time sessions and rustls PEM loading |
| 4.0.1 | Content coding negotiation | Shared Accept-Encoding parser, explicit refusals, weighted selection and Vary on eligible identity responses |
| 4.1.0 | Overload protection | ConcurrencyLimit with shared capacity, immediate 503 responses and configurable Retry-After |
| 4.2.0 | Structured access logs | Route templates, final response status, cancellation events, optional correlation IDs and shared completion timing with metrics |
| 4.3.0 | Tracked background tasks | Listener-scoped jobs, shared drain deadline, private matcher adapter and reduced parameter copying |
| 4.4.0 | Routing contracts and measurement | Deferred mount captures, fewer method probes and loopback dispatch benchmarks |
| 4.5.0 | Dynamic matcher decision | Ordered pattern comparisons, overlap regressions and registration memory measurements |
| 4.6.0 | Framework-owned routing | Ordered segment trie, inline capture storage and differential tests against the previous engine |
| 4.7.0 | Matcher hardening | Reduced allocation on competing matches, seeded comparisons and concurrent HTTP load tests |
| 5.0.0 | Framework-owned parameters | Public Params and Iter, owned nested captures and removal of route-recognizer from the package |
| 5.1.0 | Client-facing errors | Opt-in public messages for custom renderers and updated JSON examples |
| 5.2.0 | Route diagnostics and representation selection | Duplicate registrations, Vary handling and weighted Accept selection |
| 5.3.0 | Failure-path resource ownership | Atomic uploads, safe Unix socket lifecycle, bounded streaming drain, TLS shutdown cancellation and tracked SSE pumps |
| 5.4.0 | Measured request-path allocations | Compact shared-name Params, inline capture/observer storage, allocation benchmark and thread-local regression budgets |
| 5.5.0 | API and composition ergonomics | Request helpers, mutable router configuration, `nest_with`, string response headers, test verbs and a doctested composition guide |
| 5.6.0 | Production deployment and fail-closed sessions | Fallible session storage, generic 503 failure semantics, production auth reference, deployment/upgrade guides and container workflow |
| 6.0.0 | One fail-closed session contract | Unified result-returning SessionStore, removed transitional session APIs, migration guide and explicit major-version semver policy |
| 6.1.0 | Production WebSocket lifecycle | Connection context, heartbeat and idle controls, graceful 1001 drain, close-reason metrics and WebSocket test clients |
| 6.2.0 | WebSocket negotiation and bounded delivery | Subprotocol selection, bounded writes, cloneable senders, receiver wake-up and send-timeout metrics |
| 6.3.0 | WebSocket handshake context | Handshake metadata, nested router state, opt-in middleware extension capture and debug-safe identity propagation |
| 6.4.0 | WebSocket outbound queues | Dedicated writer task, bounded FIFO data lane, priority control frames, non-blocking try_send and queue-full metrics |
| 6.5.0 | Request hot-path performance | Disabled-tracing fast path, consolidated server context, shared lifecycle tokens, abort-mode polling and fixed-state routing maps |
| 6.6.0 | Verifiable production performance and resilience | Reproducible framework comparison, real-socket soak, fuzz targets, security policy and threat model |
| 7.0.1 | Split cookie and gzip streaming correctness | Ordered split-Cookie reading and bounded streaming gzip, with socket regressions and middle-wildcard documentation |
| 7.1.0 | Streaming body concurrency slots | Opt-in streaming-body permits in `ConcurrencyLimit`, socket lifetime coverage, bounded SSE documentation and soak recovery verification |
| 7.2.0 | Single-split path policy matching | One path split per rule selection, allocation budgets, timing benchmarks and compatibility tests |
| 7.3.0 | Validation, guards and routing | Reusable `Validate`/`Validation` 422 helpers, content-type and custom guards, `Router::methods`, matcher/parameter/dispatch optimizations and scoped observer fixes |

## Historical baseline at 3.11

3.11.0 closed the app-composition and error-ergonomics gaps identified against
the 3.10.0 tree. The table below re-measures the tree; it is the evidence base
for the milestones that follow, not a wish list.

| Area | Shipped through 3.11.0 | Verified gap |
|------|-------------------------|--------------|
| Failure containment | Panics become `500` through the error pipeline; keep-alive connections stay usable; `anyhow::Error` flows through the renderer; `Metrics` in-flight gauge is panic-safe | Guard-rendered `500`s are not counted in `Metrics` (3.12); `panic = "abort"` builds cannot unwind |
| Compression | gzip for buffered and streamed bodies (`compression`), `Vary`, `206`/SSE skips, ETag weakening, opt-out | No brotli/zstd; no negotiation beyond `Accept-Encoding` presence |
| Protocol tuning | `http1_header_read_timeout`, `http1_keep_alive`, `http2_keep_alive`, `http2_max_concurrent_streams` | No HTTP/2 idle-connection pings (hyper-util has no `keep_alive_while_idle`); knobs are server-wide only |
| WebSocket | HTTP/1.1 upgrade + `WebSocketConn` (`websocket`), per-route `WebSocketLimits`, `1009` close frame on overflow | HTTP/1.1 only; no `split()` for concurrent send/receive |
| Errors | Typed `Error` → status mapping; panic and `anyhow` through the pipeline; `Error::with_status(status, msg)` carries a custom status through `?` inside `Error::Any`; default renderer keeps 4xx messages and masks 5xx | Custom statuses stay inside `Error::Any` until 4.0 promotes `Error::Status`; `Error::Message` is still fixed to 500 |
| App composition | `Router::nest(prefix, router)` mounts sub-apps whole (routes, middleware, 404/405, error renderer, state; mount-relative paths, longest/most-specific prefix wins, `:param` captures); chainable `merge` carrying state and nested mounts; `Router::any`; per-type state (`with_state` × N coexisting, `state::<T>()` by type, inner layers win) | `merge` still discards the target's 404/405 handlers and error renderer (use `nest` for those); `*wildcard` has no special meaning in mount prefixes; state is router-scoped, not request-scoped |
| Sessions | Cookie + server-side stores, fixation defense | Absolute expiry only; the store has no TTL and no sweep; `chrono` (unmaintained) is in the public `SessionData.created` field |
| Rate limiting | Per-IP token buckets | Process-local, keyed on client IP only |
| Metrics | Counters, panic-safe in-flight gauge, duration sum | No route labels, no histogram, no trace-context propagation |
| CORS / CSRF / headers | Baseline set | CORS allows a single origin; CSRF is token-only with no exemptions; no `Permissions-Policy`/COOP/COEP |
| Static hosting | Conditional GET, single range, precompressed, SPA fallback, cache rules | No `Accept-Ranges`, no `If-Match`/`If-Unmodified-Since`, directory index hard-coded to `index.html` |
| Testing | `TestServer` over real TCP (`spawn_with`, `request_with`); `TestClient` in memory (duplex pipe, no socket; loopback peer, `body_limit`/`no_body_limit`/`trusted_proxies`); opt-in cookie jar on both (`Max-Age`/`Expires`); `request_stream` chunked uploads; `TestResponse::header_str` | No WebSocket/TLS helpers beyond raw sockets; `TestClient` speaks HTTP/1.1 only and covers no accept-loop knobs (timeouts, connection caps — `TestServer`'s domain) |
| Docs & CI | CI: build/test/clippy/fmt, msrv (1.88), docs `-D warnings` (all features), examples check + clippy, semver-checks, advisory audit, dependabot; every rustdoc example and every README snippet compiles as a doctest (152 with default features, 158 with `--all-features`), zero `rust,ignore` left; the ratchet covers `src/` + `README.md` with budget 0 | None for coverage — the feature-gated README blocks compile under `--all-features` (CI runs it); runtime behavior is covered by the integration suites, not by doctests |

## Archived plan for 3.10 through 4.0

| Milestone | Theme | New default dependencies |
|-----------|-------|--------------------------|
| 3.10 | Failure containment & protocol hardening | none |
| 3.11 | App composition & error ergonomics | none |
| 3.12 | Observability that scales | none |
| 3.13 | Sessions & security depth | none |
| 3.14 | Static hosting & real-time completion | none (`mime-guess` optional) |
| 4.0 | API cleanup and dependency migrations | none |

These milestones have shipped. The following notes preserve the original scope.

### v3.10 — shipped (2026-12-19)

Theme: *a bug never drops a connection, and nothing leaks on the error path.*
Design: [2026-12-19-desirable-v3.10-design.md](docs/superpowers/specs/2026-12-19-desirable-v3.10-design.md).
Delivered in full; the 3.10.0 CHANGELOG entry is the API reference. Four
places where the implementation settled differently from the design draft,
recorded so later releases do not re-derive them:

- **h2 keep-alive pings only while a stream is open and the connection is
  quiet.** hyper-util's auto builder has no `keep_alive_while_idle`, so idle
  connections receive no PINGs. The knob detects dead peers mid-request
  (long-poll, slow handlers, slow bodies).
- **The panic guard is std-only:** a per-poll `catch_unwind` through
  `poll_fn`, because `futures-util` is optional and the guard is always on.
- **Merged doctest bundles drop `#[test]` functions** (they compile as plain
  libraries), so the README testing snippet shows a plain `async fn` with a
  hidden caller whose assertions still run; closure parameters also need
  explicit types (`|req: Request| async move { .. }`) — inference cannot see
  the generic `Endpoint` impl.
- **`Compression` streams by default**; `Compression::builder().streaming(
  false).build()` is the opt-out, as planned.

### v3.11 — shipped (2026-12-19)

Theme: *structure a real application without fighting the router.*
Design: [2026-12-19-desirable-v3.11-design.md](docs/superpowers/specs/2026-12-19-desirable-v3.11-design.md).
Delivered in full; the 3.11.0 CHANGELOG entry is the API reference. A follow-up pass in the same release added parameterized mount prefixes
(`:param` segments), `TestClient` configuration knobs (`body_limit`,
`no_body_limit`, `trusted_proxies`), cookie-jar `Expires`/`Max-Age` handling,
`examples/composition`, and converted the last 62 `rust,ignore` doc blocks
plus the 9 README snippets (zero `rust,ignore` left; the ratchet covers
`src/` + `README.md` with budget 0). Three implementation notes, recorded so later
releases do not re-derive them:

- **The status-error constructor is `Error::with_status(status, message)`** —
  the roadmap's working name `Error::status(code, msg)` collides with the
  existing `Error::status(&self)` accessor. The status rides inside
  `Error::Any`; 4.0 promotes it to a first-class variant.
- **`hyper::body::Incoming` has no public constructor**, so "in-memory
  dispatch through `Router::dispatch`" cannot synthesize a `Request`. The
  in-memory `TestClient` instead speaks HTTP/1.1 over a `tokio::io::duplex`
  pipe into the same `Svc → server::dispatch → Router::dispatch` path the
  accept loop uses — no socket, no port, full server semantics.
- **Nested apps render their own errors and panics** at the child boundary
  through the child's error renderer; parent middleware sees the rendered
  response. Parent routes win for a matching method; the longest literal
  mount prefix wins regardless of registration order.

### v3.12 — Observability that scales

**Released 2026-12-20** [3.12.0 scope, API and acceptance tests](docs/superpowers/specs/2026-12-20-desirable-v3.12-design.md).

Final response accounting covers rendered errors, panics and upgrades.
Route metrics, trace correlation and shared limits are opt-in.

Theme: *one request record that fits a multi-service deployment.*

- **Metrics with route labels and a histogram.** Counters per route template
  (the matched pattern, never the raw path — bounded cardinality; unmatched
  requests get their own label) and a fixed-bucket duration histogram, in
  both the snapshot API and the Prometheus output.
- **Trace Context.** A `TraceContext` middleware that reads W3C
  `traceparent` / `tracestate` / `baggage`, records `trace_id` and the parent
  `span_id` on the request span, and echoes `traceparent` on the response.
  Logs and spans from several services then line up under any subscriber —
  including OpenTelemetry's — without depending on it.
- **Shared rate limiting.** An object-safe `RateLimitStore` trait with the
  in-memory implementation as default, so multi-instance deployments plug in
  a shared store without framework changes; a pluggable key function (per API
  token, per tenant) alongside the client IP.

Acceptance: `/metrics` output carries per-route counters and duration
buckets; a request with an inbound `traceparent` is logged with its trace id;
two `TestServer`s sharing one store enforce a single limit.

### v3.13 — Sessions & security depth

**Released 2026-12-20** [3.13.0 design and acceptance criteria](docs/superpowers/specs/2026-12-20-desirable-v3.13-design.md).
The two rolling policies are alternatives, both capped by absolute age.
See the [Redis adapter guide](docs/redis-stores.md).

- **Session lifetime controls.** Sliding expiration (renew the cookie once
  past half its lifetime) and an idle timeout distinct from the absolute
  `max_age`; a store-side TTL and a background sweep so expired entries do
  not linger; validated `__Host-` / `__Secure-` cookie prefixes.
- **CSRF beyond tokens.** An `Origin` / `Sec-Fetch-Site` verification mode,
  path exemptions (webhooks), and a configurable header name — the
  double-submit token stays the default.
- **CORS for real origin sets.** `allow_origins([...])` and a predicate form
  (`allow_origin_if(|origin| ...)`) for wildcard subdomains.
- **Modern isolation headers.** `Permissions-Policy`,
  `Cross-Origin-Opener-Policy`, `Cross-Origin-Embedder-Policy`, and
  `Cross-Origin-Resource-Policy` on `SecurityHeaders`.
- **Recipes, not dependencies:** a documented guide to Redis-backed
  `SessionStore` and `RateLimitStore` implementations.

### v3.14 — Static hosting & real-time completion

**Released 2026-12-20** [3.14.0 design and acceptance criteria](docs/superpowers/specs/2026-12-20-desirable-v3.14-design.md).

- **Reader bodies and downloads.** `Body::from_reader` /
  `Response::from_reader` for any `AsyncRead`, and a download helper that
  sets `Content-Disposition` with RFC 5987 filename encoding.
- **Static-file completeness.** `Accept-Ranges: bytes`,
  `If-Match` / `If-Unmodified-Since` → `412`, and `ServeDir::index_file(name)`
  to replace the hard-coded `index.html`.
- **Optional `mime-guess` feature.** `mime_for_path` delegates unknown
  extensions to `mime_guess` when enabled; the built-in table stays the dependency-free
  default.
- **Resumable SSE.** `id:` assignment, a bounded replay buffer, and
  `Last-Event-ID` replay (`Sse::with_replay(n)`), plus an automatic
  heartbeat interval.
- **WebSocket over HTTP/2.** Hyper supports RFC 8441 extended CONNECT.
  Socket tests cover negotiation, bidirectional frames and close.
  `WebSocketConn::split()` supports concurrent send and receive on both transports.

### v4.0 — Breaking budget

**Released 2026-12-20** [Design](docs/superpowers/specs/2026-12-20-desirable-v4.0-design.md)
and [migration guide](docs/migration-4.md).

- Make public enums non-exhaustive and give explicit HTTP errors their own variant.
- Encapsulate router tables, typed state and response storage. List mounted
  registrations with `Router::routes()`. Store labels in the dispatch table.
- Use `time` for sessions and preserve existing RFC 3339 cookies.
- Share `ServeOptions` across file and directory endpoints.
- Load PEM through rustls pki-types and keep Rust 1.88.

## Settled decisions

Carried over from earlier design rounds because they still constrain new
work. Each was taken on evidence and should not be reopened without new
evidence.

- **`Middleware` / `Endpoint` keep `dyn` dispatch** (3.0). Removing
  `#[async_trait]`'s per-layer `Pin<Box<dyn Future>>` means abandoning
  `dyn Middleware` — rewriting the scoped-chain capture, `merge`, and every
  user middleware signature. Measured in `benches/middleware_overhead.rs`:
  ~38 ns per layer (0 layers: 40 ns, 3: 153 ns, 8: 378 ns) — negligible
  against real handler work (JSON and I/O, microseconds and up). The
  benchmark stays in the repo as the evidence.
- **No extractors, no macros** (3.0). The named-`async fn`-returning-`Result`
  handler is the permanent API; `req.state::<T>()` / `req.param::<T>()` are
  how data reaches handlers.
- **`Router::with` is router-wide** (3.8). It applies to every route and the
  404/405 fallbacks regardless of registration order. Use `Router::scope`
  for selected registrations in 7.x. A merged child retains its middleware.
- **Mounts: literal and `:param` segments, most-specific-first,
  parent-routes-first** (3.11). A path under a mount prefix that does not
  match a parent route for the method belongs to the nested app (including
  its 404). Longest prefix (most segments) wins; at equal length literal
  segments beat `:param`; ties keep the first registered; `*wildcard` is
  literal in mount prefixes. `merge` remains the flattening option and still
  discards the target's fallbacks.
- **MSRV 1.88 / edition 2024**, floored by the let-chains used throughout.
- **WebSocket transport** uses HTTP/1.1 Upgrade or HTTP/2 extended CONNECT
  with the websocket feature in 3.14.

## Dependency policy (3.x and beyond)

Default builds stay dependency-light. Optional features include
`compression`, `websocket`, `tls`, `multipart`, `redis` and `mime-guess`.
An ungated addition must already be in the dependency
tree or be justified in the release's design doc, and every gated dependency
must be a mature, widely-audited crate. Tooling that runs only in CI
(semver-checks, advisory scanning) does not count against this budget.

CI checks all features with cargo-deny. Vulnerable or unmaintained crates
fail the check. Yanked versions trigger warnings. The 4.0 dependency tree
removes [chrono](https://rustsec.org/advisories/RUSTSEC-2026-0543.html) and
[rustls-pemfile](https://rustsec.org/advisories/RUSTSEC-2025-0134.html).

## Deferred (still conscious trade-offs)

| Item | Status |
|------|--------|
| Function-parameter extractors (axum-style) | Declined at 3.0 — permanent, see Settled decisions |
| Handler / route macros | Declined — plain functions and closures |
| Built-in authentication (login flows, OAuth, JWT) | Declined — parsing helpers (`bearer_token`/`basic_auth`, 3.11) and recipes only; policy belongs in user middleware |
| Templates, ORM, configuration loading | Out of scope for an HTTP framework |
| HTTP/3 (QUIC) | Deferred — large `quinn`/`h3` subtree; demand-gated |
| Tower `Layer` / `Service` interop | Deferred — optional feature at most, never a default dependency |
| Multi-range responses | Deferred — single range covers seeking and resumable downloads; `multipart/byteranges` adds parsing for rare clients |
| Directory listing (autoindex) | Declined by default — exposes file names; revisit only as an explicit opt-in |
| Redis-backed sessions | `SessionStore` trait and `MemorySessionStore` are built in; Redis/DB session stores stay downstream. Redis rate limiting is built in via the `redis` feature (6.8) |
| Framework-level fix for `?` in anonymous closures | Rust inference limitation; named-fn guidance stands |
| Strong content-hash ETags by default | Optional since 2.2; weak validator remains default |

## Release process

Every version follows the same path, in this order — one commit per released
version, never folded or skipped:

1. Bump `Cargo.toml`; write the `CHANGELOG.md` entry (upgrade note first if
   behavior changed) with its compare link; add the `Released` row here.
2. Pass `cargo fmt --check`,
   `cargo clippy --all-targets --all-features -- -D warnings`,
   `cargo test`, `cargo test --all-features`, and
   `cargo check --workspace --all-targets` in `examples/`.
3. Commit, tag `vX.Y.Z` on that commit, push.
4. Create the GitHub Release at that exact SHA, newest marked `Latest`.
5. `cargo publish --registry crates-io` from that commit.

Patch versions are fixes and docs, minor versions are additive, and a
behavior change — even a fix — gets an upgrade note.

Semver checks are strict within a major version. A major release records its
intentional break in the migration guide and runs semver-checks with the
explicit major release type against the previous release.

## Principles

These constraints shaped every release and should shape future ones:

1. **Default builds stay dependency-light.** New capabilities ship behind cargo features; ungated additions must already be in the dependency tree.
2. **No macros** for handlers; plain functions and closures.
3. **Correct HTTP semantics first**: status codes, `Allow`, HEAD, conditional requests, and not leaking internals.
4. **Behavior changes are documented** in the CHANGELOG, including internal-type changes.
5. **End-to-end tests over real sockets** for anything behavioral; unit tests for pure logic.
6. **A failure produces a response, not a dropped connection.**
7. **Real projects set the order.** Downstream integration reports drive prioritization, and each milestone gets a design doc before implementation.
8. **Every version in the CHANGELOG exists as a tag, a GitHub Release, and a crates.io publish.**
