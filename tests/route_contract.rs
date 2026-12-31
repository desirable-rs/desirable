//! Public dispatch behavior to preserve across matcher changes.
use desirable::{Request, Router, test::TestServer};

#[tokio::test]
async fn legacy_patterns_and_conflict_resolution() {
  let mut app = Router::new();
  app.get("/a/*b/c", |r: Request| async move { r.param_str("b") });
  app.get("/file/:stem.:ext", |r: Request| async move {
    format!(
      "{}/{}",
      r.param_str("stem").unwrap(),
      r.param_str("ext").unwrap()
    )
  });
  app.get("/anonymous/*", |r: Request| async move {
    r.params().iter().count().to_string()
  });
  app.get(
    "/teams/:id/:id",
    |r: Request| async move { r.param_str("id") },
  );
  app.get("/u/:id", |_| async { "first" });
  app.get("/u/:key", |r: Request| async move { r.param_str("key") });
  app.get("/u/me", |_| async { "exact" });
  app.get("/u/me", |_| async { "shadowed" });
  let server = TestServer::spawn(app).await;
  for (path, expected) in [
    ("/a/x/y/c", "x/y"),
    ("/file/index.html", "index/html"),
    ("/anonymous/a/b", "0"),
    ("/teams/a/b", "b"),
    ("/u/a%2Fb", "a%2Fb"),
    ("/u/me/", "exact"),
  ] {
    let r = server.get(path).await;
    assert_eq!(r.status(), 200, "{path}");
    assert_eq!(r.text(), expected, "{path}");
  }
  let head = server.request("HEAD", "/u/me", None).await;
  assert_eq!(head.status(), 200);
  assert!(head.bytes().is_empty());
  let miss = server.post("/u/key", "").await;
  assert_eq!(miss.status(), 405);
  assert!(miss.header_str("allow").unwrap().contains("GET"));
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn precedence_and_allow_are_stable_across_registration_orders() {
  for order in [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
  ] {
    let mut app = Router::new();
    for kind in order {
      match kind {
        0 => app.get("/items/me", |_| async { "literal" }),
        1 => app.get("/items/:id", |r: Request| async move { r.param_str("id") }),
        _ => app.get("/items/*tail", |_| async { "wildcard" }),
      };
    }
    app.post("/items/:id", |_| async { "posted" });
    app.head("/items/me", |_| async {
      (desirable::http::StatusCode::NO_CONTENT, "")
    });
    let server = TestServer::spawn(app).await;
    for (path, body) in [
      ("/items/me", "literal"),
      ("/items/me/", "literal"),
      ("/items/42", "42"),
      ("/items/a/b", "wildcard"),
      ("/items/a%2Fb", "a%2Fb"),
    ] {
      assert_eq!(server.get(path).await.text(), body, "{order:?} {path}");
    }
    for (path, status, allow) in [
      ("/items/me", 204, "GET, HEAD, POST"),
      ("/items/42", 200, "GET, POST"),
    ] {
      let head = server.request("HEAD", path, None).await;
      assert_eq!(head.status(), status);
      assert!(head.bytes().is_empty());
      let res = server.request("DELETE", path, None).await;
      assert_eq!(res.status(), 405);
      assert_eq!(res.header_str("allow"), Some(allow));
    }
    assert_eq!(server.get("/unrelated").await.status(), 404);
    server.shutdown().await.unwrap();
  }
}

#[tokio::test]
async fn nested_winner_shadows_only_its_own_captures() {
  for reverse in [true, false] {
    let mut app = Router::new();
    let mut specific = Router::new();
    specific.get("/items/:id", |r: Request| async move {
      let p = r.params();
      assert!(p.find("loser").is_none());
      format!(
        "{}:{}:{}",
        p.find("org").unwrap(),
        p.find("id").unwrap(),
        r.uri().query().unwrap()
      )
    });
    let mut broad = Router::new();
    broad.get("/items/:id", |_| async { "broad" });
    let pair = [("/org/:org/:id", specific), ("/:loser/:org/:id", broad)];
    let mut mounts = Vec::from(pair);
    if reverse {
      mounts.reverse();
    }
    for (prefix, child) in mounts {
      app.nest(prefix, child);
    }
    let server = TestServer::spawn(app).await;
    for value in [
      "%E6%9D%B1%E4%BA%AC",
      "%F0%9F%98%80",
      "a%2Fb",
      "a%252Fb",
      "a+b",
      "a.b",
      "%00",
    ] {
      let path = format!("/org/acme/outer/items/{value}?x=%2F");
      assert_eq!(
        server.get(&path).await.text(),
        format!("acme:{value}:x=%2F")
      );
    }
    assert_eq!(
      server.get("/other/team/outer/items/1").await.text(),
      "broad"
    );
    server.shutdown().await.unwrap();
  }
}

#[tokio::test]
async fn mount_stripping_uses_the_uri_after_outer_middleware() {
  use desirable::{Middleware, Next, Result};
  struct Rewrite;
  #[async_trait::async_trait]
  impl Middleware for Rewrite {
    async fn handle(&self, mut req: Request, next: Next<'_>) -> Result {
      assert_eq!(req.param_str("org")?, "a");
      *req.hyper_mut().uri_mut() = "/org/longer/inside?new=1".parse().unwrap();
      next.run(req).await
    }
  }
  let mut child = Router::new();
  child.get("/inside", |req: Request| async move {
    format!("{} {}", req.param_str("org").unwrap(), req.uri())
  });
  let mut parent = Router::new();
  parent.with(Rewrite).nest("/org/:org", child);
  let server = TestServer::spawn(parent).await;
  assert_eq!(
    server.get("/org/a/before?old=1").await.text(),
    "a /inside?new=1"
  );
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn overlapping_dynamic_routes_keep_winner_captures_and_metric_label() {
  let left = "/a/:id/end";
  let right = "/a/x/:id";
  let group = "/:group/x/:id";
  for (first, second, winner, value) in [
    (left, right, left, "x"),
    (right, left, right, "end"),
    ("/a/:id/:id", group, "/a/:id/:id", "end"),
    (group, "/a/:id/:id", group, "a/end"),
    ("/a/*tail", group, group, "a/end"),
    (group, "/a/*tail", group, "a/end"),
  ] {
    let metrics = desirable::Metrics::new().with_route_metrics();
    let mut app = Router::new();
    app.with(metrics.clone());
    for pattern in [first, second] {
      app.get(pattern, move |req: Request| async move {
        let params = req.params();
        let value = match (params.find("group"), params.find("id")) {
          (Some(group), Some(id)) => format!("{group}/{id}"),
          (None, Some(id)) => id.to_owned(),
          _ => params.find("tail").unwrap().to_owned(),
        };
        format!("{pattern} {value}")
      });
    }
    let server = TestServer::spawn(app).await;
    let response = server.get("/a/x/end").await;
    assert_eq!(
      response.text(),
      format!("{winner} {value}"),
      "{first} then {second}"
    );
    server.shutdown().await.unwrap();
    let rows = metrics.route_snapshots();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].route, winner);
  }
}

