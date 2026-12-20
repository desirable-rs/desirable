use desirable::{Metrics, Request, RouteConflict, Router, http::Method, test::TestServer};

#[tokio::test]
async fn reports_final_winners_in_registration_order_without_dispatch() {
  let metrics = Metrics::new().with_route_metrics();
  let mut app = Router::new();
  app.with(metrics.clone());
  app.get("/users/:a", |_| async { "old" });
  app.get("/health", |_| async { "first" });
  app.get("/users/:b", |_| async { "middle" });
  app.get("/health", |_| async { "second" });
  app.get("/users/:c", |r: Request| async move { r.param_str("c") });
  app.post("/users/:id", |_| async { "different method" });
  app.head("/users/:id", |_| async { "explicit" });
  app.get("/users/me", |_| async { "me" });
  app.get("/users/*tail", |_| async { "tail" });
  app.get("/a/:id/end", |_| async { "left" });
  app.get("/a/x/:id", |_| async { "right" });
  let before: Vec<_> = app.routes().collect();
  let conflicts: Vec<RouteConflict> = app.route_conflicts();
  assert_eq!(conflicts, app.route_conflicts());
  assert_eq!(before, app.routes().collect::<Vec<_>>());
  assert!(metrics.route_snapshots().is_empty());
  assert_eq!(
    conflicts
      .iter()
      .map(|c| (c.shadowed_index(), c.winner_index()))
      .collect::<Vec<_>>(),
    [(0, 4), (2, 4), (3, 1)]
  );
  for conflict in conflicts {
    assert_eq!(conflict.method(), Method::GET);
    assert_eq!(before[conflict.winner_index()].1, conflict.winner());
    assert_eq!(before[conflict.shadowed_index()].1, conflict.shadowed());
    assert!(conflict.to_string().contains(conflict.winner()));
  }
  let server = TestServer::spawn(app).await;
  assert_eq!(server.get("/users/42").await.text(), "42");
  assert_eq!(server.get("/health").await.text(), "first");
  assert_eq!(server.get("/users/me").await.text(), "me");
  assert_eq!(server.get("/users/x/y").await.text(), "tail");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn merge_shares_a_table_but_nested_routes_have_local_winners() {
  let mut app = Router::new();
  app.any("/ping", |_| async { "any" });
  app.get("/ping", |_| async { "late" });
  app.get("/api/shared", |_| async { "parent" });
  app.get("/files/:a.:b", |_| async { "old" });
  let mut merged = Router::new().prefix("/files");
  merged.get("/:name.:ext", |_| async { "merged" });
  app.merge(merged);
  let mut api = Router::new();
  api.get("/shared", |_| async { "child" });
  api.get("/a/*first/end", |_| async { "old tail" });
  api.get(
    "/a/*last/end",
    |r: Request| async move { r.param_str("last") },
  );
  app.nest("/api/", api);
  let all: Vec<_> = app.routes().collect();
  let found = app.route_conflicts();
  assert_eq!(found.len(), 3);
  assert_eq!(found[0].method(), Method::GET);
  assert_eq!(found[0].winner(), "/ping");
  assert_eq!(found[1].winner(), "/files/:name.:ext");
  assert_eq!(found[2].shadowed(), "/api/a/*first/end");
  assert_eq!(found[2].winner(), "/api/a/*last/end");
  for c in found {
    assert_eq!(all[c.winner_index()].1, c.winner());
    assert_eq!(all[c.shadowed_index()].1, c.shadowed());
  }
  let server = TestServer::spawn(app).await;
  assert_eq!(server.get("/ping").await.text(), "any");
  assert_eq!(server.get("/api/shared").await.text(), "parent");
  assert_eq!(server.get("/files/a.txt").await.text(), "merged");
  assert_eq!(server.get("/api/a/x/y/end").await.text(), "x/y");
  server.shutdown().await.unwrap();
}

#[test]
fn separators_and_capture_kinds_are_structural() {
  let mut app = Router::new();
  for path in [
    "/a/:a", "/a/:x/", "/a//:b", "/a/*t", "/a/:b.c", "/a/:b/c", "/a/b:c", "/a/b*d",
  ] {
    app.get(path, |_| async { "ok" });
  }
  assert!(app.route_conflicts().is_empty());
}
