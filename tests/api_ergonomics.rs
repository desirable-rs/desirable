//! Additive API helpers for state, headers, composition, and test verbs.

use desirable::test::{TestClient, TestServer};
use desirable::{Error, Request, RequestId, Response, Router};

struct AppState(u32);
struct ChildState(&'static str);

#[tokio::test]
async fn mutable_state_and_error_renderer_apply_after_route_registration() {
  let mut app = Router::new();
  app.get("/state", |req: Request| async move {
    req
      .require_state::<AppState>()
      .map(|state| state.0.to_string())
  });
  app.get("/conflict", |_| async {
    Err::<&str, Error>(Error::with_status(
      desirable::http::StatusCode::CONFLICT,
      "already exists",
    ))
  });

  app.set_state(AppState(7)).set_error_handler(|err| {
    Response::builder()
      .status(err.status())
      .header_str("x-error-renderer", "local")
      .json(serde_json::json!({ "error": err.public_message() }))
      .unwrap()
  });

  let client = TestClient::new(app);
  assert_eq!(client.get("/state").await.text(), "7");

  let response = client.get("/conflict").await;
  assert_eq!(response.status(), 409);
  assert_eq!(response.header_str("x-error-renderer"), Some("local"));
  assert_eq!(
    response.json::<serde_json::Value>(),
    serde_json::json!({ "error": "already exists" })
  );
}

#[tokio::test]
async fn require_state_missing_renders_a_generic_internal_error() {
  let mut app = Router::new();
  app.get("/", |req: Request| async move {
    let _ = req.require_state::<AppState>()?;
    Ok::<_, Error>("unreachable")
  });

  let response = TestClient::new(app).get("/").await;
  assert_eq!(response.status(), 500);
  assert_eq!(response.text(), "internal server error");
}

#[tokio::test]
async fn request_header_and_request_id_helpers_borrow_without_extension_plumbing() {
  let mut app = Router::new();
  app.with(RequestId).get("/", |req: Request| async move {
    format!(
      "{}|{}",
      req.header_str("x-language").unwrap_or("none"),
      req.request_id().unwrap_or("none")
    )
  });

  let client = TestClient::new(app);
  let response = client
    .request_with(
      "GET",
      "/",
      &[("x-language", "zh"), ("x-request-id", "req-42")],
      None,
    )
    .await;
  assert_eq!(response.text(), "zh|req-42");
}

#[tokio::test]
async fn nest_with_keeps_child_fallbacks_state_errors_and_mount_params() {
  let mut app = Router::new();
  app.nest_with("/api/:version", |api| {
    api.set_state(ChildState("child"));
    api.set_error_handler(|err| {
      Response::builder()
        .status(err.status())
        .header_str("x-child", "yes")
        .json(serde_json::json!({ "error": err.public_message() }))
        .unwrap()
    });
    api.get("/state", |req: Request| async move {
      let version = req.param::<String>("version")?;
      let state = req.require_state::<ChildState>()?;
      Ok::<_, Error>(format!("{version}|{}", state.0))
    });
    api.get("/conflict", |_| async {
      Err::<&str, Error>(Error::with_status(
        desirable::http::StatusCode::CONFLICT,
        "child conflict",
      ))
    });
    api.fallback(|_| async { "child fallback" });
  });
  app.fallback(|_| async { "parent fallback" });

  let client = TestClient::new(app);
  assert_eq!(client.get("/api/v1/state").await.text(), "v1|child");
  assert_eq!(client.get("/api/v1/nope").await.text(), "child fallback");
  assert_eq!(client.get("/outside").await.text(), "parent fallback");

  let conflict = client.get("/api/v1/conflict").await;
  assert_eq!(conflict.status(), 409);
  assert_eq!(conflict.header_str("x-child"), Some("yes"));
  assert_eq!(
    conflict.json::<serde_json::Value>(),
    serde_json::json!({ "error": "child conflict" })
  );
}

async fn echo_method_and_body(mut req: Request) -> desirable::Result {
  let method = req.method().as_str().to_owned();
  let body: String = req.json().await?;
  Ok(format!("{method}:{body}").into())
}

async fn delete_method(req: Request) -> &'static str {
  assert_eq!(req.method(), "DELETE");
  "deleted"
}

async fn head_handler(_req: Request) -> &'static str {
  "ignored by HEAD"
}

fn verb_app() -> Router {
  let mut app = Router::new();
  app
    .put("/items/:id", echo_method_and_body)
    .patch("/items/:id", echo_method_and_body)
    .delete("/items/:id", delete_method)
    .head("/items/:id", head_handler);
  app
}

#[tokio::test]
async fn test_clients_expose_put_patch_delete_and_head_helpers() {
  let client = TestClient::new(verb_app());
  assert_eq!(client.put("/items/1", "\"one\"").await.text(), "PUT:one");
  assert_eq!(
    client.patch("/items/1", "\"two\"").await.text(),
    "PATCH:two"
  );
  assert_eq!(client.delete("/items/1").await.text(), "deleted");
  let head = client.head("/items/1").await;
  assert_eq!(head.status(), 200);
  assert!(head.bytes().is_empty());

  let server = TestServer::spawn(verb_app()).await;
  assert_eq!(server.put("/items/1", "\"one\"").await.text(), "PUT:one");
  assert_eq!(
    server.patch("/items/1", "\"two\"").await.text(),
    "PATCH:two"
  );
  assert_eq!(server.delete("/items/1").await.text(), "deleted");
  assert!(server.head("/items/1").await.bytes().is_empty());
  server.shutdown().await.unwrap();
}
