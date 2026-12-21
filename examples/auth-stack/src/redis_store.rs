use std::time::Duration;

use desirable::session::{OffsetDateTime, SessionData, SessionStore};
use redis::aio::ConnectionManager;
use tracing::error;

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

  async fn save_inner(&self, data: &SessionData, ttl: Option<Duration>) {
    let encoded = match serde_json::to_string(data) {
      Ok(encoded) => encoded,
      Err(err) => {
        error!(%err, "could not serialize session for Redis");
        return;
      }
    };
    let mut connection = self.connection.clone();
    let result = match ttl {
      Some(ttl) => {
        let seconds = ttl.as_secs().max(1);
        redis::cmd("SET")
          .arg(self.key(&data.id))
          .arg(encoded)
          .arg("EX")
          .arg(seconds)
          .query_async::<()>(&mut connection)
          .await
      }
      None => {
        redis::cmd("SET")
          .arg(self.key(&data.id))
          .arg(encoded)
          .query_async::<()>(&mut connection)
          .await
      }
    };
    if let Err(err) = result {
      error!(%err, "could not save session to Redis");
    }
  }
}

#[async_trait::async_trait]
impl SessionStore for RedisSessionStore {
  async fn load(&self, id: &str) -> Option<SessionData> {
    let mut connection = self.connection.clone();
    let result = redis::cmd("GET")
      .arg(self.key(id))
      .query_async::<Option<String>>(&mut connection)
      .await;
    match result {
      Ok(Some(encoded)) => match serde_json::from_str(&encoded) {
        Ok(data) => Some(data),
        Err(err) => {
          error!(%err, "could not deserialize session from Redis");
          None
        }
      },
      Ok(None) => None,
      Err(err) => {
        error!(%err, "could not load session from Redis");
        None
      }
    }
  }

  async fn save(&self, data: &SessionData) {
    self.save_inner(data, None).await;
  }

  async fn save_with_ttl(&self, data: &SessionData, ttl: Option<Duration>) {
    if ttl == Some(Duration::ZERO) {
      self.remove(&data.id).await;
    } else {
      self.save_inner(data, ttl).await;
    }
  }

  async fn refresh(&self, id: &str, _accessed: OffsetDateTime, ttl: Duration) -> bool {
    let mut connection = self.connection.clone();
    let result = redis::Script::new(
      "if redis.call('EXISTS', KEYS[1]) == 1 then \
         return redis.call('EXPIRE', KEYS[1], ARGV[1]) \
       else \
         return 0 \
       end",
    )
    .key(self.key(id))
    .arg(ttl.as_secs().max(1))
    .invoke_async::<i32>(&mut connection)
    .await;
    match result {
      Ok(refreshed) => refreshed == 1,
      Err(err) => {
        error!(%err, "could not refresh session in Redis");
        false
      }
    }
  }

  async fn remove(&self, id: &str) {
    let mut connection = self.connection.clone();
    if let Err(err) = redis::cmd("DEL")
      .arg(self.key(id))
      .query_async::<i32>(&mut connection)
      .await
    {
      error!(%err, "could not revoke session in Redis");
    }
  }
}
