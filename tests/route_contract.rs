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
