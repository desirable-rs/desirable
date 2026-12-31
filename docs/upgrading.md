# Upgrading desirable

Desirable follows semantic versioning for its public Rust API.

- Patch releases fix defects and documentation without requiring source
  changes.
- Minor releases add APIs and may change documented failure-path behavior
  when the new result is safer. Every such change appears in the changelog
  with an upgrade note.
- Major releases may remove or change public types and behavior.

The Rust minimum supported version is declared in `Cargo.toml` and tested in
CI. Raising it is called out in the release notes.

## Unreleased validation and routing

Existing JSON, form and query parsers keep their behavior. Opt in to
`Validate` and the `validated_*` helpers to apply application rules after
decoding. `Error::validation` produces 422. Install `RequireContentType`
only on routes that should reject absent or incompatible media types with
415. Review custom renderers that match `Error::InvalidParam`. Its `name`
now contains the path parameter name, correcting an earlier substitution
of the rejected value. The default 400 response is unchanged.

Use `Validation` for multiple field failures. The default 422 body for
this form is `validation failed`. Call `err.validation_errors()` for a
serializable list of field names, codes and public messages. Missing
required Serde fields still fail during decoding. Apply `#[serde(default)]`
to fields where a missing value should reach the rules.

`Router::methods` registers selected methods with one handler. Existing
registrations, match precedence and HEAD handling keep their behavior.
A single named parameter now lives inline in `Params`, increasing its
size while saving a collection allocation.

If you install observers only through `Router::scope`, check dashboards
that use `<unknown>` or the original error status. Scoped metrics now use
the matched template and the final rendered status, including recovered
panics. Scoped `TraceContext` echoes valid parents on those responses
unless the response already has a `traceparent` header.

## Before changing the version

1. Read the changelog entries between the deployed version and the target.
   Pay particular attention to upgrade notes, MSRV changes and feature flags.
2. Decide whether to pin the exact version or accept compatible minor
   updates with a caret requirement.
3. Update the lockfile for the application, not only for a workspace member.
4. Keep the previous lockfile and binary available for rollback.
5. Review `cargo tree -e features` when feature flags changed. A disabled
   default feature stays disabled across an upgrade.

```sh
cargo update -p desirable --precise 6.1.0
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo test --all-features
```

Run the application's own integration tests against real sockets, database
and cache services. Unit tests alone cannot reveal cookie, proxy, drain or
session-backend regressions.

## Upgrade behavior in 5.6

`FallibleSessionStore` and `SessionManager::with_fallible_store` are additive.
Applications using the existing `SessionStore` and `with_store` keep their
current behavior.

Applications that adopt `FallibleSessionStore` opt into fail-closed handling.
A session backend error during load, save, refresh or revocation now becomes
a generic `503 Service Unavailable`. The handler does not run after a load
failure, protected output is discarded after a refresh failure, and no
success or replacement cookie is sent when persistence or revocation fails.
Monitor `503` responses and the server-side session error logs during the
rollout.

The reference authentication application adds explicit `migrate`,
`bootstrap-admin` and `serve` commands. Existing deployments that copied the
old example must run migrations and bootstrap separately before serving.
`serve` no longer mutates the database schema or an existing administrator
password.

## Upgrade behavior in 6.0

Version 6.0 unifies `SessionStore` and removes the transitional
`FallibleSessionStore`, `SessionManager::with_fallible_store`,
`try_persist_session` and `try_revoke_session` APIs. Every store now returns
results and every server-side session fails closed.

Follow the [6.0 migration guide](migration-6.md) before deploying. Cookie
format and stored session data are unchanged, so mixed 5.6 and 6.0 replicas
can share a Redis store during a rolling deployment once both versions use
compatible fail-closed adapters.

## Upgrade behavior in 6.7

`Response::json_with_status` and `Response::status_text` are additive;
`Response::json` still returns `200 OK` and logs a debug-build warning when a
`{"code": 4xx/5xx}` envelope is sent through it. `Router::body_limit_for` /
`timeout_for` allow per-path overrides on router-wide limits, and multiple
`BodyLimit` or `Timeout` layers now combine with the smallest limit / shortest
deadline. Middleware rejections render through the installed error renderer
when one is present and keep plain-text defaults otherwise. See the 6.7.0
CHANGELOG entry for the full list.

## Upgrade behavior in 6.1

WebSocket connections now send `1001 Going Away` when a server listener starts
draining. Existing callbacks keep their `WebSocketConn` signature and
`WebSocketLimits` registration APIs. Applications that need a custom close
can use `WebSocketOptions::close_on_shutdown(false)` and call `close_with`
from `conn.context().shutdown()`.

