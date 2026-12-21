# Migrating from desirable 5.x to 6.0

Set `desirable = "6"` in `Cargo.toml`. Keep the existing feature flags. The
Rust minimum stays at 1.88.

Version 6.0 unifies server-side session storage into one fail-closed
`SessionStore` contract. Client-cookie sessions, serialized cookie format,
rolling expiration, session fixation defense and middleware ordering do not
change.

## Unified SessionStore

`FallibleSessionStore` is removed. Implement `SessionStore` with result
returning methods:

| 5.x | 6.0 |
| --- | --- |
| `impl FallibleSessionStore for MyStore` | `impl SessionStore for MyStore` |
| `load -> Option<SessionData>` | `load -> AnyResult<Option<SessionData>>` |
| `save(data)` | `save(data, None)` |
| `save_with_ttl(data, ttl)` | `save(data, ttl)` |
| `refresh -> bool` | `refresh -> AnyResult<bool>` |
| `remove -> ()` | `remove -> AnyResult<()>` |

In-process stores wrap successful operations in `Ok(...)`. Remote stores
return their existing backend error. `Ok(None)` from load and `Ok(false)`
from refresh describe an absent or revoked entry. Errors describe an
authoritative backend that could not answer.

```rust
use std::time::Duration;

use desirable::session::{OffsetDateTime, SessionData};
use desirable::{AnyResult, SessionConfig, SessionManager, SessionStore};

struct Store;

#[async_trait::async_trait]
impl SessionStore for Store {
  async fn load(&self, _id: &str) -> AnyResult<Option<SessionData>> {
    Ok(None)
  }

  async fn save(&self, _data: &SessionData, _ttl: Option<Duration>) -> AnyResult<()> {
    Ok(())
  }

  async fn refresh(
    &self,
    _id: &str,
    _accessed: OffsetDateTime,
    _ttl: Duration,
  ) -> AnyResult<bool> {
    Ok(false)
  }

  async fn remove(&self, _id: &str) -> AnyResult<()> {
    Ok(())
  }
}

#[tokio::main]
async fn main() -> AnyResult<()> {
  let manager = SessionManager::new(SessionConfig::new(
    b"your-32-byte-secret-key-here!!!!",
  ))
  .with_store(Store);
  let session = manager.create_session();
  let _header = manager.persist_session(&session).await?;
  manager.revoke_session(session.id()).await?;
  Ok(())
}
```

## Manager methods

Replace `with_fallible_store(store)` with `with_store(store)`.

Direct calls to `persist_session` and `revoke_session` now return framework
results:

```rust,no_run
# use desirable::{SessionConfig, SessionManager, SessionStore};
# use std::time::Duration;
# use desirable::session::{OffsetDateTime, SessionData};
# use desirable::AnyResult;
# struct Store;
# #[async_trait::async_trait]
# impl SessionStore for Store {
#   async fn load(&self, _: &str) -> AnyResult<Option<SessionData>> { Ok(None) }
#   async fn save(&self, _: &SessionData, _: Option<Duration>) -> AnyResult<()> { Ok(()) }
#   async fn refresh(&self, _: &str, _: OffsetDateTime, _: Duration) -> AnyResult<bool> { Ok(false) }
#   async fn remove(&self, _: &str) -> AnyResult<()> { Ok(()) }
# }
# async fn example() -> AnyResult<()> {
let manager = SessionManager::new(SessionConfig::new(
  b"your-32-byte-secret-key-here!!!!",
))
.with_store(Store);
let session = manager.create_session();
let header = manager.persist_session(&session).await?;
manager.revoke_session(session.id()).await?;
# let _ = header;
# Ok(())
# }
```

Remove calls to `try_persist_session` and `try_revoke_session`. Use
`persist_session` and `revoke_session` directly.

## Failure behavior

Every `SessionStore` now fails closed. A load error stops before the handler.
A save or refresh error discards protected output. A logout or ID-rotation
revocation error returns `503` without a deletion or replacement cookie.
Backend details remain server-side.

`MemorySessionStore` implements the unified contract with successful
in-process operations. Existing in-memory application code only needs the
`with_store` call to keep compiling.

## Verification

Update custom store implementations and direct manager calls, then run:

```sh
cargo check --all-targets
cargo test
cargo test --all-features
```

Exercise a backend outage against the real adapter. Loading, saving,
refreshing, logging out and rotating a session should each produce the
documented outcome without an anonymous fallback or false success cookie.
