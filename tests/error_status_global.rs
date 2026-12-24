//! `set_error_handler` (the process-wide renderer) receives status-carrying
//! errors with their status and message. Its own test binary: the renderer is
//! installed once per process and would leak into unrelated tests.

use desirable::http::StatusCode;
use desirable::test::TestClient;
use desirable::{Error, Response, Router};

#[tokio::test]
async fn global_error_renderer_reads_with_status() {
  desirable::set_error_handler(|err| {
    Response::builder()
      .status(err.status())
      .json(serde_json::json!({
        "error": err.to_string(),
        "status": err.status().as_u16(),
      }))
      .unwrap()
  });

  let mut app = Router::new();
  app.get("/conflict", |_| async {
    Err::<&'static str, Error>(Error::with_status(StatusCode::CONFLICT, "email taken"))
  });
  let client = TestClient::new(app);
  let res = client.get("/conflict").await;
  assert_eq!(res.status(), StatusCode::CONFLICT);
  assert_eq!(
    res.json::<serde_json::Value>(),
    serde_json::json!({ "error": "email taken", "status": 409 })
  );

  // A later setter replaces the process-wide renderer; clearing restores
  // the default client-safe policy.
  desirable::set_error_handler(|err| Response::status_text(err.status(), "replaced"));
  let res = client.get("/conflict").await;
  assert_eq!(res.status(), StatusCode::CONFLICT);
  assert_eq!(res.text(), "replaced");

  desirable::clear_error_handler();
  let res = client.get("/conflict").await;
  assert_eq!(res.status(), StatusCode::CONFLICT);
  assert_eq!(res.text(), "email taken");
}
