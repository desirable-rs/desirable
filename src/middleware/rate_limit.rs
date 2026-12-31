use std::collections::HashMap;
use std::net::IpAddr;
use std::panic::RefUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hyper::{StatusCode, header};

use crate::error::{Error, RejectionRenderer};
use crate::middleware::path_rule::PathRules;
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

impl RateLimitPolicy {
  /// Creates a policy from burst capacity and tokens per second.
  #[must_use]
  pub fn new(capacity: u64, refill_per_sec: f64) -> Self {
    Self {
      capacity,
      refill_per_sec,
    }
  }

  /// Uses the same burst size and per-second refill rate.
  #[must_use]
  pub fn per_second(per_second: u32) -> Self {
    Self::new(u64::from(per_second), f64::from(per_second))
  }
}

/// Policy selected by [`Router::rate_limit_for`](crate::Router::rate_limit_for).
#[derive(Clone, Debug)]
pub(crate) struct RateLimitPolicyOverride {
  pub(crate) policy: RateLimitPolicy,
  pub(crate) pattern: Arc<str>,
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

/// How a shared [`RateLimitStore`] failure is handled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum StoreErrorPolicy {
  /// Stop dispatch with a generic `503 Service Unavailable` (default; fail closed).
  #[default]
  Reject,
  /// Allow the request without checking quota (fail open; log a warning).
  Allow,
  /// Use this middleware instance's process-local token buckets.
  MemoryFallback,
}

/// Token bucket middleware. Defaults to process-local buckets keyed on
/// [`Request::client_ip`] and a static 429 with `Retry-After` of one second.
/// Without a custom key, requests with no peer address bypass the limiter.
///
/// # Shared stores, paths and errors
///
/// - [`RateLimit::with_store`] shares quota across replicas. Store failures
///   stop dispatch with `503` (fail closed) by default; see
///   [`RateLimit::on_store_error`] to allow requests or fall back to local
///   buckets during a backend outage.
/// - [`RateLimit::except`] / [`RateLimit::skip_paths`] skip matching paths
///   (for example `/health`, `/metrics`, or payment provider callbacks).
/// - [`RateLimit::for_path`] applies a different bucket policy to matching
///   paths. [`Router::rate_limit_for`](crate::Router::rate_limit_for) sets a
///   router-relative override that applies to every `RateLimit` in scope.
/// - `429` responses include `Retry-After`, `X-RateLimit-Limit` and
///   `X-RateLimit-Remaining: 0` (plus `X-RateLimit-Reset` in seconds).
///
/// ```rust
/// use desirable::{Router, RateLimit};
/// let mut router = Router::new();
/// router.with(
///   RateLimit::per_second(100)
///     .except("/health")
///     .except("/metrics"),
/// );
/// ```
#[derive(Clone)]
pub struct RateLimit {
  policy: RateLimitPolicy,
  overrides: PathRules<RateLimitPolicy>,
  skip: PathRules<()>,
  local: Arc<MemoryRateLimitStore>,
  store: Option<Arc<dyn RateLimitStore>>,
  store_error: StoreErrorPolicy,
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
      overrides: PathRules::default(),
      skip: PathRules::default(),
      local: Arc::default(),
      store: None,
      store_error: StoreErrorPolicy::Reject,
      key: None,
    }
  }

  /// Share quota decisions with other instances. Store failures follow
  /// [`RateLimit::on_store_error`] (default: `503 Service Unavailable`).
  #[must_use]
  pub fn with_store(mut self, store: Arc<dyn RateLimitStore>) -> Self {
    self.store = Some(store);
    self
  }

  /// Chooses how an error from [`RateLimit::with_store`] is handled.
  ///
  /// Default: [`StoreErrorPolicy::Reject`]. `Allow` fails open and
  /// `MemoryFallback` keeps enforcing this instance's local buckets; both
  /// trade strict shared quota for availability during a backend outage and
  /// should be chosen deliberately.
  #[must_use]
  pub fn on_store_error(mut self, policy: StoreErrorPolicy) -> Self {
    self.store_error = policy;
    self
  }

  /// Skips rate limiting for paths matching `pattern`.
  ///
  /// Patterns use route syntax (`:name`, and `*`/`*name` for zero or more
  /// segments anywhere in the pattern) and match the path visible to this
  /// middleware. Use it for health checks, metrics and provider callbacks.
  /// More specific patterns can still be skipped with additional calls.
  ///
  /// # Panics
  ///
  /// Panics if `pattern` is empty or a `:name` segment has no name.
  #[must_use]
  pub fn except(mut self, pattern: &str) -> Self {
    self.skip.insert(pattern, ());
    self
  }

  /// Skips rate limiting for each path pattern in `patterns`; equivalent to
  /// chained [`RateLimit::except`] calls.
  #[must_use]
  pub fn skip_paths<I, S>(mut self, patterns: I) -> Self
  where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
  {
    for pattern in patterns {
      self.skip.insert(pattern.as_ref(), ());
    }
    self
  }

  /// Uses a different bucket policy for paths matching `pattern`.
  ///
  /// Patterns follow [`RateLimit::except`] syntax. A more specific pattern
  /// wins; ties keep the later call. A router-level override installed with
  /// [`Router::rate_limit_for`](crate::Router::rate_limit_for) takes
  /// precedence over this instance's path override.
  ///
  /// # Panics
  ///
  /// Panics if `pattern` is empty or a `:name` segment has no name.
  #[must_use]
  pub fn for_path(mut self, pattern: &str, capacity: u64, refill_per_sec: f64) -> Self {
    self
      .overrides
      .insert(pattern, RateLimitPolicy::new(capacity, refill_per_sec));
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

  fn try_acquire(&self, ip: &IpAddr, policy: RateLimitPolicy) -> bool {
    self.local.take(RateLimitKey::Ip(*ip), policy) == RateLimitDecision::Allow
  }

  fn policy_for<'a>(&'a self, req: &'a Request) -> (RateLimitPolicy, Option<&'a str>) {
    if let Some(override_policy) = req.extensions().get::<RateLimitPolicyOverride>() {
      return (override_policy.policy, Some(&override_policy.pattern));
    }
    if let Some((pattern, policy)) = self.overrides.select_with_source(req.path()) {
      return (policy, Some(pattern));
    }
    (self.policy, None)
  }
}

