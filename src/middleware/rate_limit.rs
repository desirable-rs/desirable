use std::collections::HashMap;
use std::net::IpAddr;
use std::panic::RefUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hyper::{StatusCode, header};

use crate::error::{Error, RejectionRenderer};
use crate::{AnyResult, Middleware, Next, Request, Response, Result};

const DEFAULT_MAX_BUCKETS: usize = 65_536;
const BUCKET_IDLE_SECS: u64 = 60;

/// A quota namespace within one store. Use stable identifiers, never raw credentials.
#[derive(Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RateLimitKey {
  /// Client address resolved using the server's trusted proxy policy.
  Ip(IpAddr),
  /// Application-defined identifier.
  Custom(String),
  /// No custom identifier or peer address available.
  Anonymous,
}

/// Token bucket settings passed to a store on each acquisition.
#[derive(Clone, Copy, Debug)]
pub struct RateLimitPolicy {
  /// Maximum burst size.
  pub capacity: u64,
  /// Tokens replenished per second.
  pub refill_per_sec: f64,
}

/// Outcome of a single atomic acquisition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RateLimitDecision {
  /// One token was consumed.
  Allow,
  /// Bucket exhausted. Suggest a delay before the next attempt.
  Deny(Duration),
}

/// A shared quota namespace. Use separate stores for unrelated policies.
/// Adapters are responsible for deadlines, expiry and a consistent clock.
/// Shared adapters must be unwind-safe so existing RateLimit users can
/// continue to recover from panics without changing trait bounds.
#[async_trait::async_trait]
pub trait RateLimitStore: Send + Sync + RefUnwindSafe {
  /// Atomically refill and attempt to consume one token. Return an error
  /// on backend failure to stop the request with a generic 503.
  async fn acquire(
    &self,
    key: &RateLimitKey,
    policy: RateLimitPolicy,
  ) -> AnyResult<RateLimitDecision>;
}

struct Bucket {
  tokens: f64,
  last_refill: Instant,
}

/// Bounded process-local token buckets. Share one Arc between servers to
/// enforce a single quota within a process.
pub struct MemoryRateLimitStore {
  max_buckets: usize,
  state: Mutex<HashMap<RateLimitKey, Bucket>>,
}

impl Default for MemoryRateLimitStore {
  fn default() -> Self {
    Self {
      max_buckets: DEFAULT_MAX_BUCKETS,
      state: Mutex::default(),
    }
  }
}

impl MemoryRateLimitStore {
  fn take(&self, key: RateLimitKey, policy: RateLimitPolicy) -> RateLimitDecision {
    self.take_at(key, policy, Instant::now())
  }

  fn take_at(&self, key: RateLimitKey, policy: RateLimitPolicy, now: Instant) -> RateLimitDecision {
    let mut state = self.state.lock().expect("rate limit mutex poisoned");
    if state.len() >= self.max_buckets && !state.contains_key(&key) {
      let idle = Duration::from_secs(BUCKET_IDLE_SECS);
      state.retain(|_, bucket| now.duration_since(bucket.last_refill) <= idle);
      if state.len() >= self.max_buckets
        && let Some(oldest) = state
          .iter()
          .min_by_key(|(_, b)| b.last_refill)
          .map(|(k, _)| k.clone())
      {
        state.remove(&oldest);
      }
    }
    let capacity = policy.capacity as f64;
    let bucket = state.entry(key).or_insert(Bucket {
      tokens: capacity,
      last_refill: now,
    });
    let elapsed = now.duration_since(bucket.last_refill).as_secs_f64();
    bucket.tokens = (bucket.tokens + elapsed * policy.refill_per_sec).min(capacity);
    bucket.last_refill = now;
    if bucket.tokens >= 1.0 {
      bucket.tokens -= 1.0;
      RateLimitDecision::Allow
    } else {
      let delay = Duration::try_from_secs_f64((1.0 - bucket.tokens) / policy.refill_per_sec)
        .unwrap_or(Duration::from_secs(1));
      RateLimitDecision::Deny(delay)
    }
  }
}

#[async_trait::async_trait]
impl RateLimitStore for MemoryRateLimitStore {
  async fn acquire(
    &self,
    key: &RateLimitKey,
    policy: RateLimitPolicy,
  ) -> AnyResult<RateLimitDecision> {
    Ok(self.take(key.clone(), policy))
  }
}

type KeyFn = dyn Fn(&Request) -> Option<String> + Send + Sync + RefUnwindSafe;

/// Token bucket middleware. Defaults to process-local buckets keyed on
/// [`Request::client_ip`] and a static 429 with Retry-After of one second.
/// Without a custom key, requests with no peer address bypass the limiter.
///
/// ```rust
/// use desirable::{Router, RateLimit};
/// let mut router = Router::new();
/// router.with(RateLimit::per_second(100));
/// ```
#[derive(Clone)]
pub struct RateLimit {
  policy: RateLimitPolicy,
  local: Arc<MemoryRateLimitStore>,
  store: Option<Arc<dyn RateLimitStore>>,
  key: Option<Arc<KeyFn>>,
}

impl std::fmt::Debug for RateLimit {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("RateLimit")
      .field("policy", &self.policy)
      .finish_non_exhaustive()
  }
}

impl RateLimit {
  /// Use the same burst size and per-second refill rate.
  #[must_use]
  pub fn per_second(per_second: u32) -> Self {
    Self::new(u64::from(per_second), f64::from(per_second))
  }

  /// Configure burst capacity and refill rate in tokens per second.
  #[must_use]
  pub fn new(capacity: u64, refill_per_sec: f64) -> Self {
    Self {
      policy: RateLimitPolicy {
        capacity,
        refill_per_sec,
      },
      local: Arc::default(),
      store: None,
      key: None,
    }
  }

