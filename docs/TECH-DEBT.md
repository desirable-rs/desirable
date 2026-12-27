# Technical debt inventory (as of 6.8.0 / resolved in 7.0.0)

This is an implementation-facing inventory kept for the 6.x → 7.0 transition.
The user-facing plan is [ROADMAP.md](../ROADMAP.md); the breaking-change design
is [the 7.0 design](superpowers/specs/2026-12-25-desirable-v7.0-design.md) and
the migration guide is [migration-7.md](migration-7.md).

## Breaking changes resolved in 7.0

| # | Area | Current state (6.8.0) | 7.0 action | Reason |
| --- | --- | --- | --- | --- |
| 1 | Response status | `Response::json(payload)` always 200; `json_with_status(status, payload)` is the other form; `with_status(u16, String)` is text-only; `redirect(u16, ..)`; `ResponseBuilder::status_u16`; `IntoResponse for (u16, T)`; debug-only JSON envelope warning | `json(status, payload)`, `json_ok(payload)`, `text(status, body)`, `status_text(status, &str)`, `redirect(StatusCode, ..)`; remove `u16` forms and the debug warning; `ResponseBuilder::json -> Result` | Error envelopes with HTTP 200 and mixed status integer types are too easy to write |
| 2 | Router middleware | `with` is router-wide; `route_layer` is registration-order; both look like global middleware | Remove `route_layer`; `Router::scope(mw, \|r\| { ... })` is the sole scoped form | Order-dependent scope is a footgun; `scope` makes boundaries explicit |
| 3 | Request API | `inner`, `params`, `remote_addr` public fields; raw `inner()` accessor; `body::<T>()` parses JSON while `body_json()` duplicates it and `bytes()` is raw | Private fields + `params()`, `remote_addr()`, `hyper()`, `hyper_mut()`, `into_parts()`; rename JSON parsing to `json()`; remove `body::<T>()`/`body_json()` | `body()` does not return bytes, and mutable field access bypasses invariants |
| 4 | Sessions | `req.session().lock().unwrap()` exposed mutex; `get_str` returns raw JSON text (quotes included); `data_mut` bypasses tracking; `try_new -> &'static str`; `SessionError::NotFound`/`KeyNotFound` unused | `SessionHandle` direct methods with poison recovery; remove string/map escape hatches; add `Session::with`; `SessionConfig::try_new` + typed `SessionConfigError`; remove unused variants | Common handler code and error handling become safer and typed |
| 5 | Optional dependency types | `MultipartField = multer::Field`, methods return `multer::Error`, `Error::Multipart(multer::Error)`; WebSocket methods return `tungstenite::Error` | Framework `MultipartField` wrapper + opaque `MultipartError`; framework `WebSocketError`; keep `Message`/`CloseFrame`/`CloseCode` re-exports | Applications should not need optional dependency docs/types in public APIs |
| 6 | Error rendering | Default 4xx body uses `Display` (parser details); `set_error_handler` is one-shot `OnceLock` | Default uses `public_message()` like custom renderers; replaceable global renderer + `clear_error_handler()` | Consistent safe client messages and testable/embedded renderer configuration |
| 7 | Duplicate aliases | `Server::run_graceful`, `ServeDir::spa_fallback`, `Sse::with_replay`, `StructuredLogger` + `HookedStructuredLogger`, `Logger::structured_on_response` | Remove aliases: `run`, `fallback`, `SseReplay::new`, one `StructuredLogger`, `Logger::structured().on_response` | One obvious spelling per behavior |
| 8 | Canonical exports | `Bytes`, `Cookie`, `SameSite`, `AllowedMethods`, `BodyLimitValue`, `ClientIp` require direct dependencies or module paths | Re-export at crate root | Public signatures already mention those types |

## Internal debt cleaned in 7.0

| Area | Debt | Cleanup |
| --- | --- | --- |
| Router | `route_middlewares`, `route_middlewares_arc`, `wrap_route_layer`, debug warning for late calls | Delete with `route_layer`; `scope` only saves/restores the chain |
| Response | `warn_on_error_envelope` parses every debug JSON body | Delete once `json` takes an explicit status |
| Session | Duplicate `SESSION_ID_LENGTH` in `session/mod.rs` and `session/data.rs`; validation duplicated between `SessionConfig::new` and `SessionManager::try_new` | Single constant; `SessionConfigError` owns validation |
| Static files | Strong ETag cache is a process-global `HashMap` capped at 1024 entries, cleared wholesale | Bounded private cache per path/options with LRU-style eviction; no public signature change |
| Tests | `TestServer` and `TestClient` duplicate request verbs (`get`, `post`, `put`, `patch`, `delete`, `head`, `request`, `request_with`, `post_form`, `request_form`) | Internal shared request trait/helper; public APIs unchanged |
| Docs | `docs/articles/*` describe pre-4.x/1.x APIs | Mark as historical; keep README and `docs/*.md` current |
| Roadmap | Deferred table still says Redis rate-limit backends stay downstream after the 6.8 `redis` feature | Update the row |
| Publishing | `docs/migration-7.md` must be in `Cargo.toml` `include` and compiled as a doctest | Add during 7.0 implementation |

## Public API audit notes

- `Router::with` remains router-wide. `Router::merge` / `Router::nest`
  precedence, state layering, error-renderer isolation and body/timeout/rate
  override propagation are settled behavior.
- `Body` stays a public non-exhaustive enum (`Full`, `Streaming`). Hiding
  either variant would break downstream matches and requires a major release.
- `Middleware` / `Endpoint` keep `dyn` dispatch; no extractors or macros.
- `rate_limit_overrides`, `body_limit_overrides`, `timeout_overrides` all use
  the shared `PathRules` matcher; static-file cache patterns still use their
  older string wildcard matcher (`fs.rs::wildcard_match`). Unifying them is a
  follow-up; semantics differ (`*` in cache patterns spans `/`, path rules
  split segments).
- `Metrics` has no optional HTTP method label; adding it is additive and can
  wait for a concrete query need.
- `Response::builder().json()` currently panics on invalid queued headers;
  7.0 changes it to `Result`, matching `text()`/`body()`.
- `docs/dependency-review-4.2.md` flags `multer` 4.0 release candidates: the
  public type cleanup in 7.0 is a prerequisite before any future upgrade, so
  that upgrade work is not blocked by public `multer::Error` exposure.

## Verification requirements for 7.0 (completed)

- `cargo fmt --check`, clippy all targets/features `-D warnings`.
- Default + all-feature tests and doctests (including `docs/migration-7.md`
  once added to `lib.rs` doctest modules).
- `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features`.
- MSRV 1.88 all features/all targets.
- Examples workspace check/tests/clippy.
- `cargo semver-checks --all-features --baseline-rev v6.8.0 --release-type major`.
- `cargo deny --all-features --offline check advisories` and doc ratchet.

## Deferred beyond 7.0

The [7.x design](superpowers/specs/2026-12-28-desirable-v7.x-design.md)
keeps the existing pattern languages separate and makes method metrics
conditional on a concrete use case.

- Metrics HTTP-method labels (low-cardinality optional label).
- Unified static cache/route path-pattern grammar.
- Opaque `Body` with public constructors only.
- Extractor/macro ergonomics and Tower interop remain declined.
- HTTP/3 and multi-range responses remain deferred.