Heartbeat, idle timeout, connection metrics and the HTTP/1.1 or HTTP/2 test
clients are opt-in additions.

## Upgrade behavior in 7.0

7.0 is a breaking cleanup release. It makes response status explicit
(`Response::json(status, payload)` / `json_ok`), replaces registration-order
`Router::route_layer` with `Router::scope`, renames JSON request parsing to
`Request::json`, turns `SessionHandle` into a direct facade, wraps optional
dependency errors behind framework types, and makes the default error renderer
use `Error::public_message()`. Follow the [7.0 migration guide](migration-7.md)
for the complete old-to-new mapping before upgrading from 6.x. Session cookie
format, router precedence and default server behavior other than documented
4xx bodies and replaceable global error rendering are unchanged.

## Upgrade behavior in 7.0.1

No source changes are required. Requests whose `Cookie` header arrives across
multiple field lines are now read in field order across `Request::cookie`,
sessions and CSRF checks; the first matching pair wins and base64 padding is
preserved. Streaming gzip skips empty input frames, bounds input work per poll
and output per frame at 64 KiB, and ends an errored upstream stream without a
valid gzip completion trailer. Pattern wildcard documentation now describes
`*`/`*name` matching zero or more segments anywhere.

## Upgrade behavior in 7.1

This release is additive. `ConcurrencyLimit` still releases its slot at
response handoff by default. Applications with long-lived SSE connections,
downloads or other streaming bodies can opt in with
`ConcurrencyLimit::hold_for_streaming_body()` inside a separate
`Router::scope`: the slot is carried by the response body and released when
the body ends, errors, resets or is dropped. Full responses, `HEAD`,
bodyless statuses and upgrades still release at handoff, and existing
`Body` variants and feature defaults are unchanged. When combined with
`Compression`, a limiter outside compression wraps the encoded stream; a
limiter inside compression is released when encoding finishes or the encoded
body drops.

## Upgrade behavior in 7.2

No source changes are required. Per-path policy selection splits the request
path once per non-empty rule set instead of once per candidate rule, keeping
the same winning rules, source pattern strings and rate-limit namespaces.
Empty rule sets remain allocation-free, and paths rewritten by middleware are
matched against the current URI. APIs, defaults and routing grammar are
unchanged.

## Major-version migrations

The repository keeps detailed guides for breaking releases:

- [Desirable 6.x to 7.0](migration-7.md) corrects misleading APIs and removes
  compatibility layers.
- [Desirable 5.x to 6.0](migration-6.md) unifies fail-closed session storage.
- [Desirable 4.x to 5.0](migration-5.md) replaces the public route parameter
  type with `desirable::Params`.
- [Desirable 3.x to 4.0](migration-4.md) covers the parameter and response
  changes from that release.

Update one major version at a time. Compile after each migration, then run
the full test suite and inspect public helper signatures that name framework
types.

## Deploy an upgrade

Use a backward-compatible database migration before the application rollout.
The deployment guide describes the full expand and contract sequence.

1. Run the migration job and verify its result.
2. Deploy one new replica with the new configuration.
3. Check liveness, readiness, authentication, error rate and latency.
4. Drain old replicas through the configured readiness notice.
5. Observe the new version through a complete traffic cycle.
6. Remove old schema or configuration in a later release.

Keep old and new replicas compatible during the overlap. A signing-key change,
cookie format change, serialized session change or stricter proxy rule can
break requests that reach the wrong replica even when both binaries start
successfully.

## Roll back safely

Stop the rollout first, then restore the previous artifact and configuration.
Keep the readiness notice and drain timeout in effect during rollback so
connections finish normally.

Application rollback requires a schema that the previous version can still
read and write. A destructive migration is not reversible by replacing the
binary. Restore data from a verified backup or run a separately tested
down-migration with its own compatibility checks.

After rollback, inspect session revocation, rate-limit counters and audit
logs. State written by the newer version may still be present even when the
old binary is running.

## Upgrade checklist

- [ ] Read every intervening changelog entry and upgrade note.
- [ ] Confirm the toolchain satisfies the declared MSRV.
- [ ] Review feature flags and the resolved dependency tree.
- [ ] Run default and all-feature tests plus application socket tests.
- [ ] Keep a previous artifact and lockfile for rollback.
- [ ] Apply additive migrations as a separate job.
- [ ] Validate new configuration before removing old configuration.
- [ ] Roll out one replica and verify probes and critical requests.
- [ ] Drain old replicas with enough readiness notice and timeout.
- [ ] Delay destructive cleanup until the rollback window closes.
