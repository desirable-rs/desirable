# Changelog

All notable changes to the desirable web framework will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [7.3.0] - 2027-01-01

> **Upgrade note** — Additive validation, guard and routing release. Existing
> JSON, form and query parsers stay permissive and `Router::with` scoping is
> unchanged. `Error::InvalidParam.name` now contains the path parameter name
> on parse failure instead of the rejected value; the default 400 body is
> unchanged. Scoped `Metrics` and `TraceContext` now report the matched route
> template and final rendered status, including recovered panics. `Params`
> stores one named parameter inline, so its value size increases slightly.
> New validation, content-type, guard and `Router::methods` APIs are opt-in.

- Add `Validate`, `Validation`, `FieldError`, `Error::validation`,
  `Error::validation_errors`, 422 `Error::Validation`/`Error::InvalidFields`
  and request helpers `validated_json`, `validated_form`, `validated_query`,
  `validated_optional_query` and `validated_param`. Parsing errors stay 400,
  body limits 413, and successful checks allocate no error storage.
- Add `RequireContentType::json()` / `RequireContentType::form()` for 415
  media-type checks and `guard(check)` for synchronous request checks that
  render through the active error renderer without consuming the body.
- Add `Router::methods` to share one endpoint across selected methods,
  including extension methods, with duplicate and conflict handling.
- Improve routing and dispatch: direct unambiguous trie transitions,
  resumable ambiguous search, inline first named parameter, inline path
  segmentation for up to eight segments shared by router-level limit, timeout
  and rate-limit overrides, single-buffer 405 `Allow`, smaller dispatch
  futures, and completion tracking for scoped observers on merged and nested
  routes.
- Fix `InvalidParam.name` on path parameter parse failure and update patch
  dependencies (`async-compression` 0.4.58, `async-trait` 0.1.95,
  `hyper-util` 0.1.23, `redis` 1.8.6, `serde_json` 1.0.158, `thiserror`
  2.0.28, `tokio` 1.55.1).

## [7.2.0] - 2026-12-28

> **Upgrade note** — Additive performance release. Path-policy matching keeps
> the same winning rules, source pattern strings and rate-limit namespaces;
> APIs, defaults and routing grammar are unchanged.

- Split the request path once per non-empty `PathRules` selection and pass
  borrowed segments to every candidate matcher. Empty rule sets stay
  allocation-free; 1, 16 and 128 rules use one allocation per selection
  instead of one per candidate rule (128 allocations with 128 rules).
- Preserve winning source patterns and values, including rate-limit override
  namespaces. Add differential coverage for repeated slashes, percent-encoded
  and Unicode segments, ties, prefixed/merged/nested routers and URI rewrites.
- Extend `tests/performance_budgets.rs` with path-policy allocation budgets and
  `benches/middleware_overhead.rs` with path-policy selection and per-path
  body-limit dispatch timing for 1, 16 and 128 rules.

## [7.1.0] - 2026-12-28

> **Upgrade note** — Additive. `ConcurrencyLimit` keeps its default handoff
> behavior unless `.hold_for_streaming_body()` is selected; existing `Body`
> variants, feature defaults and wire behavior are unchanged.

- Add `ConcurrencyLimit::hold_for_streaming_body()`. In opt-in mode a
  streaming response carries the slot in a private body wrapper until the
  stream ends, errors, resets or is dropped — including an unpolled body.
  Full responses, `HEAD`, informational/`204`/`304` statuses and upgrades
  still release at handoff; handler failure, cancellation, unwind and timeout
  release when the future ends. `size_hint`, `is_end_stream`, data and
  trailers are forwarded unchanged.
- Add socket coverage for paired default/opt-in handoff, HTTP/1.1 disconnect,
  HTTP/2 stream reset on a shared connection, empty/trailer/error/timeout/
  HEAD/bodyless/upgrade responses, and both `Compression` middleware orders.
- Document a bounded SSE deployment example and extend the soak harness with a
  saturated streaming scope that verifies recovery after disconnect and during
  graceful shutdown.

## [7.0.1] - 2026-12-28

> **Upgrade note** — Correctness patch. Requests whose `Cookie` header is
> split across multiple field lines are now read in field order: the first
> matching cookie pair wins across all fields and base64 padding survives.
> Streaming gzip skips empty input frames, caps input work per poll and output
> per frame at 64 KiB, and ends an errored upstream stream without a valid gzip
> completion trailer. No source changes are required.

- Read cookies in field order for `Request::cookie`, sessions and CSRF checks;
  the first matching pair wins and signed cookie padding is preserved.
- Skip empty gzip input frames, bound input work per poll and output per frame
  at 64 KiB, and terminate errored streams without a gzip completion trailer.
- Correct path-pattern rustdoc so `*`/`*name` is documented as matching zero
  or more segments anywhere, and cover split cookies, delayed/failing streams
  and middle wildcards with public and socket tests.

## [7.0.0] - 2026-12-25

> **Upgrade note** — Breaking major release. See the [7.0 migration guide](docs/migration-7.md)
> for the complete old-to-new mapping. Response status is now explicit
> (`Response::json(status, payload)` / `json_ok`), `Router::route_layer` is
> replaced by `Router::scope`, JSON request parsing is `Request::json()` and
> request fields are private, `SessionHandle` is a direct facade, optional
> dependency errors are wrapped as `MultipartError` / `WebSocketError`, the
> default error renderer uses `Error::public_message()`, `set_error_handler`
> is replaceable with `clear_error_handler()`, and duplicate aliases are
> removed. Session cookie format, routing precedence, `Router::with` scoping
> and server defaults otherwise stay the same.

- Make response status explicit: add `Response::json(status, payload)`,
  `Response::json_ok(payload)`, `Response::text(status, body)`,
  `Response::status_text(status, &'static str)` and
  `Response::redirect(StatusCode, url)`; remove `Response::json_with_status`,
  `Response::with_status(u16, ..)`, `ResponseBuilder::status_u16`,
  `(u16, T)` responses and the debug-only JSON envelope warning.
  `ResponseBuilder::json` now returns `Result<Response>`.
- Remove registration-order `Router::route_layer` and its internal scope
  machinery; `Router::scope(middleware, |r| { ... })` is the only scoped form.
- Rename JSON parsing to `Request::json()` and remove `Request::body` /
  `body_json`; make `Request` fields private and add `hyper()`, `hyper_mut()`,
  `remote_addr()` and `into_parts()`.
- Turn `SessionHandle` into a direct session facade with poison recovery;
  remove `get_str`, `remove_str`, `data` and `data_mut`; add `Session::with`;
  add `SessionConfig::try_new` and typed `SessionConfigError`; remove unused
  session error variants.
- Wrap multipart fields in framework `MultipartField` / opaque
  `MultipartError` and WebSocket errors in `WebSocketError`, removing
  `multer`/`tungstenite` error types from public signatures.
- Make the default error renderer use `Error::public_message()` (safe 4xx
  text, masked 5xx); make `set_error_handler` replaceable and add
  `clear_error_handler()`.
- Remove duplicate aliases (`Server::run_graceful`, `ServeDir::spa_fallback`,
  `Sse::with_replay`, `HookedStructuredLogger`, `Logger::structured_on_response`);
  use `Server::run`, `ServeDir::fallback`, `SseReplay::new`,
  `Logger::structured().on_response(...)`.
- Re-export `Bytes`, `Cookie`, `SameSite`, `AllowedMethods`, `BodyLimitValue`
  and `ClientIp` from the crate root.
- Internal cleanup: bound the static strong-ETag cache, deduplicate test
  client request verbs, mark historical articles, update the Redis roadmap
  note, and compile `docs/migration-7.md` as a doctest.

## [6.8.0] - 2026-12-25

> **Upgrade note** — Additive only. `Response::json` still returns `200 OK`
> (debug builds now warn on `{"code": 4xx/5xx}` error envelopes); router-wide
> `RateLimit` / `ConcurrencyLimit` defaults are unchanged, and new path
> exemptions / per-path policies are opt-in. `route_layer` gains a debug-build
> warning when called after registrations.

- Add `RateLimit::except`, `RateLimit::skip_paths`, `RateLimit::for_path` and
  `Router::rate_limit_for(pattern, capacity, refill_per_sec)`; path overrides
  use a namespaced bucket per pattern. `Router::rate_limit_for`, `body_limit_for`
  and `timeout_for` now accept wildcards in the middle of a pattern
  (`/api/pay/*/notify`).
- Add `StoreErrorPolicy` and `RateLimit::on_store_error` (`Reject` 503 default,
  `Allow`, `MemoryFallback`). `429` responses add `X-RateLimit-Limit`,
  `X-RateLimit-Remaining: 0` and `X-RateLimit-Reset` alongside `Retry-After`.
- Add `ConcurrencyLimit::except` / `ConcurrencyLimit::skip_paths`.
- Add the optional `redis` feature with `RedisRateLimitStore` (atomic Lua
  token bucket using Redis `TIME`, bounded key TTL, configurable prefix) and
  `RateLimit::with_redis(connection)`.
- Add `Router::scope(middleware, |r| { ... })` for explicit middleware scopes;
  `Router::route_layer` logs a warning in debug builds when called after routes
  or mounts were registered.
- `Response::json` logs a debug-build warning when a JSON object carrying
  `code >= 400` is sent with HTTP 200.
- Add `Request::form_pairs()` returning ordered `(name, value)` pairs and
  preserving duplicate keys (useful for callback signature verification).
- Add `TestClient::with_peer(IpAddr)`, `TestServer`/`TestClient` `post_form` /
  `request_form` helpers.
- Add `AccessResponse` and `StructuredLogger::on_response` /
  `Logger::structured_on_response`: a hook receives final status, route template
  and duration per access event without requiring a tracing subscriber.
- Document the multi-replica Redis rate-limit + `trusted_proxies` snippet,
  router scopes, and new helpers in README, `docs/composition.md`,
  `docs/redis-stores.md` and `docs/upgrading.md`.

## [6.7.0] - 2026-12-24

> **Upgrade note** — Additive only. Existing `Response::json` still returns
> `200 OK`; middleware rejection responses keep their plain-text bodies unless
> an error renderer is installed. Multiple `BodyLimit`/`Timeout` layers now
> combine with the smallest limit / shortest deadline, and per-path overrides
> can raise them explicitly.

- Add `Response::json_with_status(status, payload)` and
  `Response::status_text(status, &'static str)`, and clarify that
  `Response::json` always returns `200 OK` while `Response::with_status`
  returns `text/plain; charset=utf-8`.
- Add `Router::body_limit_for(pattern, max_bytes)` and
  `Router::timeout_for(pattern, duration)` so a router-wide `BodyLimit` or
  `Timeout` can allow longer/larger work for specific paths (for example
  uploads) without splitting routers. Nested and merged routers carry their
  overrides into the parent path space.
- Add `BodyLimit::for_path` and `Timeout::for_path` on the middleware
  instances, plus `BodyLimit::max_bytes` and `Timeout::duration`.
- Make multiple `BodyLimit`/`Timeout` layers combine conservatively (smallest
  limit / shortest deadline wins), so an inner `route_layer` cannot bypass an
  outer router-wide limit.
- Render middleware rejections (`BodyLimit`, `Timeout`, `Csrf`, `RateLimit`,
  `ConcurrencyLimit`) through the active `Router::error_handler` /
  `set_error_handler` when installed, while keeping default plain-text
  responses and status-specific headers (`Retry-After`, `Cache-Control`,
  `Set-Cookie`).
- Add `Request::bytes()` for raw request bodies (honoring the body limit) and
  `Request::query_required()` for mandatory query strings (`400` when absent).
- Map body-limit failures surfaced while reading multipart fields to `413`
  with the public message `request body too large`.
- Add `desirable::test::MultipartBody` plus
  `TestServer`/`TestClient::post_multipart` and `request_multipart` for
  building multipart upload tests without curl.
- Document the `AppError` + JSON envelope pattern, JSON 404/405 fallbacks,
  multipart field methods, and custom JSON health handlers in the README.

## [6.6.0] - 2026-12-23

> **Upgrade note** — No public API or default runtime dependency changes.
> This release adds reproducible performance and production-validation
> infrastructure outside the published crate, plus security documentation in
> the package.

- Commit the cross-framework comparison workspace with pinned framework
  versions, identical response verification, raw RPS/p99/instruction results
  and automatic README performance-table rendering.
- Add a real-socket soak harness covering HTTP/1.1, HTTP/2, oversized bodies,
  SSE disconnects, WebSocket churn, slow consumers and graceful `1001` drain.
  Short runs gate pull requests; the scheduled workflow runs a 20-minute soak
  and uploads its JSON report.
