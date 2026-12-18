//! SPA static hosting: `Router::fallback` + `ServeDir::fallback`, root-path
//! resolution, MIME coverage, traversal blocking, HEAD and conditional GET.

use desirable::{Router, ServeDir, test::TestServer};
use std::path::{Path, PathBuf};

struct Fixture {
  root: PathBuf,
  dist: PathBuf,
}

impl Fixture {
  fn new(tag: &str) -> Self {
    let root = std::env::temp_dir().join(format!(
      "desirable-spa-{tag}-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
    ));
    let dist = root.join("dist");
    std::fs::create_dir_all(dist.join("assets")).unwrap();
    std::fs::create_dir_all(dist.join("docs")).unwrap();
    std::fs::write(dist.join("index.html"), "<h1>spa shell</h1>").unwrap();
    std::fs::write(dist.join("docs/index.html"), "<h1>docs</h1>").unwrap();
    std::fs::write(dist.join("assets/app.js"), "console.log('spa');").unwrap();
    std::fs::write(dist.join("site.webmanifest"), "{\"name\":\"app\"}").unwrap();
    std::fs::write(dist.join("app.js.map"), "{}").unwrap();
    std::fs::write(dist.join("data.csv"), "a,b\n1,2\n").unwrap();
    std::fs::write(dist.join("NOTES.md"), "# notes\n").unwrap();
    Self { root, dist }
  }
}

impl Drop for Fixture {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.root);
  }
}

fn spa_app(dist: &Path) -> Router {
  let mut app = Router::new();
  app.get(
    "/assets/*file",
    ServeDir::new(dist.join("assets")).cache_control("public, max-age=31536000, immutable"),
  );
  app.get("/files/*file", ServeDir::new(dist.to_path_buf()));
  app.fallback(ServeDir::new(dist.to_path_buf()).fallback("index.html"));
  app
}

