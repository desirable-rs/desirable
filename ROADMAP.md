# Roadmap

This document tracks what has been delivered, what is planned next, what is
deliberately deferred, and the reasoning behind each decision. Anything marked
**deferred** is a conscious trade-off for the framework's lightweight
positioning — not an oversight. Each deferred item is worth its own design
round when a real need arrives.

Last updated 2026-12-19, against 3.10.0.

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

## Where 3.10 leaves us

3.10.0 closed the failure-containment and protocol gaps identified against
the 3.9.0 tree. The table below re-measures the tree; it is the evidence base
for the milestones that follow, not a wish list.

| Area | Shipped through 3.10.0 | Verified gap |
|------|-------------------------|--------------|
| Failure containment | Panics become `500` through the error pipeline; keep-alive connections stay usable; `anyhow::Error` flows through the renderer; `Metrics` in-flight gauge is panic-safe | Guard-rendered `500`s are not counted in `Metrics` (3.12); `panic = "abort"` builds cannot unwind |
| Compression | gzip for buffered and streamed bodies (`compression`), `Vary`, `206`/SSE skips, ETag weakening, opt-out | No brotli/zstd; no negotiation beyond `Accept-Encoding` presence |
| Protocol tuning | `http1_header_read_timeout`, `http1_keep_alive`, `http2_keep_alive`, `http2_max_concurrent_streams` | No HTTP/2 idle-connection pings (hyper-util has no `keep_alive_while_idle`); knobs are server-wide only |
| WebSocket | HTTP/1.1 upgrade + `WebSocketConn` (`websocket`), per-route `WebSocketLimits`, `1009` close frame on overflow | HTTP/1.1 only; no `split()` for concurrent send/receive |
| Errors | Typed `Error` → status mapping; panic and `anyhow` through the pipeline | No way to raise a custom 4xx/5xx through `?` (`Error::Message` is fixed to 500) |
| App composition | `prefix` + `merge` scopes, router-wide `with`, `route_layer`, per-router `error_handler` | `merge` is not chainable, discards the child's 404/405 handlers and its state; one state slot per router; no app-in-app mounting |
| Sessions | Cookie + server-side stores, fixation defense | Absolute expiry only; the store has no TTL and no sweep; `chrono` (unmaintained) is in the public `SessionData.created` field |
| Rate limiting | Per-IP token buckets | Process-local, keyed on client IP only |
| Metrics | Counters, panic-safe in-flight gauge, duration sum | No route labels, no histogram, no trace-context propagation |
| CORS / CSRF / headers | Baseline set | CORS allows a single origin; CSRF is token-only with no exemptions; no `Permissions-Policy`/COOP/COEP |
| Static hosting | Conditional GET, single range, precompressed, SPA fallback, cache rules | No `Accept-Ranges`, no `If-Match`/`If-Unmodified-Since`, directory index hard-coded to `index.html` |
| Testing | `TestServer` over real TCP (`spawn_with`, `request_with`) | No cookie jar, no in-memory dispatch, no WebSocket/TLS helpers |
| Docs & CI | CI: build/test/clippy/fmt, msrv (1.88), docs `-D warnings`, examples check + clippy, semver-checks, advisory audit, dependabot; README + 24 core rustdoc blocks compile as doctests; ratchet budget 62 | 62 `rust,ignore` examples remain under `src/` (`request.rs` 17, `response.rs` 11, `error.rs` 5, …); the 9 feature-gated README snippets are still unchecked |

## Roadmap: 3.10 → 4.0

| Milestone | Theme | New default dependencies |
|-----------|-------|--------------------------|
| 3.10 | Failure containment & protocol hardening | none |
| 3.11 | App composition & error ergonomics | none |
| 3.12 | Observability that scales | none |
| 3.13 | Sessions & security depth | none |
| 3.14 | Static hosting & real-time completion | none (`mime-guess` optional) |
| 4.0 | Breaking budget | — |

