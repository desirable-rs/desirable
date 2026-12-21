//! WebSocket lifecycle, control frames, metrics and test-client behavior.

#![cfg(feature = "websocket")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use desirable::test::TestServer;
use desirable::websocket::{
  CloseCode, CloseFrame, Message, WebSocketCloseReason, WebSocketMetrics,
};
use desirable::{RequestId, Router, WebSocketConn, WebSocketContext, WebSocketOptions};

async fn wait_for_context(observed: &Arc<Mutex<Option<WebSocketContext>>>) -> WebSocketContext {
  tokio::time::timeout(Duration::from_secs(5), async {
    loop {
      if let Some(context) = observed.lock().unwrap().clone() {
        break context;
      }
      tokio::time::sleep(Duration::from_millis(5)).await;
    }
  })
  .await
  .expect("WebSocket callback did not start")
}

#[tokio::test]
async fn context_carries_identity_request_ip_and_server_signals() {
  let observed = Arc::new(Mutex::new(None));
  let callback_seen = Arc::clone(&observed);
  let mut app = Router::new();
  app.with(RequestId).websocket_with_options(
    "/ws",
    WebSocketOptions::new(),
    move |mut conn: WebSocketConn| {
      let observed = Arc::clone(&callback_seen);
      async move {
        *observed.lock().unwrap() = Some(conn.context().clone());
        while conn.recv().await.is_some() {}
      }
    },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server
    .websocket_with("/ws", &[("x-request-id", "req-context-42")])
    .await;
  assert_eq!(client.status(), 101);

  let context = wait_for_context(&observed).await;
  assert_eq!(context.connection_id().len(), 32);
  assert!(
    context
      .connection_id()
      .chars()
      .all(|character| character.is_ascii_hexdigit())
  );
  assert_eq!(context.request_id(), Some("req-context-42"));
  assert_eq!(context.client_ip(), Some("127.0.0.1".parse().unwrap()));
  assert!(context.shutdown().is_some());
  assert!(context.is_ready());

  client.close().await.unwrap();
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn split_connection_runs_heartbeat_and_keeps_one_context() {
  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new().heartbeat_interval(Duration::from_millis(30)),
    |conn: WebSocketConn| async move {
      let (mut sender, mut receiver) = conn.split();
      assert_eq!(
        sender.context().connection_id(),
        receiver.context().connection_id()
      );
      sender
        .send_text(sender.context().connection_id().to_owned())
        .await
        .unwrap();
      while let Some(Ok(message)) = receiver.recv().await {
        if message.is_pong() {
          sender.send_text("heartbeat-ok").await.unwrap();
          break;
        }
      }
    },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server.websocket("/ws").await;
  let Message::Text(connection_id) = client.recv().await.unwrap().unwrap() else {
    panic!("expected connection id");
  };
  assert_eq!(connection_id.len(), 32);
  let Message::Ping(payload) = tokio::time::timeout(Duration::from_secs(2), client.recv())
    .await
    .expect("heartbeat timed out")
    .expect("connection ended")
    .expect("valid ping")
  else {
    panic!("expected automatic Ping");
  };
  assert!(payload.is_empty());
  client.send(Message::Pong(payload)).await.unwrap();
  assert_eq!(
    client.recv().await.unwrap().unwrap(),
    Message::text("heartbeat-ok")
  );
  client.close().await.unwrap();
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn idle_timeout_closes_with_policy_and_records_reason() {
  let metrics = WebSocketMetrics::new();
  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new()
      .idle_timeout(Duration::from_millis(60))
      .metrics(metrics.clone()),
    |mut conn: WebSocketConn| async move { while conn.recv().await.is_some() {} },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server.websocket("/ws").await;
  let close = tokio::time::timeout(Duration::from_secs(2), client.recv())
    .await
    .expect("idle close timed out")
    .expect("connection ended without a close frame")
    .expect("valid close");
  let Message::Close(Some(CloseFrame { code, reason })) = close else {
    panic!("expected idle close frame, got {close:?}");
  };
  assert_eq!(code, CloseCode::Policy);
  assert_eq!(reason.as_str(), "idle timeout");

  server.shutdown().await.unwrap();
  let snapshot = metrics.snapshot();
  assert_eq!(snapshot.connections_total, 1);
  assert_eq!(snapshot.active_connections, 0);
  assert_eq!(snapshot.idle_timeout_closes, 1);
}

#[tokio::test]
async fn server_drain_sends_going_away_and_completes_shutdown() {
  let metrics = WebSocketMetrics::new();
  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new().metrics(metrics.clone()),
    |conn: WebSocketConn| async move {
      let shutdown = conn.context().shutdown().unwrap();
      shutdown.cancelled().await;
      tokio::time::sleep(Duration::from_millis(40)).await;
    },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server.websocket("/ws").await;
  let shutdown = tokio::spawn(async move { server.shutdown().await.unwrap() });
  let close = tokio::time::timeout(Duration::from_secs(2), client.recv())
    .await
    .expect("drain close timed out")
    .expect("connection ended without a close frame")
    .expect("valid close");
  let Message::Close(Some(CloseFrame { code, reason })) = close else {
    panic!("expected drain close frame, got {close:?}");
  };
  assert_eq!(code, CloseCode::Away);
  assert_eq!(reason.as_str(), "server shutting down");
  shutdown.await.unwrap();

  let snapshot = metrics.snapshot();
  assert_eq!(snapshot.going_away_closes, 1);
  assert_eq!(snapshot.active_connections, 0);
}

#[tokio::test]
async fn readiness_flips_during_notice_before_going_away() {
  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new(),
    |mut conn: WebSocketConn| async move {
      let context = conn.context().clone();
      while context.is_ready() {
        tokio::time::sleep(Duration::from_millis(5)).await;
      }
      conn.send_text("unready").await.unwrap();
      let shutdown = context.shutdown().unwrap();
      shutdown.cancelled().await;
    },
  );

  let server = TestServer::spawn_with(app, |server| {
    server.drain_notice(Duration::from_millis(120))
  })
  .await;
  let mut client = server.websocket("/ws").await;
  let shutdown = tokio::spawn(async move { server.shutdown().await.unwrap() });

  assert_eq!(
    tokio::time::timeout(Duration::from_secs(2), client.recv())
      .await
      .expect("readiness event timed out")
      .expect("connection ended")
      .expect("valid readiness event"),
    Message::text("unready")
  );
  let close = tokio::time::timeout(Duration::from_secs(2), client.recv())
    .await
    .expect("drain close timed out")
    .expect("connection ended")
    .expect("valid close");
  assert!(matches!(
    close,
    Message::Close(Some(CloseFrame {
      code: CloseCode::Away,
      ..
    }))
  ));
  shutdown.await.unwrap();
}

#[tokio::test]
async fn shutdown_opt_out_can_send_a_custom_close_code() {
  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new().close_on_shutdown(false),
    |mut conn: WebSocketConn| async move {
      let shutdown = conn.context().shutdown().unwrap();
      tokio::select! {
        _ = shutdown.cancelled() => {
          conn
            .close_with(CloseCode::Normal, "manual drain")
            .await
            .unwrap();
        }
        _ = conn.recv() => {}
      }
    },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server.websocket("/ws").await;
  let shutdown = tokio::spawn(async move { server.shutdown().await.unwrap() });
  let close = tokio::time::timeout(Duration::from_secs(2), client.recv())
    .await
    .expect("manual drain timed out")
    .expect("connection ended without a close frame")
    .expect("valid close");
  let Message::Close(Some(CloseFrame { code, reason })) = close else {
    panic!("expected manual close frame, got {close:?}");
  };
  assert_eq!(code, CloseCode::Normal);
  assert_eq!(reason.as_str(), "manual drain");
  shutdown.await.unwrap();
}

#[tokio::test]
async fn explicit_ping_and_pong_round_trip() {
  let mut app = Router::new();
  app.websocket("/ws", |mut conn: WebSocketConn| async move {
    conn.ping("server-ping").await.unwrap();
    conn.pong("server-pong").await.unwrap();
    while let Some(Ok(message)) = conn.recv().await {
      if let Message::Pong(payload) = message
        && payload.as_ref() == b"client-pong"
      {
        conn.send_text("pong-seen").await.unwrap();
        break;
      }
    }
  });

  let server = TestServer::spawn(app).await;
  let mut client = server.websocket("/ws").await;
  assert_eq!(
    client.recv().await.unwrap().unwrap(),
    Message::Ping("server-ping".into())
  );
  assert_eq!(
    client.recv().await.unwrap().unwrap(),
    Message::Pong("server-pong".into())
  );
  client
    .send(Message::Pong("client-pong".into()))
    .await
    .unwrap();
  assert_eq!(
    client.recv().await.unwrap().unwrap(),
    Message::text("pong-seen")
  );
  client.close().await.unwrap();
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn repeated_and_drain_closes_keep_the_first_close_reason() {
  let metrics = WebSocketMetrics::new();
  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new().metrics(metrics.clone()),
    |mut conn: WebSocketConn| async move {
      conn
        .close_with(CloseCode::Normal, "first close")
        .await
        .unwrap();
      conn
        .close_with(CloseCode::Policy, "second close")
        .await
        .unwrap();
      conn.context().shutdown().unwrap().cancelled().await;
    },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server.websocket("/ws").await;
  let close = tokio::time::timeout(Duration::from_secs(2), client.recv())
    .await
    .expect("explicit close timed out")
    .expect("connection ended without a close frame")
    .expect("valid close");
  let Message::Close(Some(CloseFrame { code, reason })) = close else {
    panic!("expected explicit close frame, got {close:?}");
  };
  assert_eq!(code, CloseCode::Normal);
  assert_eq!(reason.as_str(), "first close");

  server.shutdown().await.unwrap();
  let snapshot = metrics.snapshot();
  assert_eq!(snapshot.normal_closes, 1);
  assert_eq!(snapshot.policy_closes, 0);
  assert_eq!(snapshot.going_away_closes, 0);
}

#[tokio::test]
async fn idle_timer_does_not_send_a_second_close() {
  let metrics = WebSocketMetrics::new();
  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new()
      .idle_timeout(Duration::from_millis(40))
      .metrics(metrics.clone()),
    |conn: WebSocketConn| async move {
      let (mut sender, mut receiver) = conn.split();
      let send_close = async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        sender
          .close_with(CloseCode::Normal, "manual close")
          .await
          .unwrap();
      };
      let receive = async move { while receiver.recv().await.is_some() {} };
      tokio::join!(send_close, receive);
    },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server.websocket("/ws").await;
  let close = tokio::time::timeout(Duration::from_secs(2), client.recv())
    .await
    .expect("manual close timed out")
    .expect("connection ended without a close frame")
    .expect("valid close");
  let Message::Close(Some(CloseFrame { code, reason })) = close else {
    panic!("expected manual close frame, got {close:?}");
  };
  assert_eq!(code, CloseCode::Normal);
  assert_eq!(reason.as_str(), "manual close");
  assert!(
    tokio::time::timeout(Duration::from_secs(2), client.recv())
      .await
      .expect("connection did not end after close")
      .is_none()
  );

  server.shutdown().await.unwrap();
  let snapshot = metrics.snapshot();
  assert_eq!(snapshot.normal_closes, 1);
  assert_eq!(snapshot.idle_timeout_closes, 0);
}

#[tokio::test]
async fn metrics_count_messages_bytes_duration_and_normal_close() {
  let metrics = WebSocketMetrics::new();
  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new().metrics(metrics.clone()),
    |mut conn: WebSocketConn| async move {
      while let Some(Ok(message)) = conn.recv().await {
        if message.is_close() {
          let _ = conn.close().await;
          break;
        }
        if let Message::Text(text) = message {
          conn.send_text(format!("echo:{text}")).await.unwrap();
        }
      }
    },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server.websocket("/ws").await;
  client.send_text("hello").await.unwrap();
  assert_eq!(
    client.recv().await.unwrap().unwrap(),
    Message::text("echo:hello")
  );
  client
    .close_with(CloseCode::Normal, "test complete")
    .await
    .unwrap();
  assert!(client.recv().await.unwrap().unwrap().is_close());
  server.shutdown().await.unwrap();

  let snapshot = metrics.snapshot();
  assert_eq!(snapshot.connections_total, 1);
  assert_eq!(snapshot.active_connections, 0);
  assert_eq!(snapshot.closed, 1);
  assert_eq!(snapshot.messages_in, 1);
  assert_eq!(snapshot.messages_out, 1);
  assert_eq!(snapshot.bytes_in, 5);
  assert_eq!(snapshot.bytes_out, 10);
  assert_eq!(snapshot.normal_closes, 1, "{snapshot:?}");
  assert!(snapshot.total_duration_us > 0);

  let text = metrics.render_prometheus();
  assert!(text.contains("desirable_websocket_connections_total 1"));
  assert!(text.contains("desirable_websocket_messages_total{direction=\"in\"} 1"));
  assert!(text.contains("desirable_websocket_closed_total{reason=\"normal\"} 1"));
  assert!(text.contains("desirable_websocket_connection_duration_seconds_total"));
  assert_eq!(WebSocketCloseReason::IdleTimeout.as_str(), "idle_timeout");
}

#[tokio::test]
async fn oversized_message_records_too_large_close_reason() {
  let metrics = WebSocketMetrics::new();
  let mut app = Router::new();
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new()
      .limits(desirable::WebSocketLimits::new().max_message_size(16))
      .metrics(metrics.clone()),
    |mut conn: WebSocketConn| async move { while conn.recv().await.is_some() {} },
  );

  let server = TestServer::spawn(app).await;
  let mut client = server.websocket("/ws").await;
  client.send_text("x".repeat(32)).await.unwrap();
  let close = client.recv().await.unwrap().unwrap();
  assert!(matches!(
    close,
    Message::Close(Some(CloseFrame {
      code: CloseCode::Size,
      ..
    }))
  ));
  server.shutdown().await.unwrap();
  let snapshot = metrics.snapshot();
  assert_eq!(snapshot.too_large_closes, 1);
  assert_eq!(snapshot.active_connections, 0);
}

#[tokio::test]
async fn http2_extended_connect_test_client_round_trips() {
  let mut app = Router::new();
  app.websocket("/ws", |mut conn: WebSocketConn| async move {
    while let Some(Ok(message)) = conn.recv().await {
      if let Message::Text(text) = message {
        conn.send_text(format!("h2:{text}")).await.unwrap();
      } else if message.is_close() {
        let _ = conn.close().await;
        break;
      }
    }
  });

  let server = TestServer::spawn(app).await;
  let mut client = server.websocket_h2("/ws").await;
  assert_eq!(client.status(), 200);
  client.send_text("hello").await.unwrap();
  assert_eq!(
    client.recv().await.unwrap().unwrap(),
    Message::text("h2:hello")
  );
  client.close().await.unwrap();
  server.shutdown().await.unwrap();
}
