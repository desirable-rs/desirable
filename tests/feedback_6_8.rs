//! Second round of feedback: path-aware rate/concurrency limits, shared-store
//! error handling, rate-limit headers, explicit scopes, form pairs, response
//! diagnostics, test peer/form helpers and structured-log hooks.

use desirable::http::StatusCode;
use desirable::test::{TestClient, TestServer};
use desirable::{
  AccessResponse, AnyResult, ConcurrencyLimit, Logger, MemoryRateLimitStore, Middleware, Next,
  RateLimit, RateLimitDecision, RateLimitKey, RateLimitPolicy, RateLimitStore, Request, Response,
  Router, StoreErrorPolicy,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct AlwaysDeny;

#[async_trait::async_trait]
impl Middleware for AlwaysDeny {
  async fn handle(&self, req: Request, next: Next<'_>) -> desirable::Result {
    if req.header("x-allow").is_some() {
      next.run(req).await
    } else {
      Ok(Response::status_text(StatusCode::FORBIDDEN, "denied"))
    }
  }
}

#[tokio::test]
async fn rate_limit_skips_configured_paths() {
  let mut app = Router::new();
  app.with(
    RateLimit::per_second(1)
      .except("/health")
      .except("/metrics"),
  );
  app.get("/health", |_| async { "ok" });
  app.get("/metrics", |_| async { "ok" });
  app.get("/api", |_| async { "ok" });

  let client = TestClient::new(app);
  assert_eq!(client.get("/api").await.status(), StatusCode::OK);
  assert_eq!(
    client.get("/api").await.status(),
    StatusCode::TOO_MANY_REQUESTS
  );
  // Exempt paths never consume tokens or get rejected.
  for _ in 0..5 {
    assert_eq!(client.get("/health").await.status(), StatusCode::OK);
    assert_eq!(client.get("/metrics").await.status(), StatusCode::OK);
  }
}

#[tokio::test]
async fn rate_limit_skip_paths_and_patterns_match_nested_paths() {
  let mut app = Router::new();
  app.with(RateLimit::per_second(1).skip_paths(["/health", "/api/pay/*/notify"]));
  app.get("/health", |_| async { "ok" });
  app.get("/api/pay/alipay/notify", |_| async { "ok" });
  app.get("/api/pay/wechat/notify", |_| async { "ok" });
  app.get("/api/other", |_| async { "ok" });

  let client = TestClient::new(app);
  for _ in 0..4 {
    assert_eq!(
      client.get("/api/pay/alipay/notify").await.status(),
      StatusCode::OK
    );
    assert_eq!(
      client.get("/api/pay/wechat/notify").await.status(),
      StatusCode::OK
    );
  }
  assert_eq!(client.get("/api/other").await.status(), StatusCode::OK);
  assert_eq!(
    client.get("/api/other").await.status(),
    StatusCode::TOO_MANY_REQUESTS
  );
}

#[tokio::test]
async fn rate_limit_for_path_applies_a_different_policy() {
  let mut app = Router::new();
  app.with(RateLimit::per_second(1).for_path("/burst", 3, 0.0));
  app.get("/normal", |_| async { "ok" });
  app.get("/burst", |_| async { "ok" });

  let client = TestClient::new(app);
  for _ in 0..3 {
    assert_eq!(client.get("/burst").await.status(), StatusCode::OK);
  }
  assert_eq!(
    client.get("/burst").await.status(),
    StatusCode::TOO_MANY_REQUESTS
  );
  assert_eq!(client.get("/normal").await.status(), StatusCode::OK);
  assert_eq!(
    client.get("/normal").await.status(),
    StatusCode::TOO_MANY_REQUESTS
  );
}

#[tokio::test]
async fn router_rate_limit_for_applies_to_all_rate_limits_in_scope() {
  let mut app = Router::new();
  app.with(RateLimit::per_second(1));
  app.rate_limit_for("/api/pay/*/notify", 4, 0.0);
  app.get("/api/pay/alipay/notify", |_| async { "ok" });
  app.get("/other", |_| async { "ok" });

  let client = TestClient::new(app);
  for _ in 0..4 {
    assert_eq!(
      client.get("/api/pay/alipay/notify").await.status(),
      StatusCode::OK
    );
  }
  assert_eq!(
    client.get("/api/pay/alipay/notify").await.status(),
    StatusCode::TOO_MANY_REQUESTS
  );
  assert_eq!(client.get("/other").await.status(), StatusCode::OK);
}

#[tokio::test]
async fn rate_limit_429_includes_quota_headers() {
  let mut app = Router::new();
  app.with(RateLimit::new(2, 0.0));
  app.get("/", |_| async { "ok" });

  let client = TestClient::new(app);
  assert_eq!(client.get("/").await.status(), StatusCode::OK);
  assert_eq!(client.get("/").await.status(), StatusCode::OK);
  let limited = client.get("/").await;
  assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
  assert_eq!(limited.header_str("retry-after"), Some("1"));
  assert_eq!(limited.header_str("x-ratelimit-limit"), Some("2"));
  assert_eq!(limited.header_str("x-ratelimit-remaining"), Some("0"));
  assert!(limited.header_str("x-ratelimit-reset").is_some());
}

struct Offline;

#[async_trait::async_trait]
impl RateLimitStore for Offline {
  async fn acquire(&self, _: &RateLimitKey, _: RateLimitPolicy) -> AnyResult<RateLimitDecision> {
    anyhow::bail!("backend down")
  }
}

#[tokio::test]
async fn rate_limit_store_error_policy_controls_failure_behavior() {
  async fn app(policy: StoreErrorPolicy) -> Router {
    let mut app = Router::new();
    app.with(
      RateLimit::new(2, 0.0)
        .with_store(Arc::new(Offline))
        .on_store_error(policy),
    );
    app.get("/", |_| async { "ok" });
    app
  }

  let rejected = TestClient::new(app(StoreErrorPolicy::Reject).await);
  assert_eq!(
    rejected.get("/").await.status(),
    StatusCode::SERVICE_UNAVAILABLE
  );

  let allowed = TestClient::new(app(StoreErrorPolicy::Allow).await);
  for _ in 0..6 {
    assert_eq!(allowed.get("/").await.status(), StatusCode::OK);
  }

  let local = TestClient::new(app(StoreErrorPolicy::MemoryFallback).await);
  assert_eq!(local.get("/").await.status(), StatusCode::OK);
  assert_eq!(local.get("/").await.status(), StatusCode::OK);
  assert_eq!(local.get("/").await.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn concurrency_limit_skips_configured_paths() {
  let entered = Arc::new(tokio::sync::Notify::new());
  let release = Arc::new(tokio::sync::Notify::new());
  let mut app = Router::new();
  app.with(
    ConcurrencyLimit::new(1)
      .except("/health")
      .except("/api/pay/*/notify"),
  );
  app.get("/health", |_| async { "ok" });
  for path in [
    "/api/pay/notify",
    "/api/pay/alipay/notify",
    "/api/pay/a/b/notify",
  ] {
    app.get(path, |_| async { "ok" });
  }
  app.get("/hold", {
    let entered = entered.clone();
    let release = release.clone();
    move |_| {
      let entered = entered.clone();
      let release = release.clone();
      async move {
        let wake = release.notified();
        entered.notify_one();
        wake.await;
        "done"
      }
    }
  });

  let server = TestServer::spawn(app).await;
  let hold = tokio::spawn({
    let url = server.url("/hold");
    async move {
      // Use a separate task so the held request occupies the single slot.
      let _ = url;
    }
  });
  hold.await.unwrap();
  // Start the held request over raw HTTP and wait until it is inside the handler.
  let addr = server.addr();
  let held = tokio::spawn(async move {
    let request = "GET /hold HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
    desirable::test::raw_request(addr, request).await
  });
  entered.notified().await;
  // While the slot is held, regular paths are rejected but /health passes.
  assert_eq!(
    server.get("/hold").await.status(),
    StatusCode::SERVICE_UNAVAILABLE
  );
  assert_eq!(server.get("/health").await.status(), StatusCode::OK);
  for path in [
    "/api/pay/notify",
    "/api/pay/alipay/notify",
    "/api/pay/a/b/notify",
  ] {
    assert_eq!(server.get(path).await.status(), StatusCode::OK, "{path}");
  }
  release.notify_waiters();
  assert!(held.await.unwrap().starts_with("HTTP/1.1 200"));
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn router_scope_applies_middleware_only_inside_closure() {
  let mut app = Router::new();
  app.get("/open", |_| async { "open" });
  app.scope(AlwaysDeny, |api| {
    api.get("/api/a", |_| async { "a" });
    api.get("/api/b", |_| async { "b" });
  });
  app.get("/after", |_| async { "after" });

  let client = TestClient::new(app);
  assert_eq!(client.get("/open").await.text(), "open");
  assert_eq!(client.get("/after").await.text(), "after");
  assert_eq!(client.get("/api/a").await.status(), StatusCode::FORBIDDEN);
  let allowed = client
    .request_with("GET", "/api/b", &[("x-allow", "1")], None)
    .await;
  assert_eq!(allowed.status(), StatusCode::OK);
  assert_eq!(allowed.text(), "b");
}

#[tokio::test]
async fn request_form_pairs_preserves_duplicate_keys() {
  let mut app = Router::new();
  app.post("/callback", |mut req: Request| async move {
    let pairs = req.form_pairs().await?;
    Ok::<_, desirable::Error>(Response::json_ok(pairs))
  });
  let client = TestClient::new(app);
  let res = client
    .post_form("/callback", "a=1&sign=one&b=two+words&sign=two")
    .await;
  assert_eq!(res.status(), StatusCode::OK);
  assert_eq!(
    res.json::<Vec<(String, String)>>(),
    vec![
      ("a".into(), "1".into()),
      ("sign".into(), "one".into()),
      ("b".into(), "two words".into()),
      ("sign".into(), "two".into()),
    ]
  );
}

#[tokio::test]
async fn test_client_with_peer_uses_distinct_ip_buckets() {
  let build = || {
    let mut app = Router::new();
    app.with(RateLimit::new(1, 0.0));
    app.get("/", |req: Request| async move {
      req.client_ip().map(|ip| ip.to_string()).unwrap_or_default()
    });
    app
  };
  let a = TestClient::new(build()).with_peer("203.0.113.10".parse().unwrap());
  let b = TestClient::new(build()).with_peer("203.0.113.11".parse().unwrap());
  assert_eq!(a.get("/").await.text(), "203.0.113.10");
  assert_eq!(a.get("/").await.status(), StatusCode::TOO_MANY_REQUESTS);
  // The second peer has its own bucket.
  assert_eq!(b.get("/").await.text(), "203.0.113.11");
  assert_eq!(b.get("/").await.status(), StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn structured_logger_on_response_reports_status_route_and_duration() {
  let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
  let hook_seen = Arc::clone(&seen);
  let mut app = Router::new();
  app.with(Logger::structured().on_response(move |response| {
    hook_seen.lock().unwrap().push((
      response.route().to_string(),
      response.status().map(|s| s.as_u16()),
      response.completed(),
    ));
    let _ = response.duration();
  }));
  app.get("/users/:id", |_| async { "ok" });

  let client = TestClient::new(app);
  assert_eq!(client.get("/users/42").await.status(), StatusCode::OK);
  assert_eq!(client.get("/missing").await.status(), StatusCode::NOT_FOUND);
  let entries = seen.lock().unwrap().clone();
  assert_eq!(
    entries,
    vec![
      ("/users/:id".to_string(), Some(200), true),
      ("<not_found>".to_string(), Some(404), true),
    ]
  );
}

#[tokio::test]
async fn structured_logger_can_emit_events_without_tracing_subscriber_when_hooked() {
  let count = Arc::new(AtomicUsize::new(0));
  let counter = Arc::clone(&count);
  let mut app = Router::new();
  app.with(
    Logger::structured().on_response(move |_: AccessResponse<'_>| {
      counter.fetch_add(1, Ordering::SeqCst);
    }),
  );
  app.get("/", |_| async { "ok" });
  assert_eq!(TestClient::new(app).get("/").await.status(), StatusCode::OK);
  assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn rate_limit_store_with_memory_store_enforces_quota() {
  let store = Arc::new(MemoryRateLimitStore::default());
  let mut app = Router::new();
  app.with(
    RateLimit::new(1, 0.0)
      .with_store(store)
      .on_store_error(StoreErrorPolicy::Reject),
  );
  app.get("/", |_| async { "ok" });
  let client = TestClient::new(app);
  assert_eq!(client.get("/").await.status(), StatusCode::OK);
  assert_eq!(
    client.get("/").await.status(),
    StatusCode::TOO_MANY_REQUESTS
  );
}

#[tokio::test]
async fn response_json_error_payload_remains_200_for_compatibility() {
  let response = Response::json_ok(serde_json::json!({ "code": 401, "message": "x" }));
  assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn rate_limit_policy_helper_values() {
  assert_eq!(RateLimitPolicy::new(3, 1.5).capacity, 3);
  assert_eq!(RateLimitPolicy::per_second(10).refill_per_sec, 10.0);
  let app = TestClient::new(Router::new());
  assert_eq!(app.get("/").await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn middle_wildcard_rate_limit_matches_zero_one_and_many_segments() {
  // Skip rules exempt all three shapes but not a differing tail.
  for path in [
    "/api/pay/notify",
    "/api/pay/alipay/notify",
    "/api/pay/a/b/notify",
  ] {
    let mut app = Router::new();
    app.with(RateLimit::new(1, 0.0).except("/api/pay/*/notify"));
    app.get(path, |_| async { "ok" });
    app.get("/api/pay/alipay/other", |_| async { "ok" });
    let client = TestClient::new(app);
    for _ in 0..3 {
      assert_eq!(client.get(path).await.status(), StatusCode::OK, "{path}");
    }
    assert_eq!(
      client.get("/api/pay/alipay/other").await.status(),
      StatusCode::OK
    );
    assert_eq!(
      client.get("/api/pay/alipay/other").await.status(),
      StatusCode::TOO_MANY_REQUESTS
    );
  }

  // Per-path policies also apply to zero, one and many intermediate segments.
  for path in [
    "/api/pay/notify",
    "/api/pay/alipay/notify",
    "/api/pay/a/b/notify",
  ] {
    let mut app = Router::new();
    app.with(
      RateLimit::new(1, 0.0)
        .for_path("/api/pay/*/notify", 3, 0.0)
        .for_path("/api/pay/alipay/other", 1, 0.0),
    );
    app.get(path, |_| async { "ok" });
    let client = TestClient::new(app);
    for _ in 0..3 {
      assert_eq!(client.get(path).await.status(), StatusCode::OK, "{path}");
    }
    assert_eq!(
      client.get(path).await.status(),
      StatusCode::TOO_MANY_REQUESTS
    );
  }
}
