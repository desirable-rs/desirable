//! Router-wide middleware semantics: `with` covers routes registered before
//! and after it plus 404/405 fallbacks; `merge` preserves child scopes; and
//! `scope` provides explicit registration-order scoping.

use desirable::{Middleware, Next, Request, Response, Result, Router, test::TestServer};
use std::sync::{Arc, Mutex};

struct RequireKey;

#[async_trait::async_trait]
impl Middleware for RequireKey {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    match req.header("x-api-key").and_then(|v| v.to_str().ok()) {
      Some("secret") => next.run(req).await,
      _ => Ok(
        Response::builder()
          .status(hyper::StatusCode::UNAUTHORIZED)
          .text("unauthorized")?,
      ),
    }
  }
}

struct Record {
  label: &'static str,
  log: Arc<Mutex<Vec<&'static str>>>,
}

#[async_trait::async_trait]
impl Middleware for Record {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    self.log.lock().unwrap().push(self.label);
    next.run(req).await
  }
}

#[tokio::test]
async fn with_after_routes_protects_routes_and_fallbacks() {
  let mut app = Router::new();
  app.get("/api/data", |_| async { "data" });
  app.post("/api/data", |_| async { "created" });
  // Registered AFTER the routes — must still cover them (and fallbacks).
  app.with(RequireKey);

  let server = TestServer::spawn(app).await;

  // Existing route without the credential: blocked.
  let res = server.get("/api/data").await;
  assert_eq!(res.status(), hyper::StatusCode::UNAUTHORIZED);

  // Existing route with the credential: served.
  let res = server
    .request_with("GET", "/api/data", &[("x-api-key", "secret")], None)
    .await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.text(), "data");

  // 404 fallback runs the router-wide middleware too.
  let res = server.get("/missing").await;
  assert_eq!(res.status(), hyper::StatusCode::UNAUTHORIZED);
  let res = server
    .request_with("GET", "/missing", &[("x-api-key", "secret")], None)
    .await;
  assert_eq!(res.status(), hyper::StatusCode::NOT_FOUND);

  // 405 fallback is protected as well.
  let res = server.request("DELETE", "/api/data", None).await;
  assert_eq!(res.status(), hyper::StatusCode::UNAUTHORIZED);
  let res = server
    .request_with("DELETE", "/api/data", &[("x-api-key", "secret")], None)
    .await;
  assert_eq!(res.status(), hyper::StatusCode::METHOD_NOT_ALLOWED);
  assert!(
    res
      .header("allow")
      .and_then(|v| v.to_str().ok())
      .is_some_and(|v| v.contains("GET") && v.contains("POST")),
    "Allow header should list GET and POST"
  );

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn merge_keeps_child_scope_and_parent_middleware_wraps_all() {
  let log = Arc::new(Mutex::new(Vec::new()));

  let mut api = Router::new().prefix("/api");
  api.get("/users", |_| async { "users" });
  // Retroactive on the child's already-registered route.
  api.with(Record {
    label: "child",
    log: Arc::clone(&log),
  });

  let mut app = Router::new();
  app.get("/root", |_| async { "root" });
  app.with(Record {
    label: "parent",
    log: Arc::clone(&log),
  });
  app.merge(api);

  let server = TestServer::spawn(app).await;

  let res = server.get("/api/users").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(&*log.lock().unwrap(), &["parent", "child"]);
  log.lock().unwrap().clear();

  let res = server.get("/root").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(&*log.lock().unwrap(), &["parent"]);
  log.lock().unwrap().clear();

  // Parent middleware covers the fallback; merged child scope does not.
  let res = server.get("/missing").await;
  assert_eq!(res.status(), hyper::StatusCode::NOT_FOUND);
  assert_eq!(&*log.lock().unwrap(), &["parent"]);

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn scope_applies_only_to_routes_registered_inside_it() {
  let log = Arc::new(Mutex::new(Vec::new()));

  let mut app = Router::new();
  app.get("/public", |_| async { "public" });
  app.scope(
    Record {
      label: "scoped",
      log: Arc::clone(&log),
    },
    |app| {
      app.get("/scoped", |_| async { "scoped" });
    },
  );

  let server = TestServer::spawn(app).await;

  let res = server.get("/public").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert!(
    log.lock().unwrap().is_empty(),
    "public route must be unscoped"
  );

  let res = server.get("/scoped").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(&*log.lock().unwrap(), &["scoped"]);
  log.lock().unwrap().clear();

  // Fallbacks are wrapped by router-wide `with`, never by `scope`.
  let res = server.get("/missing").await;
  assert_eq!(res.status(), hyper::StatusCode::NOT_FOUND);
  assert!(log.lock().unwrap().is_empty());

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn router_error_handler_is_isolated_per_router() {
  async fn boom() -> Result {
    Err(desirable::error_msg("boom"))
  }

  let mut a = Router::new().error_handler(|err| {
    Response::builder()
      .status(hyper::StatusCode::IM_A_TEAPOT)
      .text(format!("A:{}", err.status().as_u16()))
      .expect("static teapot response builds")
  });
  a.get("/boom", |_| boom());

  let mut b = Router::new();
  b.get("/boom", |_| boom());

  let server_a = TestServer::spawn(a).await;
  let res = server_a.get("/boom").await;
  assert_eq!(res.status(), hyper::StatusCode::IM_A_TEAPOT);
  assert_eq!(res.text(), "A:500");
  server_a.shutdown().await.unwrap();

  // The other router still uses the default policy: 5xx details hidden.
  let server_b = TestServer::spawn(b).await;
  let res = server_b.get("/boom").await;
  assert_eq!(res.status(), hyper::StatusCode::INTERNAL_SERVER_ERROR);
  assert_eq!(res.text(), "internal server error");
  server_b.shutdown().await.unwrap();
}

#[tokio::test]
async fn registration_methods_chain_on_a_mutable_router() {
  let mut app = Router::new();
  app
    .with(RequireKey)
    .get("/ping", |_| async { "pong" })
    .fallback(|_: Request| async { (hyper::StatusCode::NOT_FOUND, "custom 404") })
    .method_not_allowed(|_: Request| async {
      (hyper::StatusCode::METHOD_NOT_ALLOWED, "custom 405")
    });

  let server = TestServer::spawn(app).await;

  let res = server.get("/ping").await;
  assert_eq!(res.status(), hyper::StatusCode::UNAUTHORIZED);

  let res = server
    .request_with("GET", "/ping", &[("x-api-key", "secret")], None)
    .await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.text(), "pong");

  let res = server
    .request_with("GET", "/missing", &[("x-api-key", "secret")], None)
    .await;
  assert_eq!(res.status(), hyper::StatusCode::NOT_FOUND);
  assert_eq!(res.text(), "custom 404");

  let res = server
    .request_with("POST", "/ping", &[("x-api-key", "secret")], None)
    .await;
  assert_eq!(res.status(), hyper::StatusCode::METHOD_NOT_ALLOWED);
  assert_eq!(res.text(), "custom 405");

  server.shutdown().await.unwrap();
}