#[tokio::test]
async fn shared_prefix_order_and_greedy_captures_survive_dispatch() {
  let mut app = Router::new();
  // The first route establishes the literal branch without matching /a/x/end.
  app.get("/a/x/other", |_| async { "other" });
  app.get("/a/:id/end", |_| async { "wrong branch" });
  app.get(
    "/a/x/:id",
    |req: Request| async move { req.param_str("id") },
  );
  app.get("/assets/*dirs/:stem.:ext", |req: Request| async move {
    format!(
      "{}|{}|{}",
      req.param_str("dirs").unwrap(),
      req.param_str("stem").unwrap(),
      req.param_str("ext").unwrap()
    )
  });
  let server = TestServer::spawn(app).await;
  assert_eq!(server.get("/a/x/end").await.text(), "end");
  let path = "/assets/a%2Fb/c/archive.tar.gz";
  assert_eq!(server.get(path).await.text(), "a%2Fb/c|archive.tar|gz");
  let head = server.request("HEAD", path, None).await;
  assert_eq!(head.status(), 200);
  assert!(head.bytes().is_empty());
  let post = server.post(path, "").await;
  assert_eq!(post.status(), 405);
  assert_eq!(post.header_str("allow"), Some("GET"));
  assert_eq!(server.get("/assets/no-extension").await.status(), 404);
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn selected_methods_share_scope_and_preserve_explicit_registrations() {
  use desirable::{SecurityHeaders, http::Method};

  let mut app = Router::new().prefix("/api");
  let extension = Method::from_bytes(b"REPORT").unwrap();
  app.methods([], "/empty", |_| async { "unused" });
  app.scope(SecurityHeaders::new().nosniff(), |api| {
    api.methods(
      [Method::PUT, Method::GET, extension, Method::PUT],
      "/items/:id",
      |req: Request| async move { format!("{} {}", req.method(), req.params()["id"]) },
    );
  });
  assert_eq!(
    app
      .routes()
      .map(|(m, p)| (m.as_str(), p))
      .collect::<Vec<_>>(),
    ["PUT", "GET", "REPORT"].map(|m| (m, "/api/items/:id".to_owned()))
  );
  assert!(app.route_conflicts().is_empty());
  let server = TestServer::spawn(app).await;
  for method in ["GET", "PUT", "REPORT"] {
    let res = server.request(method, "/api/items/42/", None).await;
    assert_eq!(res.header_str("x-content-type-options"), Some("nosniff"));
    assert_eq!(res.text(), format!("{method} 42"));
  }
  let head = server.request("HEAD", "/api/items/42", None).await;
  assert_eq!(head.status(), 200);
  assert!(head.bytes().is_empty());
  let res = server.post("/api/items/42", "").await;
  assert_eq!(res.status(), 405);
  assert_eq!(res.header_str("allow"), Some("GET, PUT, REPORT"));
  assert_eq!(res.header_str("x-content-type-options"), None);
  assert_eq!(server.get("/api/empty").await.status(), 404);
  server.shutdown().await.unwrap();

  let mut app = Router::new();
  app.get("/", |_| async { "original" });
  app.methods([Method::GET, Method::PUT], "/", |_| async { "another" });
  assert_eq!(app.route_conflicts().len(), 1);
}
