//! WebSocket subprotocol negotiation, shared senders and send timeouts.

#![cfg(feature = "websocket")]

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use desirable::test::TestServer;
use desirable::websocket::{Message, WebSocketOptions};
use desirable::{Router, WebSocketConn, WebSocketError, WebSocketMetrics};
use tokio_tungstenite::tungstenite::Error as WsError;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

async fn wait_for<T: Clone>(slot: &Arc<Mutex<Option<T>>>) -> T {
  tokio::time::timeout(Duration::from_secs(5), async {
    loop {
      if let Some(value) = slot.lock().unwrap().clone() {
        break value;
      }
      tokio::time::sleep(Duration::from_millis(5)).await;
    }
  })
  .await
  .expect("timed out waiting for WebSocket callback")
}

async fn handshake_status(server: &TestServer, headers: &[(&str, &str)]) -> hyper::StatusCode {
  let stream = tokio::net::TcpStream::connect(server.addr()).await.unwrap();
  let mut request = format!("ws://{}/ws", server.addr())
    .into_client_request()
    .unwrap();
  for (name, value) in headers {
    request.headers_mut().append(
      hyper::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
      hyper::header::HeaderValue::from_str(value).unwrap(),
    );
  }
  match tokio_tungstenite::client_async(request, stream).await {
    Err(WsError::Http(response)) => response.status(),
    Err(error) => panic!("expected an HTTP handshake rejection, got {error}"),
    Ok(_) => panic!("expected the handshake to be rejected"),
  }
}

#[tokio::test]
async fn http1_selects_server_preferred_subprotocol_and_exposes_it_in_context() {
  let observed = Arc::new(Mutex::new(None));
  let callback_seen = Arc::clone(&observed);
  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new().subprotocols(["chat.v2", "chat.v1"]),
    move |mut conn: WebSocketConn| {
      let observed = Arc::clone(&callback_seen);
      async move {
        *observed.lock().unwrap() = Some(conn.context().protocol().map(str::to_owned));
        while conn.recv().await.is_some() {}
      }
    },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server
    .websocket_with("/ws", &[("sec-websocket-protocol", "chat.v1, chat.v2")])
    .await;
  assert_eq!(client.status(), 101);
  assert_eq!(client.protocol(), Some("chat.v2"));
  assert_eq!(wait_for(&observed).await, Some("chat.v2".to_string()));

  client.close().await.unwrap();
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn http2_extended_connect_selects_subprotocol() {
  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new().subprotocols(["im.v1"]),
    |mut conn: WebSocketConn| async move { while conn.recv().await.is_some() {} },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server
    .websocket_h2_with("/ws", &[("sec-websocket-protocol", "other, im.v1")])
    .await;
  assert_eq!(client.status(), 200);
  assert_eq!(client.protocol(), Some("im.v1"));

  client.close().await.unwrap();
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_and_malformed_subprotocol_offers_are_rejected() {
  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new().subprotocols(["chat.v1"]),
    |_conn: WebSocketConn| async {},
  );
  let server = TestServer::spawn(app).await;

  assert_eq!(
    handshake_status(&server, &[]).await,
    hyper::StatusCode::BAD_REQUEST
  );
  assert_eq!(
    handshake_status(&server, &[("sec-websocket-protocol", "chat v1")]).await,
    hyper::StatusCode::BAD_REQUEST
  );

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn cloned_senders_deliver_concurrently_on_one_connection() {
  let mut app = Router::new();
  app.websocket("/ws", |conn: WebSocketConn| async move {
    let (mut sender, mut receiver) = conn.split();
    let mut first = sender.clone();
    let mut second = sender.clone();
    let senders = async move {
      let (first, second) = tokio::join!(first.send_text("one"), second.send_text("two"));
      first.unwrap();
      second.unwrap();
    };
    let third = async move {
      sender.send_text("three").await.unwrap();
    };
    let receive = async move { while receiver.recv().await.is_some() {} };
    tokio::join!(senders, third, receive);
  });

  let server = TestServer::spawn(app).await;
  let mut client = server.websocket("/ws").await;
  let mut received = tokio::time::timeout(Duration::from_secs(2), async {
    let mut received = Vec::new();
    while received.len() < 3 {
      match client.recv().await.unwrap().unwrap() {
        Message::Text(text) => received.push(text.to_string()),
        other => panic!("expected text, got {other:?}"),
      }
    }
    received
  })
  .await
  .expect("cloned senders timed out");
  received.sort();
  assert_eq!(received, ["one", "three", "two"]);

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn send_timeout_wakes_receiver_and_records_abnormal_close() {
  let metrics = WebSocketMetrics::new();
  let observed = Arc::new(Mutex::new(None));
  let callback_seen = Arc::clone(&observed);
  let receiver_ended = Arc::new(AtomicBool::new(false));
  let callback_ended = Arc::clone(&receiver_ended);

  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new()
      .send_timeout(Duration::from_millis(50))
      .metrics(metrics.clone()),
    move |conn: WebSocketConn| {
      let observed = Arc::clone(&callback_seen);
      let receiver_ended = Arc::clone(&callback_ended);
      async move {
        let (mut sender, mut receiver) = conn.split();
        let payload = "x".repeat(8 * 1024 * 1024);
        let send = async move {
          loop {
            match sender.send_text(payload.clone()).await {
              Ok(()) => {}
              Err(WebSocketError::Io(error)) => {
                *observed.lock().unwrap() = Some(Ok(error.kind()));
                break;
              }
              Err(error) => {
                *observed.lock().unwrap() = Some(if error.is_timeout() {
                  Ok(io::ErrorKind::TimedOut)
                } else {
                  Err(error.to_string())
                });
                break;
              }
            }
          }
        };
        let receive = async move {
          let next = receiver.recv().await;
          receiver_ended.store(next.is_none(), Ordering::Release);
        };
        tokio::join!(send, receive);
      }
    },
  );

  let server = TestServer::spawn(app).await;
  let _client = server.websocket("/ws").await;
  let result = wait_for(&observed).await;
  assert_eq!(result, Ok(io::ErrorKind::TimedOut));
  assert!(receiver_ended.load(Ordering::Acquire));

  server.shutdown().await.unwrap();
  let snapshot = metrics.snapshot();
  assert_eq!(snapshot.active_connections, 0);
  assert_eq!(snapshot.closed, 1);
  assert_eq!(snapshot.abnormal_closes, 1);
  assert_eq!(metrics.send_timeouts(), 1);
  assert!(
    metrics
      .render_prometheus()
      .contains("desirable_websocket_send_timeouts_total 1")
  );
}
