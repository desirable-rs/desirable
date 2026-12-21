use std::panic::AssertUnwindSafe;
use std::time::Duration;

use desirable::session::{OffsetDateTime, SessionData};
use desirable::{
  AnyResult, FallibleSessionStore, RateLimitDecision, RateLimitKey, RateLimitPolicy, RateLimitStore,
};
use redis::aio::ConnectionManager;

const REFRESH_ATTEMPTS: usize = 4;
const RATE_LIMIT_SCRIPT: &str = r#"
local current = redis.call('TIME')
local now = tonumber(current[1]) + tonumber(current[2]) / 1000000
local capacity = tonumber(ARGV[1])
local refill = tonumber(ARGV[2])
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

#[derive(Clone)]
pub(super) struct RedisSessionStore {
  connection: ConnectionManager,
  prefix: &'static str,
}

impl RedisSessionStore {
  pub(super) fn new(connection: ConnectionManager) -> Self {
    Self {
      connection,
      prefix: "desirable:session:",
    }
  }

  fn key(&self, id: &str) -> String {
    format!("{}{id}", self.prefix)
  }
}

fn ttl_millis(ttl: Duration) -> u64 {
  let millis = ttl.as_millis().max(1);
  u64::try_from(millis).unwrap_or(u64::MAX)
}

#[async_trait::async_trait]
impl FallibleSessionStore for RedisSessionStore {
  async fn load(&self, id: &str) -> AnyResult<Option<SessionData>> {
    let mut connection = self.connection.clone();
    let encoded: Option<String> = redis::cmd("GET")
      .arg(self.key(id))
      .query_async(&mut connection)
      .await?;
    let Some(encoded) = encoded else {
      return Ok(None);
    };
    let data: SessionData = serde_json::from_str(&encoded)?;
    if data.id != id {
      return Ok(None);
    }
    Ok(Some(data))
  }

  async fn save(&self, data: &SessionData, ttl: Option<Duration>) -> AnyResult<()> {
    let mut connection = self.connection.clone();
    if ttl == Some(Duration::ZERO) {
      redis::cmd("DEL")
        .arg(self.key(&data.id))
        .query_async::<i64>(&mut connection)
        .await?;
      return Ok(());
    }
    let encoded = serde_json::to_string(data)?;
    let mut command = redis::cmd("SET");
    command.arg(self.key(&data.id)).arg(encoded);
    if let Some(ttl) = ttl {
      command.arg("PX").arg(ttl_millis(ttl));
    }
    command.query_async::<()>(&mut connection).await?;
    Ok(())
  }

  async fn refresh(&self, id: &str, accessed: OffsetDateTime, ttl: Duration) -> AnyResult<bool> {
    if ttl.is_zero() {
      return Ok(false);
    }
    let key = self.key(id);
    let ttl = ttl_millis(ttl);
    for _ in 0..REFRESH_ATTEMPTS {
      let mut connection = self.connection.clone();
      let Some(encoded) = redis::cmd("GET")
        .arg(&key)
        .query_async::<Option<String>>(&mut connection)
        .await?
      else {
        return Ok(false);
      };
      let mut data: SessionData = serde_json::from_str(&encoded)?;
      if data.id != id || accessed < data.accessed {
        return Ok(false);
      }
      data.accessed = accessed;
      let replacement = serde_json::to_string(&data)?;
      let replaced: i32 = redis::Script::new(
        "if redis.call('GET', KEYS[1]) == ARGV[1] then \
           return redis.call('SET', KEYS[1], ARGV[2], 'PX', ARGV[3], 'XX') and 1 or 0 \
         end \
         return 0",
      )
      .key(&key)
      .arg(&encoded)
      .arg(replacement)
      .arg(ttl)
      .invoke_async(&mut connection)
      .await?;
      if replaced == 1 {
        return Ok(true);
      }
    }
    anyhow::bail!("session refresh contended with concurrent updates")
  }

  async fn remove(&self, id: &str) -> AnyResult<()> {
    let mut connection = self.connection.clone();
    redis::cmd("DEL")
      .arg(self.key(id))
      .query_async::<i64>(&mut connection)
      .await?;
    Ok(())
  }
}

pub(super) struct RedisRateLimitStore {
  connection: AssertUnwindSafe<ConnectionManager>,
  prefix: &'static str,
}

impl Clone for RedisRateLimitStore {
  fn clone(&self) -> Self {
    Self {
      connection: AssertUnwindSafe(self.connection.0.clone()),
      prefix: self.prefix,
    }
  }
}

impl RedisRateLimitStore {
  pub(super) fn new(connection: ConnectionManager) -> Self {
    Self {
      connection: AssertUnwindSafe(connection),
      prefix: "desirable:ratelimit:",
    }
  }

  fn key(&self, key: &RateLimitKey) -> String {
    let suffix = match key {
      RateLimitKey::Ip(ip) => format!("ip:{ip}"),
      RateLimitKey::Custom(value) => format!("custom:{value}"),
      RateLimitKey::Anonymous => "anonymous".to_owned(),
      _ => "unknown".to_owned(),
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
      .key(self.key(key))
      .arg(policy.capacity)
      .arg(policy.refill_per_sec)
      .invoke_async(&mut connection)
      .await?;
    if allowed == 1 {
      Ok(RateLimitDecision::Allow)
    } else {
      Ok(RateLimitDecision::Deny(Duration::from_micros(
        u64::try_from(delay_us).unwrap_or(0),
      )))
    }
  }
}
