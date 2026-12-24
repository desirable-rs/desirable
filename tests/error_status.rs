//! Status-carrying errors: `Error::with_status` through the default and
//! custom renderers, 5xx masking, and `Error::Any` display.

use desirable::http::StatusCode;
use desirable::test::TestClient;
use desirable::{Error, Request, Response, Result, Router};

async fn not_found_through_question_mark(_req: Request) -> Result {
  Err(Error::with_status(StatusCode::NOT_FOUND, "no such user"))?;
  Ok("unreachable".into())
}

#[tokio::test]
async fn default_renderer_keeps_the_message_for_4xx() {
  let mut app = Router::new();
  app.get("/conflict", |_| async {
    Err::<&'static str, Error>(Error::with_status(StatusCode::CONFLICT, "email taken"))
  });
  app.get("/users/:id", not_found_through_question_mark);

  let client = TestClient::new(app);
  let res = client.get("/conflict").await;
  assert_eq!(res.status(), StatusCode::CONFLICT);
  assert_eq!(res.text(), "email taken");

  let res = client.get("/users/7").await;
  assert_eq!(res.status(), StatusCode::NOT_FOUND);
  assert_eq!(res.text(), "no such user");
}

#[tokio::test]
async fn default_renderer_masks_5xx_messages() {
  let mut app = Router::new();
  app.get("/unavailable", |_| async {
    Err::<&'static str, Error>(Error::with_status(
      StatusCode::SERVICE_UNAVAILABLE,
      "db down at secret-host:5432",
    ))
  });
  let client = TestClient::new(app);
  let res = client.get("/unavailable").await;
  assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
  assert_eq!(res.text(), "internal server error");
}

#[tokio::test]
async fn router_error_handler_reads_status_and_message() {
  let mut app = Router::new().error_handler(|err| {
    Response::builder()
      .status(err.status())
      .json(serde_json::json!({
        "error": err.to_string(),
        "status": err.status().as_u16(),
      }))
      .unwrap()
  });
  app.get("/conflict", |_| async {
    Err::<&'static str, Error>(Error::with_status(StatusCode::CONFLICT, "email taken"))
  });
  app.get("/bad-gateway", |_| async {
    Err::<&'static str, Error>(Error::with_status(StatusCode::BAD_GATEWAY, "upstream"))
  });

  let client = TestClient::new(app);
  let res = client.get("/conflict").await;
  assert_eq!(res.status(), StatusCode::CONFLICT);
  assert_eq!(
    res.json::<serde_json::Value>(),
    serde_json::json!({ "error": "email taken", "status": 409 })
  );

  let res = client.get("/bad-gateway").await;
  assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
  assert_eq!(
    res.json::<serde_json::Value>(),
    serde_json::json!({ "error": "upstream", "status": 502 })
  );
}

#[test]
fn error_any_displays_the_inner_message() {
  let any = Error::Any(anyhow::anyhow!("disk full"));
  assert_eq!(any.to_string(), "disk full");
  assert_eq!(any.status(), StatusCode::INTERNAL_SERVER_ERROR);

  let conflict = Error::with_status(StatusCode::CONFLICT, "email taken");
  assert_eq!(conflict.to_string(), "email taken");
  assert_eq!(conflict.status(), StatusCode::CONFLICT);
  assert!(!conflict.is_server_error());

  let gateway = Error::with_status(StatusCode::BAD_GATEWAY, "upstream");
  assert_eq!(gateway.status(), StatusCode::BAD_GATEWAY);
  assert!(gateway.is_server_error());

  // Existing variants keep their display and status mapping.
  let msg = desirable::error_msg("boom");
  assert_eq!(msg.to_string(), "error msg \"boom\"");
  assert_eq!(msg.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

#[test]
fn explicit_status_and_response_round_trip() {
  let err = Error::with_status(StatusCode::CONFLICT, "taken");
  assert!(matches!(err,Error::Status{status:StatusCode::CONFLICT,message} if message=="taken"));
  let mut response = Response::from("ok");
  *response.as_inner_mut().status_mut() = StatusCode::CREATED;
  assert_eq!(response.as_inner().status(), StatusCode::CREATED);
  assert_eq!(
    Response::from(response.into_inner()).status(),
    StatusCode::CREATED
  );
}

#[tokio::test]
async fn nested_public_json_messages_preserve_status_and_hide_diagnostics() {
  use desirable::test::TestServer;

  let mut child = Router::new().error_handler(|err| {
    Response::builder()
      .status(err.status())
      .json(serde_json::json!({"error": err.public_message()}))
      .unwrap()
  });
  child.get("/items/:id", |req: Request| async move {
    let id = req.param::<u32>("id")?;
    match id {
      1 => Err(Error::with_status(StatusCode::CONFLICT, "already reserved")),
      2 => Err(Error::with_status(
        StatusCode::SERVICE_UNAVAILABLE,
        "private host",
      )),
      3 => panic!("private panic"),
      _ => Ok::<_, Error>("ok"),
    }
  });
  let mut app = Router::new();
  app.nest("/api", child);
  let server = TestServer::spawn(app).await;
  for (id, status, message) in [
    ("1", 409, "already reserved"),
    ("bad", 400, "bad request"),
    ("2", 503, "internal server error"),
    ("3", 500, "internal server error"),
  ] {
    let res = server.get(&format!("/api/items/{id}")).await;
    assert_eq!(res.status(), status);
    assert_eq!(
      res.json::<serde_json::Value>(),
      serde_json::json!({"error":message})
    );
  }
  assert_eq!(server.get("/api/items/4").await.text(), "ok");
  server.shutdown().await.unwrap();
}
