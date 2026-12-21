//! Pluggable server-side session storage.
//!
//! By default sessions live entirely inside the signed cookie (~4 KB, no
//! server-side state, no revocation). Installing a [`SessionStore`] switches
//! the manager to *server-side sessions*: the cookie then carries only the
//! signed session ID and the data lives in the store, which buys
//!
//! - **Revocation** — `Session::destroy()` deletes the stored entry, so a
//!   stolen cookie dies with the session instead of surviving to `max_age`;
//! - **Capacity** — session data is no longer bounded by cookie size limits;
//! - **Restart invalidation** — cookies reference store entries, so nothing
//!   survives a process restart with the in-memory store.
//!
//! The trait is object-safe (`Arc<dyn SessionStore>`), so deployments can
//! swap in a Redis/database implementation without touching the framework.
//! Remote stores that must propagate outages should implement
//! [`FallibleSessionStore`] instead.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use time::OffsetDateTime;

use super::data::SessionData;
use crate::AnyResult;

/// Server-side session storage.
///
/// Implement this trait to persist sessions anywhere (memory, Redis, a
/// database). The manager calls `save_with_ttl` for modifications,
/// `refresh` for read-only rolling renewals and
/// `remove` on `Session::destroy()`; `load` must return `None` for unknown,
/// expired, or revoked IDs — the request then simply starts a fresh session.
#[async_trait::async_trait]
pub trait SessionStore: Send + Sync + 'static {
  /// Loads the data stored under `id`, if present.
  async fn load(&self, id: &str) -> Option<SessionData>;

  /// Persists `data` under `data.id`.
  async fn save(&self, data: &SessionData);

  /// Persist the session with a remaining lifetime. None means no TTL.
  /// Legacy stores can rely on manager-side validation until they implement TTL.
  async fn save_with_ttl(&self, data: &SessionData, ttl: Option<Duration>) {
    if ttl == Some(Duration::ZERO) {
      self.remove(&data.id).await;
    } else {
      self.save(data).await;
    }
  }

  /// Atomically advance only the access time and expiry of a live entry.
  /// Return false on missing, expired, revoked or unsupported sessions.
  /// Rolling policies require an implementation. Never recreate a missing ID.
  async fn refresh(&self, _id: &str, _accessed: OffsetDateTime, _ttl: Duration) -> bool {
    false
  }

  /// Deletes the session with the given ID (revocation).
  async fn remove(&self, id: &str);
}

/// A server-side session backend that reports infrastructure failures.
///
/// Unlike [`SessionStore`], every operation can fail. Use this trait for
/// Redis, SQL and other remote stores where silently treating a backend
/// outage as an anonymous or logged-out request would be unsafe.
///
/// The session middleware fails closed: a load, save, refresh or revocation
/// error stops the request with a generic `503 Service Unavailable`. Return
/// `Ok(None)` from [`Self::load`] only for an unknown, expired or revoked ID,
/// and `Ok(false)` from [`Self::refresh`] when the entry no longer exists.
///
/// # Example
///
/// ```rust
/// use std::time::Duration;
///
/// use desirable::session::{OffsetDateTime, SessionData};
/// use desirable::{AnyResult, FallibleSessionStore};
///
/// struct Store;
///
/// #[async_trait::async_trait]
/// impl FallibleSessionStore for Store {
///   async fn load(&self, _id: &str) -> AnyResult<Option<SessionData>> {
///     Ok(None)
///   }
///
///   async fn save(&self, _data: &SessionData, _ttl: Option<Duration>) -> AnyResult<()> {
///     Ok(())
///   }
///
///   async fn refresh(
///     &self,
///     _id: &str,
///     _accessed: OffsetDateTime,
///     _ttl: Duration,
///   ) -> AnyResult<bool> {
///     Ok(false)
///   }
///
///   async fn remove(&self, _id: &str) -> AnyResult<()> {
///     Ok(())
///   }
/// }
/// ```
#[async_trait::async_trait]
pub trait FallibleSessionStore: Send + Sync + 'static {
  /// Loads the data stored under `id`.
  ///
  /// Return `Ok(None)` for an unknown, expired or revoked session. Return an
  /// error when the backend could not answer authoritatively.
  async fn load(&self, id: &str) -> AnyResult<Option<SessionData>>;

  /// Persists `data` together with its remaining lifetime.
  ///
  /// `None` means no expiry. `Some(Duration::ZERO)` must not leave a live
  /// entry. A remote store should write the value and deadline atomically.
  async fn save(&self, data: &SessionData, ttl: Option<Duration>) -> AnyResult<()>;

  /// Atomically advances the access time and expiry of a live entry.
  ///
  /// Preserve application data and any concurrent full write. Return
  /// `Ok(false)` when the entry is missing or expired; never recreate it.
  async fn refresh(&self, id: &str, accessed: OffsetDateTime, ttl: Duration) -> AnyResult<bool>;

  /// Deletes the session with `id`. Repeated deletion must be harmless.
  async fn remove(&self, id: &str) -> AnyResult<()>;
}

