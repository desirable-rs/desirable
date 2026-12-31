//! Shared quota decisions over independent TCP servers.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use desirable::test::{TestClient, TestServer};
use desirable::{
  AnyResult, MemoryRateLimitStore, RateLimit, RateLimitDecision, RateLimitKey, RateLimitPolicy,
  RateLimitStore, Router,
};

// A single IP quota with a manually advanced clock.
#[derive(Default)]
struct FrozenStore {
  // (clock seconds, last acquisition, remaining tokens)
  bucket: Mutex<(u64, u64, Option<u64>)>,
}

#[async_trait::async_trait]
impl RateLimitStore for FrozenStore {
  async fn acquire(
    &self,
    key: &RateLimitKey,
    policy: RateLimitPolicy,
  ) -> AnyResult<RateLimitDecision> {
    assert!(matches!(key, RateLimitKey::Ip(ip) if ip.is_loopback()));
    let mut state = self.bucket.lock().unwrap();
    let (now, last, tokens) = *state;
    let refill = ((now - last) as f64 * policy.refill_per_sec) as u64;
    let available = (tokens.unwrap_or(policy.capacity) + refill).min(policy.capacity);
    *state = (now, now, Some(available.saturating_sub(1)));
    Ok(if available > 0 {
      RateLimitDecision::Allow
    } else {
      RateLimitDecision::Deny(Duration::from_millis(1001))
    })
  }
}

fn app(limit: RateLimit) -> Router {
  let mut router = Router::new();
  router.with(limit).get("/", |_| async { "ok" });
  router
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_servers_share_one_atomic_burst_and_refill() {
  let store = Arc::new(FrozenStore::default());
  let mut servers = Vec::new();
  for _ in 0..2 {
    servers.push(Arc::new(
      TestServer::spawn(app(RateLimit::new(10, 1.0).with_store(store.clone()))).await,
    ));
  }
  let mut requests = tokio::task::JoinSet::new();
  for i in 0..100 {
    let server = servers[i % 2].clone();
    requests.spawn(async move { server.get("/").await });
  }
  let mut counts = (0, 0);
  while let Some(result) = requests.join_next().await {
    let res = result.unwrap();
    match res.status().as_u16() {
      200 => counts.0 += 1,
      429 => {
        counts.1 += 1;
        assert_eq!(res.header_str("retry-after"), Some("2"));
      }
      other => panic!("unexpected status {other}"),
    }
  }
  assert_eq!(counts, (10, 90));
  store.bucket.lock().unwrap().0 += 1;
  assert_eq!(servers[1].get("/").await.status(), 200);
  assert_eq!(servers[0].get("/").await.status(), 429);
  for server in servers {
    Arc::into_inner(server).unwrap().shutdown().await.unwrap();
  }
}

#[tokio::test]
async fn custom_keys_are_isolated_from_each_other_and_ip_fallback() {
  let shared = Arc::new(MemoryRateLimitStore::default());
  let client = || {
    TestClient::new(app(
      RateLimit::new(1, 0.0)
        .with_store(shared.clone())
        .key_by(|req| Some(req.header("tenant")?.to_str().ok()?.to_owned())),
    ))
  };
  for tenant in ["one", "two", "127.0.0.1"] {
    for expected in [200, 429] {
      assert_eq!(
        client()
          .request_with("GET", "/", &[("tenant", tenant)], None)
          .await
          .status(),
        expected
      );
    }
  }
  assert_eq!(client().get("/").await.status(), 200);
  assert_eq!(client().get("/").await.status(), 429);
}

struct Offline;

#[async_trait::async_trait]
impl RateLimitStore for Offline {
  async fn acquire(&self, _: &RateLimitKey, _: RateLimitPolicy) -> AnyResult<RateLimitDecision> {
    anyhow::bail!("private backend message")
  }
}

#[tokio::test]
async fn store_errors_stop_dispatch_without_exposing_backend_details() {
  let mut router = Router::new();
  router
    .with(RateLimit::per_second(1).with_store(Arc::new(Offline)))
    .get("/", |_| async { "handler ran" });
  let res = TestClient::new(router).get("/").await;
  assert_eq!(res.status(), 503);
  assert_eq!(res.text(), "service unavailable");
}

#[tokio::test]
async fn deep_policy_paths_keep_independent_limits_and_exact_store_keys() {
  use desirable::{BodyLimit, Request, Timeout};

  struct Store;
  #[async_trait::async_trait]
  impl RateLimitStore for Store {
    async fn acquire(
      &self,
      key: &RateLimitKey,
      policy: RateLimitPolicy,
    ) -> AnyResult<RateLimitDecision> {
      assert_eq!(policy.capacity, 7);
      assert!(
        matches!(key, RateLimitKey::Custom(k) if k == "route:/api//*rest/end:custom:account")
      );
      Ok(RateLimitDecision::Allow)
    }
  }

  let mut router = Router::new();
  router
    .with(BodyLimit::new(1))
    .with(Timeout::new(Duration::from_secs(30)))
    .with(
      RateLimit::per_second(1)
        .key_by(|_| Some("account".into()))
        .with_store(Arc::new(Store)),
    )
    .body_limit_for("/api/*", 4)
    .timeout_for("/api/*/end", Duration::from_millis(20))
    .rate_limit_for("/api/*/end", 2, 0.0)
    .rate_limit_for("/api//*rest/end", 7, 0.0)
    .post("/api/*path", |mut req: Request| async move {
      if req.path().contains("/slow/") {
        std::future::pending::<()>().await;
      }
      req.bytes().await
    });
  let client = TestClient::new(router);
  let path = "/api/a/b/c/d/e/f/g/h/end";
  assert_eq!(client.post(path, "1234").await.text(), "1234");
  assert_eq!(client.post(path, "12345").await.status(), 413);
  let slow = client.post("/api/a/b/c/d/e/f/g/slow/end", "");
  let response = tokio::time::timeout(Duration::from_secs(2), slow)
    .await
    .expect("router timeout must override the 30-second default");
  assert_eq!(response.status(), 408);
}
