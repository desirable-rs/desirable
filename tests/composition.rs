//! App composition: `Router::nest` sub-applications, chainable `merge`,
//! `Router::any`, and per-type state.

use desirable::http::StatusCode;
use desirable::test::{TestClient, TestServer};
use desirable::{Error, Middleware, Next, Request, Response, Result, Router, ServeDir};

struct RecordPath {
  header: &'static str,
}

#[async_trait::async_trait]
impl Middleware for RecordPath {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    let path = req.path().to_string();
    let mut response = next.run(req).await?;
    response.set_header(
      desirable::http::header::HeaderName::from_static(self.header),
      desirable::http::header::HeaderValue::from_str(&path).expect("path is visible ascii"),
    );
    Ok(response)
  }
}

struct Auth;

#[async_trait::async_trait]
impl Middleware for Auth {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    if req.header("x-api-key").is_some() {
      next.run(req).await
    } else {
      Ok(
        Response::builder()
          .status(StatusCode::UNAUTHORIZED)
          .text("sign in")?,
      )
    }
  }
}

async fn panicking(_req: Request) -> &'static str {
  panic!("nested boom");
}

struct SubState(u32);
struct ParentState(&'static str);
struct ChildOnly(&'static str);

fn header_text(res: &desirable::test::TestResponse, name: &str) -> Option<String> {
  res
    .header(name)
    .and_then(|value| value.to_str().ok())
    .map(str::to_string)
}

fn temp_dir(name: &str) -> std::path::PathBuf {
  let dir = std::env::temp_dir().join(format!(
    "desirable-composition-{name}-{}",
    std::process::id()
  ));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  dir
}

#[tokio::test]
async fn nest_serves_child_routes_under_the_prefix_with_boundaries() {
  let mut child = Router::new();
  child.get("/", |_| async { "child root" });
  child.get("/users", |_| async { "child users" });

  let mut app = Router::new();
  app.get("/", |_| async { "home" });
  app.get("/app-a/own", |_| async { "parent own" });
  app.nest("/app-a", child);

  let server = TestServer::spawn(app).await;
  assert_eq!(server.get("/").await.text(), "home");
  assert_eq!(server.get("/app-a/users").await.text(), "child users");
  assert_eq!(server.get("/app-a").await.text(), "child root");
  assert_eq!(server.get("/app-a/").await.text(), "child root");
  // Prefix matching is boundary-checked, not string-prefix.
  assert_eq!(server.get("/app-ab/users").await.status(), 404u16);
  assert_eq!(server.get("/application").await.status(), 404u16);
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn parent_routes_win_over_the_mount_for_matching_methods() {
  let mut child = Router::new();
  child.get("/own", |_| async { "child own" });
  child.post("/own", |_| async { "child post" });

  let mut app = Router::new();
  app.get("/app-a/own", |_| async { "parent own" });
  app.nest("/app-a", child);

  let client = TestClient::new(app);
  // The parent registered GET; the child's GET is shadowed.
  assert_eq!(client.get("/app-a/own").await.text(), "parent own");
  // The parent has no POST: the mount serves it.
  assert_eq!(client.post("/app-a/own", "x").await.text(), "child post");
}

#[tokio::test]
async fn nested_app_owns_404_and_405_inside_its_prefix() {
  let mut child = Router::new();
  child.get("/users", |_| async { "users" });
  child.fallback(|_| async { (StatusCode::NOT_FOUND, "child-404") });

  let mut app = Router::new();
  app.get("/parent-only", |_| async { "p" });
  app.nest("/app-a", child);

  let server = TestServer::spawn(app).await;

  // Inside the prefix: the child's fallback and the child's Allow.
  let res = server.get("/app-a/nope").await;
  assert_eq!(res.status(), 404u16);
  assert_eq!(res.text(), "child-404");

  let res = server.request_with("POST", "/app-a/users", &[], None).await;
  assert_eq!(res.status(), 405u16);
  assert_eq!(header_text(&res, "allow").as_deref(), Some("GET"));

  // Outside: the parent's fallbacks stay in charge.
  let res = server.get("/nope").await;
  assert_eq!(res.status(), 404u16);
  assert_eq!(res.text(), "not found");

  let res = server.request_with("POST", "/parent-only", &[], None).await;
  assert_eq!(res.status(), 405u16);
  assert_eq!(res.text(), "method not allowed");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn longest_mount_prefix_wins_regardless_of_order() {
  let mut api = Router::new();
  api.get("/thing", |_| async { "v1" });
  let mut v2 = Router::new();
  v2.get("/thing", |_| async { "v2" });

  let mut app = Router::new();
  // Shorter prefix registered first: the longer one must still win.
  app.nest("/api", api);
  app.nest("/api/v2", v2);

  let client = TestClient::new(app);
  assert_eq!(client.get("/api/thing").await.text(), "v1");
  assert_eq!(client.get("/api/v2/thing").await.text(), "v2");
}

#[tokio::test]
async fn nested_in_nested_keeps_relative_paths_and_query() {
  let mut leaf = Router::new();
  leaf.get("/info", |req: Request| async move {
    format!("{}+{}", req.path(), req.uri().query().unwrap_or(""))
  });

  let mut mid = Router::new();
  mid.nest("/leaf", leaf);

  let mut app = Router::new();
  app.nest("/v1", mid);

  let client = TestClient::new(app);
  let res = client.get("/v1/leaf/info?q=1&x=2").await;
  assert_eq!(res.text(), "/info+q=1&x=2");
  assert_eq!(client.get("/v1/leaf/info").await.text(), "/info+");
}

#[tokio::test]
async fn nested_spas_under_two_prefixes() {
  let dir_a = temp_dir("spa-a");
  let dir_b = temp_dir("spa-b");
  std::fs::write(dir_a.join("index.html"), "<h1>A</h1>").unwrap();
  std::fs::write(dir_b.join("index.html"), "<h1>B</h1>").unwrap();

  let mut app_a = Router::new();
  app_a.fallback(ServeDir::new(dir_a.clone()).fallback("index.html"));
  let mut app_b = Router::new();
  app_b.fallback(ServeDir::new(dir_b.clone()).fallback("index.html"));

  let mut app = Router::new();
  app.get("/", |_| async { "api home" });
  app.fallback(|_| async { "parent fallback" });
  app.nest("/app-a", app_a);
  app.nest("/app-b", app_b);

  let server = TestServer::spawn(app).await;
  assert_eq!(server.get("/app-a/deep/link").await.text(), "<h1>A</h1>");
  assert_eq!(server.get("/app-b/").await.text(), "<h1>B</h1>");
  assert_eq!(server.get("/other").await.text(), "parent fallback");
  // /application is not under /app-a: the parent's fallback answers.
  assert_eq!(server.get("/application").await.text(), "parent fallback");
  server.shutdown().await.unwrap();

  let _ = std::fs::remove_dir_all(&dir_a);
  let _ = std::fs::remove_dir_all(&dir_b);
}

#[tokio::test]
async fn nested_middleware_wraps_and_sees_original_path() {
  let mut child = Router::new();
  child.with(RecordPath {
    header: "x-child-path",
  });
  child.get("/users", |_| async { "users" });
  child.fallback(|_| async { (StatusCode::NOT_FOUND, "child 404") });

  let mut app = Router::new();
  app.with(RecordPath {
    header: "x-parent-path",
  });
  app.get("/plain", |_| async { "plain" });
  app.nest("/app-a", child);

  let server = TestServer::spawn(app).await;

  // Parent middleware wraps nested requests; the child sees the stripped path.
  let res = server.get("/app-a/users").await;
  assert_eq!(
    header_text(&res, "x-parent-path").as_deref(),
    Some("/app-a/users")
  );
  assert_eq!(header_text(&res, "x-child-path").as_deref(), Some("/users"));
  assert_eq!(res.text(), "users");

  // The child's 404 runs the child's middleware too.
  let res = server.get("/app-a/nope").await;
  assert_eq!(res.status(), 404u16);
  assert_eq!(header_text(&res, "x-child-path").as_deref(), Some("/nope"));
  assert_eq!(res.text(), "child 404");

  // Parent routes skip the child's middleware.
  let res = server.get("/plain").await;
  assert_eq!(header_text(&res, "x-child-path"), None);
  assert_eq!(
    header_text(&res, "x-parent-path").as_deref(),
    Some("/plain")
  );
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn nested_error_renderer_renders_child_errors_and_panics() {
  let mut child = Router::new().error_handler(|err| {
    Response::builder()
      .status(err.status())
      .text(format!("child:{}", err.status().as_u16()))
      .expect("static error response builds")
  });
  child.get("/fail", |_| async {
    Err::<&'static str, Error>(desirable::error_msg("boom"))
  });
  child.get("/conflict", |_| async {
    Err::<&'static str, Error>(Error::with_status(StatusCode::CONFLICT, "taken"))
  });
  child.get("/panic", panicking);

  let mut app = Router::new();
  app.get("/top-fail", |_| async {
    Err::<&'static str, Error>(desirable::error_msg("top boom"))
  });
  app.nest("/child", child);

  let server = TestServer::spawn(app).await;

  // Child handler error → child renderer.
  let res = server.get("/child/fail").await;
  assert_eq!(res.status(), 500u16);
  assert_eq!(res.text(), "child:500");

  // with_status through the child's renderer.
  let res = server.get("/child/conflict").await;
  assert_eq!(res.status(), 409u16);
  assert_eq!(res.text(), "child:409");

  // Child panic → child renderer, and the server keeps serving.
  let res = server.get("/child/panic").await;
  assert_eq!(res.status(), 500u16);
  assert_eq!(res.text(), "child:500");

  // Parent handler error → parent (default) renderer.
  let res = server.get("/top-fail").await;
  assert_eq!(res.status(), 500u16);
  assert_eq!(res.text(), "internal server error");

  assert_eq!(server.get("/child/fail").await.text(), "child:500");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn scope_wraps_a_mount_registered_inside_it() {
  let mut child = Router::new();
  child.get("/thing", |_| async { "thing" });

  let mut app = Router::new();
  app.get("/open", |_| async { "open" });
  app.scope(Auth, |app| {
    app.nest("/api", child);
  });

  let server = TestServer::spawn(app).await;
  assert_eq!(server.get("/open").await.status(), StatusCode::OK);
  assert_eq!(
    server.get("/api/thing").await.status(),
    StatusCode::UNAUTHORIZED
  );
  let res = server
    .request_with("GET", "/api/thing", &[("x-api-key", "k")], None)
    .await;
  assert_eq!(res.status(), StatusCode::OK);
  assert_eq!(res.text(), "thing");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn nested_head_falls_back_to_get() {
  let mut child = Router::new();
  child.get("/page", |_| async { "body" });
  let mut app = Router::new();
  app.nest("/app-a", child);

  let client = TestClient::new(app);
  let res = client.request_with("HEAD", "/app-a/page", &[], None).await;
  assert_eq!(res.status(), 200u16);
  assert_eq!(res.text(), "");
}

#[tokio::test]
async fn typed_state_coexists_and_replaces_same_type() {
  let mut app = Router::new()
    .with_state(SubState(1))
    .with_state(ParentState("parent"))
    .with_state(SubState(3));
  app.get("/both", |req: Request| async move {
    let sub = req.state::<SubState>().map(|s| s.0).unwrap_or(0);
    let parent = req.state::<ParentState>().map(|p| p.0).unwrap_or("-");
    format!("{sub}:{parent}")
  });

  let client = TestClient::new(app);
  assert_eq!(client.get("/both").await.text(), "3:parent");
}

#[tokio::test]
async fn merge_carries_target_state_and_is_chainable() {
  let mut sub = Router::new().with_state(SubState(7));
  sub.get("/sub", |req: Request| async move {
    format!("{}", req.state::<SubState>().map(|s| s.0).unwrap_or(0))
  });

  let mut app = Router::new().with_state(ParentState("parent"));
  app.merge(sub).get("/after", |req: Request| async move {
    let sub = req.state::<SubState>().map(|s| s.0).unwrap_or(0);
    let parent = req.state::<ParentState>().map(|p| p.0).unwrap_or("-");
    format!("{sub}:{parent}")
  });

  let server = TestServer::spawn(app).await;
  assert_eq!(server.get("/sub").await.text(), "7");
  assert_eq!(server.get("/after").await.text(), "7:parent");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn merge_keeps_parent_state_on_type_conflict() {
  let mut sub = Router::new().with_state(SubState(7));
  sub.get("/sub", |req: Request| async move {
    format!("{}", req.state::<SubState>().map(|s| s.0).unwrap_or(0))
  });
  let mut app = Router::new().with_state(SubState(1));
  app.merge(sub);

  let client = TestClient::new(app);
  assert_eq!(client.get("/sub").await.text(), "1");
}

#[tokio::test]
async fn nest_child_state_overrides_and_parent_types_stay_visible() {
  let mut child = Router::new()
    .with_state(SubState(2))
    .with_state(ChildOnly("child"));
  child.get("/state", |req: Request| async move {
    format!(
      "{}:{}:{}",
      req.state::<SubState>().map(|s| s.0).unwrap_or(0),
      req.state::<ParentState>().map(|p| p.0).unwrap_or("-"),
      req.state::<ChildOnly>().map(|c| c.0).unwrap_or("-"),
    )
  });

  let mut app = Router::new()
    .with_state(SubState(1))
    .with_state(ParentState("parent"));
  app.nest("/child", child);

  let client = TestClient::new(app);
  assert_eq!(client.get("/child/state").await.text(), "2:parent:child");
}

#[tokio::test]
async fn typed_state_survives_other_registrations() {
  let mut app = Router::new().with_state(SubState(9)).with_state("other");
  app.get("/legacy", |req: Request| async move {
    format!("{}", req.state::<SubState>().map(|s| s.0).unwrap_or(0))
  });

  let client = TestClient::new(app);
  assert_eq!(client.get("/legacy").await.text(), "9");
}

#[tokio::test]
async fn any_serves_every_standard_method() {
  let mut app = Router::new();
  app.any("/hook", |req: Request| async move {
    format!("{}", req.method())
  });
  let server = TestServer::spawn(app).await;

  for method in ["GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE"] {
    let res = server.request_with(method, "/hook", &[], None).await;
    assert_eq!(res.status(), 200u16, "method {method}");
    assert_eq!(res.text(), method, "method {method}");
  }

  // HEAD: same status, no body (hyper strips the body for HEAD).
  let res = server.request_with("HEAD", "/hook", &[], None).await;
  assert_eq!(res.status(), 200u16);
  assert_eq!(res.text(), "");

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn any_honors_prefix_and_params() {
  let mut api = Router::new().prefix("/api");
  api.any("/items/:id", |req: Request| async move {
    let id = req.param::<u32>("id").unwrap();
    format!("{}:{id}", req.method())
  });
  let mut app = Router::new();
  app.nest("/v1", api);

  let client = TestClient::new(app);
  let res = client
    .request_with("PATCH", "/v1/api/items/7", &[], None)
    .await;
  assert_eq!(res.text(), "PATCH:7");
  let res = client
    .request_with("DELETE", "/v1/api/items/7", &[], None)
    .await;
  assert_eq!(res.text(), "DELETE:7");
}

#[tokio::test]
async fn merge_carries_nested_mounts_and_their_middleware_scope() {
  let mut inner = Router::new();
  inner.get("/thing", |_| async { "inner thing" });

  let mut sub = Router::new();
  sub.with(RecordPath {
    header: "x-sub-path",
  });
  sub.nest("/inner", inner);

  let mut app = Router::new();
  app.with(RecordPath {
    header: "x-parent-path",
  });
  app.merge(sub);

  let client = TestClient::new(app);
  let res = client.get("/inner/thing").await;
  // The nested mount survived the merge: the sub-router's middleware scope
  // wraps it, and the parent's middleware wraps everything.
  assert_eq!(
    header_text(&res, "x-parent-path").as_deref(),
    Some("/inner/thing")
  );
  assert_eq!(
    header_text(&res, "x-sub-path").as_deref(),
    Some("/inner/thing")
  );
  assert_eq!(res.text(), "inner thing");
}

#[tokio::test]
async fn root_mount_handles_unmatched_paths() {
  let mut child = Router::new();
  child.get("/", |_| async { "child home" });
  child.fallback(|_| async { (StatusCode::NOT_FOUND, "child-404") });

  let mut app = Router::new();
  app.get("/parent", |_| async { "parent" });
  app.nest("/", child);

  let client = TestClient::new(app);
  // The parent's own route still wins...
  assert_eq!(client.get("/parent").await.text(), "parent");
  // ...everything else belongs to the root-mounted child.
  assert_eq!(client.get("/").await.text(), "child home");
  let res = client.get("/anything/else").await;
  assert_eq!(res.status(), 404u16);
  assert_eq!(res.text(), "child-404");
}

#[tokio::test]
async fn mount_prefix_is_normalized() {
  let mut child = Router::new();
  child.get("/x", |_| async { "x" });
  let mut app = Router::new();
  app.nest("app-a/", child); // no leading slash, trailing slash

  let client = TestClient::new(app);
  assert_eq!(client.get("/app-a/x").await.text(), "x");
}

#[tokio::test]
async fn nested_exact_mount_path_preserves_query() {
  let mut child = Router::new();
  child.get("/", |req: Request| async move {
    format!("{}+{}", req.path(), req.uri().query().unwrap_or(""))
  });
  let mut app = Router::new();
  app.nest("/app-a", child);

  let client = TestClient::new(app);
  assert_eq!(client.get("/app-a?x=1").await.text(), "/+x=1");
  assert_eq!(client.get("/app-a/?x=1").await.text(), "/+x=1");
}

struct Failing;

#[async_trait::async_trait]
impl Middleware for Failing {
  async fn handle(&self, _req: Request, _next: Next<'_>) -> Result {
    Err(Error::with_status(
      StatusCode::FORBIDDEN,
      "blocked by child middleware",
    ))
  }
}

#[tokio::test]
async fn child_middleware_error_renders_through_child_renderer() {
  let mut child = Router::new();
  child.with(Failing);
  child.get("/x", |_| async { "never" });

  let mut app = Router::new();
  app.nest("/child", child);

  let client = TestClient::new(app);
  let res = client.get("/child/x").await;
  assert_eq!(res.status(), StatusCode::FORBIDDEN);
  assert_eq!(res.text(), "blocked by child middleware");
}

#[cfg(feature = "websocket")]
#[tokio::test]
async fn nested_websocket_route_upgrades_inside_the_prefix() {
  use desirable::WebSocketConn;
  use desirable::websocket::Message;
  use futures_util::{SinkExt as _, StreamExt as _};

  let mut child = Router::new();
  child.websocket("/ws", |mut conn: WebSocketConn| async move {
    while let Some(Ok(message)) = conn.recv().await {
      if let Message::Text(text) = message {
        let _ = conn.send_text(format!("echo:{text}")).await;
      }
    }
  });
  let mut app = Router::new();
  app.nest("/app-a", child);

  let server = TestServer::spawn(app).await;
  let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/app-a/ws", server.addr()))
    .await
    .unwrap();
  ws.send(Message::Text("hi".into())).await.unwrap();
  let reply = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
    .await
    .expect("the echo must arrive")
    .expect("the stream must stay open")
    .expect("a valid message");
  match reply {
    Message::Text(text) => assert_eq!(text.as_str(), "echo:hi"),
    other => panic!("expected a text echo, got {other:?}"),
  }
  drop(ws);
  tokio::time::timeout(std::time::Duration::from_secs(5), server.shutdown())
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn parameterized_mount_passes_captures_to_child_handlers() {
  let mut settings = Router::new();
  settings.get("/theme", |req: Request| async move {
    format!("theme for {}", req.param::<String>("id").unwrap())
  });

  let mut tenants = Router::new();
  tenants.get("/users/:uid", |req: Request| async move {
    format!(
      "tenant={} user={}",
      req.param::<String>("id").unwrap(),
      req.param::<String>("uid").unwrap()
    )
  });
  tenants.get("/", |req: Request| async move {
    format!("tenant-root={}", req.param::<String>("id").unwrap())
  });
  tenants.fallback(|req: Request| async move {
    (
      StatusCode::NOT_FOUND,
      format!("no route for tenant {}", req.param::<String>("id").unwrap()),
    )
  });
  tenants.nest("/settings", settings);

  let mut app = Router::new();
  app.nest("/tenants/:id", tenants);

  let client = TestClient::new(app);
  assert_eq!(
    client.get("/tenants/42/users/7").await.text(),
    "tenant=42 user=7"
  );
  assert_eq!(client.get("/tenants/abc").await.text(), "tenant-root=abc");
  // A longer mount pattern inside the child still sees the outer capture.
  assert_eq!(
    client.get("/tenants/5/settings/theme").await.text(),
    "theme for 5"
  );
  // The child's fallback sees the mount capture too.
  let res = client.get("/tenants/xyz/missing").await;
  assert_eq!(res.status(), 404u16);
  assert_eq!(res.text(), "no route for tenant xyz");
  // `:id` never matches an empty segment.
  let res = client.get("/tenants//users").await;
  assert_eq!(res.text(), "not found");
}

#[tokio::test]
async fn child_route_params_override_mount_params_of_the_same_name() {
  let mut child = Router::new();
  child.get("/items/:id", |req: Request| async move {
    format!("id={}", req.param::<String>("id").unwrap())
  });
  let mut app = Router::new();
  app.nest("/tenants/:id", child);

  let client = TestClient::new(app);
  // The child route's `:id` (the item) wins over the mount's `:id` (the
  // tenant).
  assert_eq!(
    client.get("/tenants/ten1/items/item9").await.text(),
    "id=item9"
  );
}

#[tokio::test]
async fn mount_specificity_longest_then_literal_then_registration() {
  let mut one = Router::new();
  one.get("/", |_| async { "api-root" });
  let mut versioned = Router::new();
  versioned.get("/thing", |req: Request| async move {
    format!("versioned:{}", req.param::<String>("version").unwrap())
  });
  let mut literal = Router::new();
  literal.get("/thing", |_| async { "literal-v1" });

  let mut app = Router::new();
  app.nest("/api", one);
  app.nest("/api/:version", versioned);
  app.nest("/api/v1", literal); // same length as `/api/:version`, all literal

  let client = TestClient::new(app);
  // Equal length: the literal mount beats the parameterized one.
  assert_eq!(client.get("/api/v1/thing").await.text(), "literal-v1");
  // The parameterized mount still serves other versions.
  assert_eq!(client.get("/api/v2/thing").await.text(), "versioned:v2");
  // A single segment can only match the shorter mount.
  assert_eq!(client.get("/api").await.text(), "api-root");
}

#[test]
fn routes_include_merged_and_mounted_templates() {
  let mut child = Router::new().prefix("/api");
  child.get("/items/:id", |_| async { "item" });
  let mut group = Router::new();
  group.nest("/tenant/:org", child);
  let mut app = Router::new();
  app.merge(group);
  assert_eq!(
    app.routes().collect::<Vec<_>>(),
    vec![(
      &hyper::Method::GET,
      "/tenant/:org/api/items/:id".to_string()
    )]
  );
}