  /// Share quota decisions with other instances. Store failures produce 503.
  #[must_use]
  pub fn with_store(mut self, store: Arc<dyn RateLimitStore>) -> Self {
    self.store = Some(store);
    self
  }

  /// Select an application key. None falls back to client IP and then
  /// a shared anonymous bucket. Prefer verified tenant or account IDs.
  #[must_use]
  pub fn key_by(
    mut self,
    key: impl Fn(&Request) -> Option<String> + Send + Sync + RefUnwindSafe + 'static,
  ) -> Self {
    self.key = Some(Arc::new(key));
    self
  }

  fn select(&self, req: &Request) -> Option<RateLimitKey> {
    if let Some(key) = &self.key {
      return Some(
        key(req)
          .map(RateLimitKey::Custom)
          .or_else(|| req.client_ip().map(RateLimitKey::Ip))
          .unwrap_or(RateLimitKey::Anonymous),
      );
    }
    req.client_ip().map(RateLimitKey::Ip)
  }

  fn try_acquire(&self, ip: &IpAddr) -> bool {
    self.local.take(RateLimitKey::Ip(*ip), self.policy) == RateLimitDecision::Allow
  }
}

#[async_trait::async_trait]
impl Middleware for RateLimit {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    let Some(key) = self.select(&req) else {
      return next.run(req).await;
    };
    let decision = if let Some(store) = &self.store {
      match store.acquire(&key, self.policy).await {
        Ok(decision) => decision,
        Err(_) => {
          let renderer = RejectionRenderer::capture(&req);
          return Ok(renderer.render(
            Error::with_status(StatusCode::SERVICE_UNAVAILABLE, "service unavailable"),
            || Response::status_text(StatusCode::SERVICE_UNAVAILABLE, "service unavailable"),
          ));
        }
      }
    } else if let RateLimitKey::Ip(ip) = key {
      if self.try_acquire(&ip) {
        RateLimitDecision::Allow
      } else {
        RateLimitDecision::Deny(Duration::from_secs(1))
      }
    } else {
      self.local.take(key, self.policy)
    };
    if let RateLimitDecision::Deny(delay) = decision {
      let renderer = RejectionRenderer::capture(&req);
      let mut response = renderer.render(
        Error::with_status(StatusCode::TOO_MANY_REQUESTS, "too many requests"),
        || Response::status_text(StatusCode::TOO_MANY_REQUESTS, "too many requests"),
      );
      let seconds = delay
        .as_secs()
        .saturating_add(u64::from(delay.subsec_nanos() > 0))
        .max(1);
      let value = if seconds == 1 {
        header::HeaderValue::from_static("1")
      } else {
        header::HeaderValue::from(seconds)
      };
      response.set_header(header::RETRY_AFTER, value);
      return Ok(response);
    }
    next.run(req).await
  }
}
#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_token_bucket_enforces_capacity() {
    let limiter = RateLimit::per_second(3);
    let ip: IpAddr = "10.0.0.1".parse().unwrap();
    let key = RateLimitKey::Ip(ip);
    let now = Instant::now();

    for _ in 0..3 {
      assert_eq!(
        limiter.local.take_at(key.clone(), limiter.policy, now),
        RateLimitDecision::Allow
      );
    }
    assert!(matches!(
      limiter.local.take_at(key, limiter.policy, now),
      RateLimitDecision::Deny(_)
    ));
  }

  #[test]
  fn test_token_bucket_refills_over_time() {
    let limiter = RateLimit::new(1, 1000.0); // refills 1000 tokens/sec
    let ip: IpAddr = "10.0.0.2".parse().unwrap();
    let key = RateLimitKey::Ip(ip);
    let now = Instant::now();

    assert_eq!(
      limiter.local.take_at(key.clone(), limiter.policy, now),
      RateLimitDecision::Allow
    );
    assert!(matches!(
      limiter.local.take_at(key.clone(), limiter.policy, now),
      RateLimitDecision::Deny(_)
    ));
    assert_eq!(
      limiter.local.take_at(
        key,
        limiter.policy,
        now + std::time::Duration::from_millis(10),
      ),
      RateLimitDecision::Allow
    );
  }

  #[test]
  fn test_clients_are_isolated() {
    let limiter = RateLimit::per_second(1);
    let a = RateLimitKey::Ip("10.0.0.3".parse().unwrap());
    let b = RateLimitKey::Ip("10.0.0.4".parse().unwrap());
    let now = Instant::now();

    assert_eq!(
      limiter.local.take_at(a.clone(), limiter.policy, now),
      RateLimitDecision::Allow
    );
    assert!(matches!(
      limiter.local.take_at(a, limiter.policy, now),
      RateLimitDecision::Deny(_)
    ));
    assert_eq!(
      limiter.local.take_at(b, limiter.policy, now),
      RateLimitDecision::Allow
    );
  }

  #[test]
  fn test_bucket_map_caps_at_capacity_with_lru_eviction() {
    let mut limiter = RateLimit::per_second(1);
    Arc::get_mut(&mut limiter.local).unwrap().max_buckets = 8;
    for i in 0..64u32 {
      let ip: IpAddr = format!("10.0.0.{i}").parse().unwrap();
      let _ = limiter.try_acquire(&ip);
    }
    // Hard cap enforced by LRU eviction; the newest client survives.
    assert_eq!(limiter.local.state.lock().unwrap().len(), 8);
    let last: IpAddr = "10.0.0.63".parse().unwrap();
    assert!(
      limiter
        .local
        .state
        .lock()
        .unwrap()
        .contains_key(&RateLimitKey::Ip(last))
    );
  }
}
