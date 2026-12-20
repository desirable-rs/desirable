//! WebSocket limits: an oversized message closes the connection with
//! `1009 Message Too Big`, and the default limits leave normal traffic alone.

#![cfg(feature = "websocket")]

use desirable::test::TestServer;
use desirable::websocket::{CloseCode, CloseFrame, Message};
use desirable::{Router, WebSocketConn, WebSocketLimits};
use futures_util::{SinkExt as _, StreamExt as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio_tungstenite::tungstenite::error::Error as WsError;

/// A payload comfortably above the 1 KiB limit used in this suite.
const BIG: usize = 4096;

#[tokio::test]
async fn oversized_message_closes_the_connection_with_1009() {
  let handler_saw_capacity = Arc::new(AtomicBool::new(false));

  let mut app = Router::new();
  let metrics = desirable::Metrics::new().with_route_metrics();
  app.with(metrics.clone());
  let flag = Arc::clone(&handler_saw_capacity);
  app.websocket_with(
    "/ws",
    WebSocketLimits::new().max_message_size(1024),
    move |mut conn: WebSocketConn| {
      let flag = Arc::clone(&flag);
      async move {
        while let Some(result) = conn.recv().await {
          match result {
            Ok(msg) => {
              let _ = conn.send(msg).await;
            }
            Err(err) => {
              flag.store(matches!(err, WsError::Capacity(_)), Ordering::SeqCst);
              break;
            }
          }
        }
      }
    },
  );

  let server = TestServer::spawn(app).await;
  let (mut ws, _response) = tokio_tungstenite::connect_async(format!("ws://{}/ws", server.addr()))
    .await
    .unwrap();
  assert_eq!(metrics.route_snapshots()[0].responses, [1, 0, 0, 0, 0]);
  assert_eq!(metrics.snapshot().server_errors, 0);
  ws.send(Message::Text("x".repeat(BIG).into()))
    .await
    .unwrap();

  let next = tokio::time::timeout(Duration::from_secs(5), ws.next())
    .await
    .expect("the server must react to the oversized message")
    .expect("the stream must not end without a close frame");
  match next {
    Ok(Message::Close(Some(CloseFrame { code, reason }))) => {
      assert_eq!(code, CloseCode::Size, "reason: {reason}");
    }
    other => panic!("expected a 1009 close frame, got {other:?}"),
  }
  assert!(
    handler_saw_capacity.load(Ordering::SeqCst),
    "the handler must see the capacity error"
  );

  tokio::time::timeout(Duration::from_secs(5), server.shutdown())
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn default_limits_leave_normal_traffic_alone() {
  let mut app = Router::new();
  app.websocket("/ws", |mut conn: WebSocketConn| async move {
    while let Some(Ok(msg)) = conn.recv().await {
      if conn.send(msg).await.is_err() {
        break;
      }
    }
  });

  let server = TestServer::spawn(app).await;
  let (mut ws, _response) = tokio_tungstenite::connect_async(format!("ws://{}/ws", server.addr()))
    .await
    .unwrap();
  let text = "x".repeat(BIG);
  ws.send(Message::Text(text.clone().into())).await.unwrap();
  let echoed = tokio::time::timeout(Duration::from_secs(5), ws.next())
    .await
    .unwrap()
    .unwrap()
    .unwrap();
  assert_eq!(echoed, Message::Text(text.into()));

  // Close the client first: the server's drain waits for live sessions.
  drop(ws);
  tokio::time::timeout(Duration::from_secs(5), server.shutdown())
    .await
    .unwrap()
    .unwrap();
}
