# desirable v3.10.0 Implementation Plan

**Goal:** Turn every request failure into a response, stop error-text leaks,
gzip streaming responses with correct caching semantics, add the HTTP/2 and
HTTP/1 knobs and WebSocket limits production needs, provide a readiness signal
that flips before the listener closes, and put CI and the docs behind quality
gates.

**Spec:** `docs/superpowers/specs/2026-12-19-desirable-v3.10-design.md`

**Constraints:** Rust 2024 / MSRV 1.88, no new default dependencies, non-breaking
minor release. Run `cargo fmt`, `cargo clippy --all-targets --all-features --
-D warnings`, `cargo test`, `cargo test --all-features`,
`RUSTDOCFLAGS=-D warnings cargo doc --no-deps`, the `examples` workspace check,
and `cargo semver-checks` against `v3.9.0`.

Tasks run in this order; each one is green before the next starts.

---

## Task 1: Quality gates in CI + rustdoc fixes

**Files:** `.github/workflows/rust.yml`, `.github/dependabot.yml`, `deny.toml`,
`src/error.rs`, `src/session/data.rs`

- [x] Fix the two rustdoc warnings: `[`Session`]` → `[`crate::Session`]`
  (`src/session/data.rs:26`), `[`Error`]` → `[`Error`](crate::Error)`
  (`src/error.rs:10`).
- [x] Add CI jobs: `msrv` (Rust 1.88), `docs` (`-D warnings`), `examples`
  (check + clippy), `semver-checks` (baseline = latest `v*` tag),
  `audit` (`cargo deny check advisories`: vulnerabilities fail, unmaintained
  and yanked warn).
- [x] Add `dependabot.yml` for cargo (root and `examples/`) and
  github-actions.

Run: `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps`.
Expected: zero warnings.

## Task 2: Error-path hygiene

**Files:** `src/response.rs`, `src/into_response.rs`

- [x] `From<anyhow::Error> for Response` renders through `render_error`.
- [x] `impl IntoResponse for anyhow::Error` → `Err(Error::Any(self))`.

Tests: unit test in `src/response.rs`; e2e in `tests/panic_containment.rs`.

## Task 3: Panic containment + Metrics guard

**Files:** `src/server.rs`, `src/router.rs`, `src/error.rs`,
`src/middleware/metrics.rs`, `tests/panic_containment.rs` (new)

- [x] `catch_unwind` around the instrumented `router.dispatch` future.
- [x] `Router::render_panic` + `error::panic_error` + `error::panic_message`.
- [x] Dedicated `error!` event inside the request span; span completion
  recorded for panics.
- [x] `Metrics`: in-flight drop guard.

Tests: keep-alive socket survives a panic, middleware panics, custom
renderer, metrics gauge back to zero, `anyhow::Result` handler.

## Task 4: HTTP/2 and HTTP/1 knobs

**Files:** `src/server.rs`, `tests/protocol_knobs.rs` (new)

- [x] `http2_keep_alive(interval, timeout)`, `http2_max_concurrent_streams`,
  `http1_keep_alive` on `Server`; threaded through `ConnConfig`.
- [x] Keep-alive pings only cover active streams (hyper does not ping idle
  connections), so the e2e test opens a stream with raw HEADERS/HPACK bytes.

## Task 5: WebSocket limits

**Files:** `src/websocket.rs`, `src/router.rs`, `src/lib.rs`,
`tests/websocket_limits.rs` (new), `examples/websocket/src/main.rs`

- [x] `WebSocketLimits` builder, `Router::websocket_with`,
  `WebSocketUpgrade::on_upgrade_with`.
- [x] `WebSocketConn::recv` sends `Close(1009)` on a capacity error.

## Task 6: Streaming compression

**Files:** `src/middleware/compression.rs`, `src/lib.rs`,
`tests/compression.rs` (new)

- [x] Poll-based `GzipBody`.
- [x] `Vary: Accept-Encoding` merge, never compress `206`, weaken strong
  ETags.
- [x] `Compression::builder().streaming(bool).build()`.

## Task 7: Readiness + drain notice

**Files:** `src/server.rs`, `src/request.rs`, `src/health.rs` (new),
`src/lib.rs`, `tests/readiness.rs` (new)

- [x] `trigger` / `unready` / `stop` tokens; `drain_notice`; serve loop
  restructure; `Request::is_ready()`.
- [x] `Health::live()` / `Health::ready()`.

## Task 8: Compile-checked documentation

**Files:** `src/lib.rs`, `src/kernel.rs`, `src/router.rs`, `src/fs.rs`,
`README.md`, `tests/doc_ratchet.rs` (new)

- [x] Convert 23 `rust,ignore` blocks in core docs.
- [x] Doctest-only README module; convert quick start + 8 snippets.
- [x] Ratchet test: the `rust,ignore` count under `src/` never grows.

Run: `cargo test --doc`.

## Task 9: Version bump and docs

**Files:** `Cargo.toml`, `CHANGELOG.md`, `README.md`, `ROADMAP.md`, design doc

- [x] Version `3.10.0`, CHANGELOG entry with upgrade note + compare link,
  Released row, README notes, spec corrections (h2 keep-alive semantics,
  test file names).

## Final verification

- [x] `cargo fmt --check`
- [x] `cargo clippy --all-targets --all-features -- -D warnings`
- [x] `cargo test`, `cargo test --all-features`
- [x] `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps`
- [x] `cargo +1.88.0 check --all-features --all-targets`
- [x] `examples/`: `cargo check --workspace --all-targets`, clippy
- [x] `cargo semver-checks --all-features --baseline-rev v3.9.0`
