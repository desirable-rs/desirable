use std::ops::Deref;
use std::sync::{Arc, Mutex};

use tracing::debug;

use crate::session::{Session, SessionError, SessionManager};
use crate::{Middleware, Next, Request, Result};

/// A cloneable handle to the request's session, shared between the
/// [`SessionLayer`] middleware and handlers.
///
/// `SessionHandle` dereferences to [`Mutex<Session>`], so all [`Session`]
/// methods are available after `lock()`:
///
/// ```rust
/// # use desirable::{Request, Result};
/// # async fn handler(req: Request) -> Result {
/// req.session().lock().unwrap().insert("user_id", 42)?;
/// let uid: Option<i32> = req.session().lock().unwrap().get("user_id")?;
/// # let _ = uid;
/// # Ok("".into())
/// # }
/// ```
#[derive(Clone)]
pub struct SessionHandle(Arc<Mutex<Session>>);

impl SessionHandle {
  /// Wraps a session in a new handle.
  pub(crate) fn new(session: Session) -> Self {
    Self(Arc::new(Mutex::new(session)))
  }

  /// Returns `true` when the session has pending changes that the
  /// [`SessionLayer`] will persist via `Set-Cookie`.
  pub fn is_modified(&self) -> bool {
    self.0.lock().expect("session mutex poisoned").is_modified()
  }
}

impl Deref for SessionHandle {
  type Target = Mutex<Session>;

  fn deref(&self) -> &Self::Target {
    &self.0
  }
}

/// Middleware that loads the request's session from its signed cookie and
/// persists it back automatically.
///
/// The loaded session is exposed to handlers through
/// [`Request::session`](crate::Request::session). When the response returns,
/// a `Set-Cookie` header is appended on modification or configured renewal —
/// anonymous requests that never touch the session produce no cookie.
///
/// A missing or empty cookie starts a fresh session. A tampered cookie
/// (signature mismatch) is logged and replaced with a fresh session rather
/// than failing the request.
///
/// With a [`FallibleSessionStore`](crate::FallibleSessionStore), backend
/// failures stop the request with a generic `503`. A load error prevents the
/// handler from running. Save and refresh errors replace its response. Logout
/// and ID rotation do not report success when revocation fails.
///
/// # Example
///
/// ```rust
/// # use desirable::{Request, Router};
/// # #[tokio::main]
/// # async fn main() {
/// use desirable::{SessionConfig, SessionLayer, SessionManager};
///
/// let manager = SessionManager::new(SessionConfig::new(b"your-32-byte-secret-key-here!!!!"));
/// let mut app = Router::new();
/// app.with(SessionLayer::new(manager));
/// app.post("/login", |req: Request| async move {
///   req.session().lock().unwrap().insert("user_id", 42)?;
///   Ok::<_, desirable::Error>(desirable::Response::builder().text("logged in")?)
/// });
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct SessionLayer {
  manager: SessionManager,
}

impl SessionLayer {
  /// Creates a session middleware backed by the given manager.
  #[must_use]
  pub fn new(manager: SessionManager) -> Self {
    Self { manager }
  }
}

#[async_trait::async_trait]
impl Middleware for SessionLayer {
  async fn handle(&self, mut req: Request, next: Next<'_>) -> Result {
    // Load (or start) the session for this request; the cookie lookup is
    // borrowing, so no per-request allocation happens here. The ID the
    // request arrived with is remembered so a handler-side
    // `Session::regenerate_id()` (session-fixation defense) can revoke it.
    let loaded = match self.manager.get_cookie_value_str(req.inner.headers()) {
      Some(cookie) => match self.manager.read_session(cookie).await {
        Ok(session) => session,
        Err(err) if matches!(err, crate::Error::Session(SessionError::Backend(_))) => {
          return Err(err);
        }
        Err(err) => {
          debug!(%err, "session cookie rejected, starting a fresh session");
          None
        }
      },
      None => None,
    };
    let renew = loaded.as_ref().is_some_and(|s| self.manager.renewal_due(s));
    let original_id = loaded.as_ref().map(|s| s.id().to_owned());
    let session = loaded.unwrap_or_else(|| self.manager.create_session());

    // Share the session with handlers; keep our own clone to persist after.
    let handle = SessionHandle::new(session);
    let persist = Arc::clone(&handle.0);
    req.extensions_mut().insert(handle);

    let mut response = next.run(req).await;

    // Persist changes or refresh a live session when due. A
    // destroyed session gets a deletion cookie — and, in store mode, its
    // server-side entry is removed so stolen cookies die immediately.
    // A regenerated ID revokes the entry the request arrived with (the
    // potentially-fixated pre-login session). The lock is dropped (via a
    // snapshot) before awaiting the store, so the future stays Send.
    let Ok(res) = &mut response else {
      return response;
    };
    let snapshot = {
      let session = persist.lock().expect("session mutex poisoned");
      if !session.is_modified() && !session.is_destroyed() && !renew {
        return response;
      }
      session.clone()
    };
    if let Some(old) = original_id.as_deref().filter(|id| *id != snapshot.id()) {
      self.manager.try_revoke_session(old).await?;
    }
    let header = if snapshot.is_destroyed() {
      self.manager.try_revoke_session(snapshot.id()).await?;
      Some(self.manager.make_deletion_cookie())
    } else if snapshot.is_modified() {
      Some(self.manager.try_persist_session(&snapshot).await?)
    } else {
      self.manager.renew(snapshot).await?
    };
    if let Some(header) = header {
      res.append_header(hyper::header::SET_COOKIE, header);
    }

    response
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_session_handle_shares_state() {
    let handle = SessionHandle::new(Session::new(crate::session::SessionData::new()));
    let clone = handle.clone();
    handle.lock().unwrap().insert("k", 1).unwrap();
    let v: Option<i32> = clone.lock().unwrap().get("k").unwrap();
    assert_eq!(v, Some(1));
    assert!(clone.is_modified());
  }
}
