# Desirable 5.6.0 production story design

## Theme

Make the documented production path executable and fail closed.

Version 5.5 completed the application-facing API audit. The next useful
question is whether a realistic application can be built, migrated, probed,
observed, drained and upgraded without inventing missing framework semantics.
The authentication stack example is the reference workload because it already
combines database state, Redis sessions, cookies, bearer tokens, CSRF and
permission checks.

The release stays additive in the core crate. Authentication policy, database
drivers, Redis clients and deployment configuration remain application
concerns. No dependency or feature flag is added to `desirable`.

## Production gap found in the reference application

The current Redis-backed session example cannot propagate backend failures.
`SessionStore::load` returns `Option`, while save, refresh and remove return no
result. A Redis outage can therefore turn a valid authenticated request into
an anonymous request, or allow a login response to claim success without a
stored session. Logging the failure does not give the caller a safe outcome.

This is a framework contract problem. It cannot be solved in deployment
documentation because the session middleware owns the load-before-handler and
save-after-handler boundaries.

## Fallible session storage

Add a separate `FallibleSessionStore` trait instead of changing
`SessionStore`. Existing stores and `SessionManager::with_store` remain source
compatible. The new trait is object-safe and returns `AnyResult` from every
backend operation:

```rust
pub trait FallibleSessionStore: Send + Sync + 'static {
  async fn load(&self, id: &str) -> AnyResult<Option<SessionData>>;
  async fn save(
    &self,
    data: &SessionData,
    ttl: Option<Duration>,
  ) -> AnyResult<()>;
  async fn refresh(
    &self,
    id: &str,
    accessed: OffsetDateTime,
    ttl: Duration,
  ) -> AnyResult<bool>;
  async fn remove(&self, id: &str) -> AnyResult<()>;
}
```

The contract distinguishes an absent, expired or revoked session (`Ok(None)`
on load, `Ok(false)` on refresh) from a backend failure (`Err`). `save` stores
the data and remaining lifetime together. `refresh` atomically advances the
access time and expiry without recreating a deleted key. `remove` is
idempotent.

`SessionManager::with_fallible_store` installs this backend. Existing
infallible stores continue through `with_store`.

`SessionManager::read_session` already returns a framework `Result`, so a
fallible load error propagates directly. Two additive methods cover writes:

- `try_persist_session(&Session) -> Result<HeaderValue>`
- `try_revoke_session(&str) -> Result<()>`

The existing infallible `persist_session` and `revoke_session` signatures stay
available for legacy stores. Their documentation states that fallible
backends must use the `try_` methods or `SessionLayer`.

A store failure becomes `SessionError::Backend`, renders as a generic `503
Service Unavailable`, and retains its source for server-side diagnostics.
Invalid or tampered cookies still start a fresh session as before. The
middleware distinguishes those client-cookie errors from backend errors.

### Fail-closed ordering

`SessionLayer` uses the fallible operations for every backend:

1. A load failure stops before the handler and produces `503`. The handler
   never observes an anonymous replacement session.
2. A save failure replaces the handler response with `503`. No success
   response or session cookie is sent.
3. A refresh failure replaces the handler response with `503`, so protected
   output is not returned without a live session.
4. A logout or session-rotation revocation failure returns `503` without a
   deletion or replacement cookie. The client can retry; success is not
   reported while the old session remains live.
5. Rotation revokes the arriving ID before storing the replacement. A failed
   revocation cannot create the replacement.

Infallible stores retain their exact behavior. Cookie parsing and signature
errors remain non-fatal because they describe an untrusted client input, not
availability of an authoritative backend.

## Redis adapters in the reference application

The auth stack implements `FallibleSessionStore` for Redis without moving the
driver into the framework. Session writes use one command with a positive
millisecond TTL. Refresh is compare-and-swap: read and decode in Rust, update
the access time, then atomically replace the value only when the stored bytes
still match. A concurrent logout or full write wins. Redis errors propagate to
the middleware.

The same example adds a Redis `RateLimitStore` using one Lua script per
acquisition. It reads Redis `TIME`, refills a fractional token bucket, debits
or computes `Retry-After`, and updates the bucket and expiry atomically.
Login and token issuance share one policy and one key namespace across
replicas. Store errors reach the existing middleware path and produce `503`.

The framework still owns only the traits. Applications choose Redis, its
timeouts and its deployment topology.

## Reference application

The authentication stack becomes an operational reference rather than a
single startup command:

- `migrate` applies embedded SQLx migrations and exits.
- `bootstrap-admin` creates the configured administrator only when absent and
  assigns the admin role. Re-running it never overwrites an existing password.
- `serve` starts the HTTP server and never migrates or mutates seed accounts.
- `--help` prints the three commands.

`serve` validates environment configuration before connecting:

- bind address and trusted proxy entries;
- positive pool, connection, body, timeout and drain limits;
- required database, Redis and independently generated signing secrets;
- `COOKIE_SECURE`, defaulting to `true`.

Argon2 hashing and verification run on Tokio's blocking pool. A shared
`ConcurrencyLimit` bounds concurrent password work, and the Redis rate limiter
protects both credential endpoints. Password input stays bounded.

Operational endpoints and middleware are explicit:

- `/healthz` reports process liveness without consulting dependencies.
- `/readyz` reports `503` during shutdown, during a dependency timeout or
  when PostgreSQL or Redis is unavailable. Both checks have a short timeout.
- `/metrics` is registered only when `METRICS_TOKEN` is configured and
  requires a constant-time bearer comparison.
- Request IDs, trace context, structured access logs, route metrics, security
  headers, timeouts, body limits, global and authentication concurrency
  limits, session loading and CSRF share one visible router setup.
- Operational routes stay outside the session, CSRF, body and concurrency
  middleware scope, so a stale client cookie or saturated application work
  pool cannot change liveness or readiness semantics.
- `Server::drain_notice` reports unready before closing the listener, and
  `Server::drain_timeout` bounds the final drain.

The application uses `FallibleSessionStore`, so Redis outages produce `503`
instead of anonymous fallback or false login success.

## Deployment and upgrade documentation

Add `docs/deployment.md`, compiled as a doctest, covering:

- artifact ownership and configuration/secrets;
- one-shot migrations before rolling a release;
- probe semantics and drain timing;
- TLS termination, trusted proxy configuration and forwarded headers;
- multiple replicas with shared Redis sessions and quotas;
- connection, request and authentication work limits;
- structured logs and metrics access;
- container and systemd entry points;
- rolling upgrade and rollback ordering.

Add `docs/upgrading.md` covering semantic-version expectations, feature flags,
MSRV, lockfile review, preflight checks, database expand/contract migrations,
rolling deploy, verification and rollback. Link the existing 4.x and 5.0
migration guides from it.

Update the auth-stack README and examples index so every command and endpoint
shown by the reference application can be run from a clean checkout. Add a
multi-stage Dockerfile, root `.dockerignore`, and opt-in Compose services for
migration, bootstrap and serving while retaining the dependency-only default.

## Verification

Core tests use a controllable `FallibleSessionStore` over real `TestServer`
sockets. They cover successful save/load/revoke, load, save, refresh and
remove failures, handler suppression, no false cookies, rotation ordering,
generic `503` bodies and unchanged legacy stores.

The examples workspace tests configuration defaults and validation, command
parsing, password hashing/verification and operational route scoping without
requiring external services. The complete release gate adds:

- default and all-feature tests;
- the examples workspace tests, check and Clippy;
- formatting, Clippy with warnings denied, rustdoc with warnings denied;
- the routing oracle, MSRV 1.88, semver checks and package verification.