- Add router matcher and router registration fuzz targets, seed corpora and a
  scheduled fuzz workflow with failure-artifact upload.
- Add `SECURITY.md` and a threat model covering assets, trust boundaries,
  untrusted inputs, mitigations, residual risks and external-audit focus.
- Add a short-soak and benchmark-response verification job to CI without
  gating shared runners on noisy wall-clock RPS thresholds.
- Update the README performance comparison from the committed benchmark result
  and document the benchmark, soak and fuzz workflows.

## [6.5.0] - 2026-12-23

> **Upgrade note** — No public API changes are required. This release focuses
> on request hot-path overhead and adds the small `foldhash` runtime dependency
> for startup-owned route and type-state tables.

- Skip request span creation, Future instrumentation and duration measurement
  when no `tracing` dispatcher has been initialized. Installed subscribers and
  scoped dispatchers keep the existing request span fields and panic logging.
- Consolidate shutdown, readiness, trusted-proxy and task-scope state into one
  internal request extension. Public `ClientIp` and `BodyLimitValue`
  extensions remain available as before.
- Share listener lifecycle tokens through one `Arc`, avoiding locked
  `CancellationToken` clone and drop operations on every request. Handlers
  still receive a token clone when they explicitly call `Request::shutdown()`.
- Skip the per-poll `catch_unwind` wrapper in `panic = "abort"` builds, where a
  panic terminates the process and cannot be caught. `panic = "unwind"` builds
  retain the existing panic containment behavior.
- Use `foldhash::fast::FixedState` for startup-owned route tables, matcher
  literal branches and typed state maps. These maps never accept untrusted
  insertions.
- Reduce measured request CPU instructions by roughly 11% to 12% against
  6.4.0 in local hot-path comparisons. The optimized framework is within
  roughly 7% of `warp` and about 12% of the raw Hyper baseline in the same
  instruction-count comparison.

## [6.4.0] - 2026-12-22

> **Upgrade note** — Each WebSocket connection now has a bounded outbound
> queue with a default capacity of 64 messages, and `send_timeout` includes
> queue admission. Existing send and close methods remain source compatible.
> Size `outbound_queue_capacity` for the application's expected burst.

- Move each connection's writer into a dedicated task with a bounded FIFO data
  queue and a separate priority control lane for Ping, Pong and automatic
  receiver flushes.
- Add `WebSocketOptions::outbound_queue_capacity`, defaulting to 64. Close
  frames remain behind already queued data and reject new data after closing
  starts.
- Add non-blocking `WebSocketSender::try_send`, `try_send_text` and matching
  `WebSocketConn` methods. A full or closed connection returns the original
  message through `WebSocketTrySendError`.
- Extend `send_timeout` to cover queue admission, waiting behind earlier
  messages and the transport write. Timed-out writers close as abnormal and
  wake blocked receivers.
- Record outbound message and byte counters in the writer so blocking and
  non-blocking sends use the same accounting.
- Add `WebSocketMetrics::outbound_queue_full()` and the
  `desirable_websocket_outbound_queue_full_total` Prometheus counter.
- Update the README, deployment guide and WebSocket example. No dependency or
  feature-flag changes.

## [6.3.0] - 2026-12-22

- Preserve validated handshake metadata in `WebSocketContext`: method, URI,
  mount-relative path, query, headers and route or enclosing-mount captures.
- Add `WebSocketContext::state::<T>()` with the same nested-router and
  inner-wins lookup as `Request::state::<T>()`.
- Add `WebSocketOptions::capture_extension::<T>()` and
  `WebSocketContext::extension::<T>()` so authentication middleware can pass a
  typed identity or authorization snapshot into a long-lived connection.
- Capture request extensions only when explicitly selected, avoiding retention
  of unrelated request-scoped middleware objects and accounting guards.
  Captured values are snapshots and do not inherit middleware cleanup or
  persistence after upgrade.
- Keep handshake headers, query values and extensions out of
  `WebSocketContext`'s `Debug` output, and preserve its `UnwindSafe` and
  `RefUnwindSafe` auto traits.
- Update the README and deployment guide with authenticated WebSocket upgrade
  guidance. No dependency or feature-flag changes.

## [6.2.0] - 2026-12-22

- Add `WebSocketOptions::subprotocols` for RFC 6455 subprotocol negotiation.
  Server preference order is preserved, configured routes reject handshakes
  with no matching offer, and malformed protocol lists return `400`. HTTP/1.1
  Upgrade and HTTP/2 extended CONNECT use the same selection rules.
- Expose the selected protocol through `WebSocketContext::protocol()` and
  `TestWebSocket::protocol()`.
- Add opt-in `WebSocketOptions::send_timeout` for the complete outbound wait,
  including the shared writer lock and transport flush. A timed-out write
  returns `ErrorKind::TimedOut`, closes the connection as abnormal and wakes a
  blocked receiver.
- Make `WebSocketSender` cloneable so multiple tasks can produce messages on
  one split connection without an application-side writer lock.
- Add `WebSocketMetrics::send_timeouts()` and the
  `desirable_websocket_send_timeouts_total` Prometheus counter. Timed-out
  connections remain visible through the existing closed and abnormal-close
  counters.
- Update the README, deployment guide and WebSocket example with protocol
  negotiation and bounded-write guidance. No dependency or feature-flag
  changes.

## [6.1.0] - 2026-12-22

> **Upgrade note** — Established WebSocket connections now send
> `1001 Going Away` when a listener starts draining. Existing callbacks and
> `WebSocketLimits` registration remain source compatible. Use
> `WebSocketOptions::close_on_shutdown(false)` when the application needs to
> send its own close code.

- Add `WebSocketContext` with a per-connection ID, HTTP request ID,
  proxy-aware client IP, listener drain token and readiness state.
- Add `WebSocketOptions` for lifecycle configuration. Existing `websocket`,
  `websocket_with` and origin-restricted registrations delegate to the same
  implementation, and `WebSocketUpgrade::on_upgrade_with_options` exposes the
  low-level entry point.
- Add opt-in automatic heartbeat Pings and idle expiry. An idle connection is
  closed with `1008 Policy Violation` and reason `idle timeout`. Both timers
  run while the receive side is polled, including after `split()`.
- Send `1001 Going Away` with reason `server shutting down` during listener
  drain, unless `close_on_shutdown(false)` is configured.
- Add explicit `ping`, `pong` and `close_with` methods to unsplit and split
  connections. Terminal close reasons are observable through `close_reason()`
  and duplicate local closes are suppressed.
- Add `WebSocketMetrics` and `WebSocketMetricsSnapshot` for active and
  cumulative connections, message counts, payload bytes, connection duration
  and close reasons, with Prometheus text output.
- Add `test::TestWebSocket` plus `TestServer::websocket`,
  `websocket_with`, `websocket_h2` and `websocket_h2_with` for HTTP/1.1 and
  HTTP/2 extended-CONNECT coverage.
- Update the README, deployment and upgrade guides, and the WebSocket example
  with lifecycle configuration and a `/metrics` endpoint. No dependency or
  feature-flag changes.

## [6.0.0] - 2026-12-21

### Breaking change

> **Upgrade note** — `SessionStore` is now the single fail-closed storage
> contract. `FallibleSessionStore`, `SessionManager::with_fallible_store`,
> `try_persist_session` and `try_revoke_session` are removed. See the
> [6.0 migration guide](docs/migration-6.md).

- Change `SessionStore` methods to return `AnyResult`: `load` returns
  `AnyResult<Option<SessionData>>`, `save` accepts the remaining lifetime,
  `refresh` returns `AnyResult<bool>` and `remove` returns `AnyResult<()>`.
- Remove `FallibleSessionStore` and `SessionManager::with_fallible_store`.
  `SessionManager::with_store` installs the unified contract.
- Change `SessionManager::persist_session` and `revoke_session` to return
  framework results. Remove their infallible and `try_*` compatibility pairs.
- Make fail-closed backend handling the default for every server-side
  session. Cookie format, rolling expiration, session fixation defense,
  serialized session data and middleware ordering are unchanged.
- Add a compiled 6.0 migration guide and update the README, deployment,
  upgrade, Redis adapter and authentication reference documentation.
- Update CI semver checks to keep same-major releases strict while allowing
  an explicitly versioned major release.

## [5.6.0] - 2026-12-21

> **Upgrade note** — `FallibleSessionStore` is opt-in. Existing `SessionStore`
> implementations and `SessionManager::with_store` keep their signatures and
> behavior. Applications that adopt `with_fallible_store` opt into generic
> `503` responses when a session backend cannot complete an operation.

- Add `FallibleSessionStore` and `SessionManager::with_fallible_store` for
  remote session storage that must propagate infrastructure failures.
- Make `SessionLayer` fail closed. Load failures stop before the handler, save
  and refresh failures discard protected output, and failed logout or ID
  rotation emits no success cookie. Backend errors render as generic `503`.
- Add `SessionManager::try_persist_session` and `try_revoke_session` for
  direct callers that need the same fallible results.
- Turn the authentication stack into a production reference with separate
  `migrate`, `bootstrap-admin` and `serve` commands, startup configuration
  validation, blocking-pool Argon2 work, fail-closed Redis sessions, atomic
  Redis quotas, dependency readiness checks, protected metrics, structured
  logs and graceful drain configuration.
- Add deployment and upgrade guides, an unprivileged multi-stage container
  image, opt-in Compose application services and an examples-workspace CI
  test step.
- Replace real-time sleeps in token-bucket unit tests with deterministic time
  injection. No core dependency or feature flag changes.

## [5.5.0] - 2026-12-21

- Add `Request::header_str`, `Request::request_id`, and
  `Request::require_state`. Missing required state becomes the standard
  generic internal 500 while keeping the Rust type name in server diagnostics.
- Add mutable `Router::set_state` and `Router::set_error_handler` alongside
  the existing consuming configuration methods.
- Add `Router::nest_with` for closure-configured child applications with the
  same isolation as `Router::nest`.
- Add `ResponseBuilder::header_str`; invalid names and values surface through
  the fallible `body`/`text` terminal methods.
- Add `put`, `patch`, `delete`, and `head` helpers to `TestServer` and
  `TestClient`.
- Add a doctested composition guide and update the composition example and
  README to use the new helpers. No existing signature, dependency, or feature
  flag changes.

## [5.4.0] - 2026-12-21

- Replace the private parameter tree with a compact sorted vector that reserves
  two entries and shares route/mount parameter names as `Arc<str>`. Public
  `Params` behavior, ordering and owned values are unchanged.
- Keep up to two matcher capture ranges inline, removing spill allocation for
  common one- and two-capture routes.
- Keep the first completion observation and structured log inline, and share
  reserved fallback labels for observed 404/405 responses.
- Add `cargo bench --bench allocations` and thread-local allocation budgets in
  `tests/performance_budgets.rs`. Matcher capture allocations fall from 3 to 2
  for one parameter and from 6 to 3 for two; dynamic `TestClient` requests
  remove one allocation and about 466 requested bytes.
- Keep middleware trait dispatch and all public APIs unchanged. Quick latency
  runs showed no statistically significant change, so no timing improvement is
  claimed. No new dependency or feature flag.

## [5.3.0] - 2026-12-21

> **Upgrade note** — `Request::save_body_to` now commits through a temporary
> file and preserves an existing destination on failure or cancellation.
> `Server::bind_unix` no longer removes active sockets, regular files,
> directories, or symlinks. Oversized streaming request bodies drain a bounded
> suffix before returning `413`.

- Make Unix socket binding ownership-safe. Replace only confirmed stale
  sockets and remove the bound socket on exit only when the path still names
  the socket created by that server.
- Make `Request::save_body_to` atomic across read, limit, write, flush, rename,
  and cancellation failures, with best-effort temporary-file cleanup.
- Drain up to 8 MiB or five seconds of an oversized streaming body before
  yielding `Error::BodyTooLarge`, preserving HTTP/1.1 connection reuse when the
  client has already sent the body.
- Cancel incomplete TLS handshakes as soon as listener draining starts.
- Track SSE replay pumps in the listener task scope on real servers while
  retaining local Tokio spawning for the in-memory test client.
- Expand reliability coverage with Unix listener lifecycle tests, atomic
  upload cancellation tests, HTTP/1.1 oversized-stream reuse, TLS shutdown,
  seeded adversarial routing paths, and multi-threaded connection churn.

## [5.2.0] - 2026-12-20

- Upgrade note for compression users. Existing Vary fields that cannot be
  read as text are now preserved when adding Accept-Encoding.
- Add `Router::route_conflicts()` and `RouteConflict` to identify duplicate
  registrations, including both positions in `Router::routes()`. No
  registration or dispatch policy changes.