/// Default cap on tracked sessions; beyond it, idle sessions are evicted
/// first, then the least-recently-touched one.
const DEFAULT_MAX_SESSIONS: usize = 65_536;

/// A session untouched for longer than this is evicted when the store is
/// at capacity.
const IDLE_EVICTION: Duration = Duration::from_secs(60 * 60);

struct Entry {
  data: SessionData,
  touched: Instant,
  deadline: Option<Instant>,
}

impl Entry {
  fn expired(&self, now: Instant) -> bool {
    self.deadline.is_some_and(|end| now >= end)
  }
}

type Entries = Mutex<HashMap<String, Entry>>;

/// In-memory [`SessionStore`] — zero dependencies, built in.
///
/// Entries are keyed by session ID and tracked with a last-touched
/// timestamp (updated on load and save). When the store hits capacity,
/// sessions idle for more than an hour are evicted; if none qualify, the
/// single least-recently-touched session is dropped, keeping memory bounded.
///
/// Data is process-local: it does not survive restarts and is not shared
/// between instances.
///
/// # Example
///
/// ```rust
/// use desirable::{MemorySessionStore, SessionConfig, SessionManager};
///
/// let manager = SessionManager::new(SessionConfig::new(b"your-32-byte-secret-key-here!!!!"))
///     .with_store(MemorySessionStore::new());
/// ```
pub struct MemorySessionStore {
  entries: Arc<Entries>,
  max_capacity: usize,
  sweep: Option<tokio::task::AbortHandle>,
}

impl Default for MemorySessionStore {
  fn default() -> Self {
    Self::new()
  }
}

impl Drop for MemorySessionStore {
  fn drop(&mut self) {
    if let Some(handle) = &self.sweep {
      handle.abort();
    }
  }
}

impl MemorySessionStore {
  /// Creates a store holding up to 65,536 sessions.
  pub fn new() -> Self {
    Self::with_capacity(DEFAULT_MAX_SESSIONS)
  }

  /// Creates a store with an explicit session-count cap. Zero disables storage.
  pub fn with_capacity(max_capacity: usize) -> Self {
    Self {
      entries: Arc::default(),
      max_capacity,
      sweep: None,
    }
  }

  /// Start periodic cleanup in the current Tokio runtime. Dropping the
  /// store stops cleanup. Panics outside a runtime or on a zero interval.
  #[must_use]
  pub fn with_sweep_interval(mut self, interval: Duration) -> Self {
    assert!(
      !interval.is_zero(),
      "session sweep interval must be positive"
    );
    if let Some(previous) = self.sweep.take() {
      previous.abort();
    }
    let entries = Arc::downgrade(&self.entries);
    self.sweep = Some(
      tokio::spawn(async move {
        loop {
          tokio::time::sleep(interval).await;
          let Some(entries) = entries.upgrade() else {
            break;
          };
          Self::sweep(&entries);
        }
      })
      .abort_handle(),
    );
    self
  }

  /// Remove expired entries immediately and return the number removed.
  pub fn sweep_expired(&self) -> usize {
    Self::sweep(&self.entries)
  }

  fn sweep(entries: &Entries) -> usize {
    let mut map = entries.lock().expect("session store mutex poisoned");
    let before = map.len();
    let now = Instant::now();
    map.retain(|_, entry| !entry.expired(now));
    before - map.len()
  }

  fn live_entry<'a>(
    map: &'a mut HashMap<String, Entry>,
    id: &str,
    now: Instant,
  ) -> Option<&'a mut Entry> {
    if map.get(id)?.expired(now) {
      map.remove(id);
      return None;
    }
    map.get_mut(id)
  }
}

#[async_trait::async_trait]
impl SessionStore for MemorySessionStore {
  async fn load(&self, id: &str) -> Option<SessionData> {
    let mut map = self.entries.lock().expect("session store mutex poisoned");
    let now = Instant::now();
    let entry = Self::live_entry(&mut map, id, now)?;
    entry.touched = now;
    Some(entry.data.clone())
  }

  async fn save(&self, data: &SessionData) {
    self.save_with_ttl(data, None).await;
  }