/// Encodes the original identity under a path-override namespace so a
/// different policy on the same client never shares another policy's bucket.
fn scope_key(namespace: &str, key: RateLimitKey) -> RateLimitKey {
  RateLimitKey::Custom(match key {
    RateLimitKey::Ip(ip) => format!("route:{namespace}:ip:{ip}"),
    RateLimitKey::Custom(value) => format!("route:{namespace}:custom:{value}"),
    RateLimitKey::Anonymous => format!("route:{namespace}:anonymous"),
  })
}

#[async_trait::async_trait]
impl Middleware for RateLimit {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    if self.skip.select(req.path()).is_some() {
      return next.run(req).await;
    }
    let (policy, namespace) = self.policy_for(&req);
    let Some(mut key) = self.select(&req) else {
      return next.run(req).await;
    };
    if let Some(namespace) = namespace {
      key = scope_key(namespace, key);
    }
    let decision = if let Some(store) = &self.store {
      match store.acquire(&key, policy).await {
        Ok(decision) => decision,
        Err(err) => match self.store_error {
          StoreErrorPolicy::Reject => {
            let renderer = RejectionRenderer::capture(&req);
            return Ok(renderer.render(
              Error::with_status(StatusCode::SERVICE_UNAVAILABLE, "service unavailable"),
              || Response::status_text(StatusCode::SERVICE_UNAVAILABLE, "service unavailable"),
            ));
          }
          StoreErrorPolicy::Allow => {
            tracing::warn!(error = %err, "rate limit store failed; allowing request");
            RateLimitDecision::Allow
          }
          StoreErrorPolicy::MemoryFallback => {
            tracing::warn!(error = %err, "rate limit store failed; using process-local buckets");
            self.local.take(key, policy)
          }
        },
      }
    } else if let RateLimitKey::Ip(ip) = key {
      if self.try_acquire(&ip, policy) {
        RateLimitDecision::Allow
      } else {
        RateLimitDecision::Deny(Duration::from_secs(1))
      }
    } else {
      self.local.take(key, policy)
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
      response.set_header(
        header::HeaderName::from_static("x-ratelimit-limit"),
        header::HeaderValue::from(policy.capacity),
      );
      response.set_header(
        header::HeaderName::from_static("x-ratelimit-remaining"),
        header::HeaderValue::from_static("0"),
      );
      response.set_header(
        header::HeaderName::from_static("x-ratelimit-reset"),
        header::HeaderValue::from(seconds),
      );
      return Ok(response);
    }
    next.run(req).await
  }
}
#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn scoped_keys_preserve_the_exact_namespace_and_identity() {
    for (key, suffix) in [
      (RateLimitKey::Ip("::1".parse().unwrap()), "ip:::1"),
      (RateLimitKey::Custom("a:b".into()), "custom:a:b"),
      (RateLimitKey::Anonymous, "anonymous"),
    ] {
      let RateLimitKey::Custom(key) = scope_key("/items//:id/*", key) else {
        panic!("expected a namespaced key")
      };
      assert_eq!(key, format!("route:/items//:id/*:{suffix}"));
    }
  }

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
      let _ = limiter.try_acquire(&ip, limiter.policy);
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
