//! Redis-backed shared rate limit quotas (feature `redis`).
//!
//! [`RedisRateLimitStore`] implements [`RateLimitStore`] with one atomic Lua
//! script per acquisition. The script reads Redis `TIME`, refills the token
//! bucket, consumes a token or computes the retry delay, and persists the
//! bucket with a bounded TTL.
//!
//! ```
//! # #[cfg(feature = "redis")]
//! # fn demo(connection: redis::aio::ConnectionManager) {
//! use desirable::{RateLimit, RedisRateLimitStore};
//! use std::sync::Arc;
//!
//! let store = Arc::new(RedisRateLimitStore::new(connection));
//! let limit = RateLimit::new(100, 10.0).with_store(store);
//! # let _ = limit;
//! # }
//! ```
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use redis::aio::ConnectionManager;

use crate::{AnyResult, RateLimitDecision, RateLimitKey, RateLimitPolicy, RateLimitStore};

/// Default key prefix for [`RedisRateLimitStore`].
pub const DEFAULT_REDIS_RATE_LIMIT_PREFIX: &str = "desirable:ratelimit:";

/// Atomic token bucket using Redis `TIME` so every replica shares one clock.
///
/// KEYS[1] = bucket key
/// ARGV[1] = capacity, ARGV[2] = refill tokens per second
/// Returns `{allowed, retry_delay_microseconds}`.
const RATE_LIMIT_SCRIPT: &str = r#"
local current = redis.call('TIME')
local now = tonumber(current[1]) + tonumber(current[2]) / 1000000
local capacity = tonumber(ARGV[1])
local refill = tonumber(ARGV[2])
if capacity <= 0 or refill < 0 then
  return redis.error_reply('invalid rate limit policy')
end
local state = redis.call('HMGET', KEYS[1], 'tokens', 'updated')
local tokens = tonumber(state[1])
local updated = tonumber(state[2])
if tokens == nil or updated == nil then
  tokens = capacity
  updated = now
end
local elapsed = now - updated
if elapsed < 0 then elapsed = 0 end
tokens = math.min(capacity, tokens + elapsed * refill)
local allowed = 0
local delay_us = 0
if tokens >= 1 then
  tokens = tokens - 1
  allowed = 1
elseif refill > 0 then
  delay_us = math.ceil((1 - tokens) / refill * 1000000)
else
  delay_us = 86400 * 1000000
end
local ttl = 86400
if refill > 0 then
  ttl = math.max(60, math.ceil((capacity - tokens) / refill) + 60)
end
redis.call('HSET', KEYS[1], 'tokens', tokens, 'updated', now)
redis.call('EXPIRE', KEYS[1], ttl)
return {allowed, delay_us}
"#;

/// Shared Redis quota store for [`RateLimit`](crate::RateLimit).
///
/// Cheap to clone; clones share the same [`ConnectionManager`]. Use one key
/// prefix per policy namespace and separate stores for unrelated policies.
pub struct RedisRateLimitStore {
  connection: AssertUnwindSafe<ConnectionManager>,
  prefix: String,
}

impl std::fmt::Debug for RedisRateLimitStore {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("RedisRateLimitStore")
      .field("prefix", &self.prefix)
      .finish_non_exhaustive()
  }
}

impl Clone for RedisRateLimitStore {
  fn clone(&self) -> Self {
    Self {
      connection: AssertUnwindSafe(self.connection.0.clone()),
      prefix: self.prefix.clone(),
    }
  }
}

impl RedisRateLimitStore {
  /// Creates a store from a shared Redis connection manager, using the
  /// default key prefix `desirable:ratelimit:`.
  #[must_use]
  pub fn new(connection: ConnectionManager) -> Self {
    Self {
      connection: AssertUnwindSafe(connection),
      prefix: DEFAULT_REDIS_RATE_LIMIT_PREFIX.to_string(),
    }
  }

  /// Overrides the key prefix. Use a distinct prefix per policy or
  /// deployment to keep quotas isolated.
  #[must_use]
  pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
    self.prefix = prefix.into();
    self
  }

  /// The Redis key for `key` under this store's prefix.
  #[must_use]
  pub fn key_for(&self, key: &RateLimitKey) -> String {
    let suffix = match key {
      RateLimitKey::Ip(ip) => format!("ip:{ip}"),
      RateLimitKey::Custom(value) => format!("custom:{value}"),
      RateLimitKey::Anonymous => "anonymous".to_owned(),
    };
    format!("{}{suffix}", self.prefix)
  }
}

#[async_trait::async_trait]
impl RateLimitStore for RedisRateLimitStore {
  async fn acquire(
    &self,
    key: &RateLimitKey,
    policy: RateLimitPolicy,
  ) -> AnyResult<RateLimitDecision> {
    if policy.capacity == 0 || !policy.refill_per_sec.is_finite() || policy.refill_per_sec < 0.0 {
      anyhow::bail!("invalid rate limit policy");
    }
    let mut connection = self.connection.0.clone();
    let (allowed, delay_us): (i32, i64) = redis::Script::new(RATE_LIMIT_SCRIPT)
      .key(self.key_for(key))
      .arg(policy.capacity)
      .arg(policy.refill_per_sec)
      .invoke_async(&mut connection)
      .await?;
    if allowed == 1 {
      Ok(RateLimitDecision::Allow)
    } else {
      Ok(RateLimitDecision::Deny(Duration::from_micros(
        u64::try_from(delay_us.max(0)).unwrap_or(0),
      )))
    }
  }
}

/// Convenience constructor for a [`RateLimit`](crate::RateLimit) backed by
/// [`RedisRateLimitStore`].
impl crate::RateLimit {
  /// Shares quota through Redis with the default key prefix.
  #[must_use]
  pub fn with_redis(self, connection: ConnectionManager) -> Self {
    self.with_store(Arc::new(RedisRateLimitStore::new(connection)))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[tokio::test]
  async fn keys_include_prefix_and_identity() {
    let client = redis::Client::open("redis://127.0.0.1/").unwrap();
    let manager =
      ConnectionManager::new_lazy_with_config(client, redis::aio::ConnectionManagerConfig::new())
        .unwrap();
    let store = RedisRateLimitStore::new(manager).with_prefix("test:rl:");
    assert_eq!(
      store.key_for(&RateLimitKey::Ip("203.0.113.7".parse().unwrap())),
      "test:rl:ip:203.0.113.7"
    );
    assert_eq!(
      store.key_for(&RateLimitKey::Custom("tenant-a".into())),
      "test:rl:custom:tenant-a"
    );
    assert_eq!(store.key_for(&RateLimitKey::Anonymous), "test:rl:anonymous");
  }

  #[tokio::test]
  async fn rejects_invalid_policy_before_contacting_redis() {
    let client = redis::Client::open("redis://127.0.0.1/").unwrap();
    let manager =
      ConnectionManager::new_lazy_with_config(client, redis::aio::ConnectionManagerConfig::new())
        .unwrap();
    let store = RedisRateLimitStore::new(manager);
    let err = store
      .acquire(&RateLimitKey::Anonymous, RateLimitPolicy::new(0, 1.0))
      .await
      .unwrap_err();
    assert!(err.to_string().contains("invalid rate limit policy"));
  }
}
