# desirable 3.13.0 — Session lifetime and browser policies

Baseline 3.12.0. Keep the public SessionConfig and SessionData layouts,
existing cookie payloads, Rust 1.88 and the default dependency set.

## Session boundaries

- SessionManager owns an optional rolling window. Sliding mode renews once
  half the window has elapsed. Exact idle mode renews on each successful
  read. The last builder selects the strategy. Both check the signed or
  stored access time and cap renewal at the original creation time plus
  max_age. Never issue a cookie for an untouched anonymous request.
- Validate reserved cookie prefixes after all configuration builders.
  Offer a fallible manager constructor. Invalid prefixed names fail early.
- Add default store methods for TTL-aware writes and conditional refresh.
  Refresh must never recreate a missing entry or replace application data.
  Existing adapters retain absolute expiry and must implement atomic
  refresh to enable rolling windows. Memory storage enforces monotonic
  deadlines on load and offers an optional weakly owned Tokio sweep.
- Exercise half-window boundaries, absolute and idle expiry, true logout,
  read-only refresh, concurrent removal, TTL cleanup and legacy adapters.

## Browser policies

- Dynamic CORS selects one serialized HTTP(S) origin from an exact list
  or predicate. Vary on Origin for hits and misses. Reject ambiguous input.
  Preserve existing static and preflight behavior.
- Keep double-submit as the default. Support a custom token header and
  exact mount-relative exemptions. An alternative browser mode accepts
  the configured public origin or same-origin Fetch Metadata when Origin
  is absent. Reject contradictory or missing evidence on unsafe methods.
- Add opt-in Permissions-Policy, COOP, COEP and CORP. Test both preflights
  and normal requests, malformed inputs, denied combinations and defaults.
- Document Redis adapter contracts without adding a driver. Run the
  repository release checks and compare public API with v3.12.0.

References include [MDN cookie prefixes](https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Set-Cookie),
[MDN CORS](https://developer.mozilla.org/en-US/docs/Web/HTTP/Guides/CORS) and
[OWASP CSRF guidance](https://cheatsheetseries.owasp.org/cheatsheets/Cross-Site_Request_Forgery_Prevention_Cheat_Sheet.html).

## Local verification

The default suite passed 438 tests including 155 doctests. All features
passed 478 including 161 doctests. Both runs had zero ignored tests.
Formatting, strict Clippy, Rust 1.88, rustdoc, the examples workspace,
dependency advisories, local package verification and all 208 applicable
semver checks against v3.12.0 passed.

The first full run exposed a TestServer startup race. Its connection probe
could temporarily consume one of the two permits in the connection-cap
test. TestServer now passes its original listener directly into the serve
loop. The unchanged regression test passed 40 consecutive reruns before
both full suites passed. The Redis guide describes downstream adapters.
No live Redis service was used.