- Add `Response::vary()` and share Vary token checks with CORS and compression.
- Add `Request::preferred_media_type()` for weighted Accept selection.
  Applications choose the response on no match and explicitly vary on Accept.
- Extend the composition demo with JSON/HTML and JSON/text representations
  and a startup check. No new dependency or feature flag.

## [5.1.0] - 2026-12-20

- Add `Error::public_message()` for custom response renderers. Explicit
  4xx messages pass through verbatim. Framework parse errors receive short
  descriptions and 5xx responses receive a generic message.
- Update the JSON renderer examples. Existing custom renderers must opt in
  to this policy. The default renderer and diagnostic Display are unchanged.

## [5.0.0] - 2026-12-20

### Breaking change

- `Request::params` and `Request::params()` now use `desirable::Params`.
  Replace explicit references to the old parameter and iterator types.
  See the [5.0 migration guide](docs/migration-5.md).

### Routing

- Remove route-recognizer from the package and benchmark dependencies.
  Preserve typed accessors, raw values, ordered iteration and shadowing.
- Move captured strings when combining nested routes. Add `Params::len`
  and `Params::is_empty`.
- Run legacy differential tests in an isolated test crate in CI.

## [4.7.0] - 2026-12-20

- Avoid a temporary hash set for small groups of competing route matches.
  Preserve first-arrival precedence when wildcard splits converge.
- Add replayable randomized comparisons against the previous matcher.
- Check capture isolation, fallback and method handling over concurrent
  HTTP connections. Add `cargo bench --bench routing_load` for mixed traffic.

## [4.6.0] - 2026-12-20

- Compile dynamic routes into a framework-owned segment trie. Keep static
  lookup, 4.x route syntax and the public `route_recognizer::Params` type.
- Track ambiguous splits iteratively, discard duplicate states and skip
  capture collection during method probes. Store the first active state
  and capture range inline to avoid temporary allocations on simple routes.
- Add ordered pair and triple comparisons against the previous engine plus
  socket tests for shared prefixes, greedy captures, HEAD and Allow.

## [4.5.0] - 2026-12-20

- Document how overlapping dynamic routes select a handler and capture values.
  Pin these cases and their metrics labels with loopback HTTP tests.
- Compare ordered pattern pairs and measure registration cost, retained heap,
  overlapping hits and fallback across three engines. Keep the existing
  matcher after finding dispatch differences in both alternatives.

## [4.4.0] - 2026-12-20

- Capture parameters only for the winning mount and skip redundant method
  lookups on 404 and 405 responses. Preserve URI rewrites by middleware.
- Extend routing tests for precedence, nested captures, encoded paths,
  Unicode, HEAD fallback and Allow ordering.
- Add a loopback HTTP benchmark and isolated matcher comparisons. The
  shipped matcher, route grammar and public parameter type stay unchanged.

## [4.3.0] - 2026-12-20

- Add `Request::spawn_tracked` for jobs that share the listener's shutdown
  deadline. A Tokio join handle exposes results, cancellation and panics.
  `SpawnError` distinguishes missing listener context from a draining server.
- Preserve the public router and parameter types. Isolate the dynamic matcher
  and move owned captures into requests when there are no outer parameters.
  The experimental matcher remains outside the library and its dependencies.

## [4.2.0] - 2026-12-20

- Add `Logger::structured()` for INFO events on `desirable::access`. Each
  registration records the selected route template, method, duration and
  final response status. Cancelled requests have a distinct outcome and
  omit status. Plain `Logger` retains its existing format.
- Include validated trace IDs from an earlier `TraceContext`. Request IDs
  require an earlier `RequestId` and explicit `with_request_id()`.
- Sample the completion time once for access events and metrics, before
  subscriber work. Demonstrate structured output in the middleware tour.

## [4.1.0] - 2026-12-20

- Add opt-in `ConcurrencyLimit` middleware. It immediately returns 503 with
  a configurable Retry-After hint and Cache-Control no-store when full.
  Clones share capacity across route groups. Slots are released on response
  handoff, cancellation or unwind, including for multiplexed HTTP/2 requests.
- Demonstrate a single-worker route in the middleware tour and correct its
  description of router-wide middleware. No new dependencies or defaults.

## [4.0.1] - 2026-12-20

> **Upgrade note** — Compression and static files now respect coding weights.
> Clients refusing gzip or Brotli may receive different bytes and validators.
> Eligible uncompressed dynamic responses now carry `Vary: Accept-Encoding`.

- Match complete coding names across repeated fields. Honor explicit exclusions
  over wildcards, and prefer the available sibling with the highest weight.
- Keep identity as the fallback when no supported coding is acceptable.

## [4.0.0] - 2026-12-20

> **Upgrade note** — Review the [migration guide](docs/migration-4.md) for
> private fields, extensible enums and session timestamp changes. Rust 1.88
> remains supported.

- Store explicit HTTP errors in `Error::Status` and keep default 5xx masking.
- Expose read-only route registrations and response accessors. Remove the
  single state slot and hidden endpoint metadata hook. Dispatch now reads
  templates directly from private tables.
- Replace chrono with time, retaining RFC 3339 cookie compatibility.
- Share `ServeOptions` between static file and directory handlers.
- Replace rustls-pemfile with rustls pki-types and reject unmaintained
  dependencies in CI.

## [3.14.0] - 2026-12-20

> **Upgrade note** — Static endpoints now enforce If-Match and
> If-Unmodified-Since before ranges. Explicit If-Match tags require strong
> validators. Dates compare at HTTP second precision. Precompressed files
> use their own metadata and strong tag cache entries. Ranges stop at the
> declared byte count. WebSocket helpers also register CONNECT, which can
> change Allow and interact with existing CONNECT routes. HTTP/1.1 upgrades
> require GET. SSE text treats a lone carriage return as a line boundary.

- Added Body::from_reader, Response::from_reader and UTF-8 attachment names
  through Response::download.
- ServeDir::index_file selects a directory index. Static responses advertise
  byte ranges. Optional mime-guess extends the default extension table.
- Sse::with_replay creates a bounded in-process topic with numeric IDs,
  Last-Event-ID catch-up and live fan-out. Added explicit IDs and automatic
  idle heartbeats for individual connections.
- WebSocketConn::split supports concurrent IO with limit enforcement.
  The websocket feature supports HTTP/2 extended CONNECT alongside HTTP/1.1.

---

## [3.13.0] - 2026-12-20

> **Upgrade note** — Invalid `__Host-` and `__Secure-` session settings now
> fail at manager construction. Both require Secure. Host cookies also
> require Path=/ and no Domain. Prefix matching ignores ASCII case. Use
> `SessionManager::try_new` for a configuration error instead of a panic.
> Empty and duplicate CSRF token headers are rejected. Memory store updates
> at capacity preserve unrelated entries. Zero capacity disables storage.

- SessionManager supports sliding or exact idle windows bounded by absolute
  max age. Existing SessionStore implementations retain their three required
  methods. Override `save_with_ttl` for backend expiry and `refresh` for
  read-only renewals. MemorySessionStore offers optional background cleanup.
- Csrf supports strict browser origin checks, custom headers and exact path
  exemptions. Cors supports allowlists and predicates with Vary handling.
- SecurityHeaders adds Permissions-Policy, COOP, COEP and CORP.
- TestServer keeps its bound listener, avoiding a startup connection that
  could temporarily consume a connection permit.
- Added a [Redis adapter guide](docs/redis-stores.md) for both store traits.

---

## [3.12.0] - 2026-12-20

> **Upgrade note** — Metrics now classifies the final rendered response,
> including middleware errors, outer rewrites, timeouts and caught panics.
> A 101 upgrade no longer increments server errors. Duration and in-flight
> tracking extend to response creation, excluding body transfer. Cancelled
> requests count as arrivals only. Review alert thresholds after upgrading.
> A full local rate limiter now evicts only when admitting a new key.

- Opt in to bounded per-template counters and duration histograms with
  `Metrics::with_route_metrics()`. Read sorted `route_snapshots()` or scrape
  the additional Prometheus families. Aggregate field names are unchanged.
- `TraceContext` records valid version-00 upstream IDs on the request span.
  `Request::trace_context()` provides bounded access to auxiliary metadata.
- `RateLimit::key_by` and `with_store` support tenant quotas and shared
  decisions. `MemoryRateLimitStore` is process-local. External backends
  implement `RateLimitStore` and control their own IO deadlines.

---

## [3.11.0] - 2026-12-19

> **Behavior changes, read before upgrading:**
> - **`Error::Any` now displays the inner error's message** (`{0}`) instead of
>   its debug representation: `err.to_string()` is the message for
>   `Error::with_status` errors and a readable message for anyhow errors.
> - **`Error::is_server_error()` covers every 5xx**, so a custom 5xx from
>   `Error::with_status` keeps the generic `internal server error` body (still
>   with its own status) and is logged like any server error.
> - **`Router::merge` returns `&mut Self`** (statement-position callers are
>   unaffected) and no longer discards the target's state: types the parent
>   does not define become available; the parent's value wins on a conflict.
> - **`Router::with_state` keeps states of different types.** It used to be one
>   slot (`with_state(a).with_state(b)` lost `a`); now both resolve via
>   `req.state::<A>()` / `req.state::<B>()`. Same-type calls still replace.
> - `TestServer` behavior is unchanged unless `cookie_jar()` is enabled.

### Added