How to read it:

- **3.x stays additive.** Every minor ships on its own; nothing is removed or
  renamed. A change that would be semver-major goes into the
  [4.0 budget](#v40--breaking-budget) until the budget is worth a major.
- **Robustness before features.** The order follows what fails or hurts in
  production: a dropped connection or a leaked error body costs more than any
  missing convenience.
- **Near-term is scoped, far-term is themed.** 3.11 is next and detailed
  enough to start a design doc. 3.12–3.14 are candidate pools that get
  re-prioritized after each downstream integration report (3.8, 3.9, and 3.10
  came out of one).
- **Evidence before implementation.** Each milestone is finalized in a design
  doc under `docs/superpowers/specs/` before coding starts. API names below
  are working names.
- **Behavior changes ship with an upgrade note** at the top of their
  CHANGELOG entry (as 3.2.0 and 3.8.0 did), even when they are fixes.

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

### v3.11 — App composition & error ergonomics

Theme: *structure a real application without fighting the router.*

- **`Router::nest(prefix, router)` — mount a sub-application.** `merge`
  flattens routes into one app; `nest` keeps the child whole. Its routes live
  under the prefix *and* its own 404/405 handlers, middleware, error
  renderer, and state apply inside it. This unlocks two SPAs at `/app-a` and
  `/app-b` with one `index.html` each, a versioned API sub-router, and
  reusable features shipped as a `Router`. It generalizes the prefix-relative
  fallback resolution added in 3.9.
- **Router consistency.** `merge` returns `&mut Self` like the other
  registration methods; `Router::any(path, handler)` registers every method.
- **Typed state per type.** Several `with_state` calls of different types
  coexist, and `req.state::<T>()` resolves by type. Today a router holds one
  slot and `merge` silently drops the child's state, so merged handlers see
  `None` at runtime.
- **Status-carrying errors.** Raise a domain error through `?` with the
  status it deserves — for example a conflict reported as `409`:
  `Err(Error::status(StatusCode::CONFLICT, "email taken"))`. Shipped in 3.x
  without adding an enum variant (which is semver-major): the status rides
  inside `Error::Any` and `Error::status()` reads it back. 4.0 promotes it to
  a first-class variant.
- **Proxy-aware request helpers.** `Request::scheme()` / `Request::host()`
  honor `X-Forwarded-Proto` / `X-Forwarded-Host` only when the peer is a
  trusted proxy; `Request::bearer_token()` / `Request::basic_auth()` parse
  credentials. Parsing only — policy stays in user middleware.
- **`TestServer` upgrades.** A cookie jar that stores and resends
  `Set-Cookie`; in-memory dispatch through `Router::dispatch` for
  handler-level tests with no socket; a streaming request-body helper.

Acceptance: a nested SPA under `/app-a` serves its own `index.html` for
unknown paths while the parent's fallback still handles everything else; a
merged sub-router's state is visible to its handlers; `Err(Error::status(..))`
produces that status under both the default and a custom error renderer.

### v3.12 — Observability that scales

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

- **Reader bodies and downloads.** `Body::from_reader` /
  `Response::from_reader` for any `AsyncRead`, and a download helper that
  sets `Content-Disposition` with RFC 5987 filename encoding.
- **Static-file completeness.** `Accept-Ranges: bytes`,
  `If-Match` / `If-Unmodified-Since` → `412`, and `ServeDir::index_file(name)`
  to replace the hard-coded `index.html`.
- **Optional `mime-guess` feature.** `mime_for_path` delegates to
  `mime_guess` when enabled; the built-in table stays the dependency-free
  default.
- **Resumable SSE.** `id:` assignment, a bounded replay buffer, and
  `Last-Event-ID` replay (`Sse::with_replay(n)`), plus an automatic
  heartbeat interval.
- **WebSocket over HTTP/2 (investigation-gated).** RFC 8441 extended CONNECT
  ships only if hyper's h2 upgrade path supports it with a stable API;
  otherwise WebSocket stays HTTP/1.1-only (terminate WSS at a proxy, which
  already negotiates h1). `WebSocketConn::split()` for concurrent send and
  receive either way.

### Candidate pool (unassigned)

Smaller items that fit the next milestone with room to spare, or wait for a
real request: a `ConcurrencyLimit` middleware (request-level semaphore,
`503` + `Retry-After`); a structured `Logger` mode emitting fields instead of
a formatted line; background tasks tracked by graceful shutdown; opt-in
directory listing; an `Accept` negotiation helper; replacing the unmaintained
`rustls-pemfile` (feature `tls`, RUSTSEC-2025-0134) with an internal PEM
loader or its maintained successor — no public API change.

### v4.0 — Breaking budget

There is no date for 4.0. It happens when two or more of these are worth a
major release, or when an ecosystem change forces one — not by calendar.

- `#[non_exhaustive]` on the public enums (`Error`, …) so later variants stop
  being breaking, and a first-class `Error::Status` variant.
- `Router` public fields (`prefix`, `middlewares`, `routes`,
  `not_found_handler`, `method_not_allowed_handler`, `state`) become private
  behind the setters added in 3.8, with a read-only `Router::routes()` for
  introspection.
- `Response::inner`: evaluate an accessor in place of the public field.
- `chrono` → `time` for sessions: `chrono` is unmaintained, and
  `SessionData.created` is a public `DateTime<Utc>` field, so the swap is
  breaking.
- One option surface for `ServeFile` / `ServeDir`.
- MSRV bump, if a dependency requires it.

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
  404/405 fallbacks regardless of registration order. Order-dependent scopes
  are always explicit: `route_layer`, or a sub-router joined with `merge`.
- **MSRV 1.88 / edition 2024**, floored by the let-chains used throughout.
- **WebSocket upgrades are HTTP/1.1 only.** HTTP/2 needs the extended-CONNECT
  flow (RFC 8441); revisited under v3.14.

## Dependency policy (3.x and beyond)

Default builds stay dependency-light: 25 direct dependencies at 3.10.0
(the unused `mime` dependency was removed in 3.10.0). New capabilities ship
behind cargo features (`compression`, `websocket`, `tls`, `multipart` today;
`mime-guess` proposed). An ungated addition must already be in the dependency
tree or be justified in the release's design doc, and every gated dependency
must be a mature, widely-audited crate. Tooling that runs only in CI
(semver-checks, advisory scanning) does not count against this budget.

Advisory policy: `deny.toml` fails CI on vulnerabilities (all features);
unmaintained advisories are warnings (`unmaintained = "none"`) until the two
known ones are migrated. `rustls-pemfile` (feature `tls`, RUSTSEC-2025-0134)
is internal and slated for 3.x; `chrono` (sessions, RUSTSEC-2026-0543) sits in
the public `SessionData.created` field, so its move to `time` waits for 4.0.

## Deferred (still conscious trade-offs)

| Item | Status |
|------|--------|
| Function-parameter extractors (axum-style) | Declined at 3.0 — permanent, see Settled decisions |
| Handler / route macros | Declined — plain functions and closures |
| Built-in authentication (login flows, OAuth, JWT) | Declined — parsing helpers (3.11) and recipes only; policy belongs in user middleware |
| Templates, ORM, configuration loading | Out of scope for an HTTP framework |
| HTTP/3 (QUIC) | Deferred — large `quinn`/`h3` subtree; demand-gated |
| Tower `Layer` / `Service` interop | Deferred — optional feature at most, never a default dependency |
| Multi-range responses | Deferred — single range covers seeking and resumable downloads; `multipart/byteranges` adds parsing for rare clients |
| Directory listing (autoindex) | Declined by default — exposes file names; revisit only as an explicit opt-in |
| Redis-backed sessions / rate limits | The trait ships in the framework (3.12); the backend implementation stays downstream |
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