#[tokio::test]
async fn spa_fallback_serves_index_for_client_routes_and_real_files_directly() {
  let fixture = Fixture::new("fallback");
  let server = TestServer::spawn(spa_app(&fixture.dist)).await;

  // Root directory index.
  let res = server.get("/").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert!(
    res
      .header("content-type")
      .is_some_and(|v| v.to_str().unwrap().starts_with("text/html"))
  );
  assert_eq!(res.text(), "<h1>spa shell</h1>");

  // Subdirectory index through the root fallback ServeDir.
  let res = server.get("/docs/").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.text(), "<h1>docs</h1>");

  // Client-side route: missing file falls back to index.html with 200.
  let res = server.get("/dashboard/settings").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.text(), "<h1>spa shell</h1>");

  // Fallback position also serves existing files by request path.
  let res = server.get("/site.webmanifest").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(
    res.header("content-type").unwrap(),
    "application/manifest+json"
  );

  // Unknown route with extension still falls back (SPA catch-all contract).
  let res = server.get("/missing.json").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.text(), "<h1>spa shell</h1>");

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn manifest_map_csv_and_markdown_content_types() {
  let fixture = Fixture::new("mime");
  let server = TestServer::spawn(spa_app(&fixture.dist)).await;

  let cases = [
    ("/site.webmanifest", "application/manifest+json"),
    ("/app.js.map", "application/json"),
    ("/data.csv", "text/csv; charset=utf-8"),
    ("/NOTES.md", "text/markdown; charset=utf-8"),
  ];
  for (path, expected) in cases {
    let res = server.get(path).await;
    assert_eq!(res.status(), hyper::StatusCode::OK, "{path}");
    assert_eq!(res.header("content-type").unwrap(), expected, "{path}");
  }

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn assets_cache_control_and_conditional_get() {
  let fixture = Fixture::new("cache");
  let server = TestServer::spawn(spa_app(&fixture.dist)).await;

  let res = server.get("/assets/app.js").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(
    res.header("cache-control").unwrap(),
    "public, max-age=31536000, immutable"
  );
  assert!(
    res
      .header("content-type")
      .is_some_and(|v| v.to_str().unwrap().starts_with("text/javascript"))
  );
  let etag = res.header("etag").unwrap().to_str().unwrap().to_string();

  let res = server
    .request_with("GET", "/assets/app.js", &[("If-None-Match", &etag)], None)
    .await;
  assert_eq!(res.status(), hyper::StatusCode::NOT_MODIFIED);
  assert!(res.bytes().is_empty());

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn head_and_traversal_for_static_serving() {
  let fixture = Fixture::new("head");
  // A sibling secret outside dist, reachable only via traversal.
  std::fs::write(fixture.root.join("secret.txt"), "top secret").unwrap();

  let server = TestServer::spawn(spa_app(&fixture.dist)).await;

  // HEAD returns headers (including exact Content-Length) and no body.
  let res = server
    .request_with("HEAD", "/assets/app.js", &[], None)
    .await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  let expected_len = std::fs::metadata(fixture.dist.join("assets/app.js"))
    .unwrap()
    .len()
    .to_string();
  assert_eq!(
    res.header("content-length").unwrap().to_str().unwrap(),
    expected_len
  );
  assert!(res.bytes().is_empty());

  // Route wildcard traversal → 403, not the sibling file.
  let addr = server.addr();
  let res = desirable::test::raw_request(
    addr,
    "GET /files/../secret.txt HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
  )
  .await;
  assert!(res.starts_with("HTTP/1.1 403"), "got: {res}");
  assert!(!res.contains("top secret"));

  // Root fallback traversal → 403 as well.
  let res = desirable::test::raw_request(
    addr,
    "GET /../secret.txt HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
  )
  .await;
  assert!(res.starts_with("HTTP/1.1 403"), "got: {res}");
  assert!(!res.contains("top secret"));

  server.shutdown().await.unwrap();
}

#[test]
#[should_panic(expected = "ServeDir fallback must be a relative path")]
fn fallback_rejects_traversal_at_construction() {
  let _ = ServeDir::new(std::env::temp_dir()).fallback("../index.html");
}

#[tokio::test]
async fn cache_control_for_selects_most_specific_rule_and_preserves_304() {
  let fixture = Fixture::new("cache-rules");
  let mut app = Router::new();
  app.get(
    "/files/*file",
    ServeDir::new(fixture.dist.clone())
      .cache_control("no-cache")
      .cache_control_for("assets/*", "public, max-age=31536000, immutable")
      .cache_control_for("docs/*", "public, max-age=120"),
  );
  let server = TestServer::spawn(app).await;

  let res = server.get("/files/index.html").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.header("cache-control").unwrap(), "no-cache");

  let res = server.get("/files/assets/app.js").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(
    res.header("cache-control").unwrap(),
    "public, max-age=31536000, immutable"
  );
  let etag = res.header("etag").unwrap().to_str().unwrap().to_string();

  let res = server
    .request_with(
      "GET",
      "/files/assets/app.js",
      &[("If-None-Match", &etag)],
      None,
    )
    .await;
  assert_eq!(res.status(), hyper::StatusCode::NOT_MODIFIED);
  assert_eq!(
    res.header("cache-control").unwrap(),
    "public, max-age=31536000, immutable"
  );

  let res = server.get("/files/docs/index.html").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.header("cache-control").unwrap(), "public, max-age=120");

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn cache_policy_follows_spa_fallback_and_directory_index() {
  let fixture = Fixture::new("cache-fallback");
  let mut app = Router::new();
  app.fallback(
    ServeDir::new(fixture.dist.clone())
      .cache_control("no-cache")
      .cache_control_for("index.html", "no-cache, no-store, must-revalidate")
      .cache_control_for("docs/index.html", "public, max-age=180")
      .fallback("index.html"),
  );
  let server = TestServer::spawn(app).await;

  // SPA route falls back to index.html: the index.html rule applies.
  let res = server.get("/dashboard/settings").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(
    res.header("cache-control").unwrap(),
    "no-cache, no-store, must-revalidate"
  );

  // Directory index resolution lands on docs/index.html: that rule applies.
  let res = server.get("/docs/").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.header("cache-control").unwrap(), "public, max-age=180");

  // Existing file without a matching rule uses the default policy.
  let res = server.get("/site.webmanifest").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.header("cache-control").unwrap(), "no-cache");

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn immutable_assets_and_precompressed_siblings_use_logical_path() {
  let fixture = Fixture::new("cache-precompressed");
  std::fs::write(fixture.dist.join("assets/app.js.br"), b"fake-br").unwrap();

  let mut app = Router::new();
  app.get(
    "/cdn/*file",
    ServeDir::new(fixture.dist.clone())
      .cache_control("no-cache")
      .cache_control_for("assets/app.js", "public, max-age=31536000, immutable")
      .precompressed(true),
  );
  app.get(
    "/immutable/*file",
    ServeDir::new(fixture.dist.clone()).immutable_assets(),
  );
  let server = TestServer::spawn(app).await;

  // Exact rule matches the logical path even when the .br sibling is served.
  let res = server
    .request_with(
      "GET",
      "/cdn/assets/app.js",
      &[("Accept-Encoding", "br")],
      None,
    )
    .await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.header("content-encoding").unwrap(), "br");
  assert_eq!(
    res.header("cache-control").unwrap(),
    "public, max-age=31536000, immutable"
  );

  // `immutable_assets()` sugar applies to assets/* only.
  let res = server.get("/immutable/assets/app.js").await;
  assert_eq!(
    res.header("cache-control").unwrap(),
    "public, max-age=31536000, immutable"
  );
  let res = server.get("/immutable/index.html").await;
  assert!(res.header("cache-control").is_none());

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn prefixed_router_fallback_resolves_paths_relative_to_prefix() {
  let fixture = Fixture::new("prefixed-fallback");
  std::fs::write(fixture.dist.join("application"), "literal application").unwrap();
  std::fs::write(fixture.root.join("secret.txt"), "top secret").unwrap();

  let mut app = Router::new().prefix("/app");
  app.fallback(ServeDir::new(fixture.dist.clone()).fallback("index.html"));
  let server = TestServer::spawn(app).await;

  // Existing file under the prefix strips `/app` before resolving in dist.
  let res = server.get("/app/site.webmanifest").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.text(), "{\"name\":\"app\"}");

  // Client route under the prefix falls back to dist/index.html.
  let res = server.get("/app/dashboard").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.text(), "<h1>spa shell</h1>");

  // A path that merely shares the textual prefix is not stripped.
  let res = server.get("/application").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.text(), "literal application");

  // Traversal under the prefix is rejected.
  let res = desirable::test::raw_request(
    server.addr(),
    "GET /app/../secret.txt HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
  )
  .await;
  assert!(res.starts_with("HTTP/1.1 403"), "got: {res}");
  assert!(!res.contains("top secret"));

  server.shutdown().await.unwrap();
}