  async fn save_with_ttl(&self, data: &SessionData, ttl: Option<Duration>) {
    let mut map = self.entries.lock().expect("session store mutex poisoned");
    let now = Instant::now();
    if self.max_capacity == 0 || ttl == Some(Duration::ZERO) {
      map.remove(&data.id);
      return;
    }
    if map.len() >= self.max_capacity && !map.contains_key(&data.id) {
      map.retain(|_, e| !e.expired(now) && now.duration_since(e.touched) <= IDLE_EVICTION);
      if map.len() >= self.max_capacity
        && let Some(id) = map
          .iter()
          .min_by_key(|(_, e)| e.touched)
          .map(|(k, _)| k.clone())
      {
        map.remove(&id);
      }
    }
    map.insert(
      data.id.clone(),
      Entry {
        data: data.clone(),
        touched: now,
        deadline: ttl.and_then(|t| now.checked_add(t)),
      },
    );
  }

  async fn refresh(&self, id: &str, accessed: OffsetDateTime, ttl: Duration) -> bool {
    let mut map = self.entries.lock().expect("session store mutex poisoned");
    let now = Instant::now();
    let Some(entry) = Self::live_entry(&mut map, id, now) else {
      return false;
    };
    if ttl.is_zero() || accessed < entry.data.accessed {
      return false;
    }
    entry.data.accessed = accessed;
    entry.deadline = now.checked_add(ttl);
    entry.touched = now;
    true
  }

  async fn remove(&self, id: &str) {
    self
      .entries
      .lock()
      .expect("session store mutex poisoned")
      .remove(id);
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[tokio::test]
  async fn test_save_load_remove_roundtrip() {
    let store = MemorySessionStore::new();
    let mut data = SessionData::new();
    data
      .data
      .insert("user".to_string(), "\"alice\"".to_string());

    store.save(&data).await;
    let loaded = store.load(&data.id).await.unwrap();
    assert_eq!(
      loaded.data.get("user").map(String::as_str),
      Some("\"alice\"")
    );

    store.remove(&data.id).await;
    assert!(store.load(&data.id).await.is_none());
  }

  #[tokio::test]
  async fn test_load_unknown_id_is_none() {
    let store = MemorySessionStore::new();
    assert!(store.load("does-not-exist").await.is_none());
  }

  #[tokio::test]
  async fn test_capacity_eviction_keeps_recent_sessions() {
    let store = MemorySessionStore::with_capacity(8);
    let mut ids = Vec::new();
    for i in 0..64u32 {
      let mut data = SessionData::new();
      data.data.insert("n".to_string(), i.to_string());
      store.save(&data).await;
      ids.push(data.id);
    }
    // Hard cap enforced; the most recently saved session survives.
    assert!(store.entries.lock().unwrap().len() <= 8);
    assert!(store.load(&ids[63]).await.is_some());
  }

  #[tokio::test]
  async fn ttl_load_manual_sweep_and_background_sweep() {
    let store = MemorySessionStore::default();
    let data = SessionData::new();
    let live = SessionData::new();
    store.save(&live).await;
    let expire = || {
      let mut entries = store.entries.lock().unwrap();
      let entry = entries.get_mut(&data.id).unwrap();
      assert!(entry.deadline.is_some());
      entry.deadline = Some(Instant::now());
    };
    let ttl = Some(Duration::from_secs(60));
    store.save_with_ttl(&data, ttl).await;
    expire();
    assert!(store.load(&data.id).await.is_none());
    store.save_with_ttl(&data, ttl).await;
    expire();
    assert_eq!(store.sweep_expired(), 1);
    assert_eq!(store.sweep_expired(), 0);
    store.save_with_ttl(&data, ttl).await;
    expire();
    let store = store.with_sweep_interval(Duration::from_millis(5));
    tokio::time::timeout(Duration::from_secs(3), async {
      while store.entries.lock().unwrap().contains_key(&data.id) {
        tokio::time::sleep(Duration::from_millis(5)).await;
      }
    })
    .await
    .unwrap();
    assert!(store.load(&live.id).await.is_some());
    let weak = Arc::downgrade(&store.entries);
    drop(store);
    assert!(weak.upgrade().is_none());
  }

  #[tokio::test]
  async fn updating_at_capacity_preserves_other_ids() {
    let store = MemorySessionStore::with_capacity(2);
    let a = SessionData::new();
    let b = SessionData::new();
    store.save(&a).await;
    store.save(&b).await;
    store.save(&b).await;
    assert!(store.load(&a.id).await.is_some());
    store.save_with_ttl(&a, Some(Duration::ZERO)).await;
    assert!(store.load(&a.id).await.is_none());
  }
}
