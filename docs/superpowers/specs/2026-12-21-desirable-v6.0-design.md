# Desirable 6.0.0 session contract design

## Theme

Make fail-closed session storage the only contract.

Version 5.6.0 introduced `FallibleSessionStore` so the existing 5.x API could
remain source-compatible. That fixed production failure handling while
leaving two storage traits, two manager installation methods and two write
paths. Applications can still choose the unsafe contract by accident, and
`SessionLayer` must branch between infallible and fallible stores for every
operation.

Version 6.0.0 removes that transition layer. It is a breaking release with one
scope. Cookie serialization, client-cookie sessions, rolling expiration,
session fixation defense, error status mapping and request ordering do not
change.

## Evidence

The 5.6.0 tree contains two public session storage traits:

- `SessionStore` returns `Option` and `()` and cannot report a backend outage.
- `FallibleSessionStore` returns `AnyResult` from load, save, refresh and
  remove.

`SessionManager` wraps both in a private enum and branches on every storage
operation. It also exposes infallible `persist_session` and `revoke_session`
alongside `try_persist_session` and `try_revoke_session`. The documentation
must warn direct callers which method pair matches the selected trait.

This is concrete duplication rather than a hypothetical simplification.
There is one correct production outcome. A Redis, SQL or custom remote store
must propagate failure, and the memory store can satisfy the same result
contract with `Ok(...)`.

## One SessionStore contract

`SessionStore` becomes the sole trait:

```rust
#[async_trait::async_trait]
pub trait SessionStore: Send + Sync + 'static {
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

`load` returns `Ok(None)` only for an unknown, expired or revoked ID.
`save` stores data and its remaining lifetime together. `refresh` atomically
advances a live entry without recreating a deleted key or overwriting a
concurrent full write. `remove` is idempotent. Backend failures return `Err`.

`MemorySessionStore` implements the same contract. Its in-process operations
return `Ok(...)`, so local applications do not pay for a second trait or
manager mode.

Remove `FallibleSessionStore` from `desirable::session` and the crate root.
Remove `SessionManager::with_fallible_store`. `SessionManager::with_store`
accepts the unified trait.

## Direct manager results

The manager removes the infallible compatibility pair:

- `persist_session(&Session) -> Result<HeaderValue>`
- `revoke_session(&str) -> Result<()>`

Remove `try_persist_session` and `try_revoke_session`. Direct callers now
receive the same backend errors that `SessionLayer` already handles.

The private `Store` enum, its branch helpers and the `infallible`/`fallible`
Debug distinction disappear. `SessionManager` stores
`Option<Arc<dyn SessionStore>>`.

## Failure semantics

The 5.6.0 fail-closed ordering becomes the behavior for every server-side
store:

1. A load failure stops before the handler with a generic `503`.
2. A save or refresh failure discards protected handler output with a
   generic `503`.
3. A logout or ID-rotation revocation failure returns `503` without a
   deletion or replacement cookie.
4. Rotation revokes the arriving ID before saving the replacement.
5. Cookie parsing, signature and expiration failures still start a fresh
   session.

`SessionError::Backend` remains the diagnostic source and continues to map to
`503 Service Unavailable`. Backend details never appear in the response.

## Migration

Add `docs/migration-6.md`, compiled as a doctest, with mechanical mappings:

| 5.x | 6.0 |
| --- | --- |
| `impl FallibleSessionStore` | `impl SessionStore` |
| `with_fallible_store(store)` | `with_store(store)` |
| `SessionStore::load -> Option` | `SessionStore::load -> AnyResult<Option>` |
| `save(data)` plus `save_with_ttl(data, ttl)` | `save(data, ttl)` |
| `refresh -> bool` | `refresh -> AnyResult<bool>` |
| `remove -> ()` | `remove -> AnyResult<()>` |
| `persist_session(...).await` | `persist_session(...).await?` |
| `revoke_session(...).await` | `revoke_session(...).await?` |
| `try_persist_session` / `try_revoke_session` | `persist_session` / `revoke_session` |

In-process adapters wrap their successful operations in `Ok(...)`.
Remote adapters return their existing driver errors with `?`.

Update the authentication stack, README, Redis adapter guide, deployment
guide and upgrade guide to describe one contract.

## Semver policy for major releases

CI must keep rejecting breaking API changes within a major version while
allowing an intentional major release. Derive the current crate version and
the latest reachable release tag. When the current major is greater, run
`cargo semver-checks --release-type major` against the previous major tag.
For every same-major change, run the existing strict check.

This keeps minor releases protected and makes major breaks pass only when
the package version explicitly declares them. The migration guide and
release review remain responsible for the intent and quality of each break.

## Verification

Replace the 5.6.0 dual-store tests with one unified backend test suite:

- `MemorySessionStore` save/load/refresh/remove success;
- controlled load, save, refresh and remove failures over real sockets;
- handler suppression, discarded output, no false cookie and retry behavior;
- session rotation ordering and legacy signed-cookie compatibility;
- a custom `SessionStore` implementation proving the public contract and
  object safety.

Update all manager tests to handle result-returning persistence and
revocation. Keep the authentication stack's Redis compare-and-swap and Lua
quota behavior unchanged.

Run default and all-feature tests, examples workspace tests and Clippy,
routing oracle, MSRV 1.88, strict rustdoc, advisory checks, package
verification and semver checks against `v5.6.0` with an explicit major release
type.
