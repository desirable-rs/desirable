//! End-to-end tests for the observability round: the `Metrics` middleware
//! counters and the enriched request span fields.

use desirable::http::StatusCode;
use desirable::{Metrics, Response, Router, test::TestServer};

#[tokio::test]
async fn metrics_counters_track_status_classes_and_in_flight() {
  let metrics = Metrics::new();
  let mut app = Router::new();
  app.with(metrics.clone());

  app.get("/ok", |_| async { "ok" });
  let missing_metrics = metrics.clone();
  app.get("/metrics", move |_| {
    let metrics = missing_metrics.clone();
    async move { Response::builder().text(metrics.render_prometheus()) }
  });

  let server = TestServer::spawn(app).await;

  // 3 × 2xx, 1 × 404 (router fallback), then render.
  for _ in 0..3 {
    let res = server.get("/ok").await;
    assert_eq!(res.status(), hyper::StatusCode::OK);
  }
  let res = server.get("/nope").await;
  assert_eq!(res.status(), hyper::StatusCode::NOT_FOUND);

  let text = server.get("/metrics").await.text();
  // At render time the /metrics request itself is already counted (on
  // arrival) but not yet classified: 3 + 1 + 1 = 5, in flight = 1.
  assert!(text.contains("desirable_requests_total 5"), "got:\n{text}");
  assert!(text.contains("desirable_in_flight 1"), "got:\n{text}");
  assert!(
    text.contains("desirable_responses_total{class=\"2xx\"} 3"),
    "got:\n{text}"
  );
  assert!(
    text.contains("desirable_responses_total{class=\"4xx\"} 1"),
    "got:\n{text}"
  );
  assert!(
    text.contains("desirable_responses_total{class=\"5xx\"} 0"),
    "got:\n{text}"
  );
  // Duration accumulated for the handled requests.
  assert!(
    !text.contains("desirable_request_duration_microseconds_total 0"),
    "duration should have accumulated, got:\n{text}"
  );

  // After traffic stops: in flight drops back to zero.
  let snapshot = metrics.snapshot();
  assert_eq!(snapshot.in_flight, 0);
  assert_eq!(snapshot.ok, 4, "3 × /ok + the classified /metrics render");
  assert_eq!(snapshot.client_errors, 1);

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn route_metrics_follow_the_winning_registration() {
  use desirable::test::TestClient;
  let metrics = Metrics::new().with_route_metrics();
  let mut users = Router::new().prefix("/users");
  users.get("/:id", |_| async { "user" });
  users.get("/me", |_| async { (StatusCode::NOT_FOUND, "gone") });
  let mut api = Router::new();
  api.merge(users);
  let mut app = Router::new();
  app.with(metrics.clone()).nest("/tenants/:tenant", api);
  let client = TestClient::new(app);
  for i in 0..10000 {
    let path = format!("/tenants/{i}/users/{i}?private=value");
    assert_eq!(client.get(&path).await.status(), 200);
  }
  assert_eq!(
    client
      .request("HEAD", "/tenants/8/users/9/", None)
      .await
      .status(),
    200
  );
  assert_eq!(client.get("/tenants/7/users/me").await.status(), 404);
  assert_eq!(client.post("/tenants/3/users/4", "").await.status(), 405);
  assert_eq!(client.get("/tenants/7/missing").await.status(), 404);
  let rows = metrics.route_snapshots();
  assert_eq!(rows.len(), 4, "{rows:?}");
  let row = |name: &str| rows.iter().find(|r| r.route == name).unwrap();
  let users = row("/tenants/:tenant/users/:id");
  assert_eq!(users.responses, [0, 10001, 0, 0, 0]);
  assert_eq!(users.completed, 10001);
  assert_eq!(users.requests, 10001);
  for name in [
    "/tenants/:tenant/users/me",
    "<method_not_allowed>",
    "<not_found>",
  ] {
    assert_eq!(row(name).responses, [0, 0, 0, 1, 0]);
  }
  let text = metrics.render_prometheus();
  assert!(!text.contains("private"));
  for r in rows {
    let samples = text
      .lines()
      .filter(|l| l.contains(&format!("route=\"{}\"", r.route)))
      .collect::<Vec<_>>();
    let buckets: Vec<u64> = samples
      .iter()
      .filter(|s| s.contains("_bucket{"))
      .map(|s| s.split_once(' ').unwrap().1.parse().unwrap())
      .collect();
    assert_eq!(buckets, r.buckets);
    assert!(
      samples
        .iter()
        .any(|s| s.contains("_count{") && s.ends_with(&format!(" {}", r.completed)))
    );
    assert!(samples.iter().any(
      |s| s.contains("_sum{") && s.ends_with(&format!(" {}", r.total_duration_us as f64 / 1e6))
    ));
  }
}

#[tokio::test]
async fn final_status_includes_errors_outer_timeouts_and_nested_renderers() {
  use desirable::{Error, Timeout, test::TestClient};
  use hyper::StatusCode;
  let m = Metrics::new().with_route_metrics();
  let mut app = Router::new();
  app
    .with(Timeout::new(std::time::Duration::from_millis(50)))
    .with(m.clone());
  app.get("/bad", |_| async {
    Err::<(), _>(Error::with_status(StatusCode::BAD_REQUEST, "bad"))
  });
  app.get("/slow", |_| std::future::pending::<()>());
  let mut child = Router::new().error_handler(|_| {
    Response::builder()
      .status(StatusCode::UNPROCESSABLE_ENTITY)
      .text("invalid")
      .unwrap()
  });
  child.get("/error", |_| async {
    Err::<(), _>(Error::with_status(
      StatusCode::INTERNAL_SERVER_ERROR,
      "error",
    ))
  });
  app.nest("/child", child);
  let client = TestClient::new(app);
  assert_eq!(client.get("/bad").await.status(), 400);
  assert_eq!(client.get("/child/error").await.status(), 422);
  assert_eq!(client.get("/slow").await.status(), 408);
  let s = m.snapshot();
  assert_eq!(
    (s.requests, s.client_errors, s.server_errors, s.in_flight),
    (3, 3, 0, 0)
  );
  assert_eq!(m.route_snapshots().len(), 3);
  for row in m.route_snapshots() {
    assert_eq!(row.responses, [0, 0, 0, 1, 0]);
  }
}

#[tokio::test]
async fn outer_rewrite_and_merged_observer_use_final_status() {
  use desirable::{Middleware, Next, Request, Result, test::TestClient};
  struct Rewrite;
  #[async_trait::async_trait]
  impl Middleware for Rewrite {
    async fn handle(&self, req: Request, next: Next<'_>) -> Result {
      let _ = next.run(req).await?;
      Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .text("maintenance")
    }
  }
  let m = Metrics::new().with_route_metrics();
  let mut child = Router::new();
  child.with(m.clone()).get("/ok", |_| async { "ok" });
  let mut root = Router::new();
  root.with(Rewrite).merge(child);
  let client = TestClient::new(root);
  assert_eq!(client.get("/ok").await.status(), 503);
  assert_eq!(m.route_snapshots()[0].responses, [0, 0, 0, 0, 1]);
  assert_eq!(m.snapshot().server_errors, 1);
}

#[tokio::test]
async fn merged_scoped_mount_keeps_its_template_for_both_observers() {
  use desirable::test::TestClient;
  let outer = Metrics::new().with_route_metrics();
  let inner = Metrics::new().with_route_metrics();
  let mut leaf = Router::new();
  leaf.get("/items/:item", |_| async { "item" });
  let mut module = Router::new();
  module.with(inner.clone()).nest("/teams/:team", leaf);
  let mut parent = Router::new();
  parent.with(outer.clone()).merge(module);
  let client = TestClient::new(parent);
  assert_eq!(client.get("/teams/3/items/4").await.status(), 200);
  for metrics in [outer, inner] {
    let rows = metrics.route_snapshots();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].route, "/teams/:team/items/:item");
    assert_eq!(rows[0].completed, 1);
  }
}