- **`Router::nest(prefix, router)` — sub-applications.** Mounts a child
  router whole at a path prefix: its routes, middleware, 404/405 handlers,
  error renderer, and state all apply inside the prefix, while the parent's
  own routes win for a matching method and the parent's fallbacks handle
  everything outside every mount. The mount prefix is stripped from the
  request path before the child sees it (`req.path()` is mount-relative, the
  query is preserved, `/app-a` and `/app-a/` reach the child's `/`); the
  child's own `prefix` applies on top. Matching is segment-based
  (`/application` is not under `/app`). Prefixes may contain `:param`
  segments: `nest("/tenants/:id", tenants)` serves `/tenants/42/users` from
  the child's `/users` route with `req.param("id") == "42"`; captures reach
  the child's handlers, middleware, and 404/405 fallbacks, and a child route
  parameter of the same name wins. Among matching mounts the longest prefix
  (most segments) wins; at equal length literal segments beat `:param`
  segments; ties keep the first registered; `*wildcard` has no special
  meaning in a mount prefix. Parent middleware wraps nested requests (seeing
  the original path), a mount registered after `route_layer` is wrapped by
  it, child errors and panics render through the child's error renderer at
  the child boundary, and the parent's state types stay visible inside the
  child (the child's value wins for the same type).
- **`Router::any(route, handler)`** — registers one handler for all nine
  standard methods (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`, `HEAD`,
  `OPTIONS`, `TRACE`, `CONNECT`), so the route never produces a `405`; the
  router's `prefix` and `:param`/`*wildcard` segments apply as with `at`.
- **Typed state per type** — several `with_state` calls of different types
  coexist on one router and `Request::state::<T>()` resolves by type. State
  merges across `Router::merge` (parent wins on a type conflict) and layers
  across `Router::nest` (child overrides the parent for the same type; the
  parent's other types stay visible). The public `Router::state` slot still
  holds the most recent value and keeps working when assigned directly.
- **Status-carrying errors** — `Error::with_status(status, message)` raises a
  domain error through `?` with the status it deserves.
  `Error::status()` reads it back; the default renderer sends a non-5xx
  status with `message` as the body (not logged as an error) and a 5xx status
  with the generic `internal server error` body (logged, never leaking
  `message`). Custom renderers (`set_error_handler`, `Router::error_handler`)
  receive it like any other error. The status travels inside `Error::Any`
  (no new enum variant in 3.x; 4.0 promotes it to a first-class variant).
- **Proxy-aware request helpers** — `Request::scheme()` (`"http"`/`"https"`)
  and `Request::host()` (`host[:port]`): `X-Forwarded-Proto` /
  `X-Forwarded-Host` are honored (leftmost value) only when the immediate
  peer is a trusted proxy; otherwise they fall back to the absolute-form URI
  scheme / the `Host` header / the URI authority. `Request::bearer_token()`
  and `Request::basic_auth()` parse the `Authorization` header (scheme
  case-insensitive; basic auth accepts padded or unpadded base64 and splits
  at the first `:`; parsing only, policy stays in middleware).
- **`test::TestClient`** — an in-memory test client: no socket, no port;
  `TestClient::new(router)` is synchronous and speaks HTTP/1.1 over an
  in-process duplex pipe into the same `Svc → server::dispatch →
  Router::dispatch` path `TestServer` uses (body limit, extensions, span,
  panic containment included). It mirrors `TestServer`'s `get`/`post`/
  `request`/`request_with` surface and is `Clone`: clones share the router and
  the cookie jar. It presents the loopback peer `127.0.0.1` (so
  `Request::client_ip()` resolves) and carries per-client server knobs:
  `body_limit(n)`, `no_body_limit()`, and `trusted_proxies([..])`.
- **Cookie jar for test clients** — opt-in `cookie_jar()` on `TestServer`
  and `TestClient`: stores the first `name=value` of every `Set-Cookie`
  response header, replays them as one `Cookie` request header unless the
  request carries an explicit `Cookie` header, and honors expiry — `Max-Age`
  wins over `Expires`, a non-positive `Max-Age` or a past `Expires` (or an
  empty value) deletes the cookie, and expired entries are dropped lazily;
  `cookie(name)` and `clear_cookies()` inspect it. One origin: `Domain` and
  `Path` are not interpreted.
- **Streaming request bodies in tests** — `request_stream(method, path,
  headers, Body)` on both clients: a `Body::channel(..)` (or
  `Body::stream(..)`) goes out chunked as it is produced.
- **`examples/composition`** — a runnable demo with a `TestClient` test: two
  nested SPAs at `/app-a` and `/app-b`, an API sub-router nested at `/api`
  with its own state and JSON `error_handler`, a `:id` mount parameter, a
  merged router carrying `MergedState`, and `Error::with_status` raising 404
  and 409 through `?`.
- **Compile-checked documentation: every example.** The 62 remaining
  `rust,ignore` rustdoc blocks under `src/` and the 9 remaining README
  snippets were all converted to compiled doctests (`rust` or `rust,no_run`;
  feature-gated README blocks sit inside hidden `#[cfg(feature = "…")]`
  modules), so the repository has **zero** `rust,ignore` examples left and
  `tests/doc_ratchet.rs` scans `src/` **and** `README.md` with a budget of 0.
  `cargo test --doc` runs 152 doctests with default features and 158 with
  `--all-features`, none ignored. Several stale snippets were fixed while
  converting: the session module example was missing `.await` on
  `read_session`, `state()`'s `Option` was treated as a `Result`, multipart
  examples had borrow conflicts, `Response::json` result shapes were wrong,
  and the `Server::run` snippet lacked `mut router`.
- **`TestResponse::header_str(name)`** — the first value of a response header
  as text (`Option<&str>`), the common assertion form without the
  `HeaderValue` detour.

### Changed

- `Router::merge` is chainable, carries the target's state types, and carries
  the target's nested mounts (still wrapped in the target's middleware scope;
  the target's 404/405 handlers and error renderer remain discarded).
- `Router::with_state` keeps states of different types (same-type replaces).
- `Error::Any` displays the inner error's message (`{0}`) instead of its debug
  form; `Error::is_server_error()` is any 5xx, and the default renderer keeps
  the carried 5xx status with the generic body.
- `Request::state::<T>()` walks typed state layers (inner to outer) before
  falling back to the legacy single-slot extension.
- README updated for composition, typed state, `Error::with_status`, request
  helpers, and the new test tools.

### Fixed

- `Router::merge` no longer discards the target router's state.
- `Router::with_state` no longer drops a state of another type.
- The default error renderer keeps a custom 5xx status from
  `Error::with_status` instead of flattening it to `500`.
- Feature-gated rustdoc links (`WebSocketLimits` in `router.rs`, `multer` in
  `multipart.rs`) now resolve; the CI `docs` job documents with
  `--all-features` so feature-gated documentation is checked too.
- The connection-limit test (`tests/server_limits.rs`) waits for the accept
  loop's permit state instead of fixed sleeps, so a loaded parallel test run
  cannot race it.

### Tests

- `tests/composition.rs` (25, plus a `websocket`-gated nested-upgrade test):
  nest boundaries, trailing slash, query preservation (including on the exact
  mount path), nested-in-nested, root mount, prefix normalization,
  longest-prefix selection, parameterized mounts (`:param` captures in child
  handlers and fallbacks, child-route override, longest/literal/first
  specificity, empty segment rejected), two nested SPAs, child
  middleware/404/405/error renderer/panics (handler, middleware, WebSocket
  upgrade inside a mount), parent route precedence, `route_layer` over a
  mount, HEAD fallback inside a child, `any` across the standard methods,
  typed state coexistence/replacement/merge/nest rules, legacy state slot,
  `merge` carrying nested mounts with their middleware scope.
- `tests/error_status.rs` (4) and `tests/error_status_global.rs` (1):
  default renderer 4xx/5xx behavior, router and process-wide renderers,
  `Error::Any` display, `?` propagation.
- `tests/request_helpers.rs` (4): untrusted vs trusted forwarded
  proto/host, leftmost-value and fallback rules, bearer/basic parsing edge
  cases.
- `tests/test_client.rs` (12): in-memory client requests, middleware, state,
  panic containment, the server body limit (413) through the in-memory path,
  `body_limit`/`no_body_limit`/`trusted_proxies` knobs and `client_ip`, cookie
  jar store/replay/override/delete/clear on both clients (including
  `Expires` and `Max-Age`), jar off by default, shared jar across cloned
  clients, streamed uploads on both clients.
- Unit tests: `Router::any` registers every standard method; mount pattern
  parsing, captures, and specificity; mount lookup path boundaries; the
  cookie jar's `Expires`/`Max-Age` precedence and lazy expiry purge.

---

## [3.10.0] - 2026-12-19

> **Behavior changes, read before upgrading:**
> - **A panicking handler now returns `500` and keeps the connection alive.**
>   Previously the panic unwound the connection task and the client got no
>   response. The panic is logged at `error` with a `panic` field; the
>   response is rendered by the router's error handler (`error_handler`, else
>   `set_error_handler`, else the default generic `500`), and the next
>   request on the same keep-alive connection is served normally. Panic
>   payloads never reach the client. Profiles using `panic = "abort"` cannot
>   unwind, so the guard cannot run there (the crate's own
>   `[profile.release]` affects only its own binaries).
> - **`Compression` now gzips streaming bodies too.** A streamed response
>   (static files, `Body::channel`, generated output) goes out chunked
>   without `Content-Length`; compressed responses now carry `Vary:
>   Accept-Encoding`, `206 Partial Content` is never compressed,
>   `text/event-stream` is skipped, and a strong `ETag` is weakened. Opt out
>   with `Compression::builder().streaming(false).build()`.
> - **`Response::from(anyhow::Error)` no longer returns the error text.** It
>   goes through the error pipeline and is rendered as a generic `500` (and
>   logged like any other server error).
> - **`WebSocketConn::recv` sends a `1009` close frame** before returning a
>   size-limit error (`Capacity`), instead of letting the TCP connection drop.
> - **With `Server::drain_notice`, `Request::shutdown()` fires when draining
>   starts** — after the notice window, not when the shutdown signal arrives.
>   Without a notice nothing changes.

### Added

- **Panic containment at the service boundary** — a std-only per-poll
  `catch_unwind` around dispatch (`futures-util` stays optional). A panicking
  handler, endpoint, or middleware becomes a `500` rendered through the
  router's error path (`Error::Message` with a `panic: ...` prefix), logs one
  structured `error!` event with the payload, records
  `http.status`/`http.duration_ms` on the request span, and leaves the
  connection usable. `Router::dispatch` itself still propagates panics, so
  direct handler tests see them.
- **`anyhow::Error` through the error pipeline** — `IntoResponse for
  anyhow::Error` and `From<anyhow::Error> for Response` route through the
  global/per-router error renderer and log server errors; the client-visible
  body stays the generic `500` (no detail leak).
- **Readiness and drain notice** — `Health::live()` (`200 ok` always) and
  `Health::ready()` (`200 ok`, then `503 shutting down`; both send
  `Cache-Control: no-store`); `Request::is_ready()`; `Server::drain_notice(
  duration)`: once the shutdown trigger fires, readiness flips immediately
  while the server keeps accepting and serving for the notice window (so load
  balancers stop routing), then the listener closes and in-flight requests
  drain. `Server::shutdown_token()` is the trigger; without a notice the
  drain starts immediately.
- **HTTP/2 and HTTP/1 knobs on `Server`** — `http2_keep_alive(interval,
  timeout)` (PINGs while a stream is open and the connection is quiet, to
  detect dead peers mid-request), `http2_max_concurrent_streams(max)`, and
  `http1_keep_alive(bool)`. Unset, hyper's own defaults apply.
- **WebSocket limits** — `WebSocketLimits` (`new`, `max_message_size`,
  `max_frame_size`, `max_write_buffer_size`; defaults match tungstenite:
  64 MiB messages, 16 MiB frames, unlimited write buffer) and
  `Router::websocket_with(route, limits, handler)` (plain `websocket` uses
  the defaults). `desirable::websocket` re-exports `Message`, `CloseFrame`,
  and `CloseCode`. Overflow closes with `1009` ("message too big") before the
  error is returned to the handler.
- **Streaming gzip** — with the `compression` feature, `Compression` encodes
  `Body::Streaming` responses as well with a streaming encoder (`GzipBody`,
  64 KiB output chunks, flush when the source is idle);
  `Compression::builder().streaming(bool).build()` (`CompressionBuilder`,
  `ConfiguredCompression`) exposes the switch. `Vary: Accept-Encoding` is
  added or merged on compressed responses, strong ETags are weakened
  (`W/"..."`), and `206` / `text/event-stream` are never compressed.
- **CI quality gates** — `msrv` (Rust 1.88, all features and targets),
  `docs` (`RUSTDOCFLAGS=-D warnings cargo doc --no-deps`), `examples`
  (workspace check + clippy), `semver-checks` (baseline: latest `v*` tag),
  `audit` (`cargo deny check advisories --all-features`, `deny.toml`), plus
  weekly Dependabot updates for cargo and GitHub Actions.
- **Compile-checked documentation** — core rustdoc examples (`lib`,
  `kernel`, `router`, `fs`) now compile (21 runnable doctests + 2 `no_run`),
  the README quick start and eight main snippets compile and run through a
  doctest-only module (the nine feature-gated snippets stay ignored), and
  `tests/doc_ratchet.rs` fails if the `rust,ignore` count under `src/` grows
  above 62.

### Changed

- `Compression` defaults to streaming: `Compression::new()` is
  `Compression::builder().build()`. Eligibility rules (2xx except `206`,
  no existing `Content-Encoding`, compressible type, 256-byte threshold for
  buffered bodies) and `Accept-Encoding` detection are unchanged.
- `Server::shutdown_token()` docs now describe the trigger and the readiness
  sequence; `Request::shutdown()` documents that it fires when draining
  starts (after `drain_notice`).
- `examples/websocket` demonstrates `websocket_with` and `WebSocketLimits`.

### Fixed

- The `Metrics` in-flight gauge leaked when a handler panicked; it is now an
  RAII drop guard and returns to zero on unwind.
- Rustdoc warnings (`session::data` link, `error` link): `cargo doc
  --no-deps` is warning-free and enforced in CI.
- Removed the unused direct `mime` dependency (default dependencies 26 → 25).

### Tests

- `tests/panic_containment.rs` (5): keep-alive connection survives a panic;
  middleware panics before and after `next.run`; router `error_handler`
  renders panics; `Metrics` gauge recovers; an `anyhow::Result` handler
  reaches the renderer.
- `tests/compression.rs` (11): buffered, streamed, static, SSE, `206`,
  `Vary`, ETag, threshold, opt-out, and client-disconnect cases.
- `tests/protocol_knobs.rs` (3): h2 SETTINGS `MAX_CONCURRENT_STREAMS`, PING on
  an open quiet stream only when enabled, h1 keep-alive off.
- `tests/websocket_limits.rs` (2): an oversized message receives `1009`; a
  message under the cap passes.
- `tests/readiness.rs` (3): signal and programmatic paths run the notice
  sequence; without a notice readiness flips with the drain.
- `tests/doc_ratchet.rs`: the ignored-doc budget.

---

## [3.9.0] - 2026-12-18

### Added

- **Per-path `Cache-Control` rules for `ServeDir`** —
  `cache_control_for(pattern, value)` matches the actually served relative
  file path (directory-index resolution and SPA fallback included), with `*`
  wildcards (any sequence, including `/`). Precedence: exact patterns beat
  wildcards, more literal characters win among wildcards, later registration
  breaks ties, and `cache_control` remains the default. Rules apply uniformly
  to `200`, `206`, `304`, `412`, and `416`; precompressed siblings use the
  logical file path. `immutable_assets()` adds the conventional
  `assets/* → public, max-age=31536000, immutable` shortcut.
- **Prefix-aware fallback static serving** — when a router with `prefix`
  routes a request to its fallback, `ServeDir` root/fallback mode resolves
  paths relative to that prefix: `Router::new().prefix("/app").fallback(
  ServeDir::new(dist).fallback("index.html"))` maps `/app/dashboard` to
  `dist/index.html` and `/app/app.js` to `dist/app.js`, while traversal still
  returns `403` and `/application` is not mis-stripped.

### Changed

- **Router registration methods are chainable** — `at`, `get`, `post`,
  `delete`, `patch`, `put`, `options`, `head`, `trace`, `connect`,
  `websocket`, `with`, `route_layer`, `fallback`, and `method_not_allowed`
  now return `&mut Self` instead of `()`. Existing statement-style callers
  are unaffected; configuration builders (`prefix`, `with_state`,
  `error_handler`) remain consuming `Self -> Self` builders.

### Documentation

- Expanded `BodySender` docs: backpressure/capacity, cancellation safety,
  `Err` on client disconnect, graceful shutdown guidance with
  `Request::shutdown()` / `Sse`.
- Expanded `TestServer` docs with middleware/auth/header examples using
  `spawn_with` and `request_with`.
- README updated for cache rules, prefix-aware SPA fallback, and Router
  chaining.

### Tests

- Cache policy unit/e2e coverage: rule matching/precedence, invalid pattern
  rejection, SPA fallback and directory-index rule selection, `304` header
  preservation, precompressed logical-path selection, `immutable_assets()`.
- Prefix-aware fallback SPA coverage including traversal and prefix-boundary
  cases.
- Router fluent registration chain integration test.

---

## [3.8.0] - 2026-12-18

> **Behavior change, read before upgrading:** `Router::with` is router-wide
> again. Middleware applies to every route in the router regardless of
> registration order, plus the 404 and 405 fallbacks. Code that relied on
> children registered before `with` being skipped was relying on a
> middleware-bypass hazard. Use `Router::route_layer` when you explicitly
> want a registration-order scope.

### Fixed

- **`Router::with` no longer misses routes registered before it.** In 3.7
  middleware was captured into a snapshot only for subsequently registered
  routes, while fallbacks used the current stack — so calling `with(Auth)`
  after registering API routes silently left them unprotected, and matched
  routes and fallbacks disagreed. `with` now applies uniformly at dispatch
  time to matched routes, 404, and 405. Router-wide middleware still travels
  through `Router::merge` as a scope (parent wraps everything, child only its
  own routes), and the explicit order-dependent form is available as
  `Router::route_layer` (routes registered after it only; fallbacks never).
- **Connection error log noise.** Hyper connection errors are now
  classified: expected client disconnects (`IncompleteMessage`,
  closed/cancelled channels, aborted body writes, reset/broken-pipe/UnexpectedEof
  IO errors, timeouts) log at `debug`; errors during drain
  (`graceful_shutdown`) always log at `debug` instead of `error`; genuine
  protocol/response-write failures remain `warn`.
- **Handler errors reach the router error boundary.** `IntoResponse for
  Error` now propagates the error instead of rendering eagerly through the
  process-wide renderer, so per-router `Router::error_handler` applies to
  handler `Result` errors as well as middleware errors.

### Added

- **`Server::shutdown_token()`** returns the server's `CancellationToken`
  (cancelling it triggers graceful shutdown). The same token is injected
  into every request and exposed as **`Request::shutdown()`** so long-poll /
  SSE handlers can `tokio::select!` on shutdown and return promptly instead
  of holding the drain until clients disconnect or `drain_timeout` expires.
- **`Server::on_connection_error(|err, phase| ...)`** with
  `server::ConnectionPhase::{Serving, Draining}` to observe every
  connection-level error for metrics or custom logging.
- **`Router::fallback(handler)` and `Router::method_not_allowed(handler)`**
  setters for the 404 and 405 handlers (the public fields remain for direct
  access).
- **`Router::error_handler(|err| ...)`** — router-local error renderer
  overriding `set_error_handler` for one router (isolated across routers and
  tests; no process-wide `OnceLock` coupling).
- **`ServeDir::fallback("index.html")` / `ServeDir::spa_fallback`** serve a
  fallback file when the requested path is missing. In `Router::fallback`
  position (no `*file` route param) `ServeDir` resolves the request path
  itself, so `app.fallback(ServeDir::new(dist).fallback("index.html"))`
  serves a SPA directly (`/dashboard` → `index.html`), with traversal still
  returning `403`. `ServeDir` in `*file` position also honors the fallback.
- **Public `fs::resolve_within`** (re-exported as
  `desirable::resolve_within`) for custom endpoints that need the same
  lexical traversal guard.
- **MIME coverage** extended: `.webmanifest`
  (`application/manifest+json`), `.avif`, `.bmp`, `.tif`/`.tiff`, `.map`
  (`application/json`), `.csv`, `.md`/`.markdown`, `.ogg`, `.wav`, `.eot`,
  `.zip`, `.gz`.
- **`Sse` helper** (`Sse::new(&req, capacity)`) and
  **`Response::event_stream(body)`** — standard SSE headers
  (`Content-Type: text/event-stream`, `Cache-Control: no-cache`,
  `X-Accel-Buffering: no`), newline-safe `data:` framing
  (`send_data`/`send_event`), `heartbeat()`, and shutdown/disconnect-aware
  sends returning `false` so producers exit cleanly. Documented in README;
  `example-sse` uses it.

### Tests

- New integration tests: router-wide middleware covering routes registered
  before/after `with` plus 404/405, `route_layer` scoping, merge scope
  isolation, per-router error handlers, shutdown token unblocking long-poll
  handlers, connection error observer, SSE framing/headers/shutdown, SPA
  fallback/root resolution, MIME types, HEAD, conditional GET, and traversal.

---

## [3.7.0] - 2026-09-19

### Added

- **Request spans carry the outcome.** The framework's per-request
  `tracing` span now records `http.status` and `http.duration_ms` when the
  response completes — one span is the full request record (method, path,
  request id, status, time) for any structured subscriber, with zero
  configuration.
- **`Metrics` middleware** (zero dependencies): lock-free atomic counters —
  total requests, responses per status class (`2xx`/`3xx`/`4xx`/`5xx`),
  in-flight gauge, cumulative handler duration. Read via
  `Metrics::snapshot()` or render with `Metrics::render_prometheus()`
  (standard text exposition format, `desirable_*` metric family). Deliberately
  no histograms/labels — plug the `metrics`/`prometheus` crates in your own
  middleware for those.

## [3.6.0] - 2026-09-19

### Added

- **`Csrf` middleware** — double-submit-cookie CSRF protection, zero new
  dependencies: a readable `csrf_token` cookie is armed on the first safe
  request; `POST`/`PUT`/`PATCH`/`DELETE` must echo it in `X-CSRF-Token`
  (compared in constant time via digests) or receive `403`. Builder
  options: `cookie_name`, `secure`. Frontend pattern: read the cookie once,
  send it back as a header on every mutating request.
- **`SecurityHeaders` middleware** — one line to opt in to the standard
  hardening headers: `nosniff()`, `frame_options_deny()`/`_same_origin()`,
  `referrer_policy()`, `hsts(max_age)`,
  `content_security_policy()`. Values are parsed at construction
  (fail-fast) and applied per response with no allocation.
- **`TestResponse::header_all`** — every value of a response header, for
  asserting multiple `Set-Cookie`s.

### Fixed

- **Session fixation (store mode)**: `Session::regenerate_id()` — the
  canonical post-login rotation — now revokes the arriving pre-login
  session's server-side entry automatically, so an attacker who learned the
  fixated ID gets nothing. Cookie mode was already safe (the old cookie's
  signature no longer matches); e2e verifies a replayed pre-rotation cookie
  starts a fresh session.

## [3.5.0] - 2026-09-19

### Fixed

- **413 responses no longer get destroyed by a TCP reset.** When a request
  body exceeded the limit, the server closed the connection with most of
  the body unread; the kernel then sent a TCP reset that could destroy the
  in-flight 413 before the client read it (client sees `ECONNRESET`). Both
  rejection paths — the buffered-read limit and the `BodyLimit` fast path —
  now drain the unread remainder first (bounded: 8 MiB / 5 s) so the
  connection closes cleanly. Verified against a 10× full-suite run that
  previously failed ~30% of the time under parallel load.

### Changed

- Dependency upgrades with API migration: `rand` 0.9 → 0.10 (`Rng` trait
  replaces the removed `RngCore` re-export), `hmac` 0.12 → 0.13 (`KeyInit`
  in scope), plus `sha2` 0.11, `base64` 0.23 and `tokio-tungstenite` 0.30.
  No public API affected; all suites green on the new versions.

## [3.4.0] - 2026-09-19

### Added

- **Request-side streaming** — `Request::body_stream()` returns the body as
  a chunk stream (honoring the body limit: exceeding it yields 413), and
  `Request::save_body_to(path)` streams the body straight to a file, one
  chunk in memory regardless of upload size. Large uploads no longer need
  to be buffered.
- **Multipart uploads** (feature `multipart`, via the `multer` crate) —
  `Request::multipart()` returns a streaming field iterator: form values
  via `Field::text()`, files chunk-by-chunk via `Field::chunk()` so uploads
  land on disk without ever being fully buffered. The body limit applies
  during parsing. Errors map semantically: `415` for non-multipart content
  types (`Error::UnsupportedMediaType`), `400` for malformed multipart
  bodies (`Error::Multipart`), `413` when the limit trips mid-parse (the
  framework error is recovered from multer's stream-error wrapping).
- `example-uploads` demonstrates both endpoints, smoke-tested with real
  400 KB curl uploads.

## [3.3.0] - 2026-09-19

### Added

- **Server-side sessions** (`SessionStore` trait + built-in
  `MemorySessionStore`). Installing a store switches the manager from
  client-cookie sessions to server-side ones: the cookie carries only the
  signed session ID and the data lives in the store. Compared to cookie
  mode this enables real **revocation** (`Session::destroy()` deletes the
  stored entry, so a stolen cookie dies immediately instead of surviving
  to `max_age`), **unbounded session size** (64 KB round-trips in e2e where
  the cookie stays ~200 bytes), and — with the in-memory store —
  invalidation of all sessions on process restart. The trait is
  object-safe for Redis/database implementations.
  Eviction in the memory store: sessions idle over 1 h drop first at
  capacity, then the least-recently-touched one.

### Changed (breaking)

- **`SessionManager::read_session` is now `async`** — it consults the
  configured store. Cookie-mode callers add `.await`; the
  `SessionLayer`-driven request path is unchanged. New methods:
  `persist_session` (save + complete `Set-Cookie`) and `revoke_session`
  (server-side destroy, no-op in cookie mode).

### Fixed

- 3 session doctests made executable (`#[tokio::main]`) with the correct
  32-byte signing key after the async conversion.

## [3.2.0] - 2026-09-19

> **Behavior change, read before upgrading:** request bodies are now capped
> at **2 MiB by default**. Handlers buffering larger bodies get `413` unless
> you raise the cap (`server.body_limit(...)`, `server.no_body_limit()`) or
> install a `BodyLimit` middleware (which overrides the server default).
> Previously bodies were buffered without any limit — one request could
> exhaust process memory.

### Added

- **Default request-body limit** (2 MiB, `desirable::server::DEFAULT_BODY_LIMIT`),
  enforced whenever a handler buffers the body (`Request::body`/`body_json`/
  `form`), for both declared `Content-Length` and chunked uploads (`413`).
  Configurable via `Server::body_limit(usize)` / `Server::no_body_limit()`;
  an explicit `BodyLimit` middleware takes precedence over the default.
- **`desirable::test` module** — `TestServer::spawn(router)` runs a router on
  an ephemeral port and speaks real HTTP to it (`get`/`post`/`request`, plus
  `spawn_with` for server options and `raw_request` for raw-socket cases);
  `TestResponse` offers status/headers/bytes/text/json. Zero extra
  dependencies — it reuses the hyper/tokio machinery the framework already
  ships.
- **Per-request tracing span**: every request is wrapped in a `request` span
  with `http.method`, `http.path`, and `http.request_id` (pre-filled from the
  incoming header; the `RequestId` middleware records the final id into the
  active span), so handler/middleware logs are automatically correlated.
- **`Server::max_connections(usize)`** — hard cap on concurrently handled
  connections via a semaphore; overflow connections are closed fail-fast and
  logged at debug level. Default remains unbounded.

## [3.1.0] - 2026-09-19

### Added

- **Focused runnable examples** — one feature per crate under `examples/`,
  all compile-verified and smoke-tested: `example-sse` (streaming via
  `Body::channel`), `example-sessions` (login/whoami/logout with auto
  `Set-Cookie`), `example-static-files` (`ServeDir` + cache/ranges),
  `example-middleware-tour` (every built-in middleware, feature `compression`),
  `example-websocket` (echo, feature `websocket`), and `example-tls`
  (rustls + ALPN h2, feature `tls`, embedding the repo's test certs).
  `examples/README.md` indexes them with run instructions.
- Fixed 4 clippy warnings in `example-hello` (enum variant naming) so the
  examples workspace is also clean under `-D warnings`.

## [3.0.1] - 2026-09-19

### Fixed

- **Documentation-only.** README refreshed for the 3.x line: version refs
  updated from `1.7` to `3`, MSRV badge + requirement (1.88), dependency
  count corrected (26 default-active), and the missing capabilities
  documented (streaming bodies / SSE via `Body::channel`, trusted proxies +
  `client_ip()`, Unix domain sockets / pre-bound listeners / header read
  timeout, O(1) static-route matching, explicit HEAD routing).
- Fixed 5 copy-paste-broken doc examples across README, crate docs, and
  rustdoc that showed zero-argument handler closures (`|| async { ... }`);
  handlers take the `Request` argument (`|_| async { ... }` — the
  `Endpoint` impl requires `Fn(Request) -> Fut`), and the SSE example is
  now compile-verified.

## [3.0.0] - 2026-09-19

The breaking-convergence release planned since 2.0. The breaking surface is
deliberately small: internal types that were never meant to be public, and
one dead constructor.

### Removed (breaking)

- **`server::Svc` is no longer public API.** It is the internal hyper
  `Service` adapter; nothing outside the crate can use it meaningfully.
- **`server::dispatch` is no longer public API.** Same reasoning — requests
  enter through `Server::run`/`Router`, never through this function.
- **`Request::mk_request` removed.** A zero-use convenience alias for
  `Request::new(request, None)`.

### Added

- **Middleware-chain boxing benchmark** (`benches/middleware_overhead.rs`):
  measures `#[async_trait]`'s per-layer boxed-future cost in the exact
  `Next::run` chain shape. Result: ~38 ns per middleware layer (0 layers:
  40 ns, 3: 153 ns, 8: 378 ns).

### Decisions recorded (ROADMAP)

- **The `Middleware`/`Endpoint` traits keep `dyn` dispatch.** The redesign
  that would remove per-layer boxing (generic axum-style layering) rewrites
  every user's middleware signature and the router's scoped-chain/`merge`
  machinery — for <0.01% of a real request's cost. Declined on evidence.
- **Extractor decision finalized: none.** The named-`async fn`-returning-
  `Result` handler pattern is the permanent API; `req.state::<T>()` /
  `req.param::<T>()` stay the way data reaches handlers. No macros.
- **MSRV stays 1.88, edition 2024** (let-chains floor the toolchain
  requirement). Nothing was deprecated during 2.x, so there is nothing
  else to remove.

---

## [2.9.0] - 2026-09-19

### Fixed

- **Explicit `Router::head()` routes are now reachable**: HEAD requests
  consult the HEAD route table (static and parameterized) before falling
  back to GET. Previously the HEAD table was never consulted at dispatch,
  so every `head()` route silently returned `405` instead of running its
  handler.

### Performance

- **O(1) static-route matching**: routes without `:param`/`*wildcard`
  segments are additionally indexed in an exact-match HashMap consulted
  before the linear pattern tables. With many routes, a static request
  costs one hash lookup instead of one pattern match per registered route;
  parameterized matching, trailing-slash tolerance, `merge`, and the 405
  `Allow` computation keep their semantics. Static routes stay visible in
  the public `routes` field.

### Changed

- **Static routes take precedence over parameterized/wildcard routes**
  regardless of registration order (axum/matchit-style). Previously the
  first-registered route won, so a `/:id` pattern registered before
  `/users/new` would capture `/users/new`. Affects only routers where a
  static path collides with a pattern registered earlier.

### Performance (static files)

- **Strong ETags hash files in 64 KiB chunks** instead of buffering the
  whole file into memory — a 1 GB asset no longer causes a 1 GB spike on
  first request.
- `client_ip()` resolution short-circuits when no trusted proxies are
  configured (the common direct-exposure deployment).

---

## [2.8.1] - 2026-09-19

### Performance

- **Encoding/content-type negotiation is allocation-free**: the
  `Accept-Encoding` scan in static-file serving (and the gzip middleware's
  negotiation and content-type checks) compares case-insensitively in
  place instead of building a lowercased copy of the header value on every
  request.

### Fixed

- CHANGELOG reference links: added the missing compare-link definitions for
  2.7.1/2.8.0, corrected the 1.0.0 date, and backfilled `v1.0.0`–`v1.2.0`
  tags + GitHub releases so every version's links resolve.

---

## [2.8.0] - 2026-09-19

### Performance

- **`Request::cookie()` scans names without allocating and parses only the
  matching cookie.** Previously every cookie in the `Cookie` header was
  parsed (two allocations each) just to find one; the scan now compares
  names zero-copy, so cost no longer grows with the number of cookies the
  client sends.
- **Static-file serving makes fewer syscalls per request**: the redundant
  `metadata()` probe before precompressed-sibling negotiation was removed
  (the directory-index flag from the open already answers it), and the
  `fstat` for the served length is skipped when no precompressed sibling
  was selected (the open-time metadata is reused).
- **`ServeDir` resolves its base directory once** (at construction, or on
  the first request if the directory did not exist yet) instead of running
  `canonicalize` on the base for every request. The per-request
  canonicalize of the *resolved* path — the actual symlink-escape check —
  is unchanged.
- **`Cache-Control` values are parsed into `HeaderValue` at builder time**
  for `ServeFile`/`ServeDir` instead of re-parsed on every response.
- **`SessionManager::make_deletion_cookie()` precomputes the constant
  cookie** on first use instead of rebuilding the cookie string on every
  destroyed session.
- **Rate-limit 429 responses are allocation-free**: static body and a
  `from_static` `Retry-After` — the throttled path is the one that gets
  hammered under load.
- **`mime_for_path` avoids the lowercase copy** for already-lowercase
  extensions (the common case).
- **Strong-ETag hashing builds its hex digest without per-byte
  `format!` allocations.**
- **Fixed-text responses skip body allocation**: a `static_text`
  constructor (zero-copy `&'static str` body) now backs the default 500,
  404/403 static-file replies, rate-limit 429, timeout 408, and CORS
  preflight 204.
- **`IntoResponse` for `Cow<'static, str>` and `Bytes` build the response
  in a single builder pass** (content type set up front) instead of
  building and then patching headers; `Body` gained the corresponding
  `From<Cow<'static, str>>` impl.

### Changed

- Invalid `Cors` and `Cache-Control` configuration values now fail fast at
  construction (`panic` with the offending value) instead of failing at
  request time.

---

## [2.7.0] - 2026-09-18

### Fixed

- **Fatal accept errors no longer orphan in-flight connections**: a listener
  failure (e.g. fd exhaustion) previously returned before the drain phase,
  killing in-flight requests. The error is now recorded, in-flight
  connections are drained, and only then is the error surfaced. Transient
  accept errors (`ConnectionAborted`, `Interrupted`, `WouldBlock`) are
  logged and retried instead of terminating the loop.
- **TLS handshakes are bounded and shutdown-aware**: a handshake may take at
  most 10 seconds and is aborted when the server is shutting down, so
  stalled handshakes can no longer pin the drain phase.
- **WebSocket sessions are tracked by graceful shutdown**: the callback task
  runs on the connection `TaskTracker`, so SIGTERM waits for live WS
  sessions (bounded by the drain timeout) instead of killing them instantly.
- **Middleware errors render as responses**: a middleware returning `Err` —
  or an `into_response` failure — is now rendered through the error pipeline
  (respecting `set_error_handler`) instead of dropping the connection with
  no response.

### Changed

- `rust-version = "1.88"` declared (required for let-chains / edition 2024).
- Jenkins pipeline now actually runs tests (`cargo test --all-features`)
  and strict clippy; CI gained the same coverage earlier.

---

## [2.7.1] - 2026-09-18

### Changed

- **Documentation-only.** Aligned docs with behavior: error status mapping
  (400/413/500), header read timeout default (30s, hyper built-in),
  rate-limit keying on the resolved client IP, and a session-layer doctest
  that referenced a non-existent constructor. No code changes.

---

## [2.6.0] - 2026-09-18

### Fixed

- **Malformed JSON/urlencoded bodies returned 500 instead of 400** (BREAKING):
  `Request::body`/`body_json`/`form`/`query`/`query_or_default` now return
  the framework `Result` with typed errors — serde failures map to
  `400 Bad Request` (`Error::Json`/`Error::Urlencoded`), oversized chunked
  bodies map to `413` (`Error::BodyTooLarge`) instead of 500. Previously the
  typed errors were erased by `anyhow` on the `AnyResult` boundary.
- **`Router::head()` routes were unreachable**: HEAD requests only looked
  up the GET table, so explicit HEAD handlers never ran and the router
  advertised `Allow: HEAD` on a 405. Explicit HEAD routes are now matched
  first (GET remains the fallback).
- **HEAD responses no longer lose `Content-Length`**: the manual body strip
  was removed — hyper already suppresses HEAD bodies while emitting the
  headers a GET would have.
- **Range/conditional handling is method-gated** (RFC 9110): `Range` on
  non-GET is ignored (full 200); matching `If-None-Match` on non-GET/HEAD
  yields `412 Precondition Failed`; `If-Modified-Since` is ignored for
  non-GET/HEAD.
- **Directory-index fallback serves the correct `Content-Type`**: previously
  `index.html` reached through a directory path was labeled
  `application/octet-stream`.
- **Middleware/`into_response` errors no longer drop the connection with no
  response**: they are rendered through the error pipeline
  (`set_error_handler` aware).

### Changed

- `ServeDir` now implements `Clone` (two routes can share one configuration).

---

## [2.5.1] - 2026-09-18

### Fixed

- **`X-Forwarded-For` spoofing** (security): `client_ip()` honored the
  forwarded chain for EVERY client — the immediate peer was never checked
  against `trusted_proxies`, so any direct client could rotate fake IPs and
  bypass `RateLimit` entirely. The chain is now honored only when the peer
  is inside a trusted network (matching the documented behavior).
- **Session cookies never expired server-side**: `max_age_secs` was only a
  browser cookie attribute. `read_session` now rejects cookies older than
  the configured max age (`SessionError::Expired`); `max_age_secs = None`
  still means no server-side expiry.
- **Static files followed symlinks**: planted symlinks (uploaded files,
  extracted archives) could serve content from outside the base directory.
  `ServeDir` now rejects both file and directory symlinks via full
  canonicalization against the base directory.
- **RateLimit bucket flush**: a full bucket map (65,536 clients) triggered a
  global `clear()` on every request, letting an attacker disable rate
  limiting for everyone. Idle buckets are now evicted first, then the least
  recently active client, keeping a hard cap on memory without resetting
  legitimate clients.

### Security

- Documented the BREACH consideration for the `Compression` middleware.

---

## [2.5.0] - 2026-09-18

### Added

- **TLS support** (feature `tls`): `Server::tls_config(Arc<ServerConfig>)`
  enables TLS on the TCP listener. Helper
  `tls::server_config_from_pem(certs_pem, key_pem)` builds a rustls config
  from PEM bytes with ALPN pre-set to negotiate HTTP/2 and HTTP/1.1
  (ring provider). WSS is expected to terminate at a reverse proxy.
- **HTTP/2 over ALPN**: the auto connection builder now serves h2 when the
  TLS handshake negotiates it — zero application changes (the 2.0 `Body`
  already satisfies h2). Both the HTTP/1.1 and HTTP/2 paths receive the
  configured timers. Note: WebSocket upgrade is served on HTTP/1.1 only
  (h2 requires the extended-CONNECT flow, future work).
- Test fixtures: self-signed CA + server certificate under `tests/certs/`.

### Dependencies

- `tls` feature adds `tokio-rustls` 0.26 (ring provider, no default
  features) and `rustls-pemfile` 2 — the first genuinely new dependency
  subtree, isolated behind the feature so default builds are unchanged.

---

## [2.4.0] - 2026-09-18

### Added

- **Unix domain socket servers** (unix): `Server::bind_unix(path)`; stale
  socket files are removed before binding. Serves like TCP, with
  `Request::client_ip()` returning `None`.
- **`Server::run_tcp_listener(router, listener)`** — serve an already-bound
  TCP listener (systemd socket activation, tests, pre-bound fd handoff).
- **Multiple listeners**: spawn one `run_with_shutdown` task per listener
  with independent shutdown triggers; connections drain per server.
- **`Server::http1_header_read_timeout(Duration)`** — protects against
  slow-loris clients that open connections and stall before sending headers.
  Also doubles as an idle keep-alive timeout.

### Breaking

- `server::dispatch` takes `Option<Arc<SocketAddr>>` for the peer address
  (Unix sockets have no IP peer); `Svc::remote_addr` likewise.
- `Server` fields are now private behind `tcp_addr()` (they were private
  before 2.2's trusted_proxies round except `addr`).

---

## [2.3.0] - 2026-09-18

### Added

- **WebSocket support** (feature `websocket`): `Router::websocket(path,
  handler)` validates the handshake, replies `101 Switching Protocols`, and
  hands the handler an established `WebSocketConn` (`recv` / `send` /
  `send_text` / `close`). Non-WebSocket requests to a websocket route
  receive `400 Bad Request`. Backed by `tokio-tungstenite` (no TLS —
  terminate WSS at a reverse proxy); the hyper `Upgraded` IO is bridged to
  tokio's IO traits for tungstenite. New optional dependencies:
  `tokio-tungstenite`, `futures-util` (both feature-gated).
- Re-exports: `desirable::websocket::Message`, `WebSocketConn`,
  `WebSocketUpgrade`.

---

## [2.2.0] - 2026-09-18

### Added

- **Range requests** for `ServeFile`/`ServeDir`: single-range
  `bytes=start-end` / `bytes=start-` / `bytes=-suffix` are served as
  `206 Partial Content` with `Content-Range` and an exact `Content-Length`
  (seek + bounded stream). Unsatisfiable ranges return `416` with
  `Content-Range: bytes */total`; multi-range and non-`bytes` units are
  ignored (full 200), as RFC 9110 permits. `If-Range` mismatches fall back
  to the full body.
- **Strong ETag option**: `ServeDir::strong_etag(true)` /
  `ServeFile::strong_etag(true)` replaces the default weak `mtime`+`size`
  validator with a SHA-256 content hash (`"<hash>-<size>"`). Computed once
  per file version and cached by path+mtime+size.
- **Trusted proxies + client IP**: `Server::trusted_proxies(["10.0.0.0/8",
  "127.0.0.1"])` — when the peer is inside a trusted network, the client IP
  is resolved by walking `X-Forwarded-For` right-to-left and taking the
  first non-trusted address. Exposed via `Request::client_ip()` and used as
  the `RateLimit` bucket key. Off by default.

### Breaking

- `server::dispatch` and the `Svc` struct gained a `trusted_proxies`
  parameter/field (they were always documented as internal, but are `pub`).
- `RateLimit` buckets are keyed on the resolved client IP (previously always
  the peer address).

---

## [2.1.0] - 2026-09-18

### Added

- **Compression middleware** (feature `compression`): `Compression::new()`
  gzips eligible buffered responses (`Accept-Encoding: gzip`, 2xx status,
  compressible content type, >= 256 bytes) and recomputes `Content-Length`.
  Streaming bodies pass through. New optional dependency: `async-compression`
  (`gzip` + `tokio` features).
- **Precompressed static assets**: `ServeDir::precompressed(true)` /
  `ServeFile::precompressed(true)` serve `.gz`/`.br` siblings (brotli
  preferred) with `Content-Encoding` and `Vary: Accept-Encoding`, keeping the
  plain file's `Content-Type` and validators.
- **`Cache-Control` for static files**: `ServeDir::cache_control(...)` /
  `ServeFile::cache_control(...)`, emitted on 200 and 304 responses.
- **`Session::destroy()`** clears the session and makes `SessionLayer` emit a
  `Max-Age=0` deletion cookie (logout). Stateless signed cookies remain
  non-revocable by design; server-side revocation needs a store (future).

### Changed

- CI now also builds and tests with `--all-features`, so feature-gated code
  is covered.

---

## [2.0.0] - 2026-09-18

### Breaking

- **The response body is now `Body`** (`crate::Body`) — a concrete enum of
  `Full(Bytes)` and `Streaming(BoxBody)` — replacing the previous fixed
  `Full<Bytes>`:
  - `HyperResponse` is now `hyper::Response<Body>`; code that names the
    body type through the alias must adapt.
  - `Response::inner` (public field) now exposes `Response<Body>`.
  - `IntoResponse for Body` added; `IntoResponse for Full<Bytes>` retained.
  - `ResponseBuilder::body` / `Response::body` now accept anything that is
    `Into<Body>` (covers all previous inputs).
- **`desirable::utils` removed** (deprecated since 1.9; never contained code).
- **`desirable::hyper::body` re-export dropped** (the module name now hosts
  `desirable::body`). Use `hyper::body` directly.

### Added

- **`Body::stream(S)`** — stream any `Stream<Item = Result<impl Into<Bytes>,
  E>>` chunk by chunk.
- **`Body::channel(cap)`** — a backpressured `(BodySender, Body)` pair for
  dynamically produced responses (e.g. server-sent events).
- **Static files now stream** instead of buffering the whole file: memory
  use is one 64 KiB chunk regardless of file size. The exact length from
  `fstat` is preserved as the body's size hint, so responses still carry
  `Content-Length` (not chunked encoding).
- New direct dependency: `futures-core` (Stream trait; already present
  transitively). `tokio-util` gains the `io` feature (same crate).

---

## [1.10.0] - 2026-09-18

### Changed

- **Middleware hot-path optimizations** (no behavior changes):
  - **Cors** precomputes its `HeaderValue`s at construction time — the
    request path previously parsed 4–6 header values (including a
    `to_string()` round-trip for `max_age`) on every response. Invalid
    configured values now panic at construction instead of on first use.
  - **SessionLayer** uses a borrowing cookie lookup (`get_cookie_value_str`)
    instead of allocating an owned `String` per request; the public
    `get_cookie_value` is unchanged.
  - **Static files** drop the redundant pre-check stat: a regular file is
    served with one `open` + `fstat` (was 2 stats + 1 open). Directory-index
    fallback happens inside the open flow.
  - **Router** skips the `ScopedEndpoint` wrapper for routes registered
    without middleware, removing one async call layer per request for those
    routes.
  - **RequestId** generates IDs via a hex lookup table (was 16 `format!`
    allocations) and caches its `HeaderName`.

---

## [1.9.0] - 2026-09-18

### Fixed

- **Session cookies were truncated at base64 padding.** `get_cookie_value`
  split on every `=`, so a signed cookie value ending in `=` padding (the
  common case for base64) lost its tail and failed signature verification —
  silently starting a new session. Values are now taken whole via
  `split_once`. Also removes a per-request (per-segment!) `format!`
  allocation from the lookup.

### Changed

- **`Router::dispatch` no longer allocates per request**: the method-clone
  and path-`String` allocations were removed in favor of scoped borrows.
- **Static files are opened once**: `metadata` + `read` (two path lookups)
  became a single `File::open` + `fstat` + `read_to_end`, also narrowing the
  stat/read race window.
- Internal status-code construction no longer re-parses `u16` literals
  (new crate-internal `Response::with_status_code`); static `HeaderValue`
  constants are passed by reference instead of cloned.
- **Architecture:** the 1,620-line `session.rs` module was split into
  `session/{mod,config,data,error,manager}.rs` (public paths unchanged);
  duplicate content-type constants were unified in `response.rs`; six
  duplicated response-builder chains in `into_response.rs` now share one
  helper.

### Deprecated

- **`desirable::utils`** — an empty placeholder module since 1.0. It will be
  removed in 2.0.

---

## [1.8.0] - 2026-09-17

### Added

- **`SessionLayer` middleware** — automatic session management. Install with
  `app.with(SessionLayer::new(manager))`; handlers read and mutate
  `req.session()` (a cloneable handle dereferencing to `Mutex<Session>`).
  The session is loaded from its signed cookie per request, and `Set-Cookie`
  is appended to the response **only when the session was modified** —
  anonymous traffic produces no cookie. Missing/empty cookies start a fresh
  session; tampered cookies are logged and replaced rather than failing the
  request.
- **`Request::session()`** — returns the `SessionHandle`; without the layer
  installed it resolves to a detached no-op session (debug-logged) instead
  of panicking.

---

## [1.7.1] - 2026-09-17

### Changed

- **Documentation:** refreshed README — crates.io/docs.rs/CI badges, a
  compile-verified quick start with typed state, and an overview of the
  built-in middleware, error semantics, and graceful shutdown. No code
  changes.

---

## [1.7.0] - 2026-07-25

### Added

- **Typed application state.** `Router::with_state(state)` stores shared
  state (DB pools, config); handlers read it with
  `req.state::<T>() -> Option<Arc<T>>` (type-checked downcast). State is
  injected into every request's extensions at dispatch time; on `merge()`,
  the parent's state wins.
- **SIGTERM triggers graceful shutdown** (in addition to Ctrl+C/SIGINT), so
  orchestrators like Kubernetes and systemd drain connections properly.
- **Trailing-slash tolerance.** `GET /users/` now matches a route registered
  as `/users` (exact match still wins); 405 `Allow` detection is slash-aware
  too.
- **`set_error_handler()`** — a process-wide custom renderer for every
  handler error, enabling uniform JSON error envelopes:
  `set_error_handler(|err| Response::builder().status(err.status()).json(...))`.

### Changed

- `Next::run` now propagates middleware errors to the caller instead of
  converting them in place, matching its documented behavior and enabling
  outer layers to observe failures.

---

## [1.6.0] - 2026-07-25

### Fixed

- **All errors returned HTTP 500** regardless of cause. Errors now map to
  proper status codes: missing/invalid parameters, malformed query strings
  and JSON bodies → `400 Bad Request`; oversized bodies →
  `413 Payload Too Large`; everything else stays `500`.
- **Server error details were leaked in response bodies** (e.g. raw
  `std::io::Error` debug output). 5xx responses now carry a generic
  `"internal server error"` body while the real error is logged via
  `tracing::error!`. 4xx responses keep their descriptive messages.
- **Missing static files returned 500** with leaked IO details. `ServeFile`
  and `ServeDir` now return a clean `404 Not Found`.
- **Connection errors were silently swallowed** when a response could not be
  produced; they are now logged.

### Added

- **`BodyLimit` middleware** rejects oversized request bodies with
  `413 Payload Too Large` — immediately when `Content-Length` is declared,
  and at read time (via `http_body_util::Limited`) for chunked bodies.
- **`RateLimit` middleware** — in-memory per-client-IP token buckets
  (`RateLimit::per_second(n)` or explicit burst + refill), returning
  `429 Too Many Requests` with `Retry-After` when exhausted. Zero external
  dependencies; process-local state.
- **`Error::status()`** — public method mapping an error to its HTTP status.

---

## [1.5.0] - 2026-07-25

### Added

- **Connection draining on shutdown.** On shutdown the server stops accepting,
  tells each in-flight connection to finish its current request (hyper's
  `graceful_shutdown`), and waits up to `Server::drain_timeout` (default 10s,
  configurable) before exiting. Previously in-flight connections were cut
  off abruptly.
- **`Server::try_bind(addr) -> Result<Server>`** parses the address without
  panicking; `bind()` keeps its existing panic behavior.
- **`Server::run_with_shutdown(router, signal)`** makes shutdown programmable
  — trigger it from tests, orchestration, or custom signals. `run_graceful`
  now delegates to it with a Ctrl+C future.
- **`TCP_NODELAY` is enabled** on accepted connections.
- **Static files support conditional requests.** `ServeFile`/`ServeDir`
  responses carry a weak `ETag` (`W/"{mtime:x}-{size:x}"`) and `Last-Modified`;
  matching `If-None-Match` or `If-Modified-Since` requests receive
  `304 Not Modified` with an empty body.

### Changed

- New dependencies `httpdate` and `tokio-util` (`rt` feature) — both were
  already present in the dependency graph transitively, so the lockfile does
  not grow.

---

## [1.4.0] - 2026-07-25

### Fixed

- **`Router::merge()` silently dropped the parent's routes** for any HTTP
  method registered on both routers (`HashMap::extend` replaced whole route
  tables). Tables are now appended per method.
  **Breaking (internal shape):** `Router::routes` is now
  `HashMap<Method, Vec<route_recognizer::Router<_>>>` — code inspecting the
  field directly must adapt.

### Changed

- **Middleware is now scoped at registration time** (axum-style ordering):
  `Router::with()` applies to routes registered *after* it, and that chain
  travels with the routes through `merge()`. Previously middleware applied to
  the whole router and was discarded on merge. The built-in 404/405 fallbacks
  always run the router-level chain. Register `with()` before routes.

### Added

- **`Router::prefix()`** builder for nesting:
  `app.merge(Router::new().prefix("/api").with(Auth))`.
- **HEAD requests fall back to GET routes**; the response body is stripped
  per HTTP semantics. Previously HEAD returned 405 when only GET existed.
- **`ServeDir` directory index**: when the path resolves to a directory,
  `index.html` inside it is served.
- **`Response::set_cookie()` / `remove_cookie()`** with append semantics
  (multiple `Set-Cookie` headers supported), plus `append_header()` and a
  public `headers_mut()`.
- **`Timeout` middleware** aborts requests past the configured duration and
  responds `408 Request Timeout`.

---

## [1.3.0] - 2026-07-25

### Fixed

- **Path traversal in `ServeDir`** (security). A `:file` parameter containing
  `..` or absolute components (e.g. `/assets/../../etc/passwd`) could read
  arbitrary files. Such requests now receive `403 Forbidden`.
- **Default 404 responses returned HTTP 200.** The built-in not-found handler
  now returns `404 Not Found` with a plain-text body.
- **Method mismatch returned 404 instead of 405.** When a path exists under
  other HTTP methods, the router now responds `405 Method Not Allowed` with
  an `Allow: GET, POST, ...` header listing the supported methods.
- **ServeFile/ServeDir never set Content-Type** despite the docs claiming it.
  The type is now inferred from the file extension (html, css, js, json,
  images, fonts, media); unknown extensions fall back to
  `application/octet-stream`.

### Added

- **`Request::form::<T>()`** parses `application/x-www-form-urlencoded`
  request bodies into any `DeserializeOwned` type.
- **`Request::header(name)`** reads a single request header.
- **`Request::cookie(name)`** parses a named cookie from the `Cookie` header.
- **`Response::html()`** constructs a response with
  `Content-Type: text/html; charset=utf-8`.
- **`RequestId` middleware** — reuses the inbound `X-Request-Id` header or
  generates a random 32-char hex ID, stores it in request extensions as
  `RequestIdValue`, and echoes it on the response.

---

## [1.2.0] - 2026-07-25

### Changed

- **`Response::json()` no longer requires `'static`, `Send`, or `Sync` bounds.**
  Only `Serialize` is needed. You can now pass references (`&T`) directly.
- **`Response::json()` now returns `Response` instead of `Result<Response>`.**
  Serialization errors cause a panic (should never happen for well-formed types).
  **Breaking:** remove `?` or `.unwrap()` from existing `Response::json()` calls.

### Added

- **`Response::builder()`** returns a `ResponseBuilder` with chainable methods:
  `.status()`, `.status_u16()`, `.header()`, `.json()`, `.text()`, `.body()`.
- **`Request::query_or_default()`** parses query strings with `Default` fallback when absent.
- **`Request::body_json()`** alias for `Request::body()` with a clearer name.
- **`Request::param_str()`** extracts a `String` path parameter without turbofish.
- **`IntoResponse` impl for `serde_json::Value`** — return `serde_json::json!(...)` directly from handlers.

---

## [1.1.0] - 2026-07-24

### Added

- **Graceful shutdown.** `Server::run()` now listens for Ctrl+C (SIGINT) and shuts down cleanly.
  `Server::run_graceful()` is also available for explicit control.
- **CORS middleware.** `Cors` struct with builder pattern (`allow_origin`, `allow_methods`, `allow_credentials`, `max_age`, `expose_headers`).
- **Logger middleware.** `Logger` logs `{method} {path} → {status} {duration}ms` via `tracing`.
- **`Response::set_header()` and `Response::with_header()`** for manipulating response headers.

### Changed

- **Dependencies upgraded:** `rand` 0.8 → 0.9 (breaking API: `thread_rng()` → `rng()`),
  `hyper` 1.8 → 1.11, `tokio` 1.49 → 1.53, and all other crates bumped to latest.
- **Edition:** Rust 2024 (already in 1.0.x).

---

## [1.0.1] - 2026-01-29

### Added

- **Session management.** Cookie-based sessions with HMAC-SHA256 signing, Base64URL encoding,
  and full `SessionConfig` builder (cookie name, path, domain, secure, http_only, same_site, max_age).
- **Benchmarks** via `criterion`.

### Changed

- Optimized internal code.
- Improved session documentation.

---

## [1.0.0] - 2026-01-13

### Added

- Initial public release.
- **Router** with HTTP method routing (`get`, `post`, `put`, `delete`, `patch`, `options`, `head`, `trace`, `connect`) and path parameter support (`:id`).
- **Middleware** trait with composable `Next` chain.
- **Request** type with JSON body parsing, query string deserialization, and path parameter extraction.
- **Response** type with `json()`, `body()`, `with_status()`, `redirect()` constructors.
- **IntoResponse** trait with impls for `String`, `&str`, `()`, `Bytes`, `(StatusCode, T)`, `(u16, T)`, `Result<T, E>`.
- **Static file serving** via `ServeFile` and `ServeDir`.
- **Error handling** via `thiserror`-derived `Error` enum.
- Re-exports of `hyper::body`, `hyper::header`, `hyper::http`.

---

[1.7.0]: https://github.com/desirable-rs/desirable/compare/v1.6.0...v1.7.0
[2.8.0]: https://github.com/desirable-rs/desirable/compare/v2.7.1...v2.8.0
[2.7.1]: https://github.com/desirable-rs/desirable/compare/v2.7.0...v2.7.1
[2.7.0]: https://github.com/desirable-rs/desirable/compare/v2.6.0...v2.7.0
[2.6.0]: https://github.com/desirable-rs/desirable/compare/v2.5.1...v2.6.0
[2.5.1]: https://github.com/desirable-rs/desirable/compare/v2.5.0...v2.5.1
[2.5.0]: https://github.com/desirable-rs/desirable/compare/v2.4.0...v2.5.0
[2.4.0]: https://github.com/desirable-rs/desirable/compare/v2.3.0...v2.4.0
[2.3.0]: https://github.com/desirable-rs/desirable/compare/v2.2.0...v2.3.0
[2.2.0]: https://github.com/desirable-rs/desirable/compare/v2.1.0...v2.2.0
[2.1.0]: https://github.com/desirable-rs/desirable/compare/v2.0.0...v2.1.0
[2.0.0]: https://github.com/desirable-rs/desirable/compare/v1.10.0...v2.0.0
[1.10.0]: https://github.com/desirable-rs/desirable/compare/v1.9.0...v1.10.0
[1.9.0]: https://github.com/desirable-rs/desirable/compare/v1.8.0...v1.9.0
[1.8.0]: https://github.com/desirable-rs/desirable/compare/v1.7.1...v1.8.0
[1.7.1]: https://github.com/desirable-rs/desirable/compare/v1.7.0...v1.7.1
[1.7.0]: https://github.com/desirable-rs/desirable/compare/v1.6.0...v1.7.0
[1.6.0]: https://github.com/desirable-rs/desirable/compare/v1.5.0...v1.6.0
[1.5.0]: https://github.com/desirable-rs/desirable/compare/v1.4.0...v1.5.0
[1.4.0]: https://github.com/desirable-rs/desirable/compare/v1.3.0...v1.4.0
[1.3.0]: https://github.com/desirable-rs/desirable/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/desirable-rs/desirable/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/desirable-rs/desirable/compare/v1.0.1...v1.1.0
[1.0.1]: https://github.com/desirable-rs/desirable/compare/v1.0.0...v1.0.1
[1.0.0]: https://github.com/desirable-rs/desirable/releases/tag/v1.0.0

[2.8.1]: https://github.com/desirable-rs/desirable/compare/v2.8.0...v2.8.1

[2.9.0]: https://github.com/desirable-rs/desirable/compare/v2.8.1...v2.9.0

[3.0.0]: https://github.com/desirable-rs/desirable/compare/v2.9.0...v3.0.0
[3.0.1]: https://github.com/desirable-rs/desirable/compare/v3.0.0...v3.0.1
[3.1.0]: https://github.com/desirable-rs/desirable/compare/v3.0.1...v3.1.0
[3.2.0]: https://github.com/desirable-rs/desirable/compare/v3.1.0...v3.2.0
[3.3.0]: https://github.com/desirable-rs/desirable/compare/v3.2.0...v3.3.0
[3.4.0]: https://github.com/desirable-rs/desirable/compare/v3.3.0...v3.4.0
[3.5.0]: https://github.com/desirable-rs/desirable/compare/v3.4.0...v3.5.0
[3.6.0]: https://github.com/desirable-rs/desirable/compare/v3.5.0...v3.6.0
[3.7.0]: https://github.com/desirable-rs/desirable/compare/v3.6.0...v3.7.0
[3.8.0]: https://github.com/desirable-rs/desirable/compare/v3.7.0...v3.8.0
[3.9.0]: https://github.com/desirable-rs/desirable/compare/v3.8.0...v3.9.0
[3.10.0]: https://github.com/desirable-rs/desirable/compare/v3.9.0...v3.10.0
[7.3.0]: https://github.com/desirable-rs/desirable/compare/v7.2.0...v7.3.0
[7.2.0]: https://github.com/desirable-rs/desirable/compare/v7.1.0...v7.2.0
[7.1.0]: https://github.com/desirable-rs/desirable/compare/v7.0.1...v7.1.0
[7.0.1]: https://github.com/desirable-rs/desirable/compare/v7.0.0...v7.0.1
[7.0.0]: https://github.com/desirable-rs/desirable/compare/v6.8.0...v7.0.0
[6.8.0]: https://github.com/desirable-rs/desirable/compare/v6.7.0...v6.8.0
[6.7.0]: https://github.com/desirable-rs/desirable/compare/v6.6.0...v6.7.0
[6.6.0]: https://github.com/desirable-rs/desirable/compare/v6.5.0...v6.6.0
[6.5.0]: https://github.com/desirable-rs/desirable/compare/v6.4.0...v6.5.0
[6.4.0]: https://github.com/desirable-rs/desirable/compare/v6.3.0...v6.4.0
[6.3.0]: https://github.com/desirable-rs/desirable/compare/v6.2.0...v6.3.0
[6.2.0]: https://github.com/desirable-rs/desirable/compare/v6.1.0...v6.2.0
[6.1.0]: https://github.com/desirable-rs/desirable/compare/v6.0.0...v6.1.0
[6.0.0]: https://github.com/desirable-rs/desirable/compare/v5.6.0...v6.0.0
[5.6.0]: https://github.com/desirable-rs/desirable/compare/v5.5.0...v5.6.0
[5.5.0]: https://github.com/desirable-rs/desirable/compare/v5.4.0...v5.5.0
[5.4.0]: https://github.com/desirable-rs/desirable/compare/v5.3.0...v5.4.0
[5.3.0]: https://github.com/desirable-rs/desirable/compare/v5.2.0...v5.3.0
[5.2.0]: https://github.com/desirable-rs/desirable/compare/v5.1.0...v5.2.0
[5.1.0]: https://github.com/desirable-rs/desirable/compare/v5.0.0...v5.1.0
[5.0.0]: https://github.com/desirable-rs/desirable/compare/v4.7.0...v5.0.0
[4.7.0]: https://github.com/desirable-rs/desirable/compare/v4.6.0...v4.7.0
[4.6.0]: https://github.com/desirable-rs/desirable/compare/v4.5.0...v4.6.0
[4.5.0]: https://github.com/desirable-rs/desirable/compare/v4.4.0...v4.5.0
[4.4.0]: https://github.com/desirable-rs/desirable/compare/v4.3.0...v4.4.0
[4.3.0]: https://github.com/desirable-rs/desirable/compare/v4.2.0...v4.3.0
[4.2.0]: https://github.com/desirable-rs/desirable/compare/v4.1.0...v4.2.0
[4.1.0]: https://github.com/desirable-rs/desirable/compare/v4.0.1...v4.1.0
[4.0.1]: https://github.com/desirable-rs/desirable/compare/v4.0.0...v4.0.1
[4.0.0]: https://github.com/desirable-rs/desirable/compare/v3.14.0...v4.0.0
[3.14.0]: https://github.com/desirable-rs/desirable/compare/v3.13.0...v3.14.0
[3.13.0]: https://github.com/desirable-rs/desirable/compare/v3.12.0...v3.13.0
[3.12.0]: https://github.com/desirable-rs/desirable/compare/v3.11.0...v3.12.0
[3.11.0]: https://github.com/desirable-rs/desirable/compare/v3.10.0...v3.11.0
