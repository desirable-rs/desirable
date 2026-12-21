//! Bounded WebSocket outbound queues and non-blocking delivery.

#![cfg(feature = "websocket")]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use desirable::test::TestServer;
use desirable::websocket::{CloseCode, CloseFrame, Message, WebSocketOptions};
use desirable::{Router, WebSocketConn, WebSocketMetrics, WebSocketSender, WebSocketTrySendError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrySendOutcome {
  Full(usize),
  Closed(usize),
}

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
  .expect("timed out waiting for WebSocket queue event")
}

async fn wait_for_flag(flag: &Arc<AtomicBool>) {
  tokio::time::timeout(Duration::from_secs(5), async {
    while !flag.load(Ordering::Acquire) {
      tokio::time::sleep(Duration::from_millis(5)).await;
    }
  })
  .await
  .expect("timed out waiting for WebSocket callback");
}

async fn wait_for_senders(
  senders: &Arc<Mutex<Vec<WebSocketSender>>>,
  expected: usize,
) -> Vec<WebSocketSender> {
  tokio::time::timeout(Duration::from_secs(5), async {
    loop {
      let current = senders.lock().unwrap().clone();
      if current.len() >= expected {
        break current;
      }
      tokio::time::sleep(Duration::from_millis(5)).await;
    }
  })
  .await
  .expect("timed out waiting for WebSocket connections")
}

#[tokio::test]
async fn try_send_preserves_fifo_and_records_writer_accounting() {
  let metrics = WebSocketMetrics::new();
  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new()
      .outbound_queue_capacity(8)
      .metrics(metrics.clone()),
    |conn: WebSocketConn| async move {
      let (sender, mut receiver) = conn.split();
      sender.try_send_text("one").unwrap();
      sender.try_send_text("two").unwrap();
      sender.try_send_text("three").unwrap();
      while receiver.recv().await.is_some() {}
    },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server.websocket("/ws").await;
  assert_eq!(client.recv().await.unwrap().unwrap(), Message::text("one"));
  assert_eq!(client.recv().await.unwrap().unwrap(), Message::text("two"));
  assert_eq!(
    client.recv().await.unwrap().unwrap(),
    Message::text("three")
  );

  client.close().await.unwrap();
  server.shutdown().await.unwrap();
  let snapshot = metrics.snapshot();
  assert_eq!(snapshot.messages_out, 3);
  assert_eq!(snapshot.bytes_out, 11);
  assert_eq!(snapshot.abnormal_closes, 0);
}

#[tokio::test]
async fn full_queue_returns_message_and_records_slow_writer_timeout() {
  let metrics = WebSocketMetrics::new();
  let observed = Arc::new(Mutex::new(None));
  let callback_seen = Arc::clone(&observed);
  let done = Arc::new(AtomicBool::new(false));
  let callback_done = Arc::clone(&done);

  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new()
      .outbound_queue_capacity(1)
      .send_timeout(Duration::from_millis(80))
      .metrics(metrics.clone()),
    move |mut conn: WebSocketConn| {
      let observed = Arc::clone(&callback_seen);
      let done = Arc::clone(&callback_done);
      async move {
        let payload = "x".repeat(8 * 1024 * 1024);
        for _ in 0..16 {
          match conn.try_send_text(payload.clone()) {
            Ok(()) => {}
            Err(WebSocketTrySendError::Full(message)) => {
              *observed.lock().unwrap() = Some(TrySendOutcome::Full(message.len()));
              break;
            }
            Err(WebSocketTrySendError::Closed(message)) => {
              *observed.lock().unwrap() = Some(TrySendOutcome::Closed(message.len()));
              break;
            }
            Err(_) => unreachable!("non-exhaustive error from this crate"),
          }
        }
        let _ = conn.recv().await;
        done.store(true, Ordering::Release);
      }
    },
  );

  let server = TestServer::spawn(app).await;
  let _client = server.websocket("/ws").await;
  assert_eq!(
    wait_for(&observed).await,
    TrySendOutcome::Full(8 * 1024 * 1024)
  );
  wait_for_flag(&done).await;

  server.shutdown().await.unwrap();
  let snapshot = metrics.snapshot();
  assert_eq!(snapshot.active_connections, 0);
  assert_eq!(snapshot.abnormal_closes, 1);
  assert_eq!(metrics.send_timeouts(), 1);
  assert!(metrics.outbound_queue_full() >= 1);
  assert!(
    metrics
      .render_prometheus()
      .contains("desirable_websocket_outbound_queue_full_total")
  );
}

#[tokio::test]
async fn try_send_after_close_returns_the_message_as_closed() {
  let closed = Arc::new(AtomicBool::new(false));
  let callback_seen = Arc::clone(&closed);

  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new().outbound_queue_capacity(4),
    move |conn: WebSocketConn| {
      let closed = Arc::clone(&callback_seen);
      async move {
        let (mut sender, _receiver) = conn.split();
        sender
          .close_with(CloseCode::Normal, "test complete")
          .await
          .unwrap();
        let rejected = matches!(
          sender.try_send_text("late"),
          Err(WebSocketTrySendError::Closed(Message::Text(text))) if text.as_str() == "late"
        );
        closed.store(rejected, Ordering::Release);
      }
    },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server.websocket("/ws").await;
  let close = client.recv().await.unwrap().unwrap();
  assert!(matches!(
    close,
    Message::Close(Some(CloseFrame {
      code: CloseCode::Normal,
      ..
    }))
  ));
  wait_for_flag(&closed).await;
  assert!(closed.load(Ordering::Acquire));
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn broadcast_enqueues_independently_for_each_connection() {
  struct Hub(Arc<Mutex<Vec<WebSocketSender>>>);

  let senders = Arc::new(Mutex::new(Vec::new()));
  let mut app = Router::new();
  app.set_state(Hub(Arc::clone(&senders)));
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new().outbound_queue_capacity(4),
    |conn: WebSocketConn| async move {
      let hub = conn.context().state::<Hub>().unwrap();
      let (sender, mut receiver) = conn.split();
      hub.0.lock().unwrap().push(sender);
      while receiver.recv().await.is_some() {}
    },
  );

  let server = TestServer::spawn(app).await;
  let mut first = server.websocket("/ws").await;
  wait_for_senders(&senders, 1).await;
  let mut second = server.websocket("/ws").await;
  let targets = wait_for_senders(&senders, 2).await;

  for sender in &targets {
    sender.try_send_text("broadcast").unwrap();
  }
  assert_eq!(
    first.recv().await.unwrap().unwrap(),
    Message::text("broadcast")
  );
  assert_eq!(
    second.recv().await.unwrap().unwrap(),
    Message::text("broadcast")
  );

  first.close().await.unwrap();
  second.close().await.unwrap();
  senders.lock().unwrap().clear();
  server.shutdown().await.unwrap();
}
