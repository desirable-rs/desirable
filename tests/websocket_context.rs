//! Handshake metadata, router state and captured extensions on WebSocket
//! connections.

#![cfg(feature = "websocket")]

use std::time::Duration;

use desirable::test::TestServer;
use desirable::websocket::Message;
use desirable::{Middleware, Next, Request, Result, Router, WebSocketConn, WebSocketOptions};

#[derive(Clone)]
struct CurrentUser(&'static str);

#[derive(Clone)]
struct Uncaptured;

struct Label(&'static str);
struct ParentOnly(&'static str);
struct Hub(&'static str);

struct Authenticate;

#[async_trait::async_trait]
impl Middleware for Authenticate {
  async fn handle(&self, mut req: Request, next: Next<'_>) -> Result {
    req.extensions_mut().insert(CurrentUser("alice"));
    req.extensions_mut().insert(Uncaptured);
    next.run(req).await
  }
}

#[tokio::test]
async fn nested_handshake_preserves_params_headers_state_and_captured_identity() {
  let mut child = Router::new();
  child.set_state(Label("child"));
  child.set_state(Hub("hub-1"));
  child.websocket_with_options(
    "/rooms/:room/ws",
    WebSocketOptions::new().capture_extension::<CurrentUser>(),
    |mut conn: WebSocketConn| async move {
      let context = conn.context().clone();
      assert_eq!(context.params().len(), 2);
      assert_eq!(context.param("tenant"), Some("acme"));
      assert_eq!(context.param("room"), Some("general"));
      assert_eq!(
        context.state::<Label>().as_deref().map(|v| v.0),
        Some("child")
      );
      assert_eq!(
        context.state::<ParentOnly>().as_deref().map(|v| v.0),
        Some("parent-state")
      );
      assert_eq!(
        context.extension::<CurrentUser>().map(|user| user.0),
        Some("alice")
      );
      assert!(context.extension::<Uncaptured>().is_none());

      let summary = format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}",
        context.method(),
        context.path(),
        context.param("tenant").unwrap(),
        context.param("room").unwrap(),
        context.query().unwrap(),
        context.header_str("x-client").unwrap(),
        context.extension::<CurrentUser>().unwrap().0,
        context.state::<Label>().unwrap().0,
        context.state::<Hub>().unwrap().0,
      );
      conn.send_text(summary).await.unwrap();
      while conn.recv().await.is_some() {}
    },
  );

  let mut app = Router::new();
  app.set_state(Label("parent"));
  app.set_state(ParentOnly("parent-state"));
  app.with(Authenticate);
  app.nest("/tenant/:tenant", child);

  let server = TestServer::spawn(app).await;
  let mut client = server
    .websocket_with(
      "/tenant/acme/rooms/general/ws?token=abc",
      &[("x-client", "mobile")],
    )
    .await;
  assert_eq!(
    client.recv().await.unwrap().unwrap(),
    Message::text("GET|/rooms/general/ws|acme|general|token=abc|mobile|alice|child|hub-1")
  );

  client.close().await.unwrap();
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn http2_context_preserves_connect_method_query_headers_and_debug_safety() {
  let mut app = Router::new();
  app.with(Authenticate);
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new().capture_extension::<CurrentUser>(),
    |mut conn: WebSocketConn| async move {
      let context = conn.context().clone();
      let debug = format!("{context:?}");
      assert!(debug.contains("path: \"/ws\""));
      assert!(!debug.contains("secret-token"));
      assert!(!debug.contains("alice"));

      let summary = format!(
        "{}|{}|{}|{}",
        context.method(),
        context.query().unwrap(),
        context.header_str("x-client").unwrap(),
        context.extension::<CurrentUser>().unwrap().0,
      );
      conn.send_text(summary).await.unwrap();
      while conn.recv().await.is_some() {}
    },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server
    .websocket_h2_with(
      "/ws?mode=im",
      &[("x-client", "h2"), ("authorization", "Bearer secret-token")],
    )
    .await;
  let response = tokio::time::timeout(Duration::from_secs(2), client.recv())
    .await
    .expect("HTTP/2 WebSocket context timed out")
    .expect("connection ended")
    .expect("valid message");
  assert_eq!(response, Message::text("CONNECT|mode=im|h2|alice"));

  client.close().await.unwrap();
  server.shutdown().await.unwrap();
}
