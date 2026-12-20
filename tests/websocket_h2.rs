//! Extended CONNECT and split I/O over real connections.
#![cfg(feature = "websocket")]

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use hyper::{Method, Request, StatusCode, Version, ext::Protocol};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio_tungstenite::{WebSocketStream, tungstenite::protocol::Role};

use desirable::websocket::{CloseCode, Message};
use desirable::{Body, Router, WebSocketConn, WebSocketLimits, test::TestServer};

async fn split_echo(conn: WebSocketConn) {
  let (mut writer, mut reader) = conn.split();
  let (tx, mut rx) = tokio::sync::mpsc::channel(2);
  let receive = async move {
    while let Some(Ok(frame)) = reader.recv().await {
      if frame.is_close() {
        break;
      }
      if (frame.is_text() || frame.is_binary()) && tx.send(frame).await.is_err() {
        break;
      }
    }
  };
  let send = async move {
    writer.send_text("ready").await.unwrap();
    while let Some(frame) = rx.recv().await {
      if writer.send(frame).await.is_err() {
        break;
      }
    }
  };
  tokio::join!(biased;receive,send);
}

#[tokio::test]
async fn extended_connect_negotiates_settings_and_exchanges_websocket_frames() {
  tokio::time::timeout(Duration::from_secs(8), async {
    let mut app = Router::new();
    app
      .get("/", |_| async { "ok" })
      .websocket("/ws", split_echo);
    let server = TestServer::spawn(app).await;
    let io = TokioIo::new(tokio::net::TcpStream::connect(server.addr()).await.unwrap());
    let (mut client, mut conn) =
      hyper::client::conn::http2::handshake::<_, _, Body>(TokioExecutor::new(), io)
        .await
        .unwrap();
    // A completed normal request guarantees receipt of the peer's SETTINGS.
    let warmup = Request::get(server.url("/"))
      .version(Version::HTTP_2)
      .body(Body::empty())
      .unwrap();
    tokio::select! {
      r=client.send_request(warmup)=>assert_eq!(r.unwrap().status(),200),
      end=&mut conn=>panic!("connection ended {end:?}"),
    }
    assert!(conn.is_extended_connect_protocol_enabled());
    let driver = tokio::spawn(conn);
    for (protocol, version) in [("other", "13"), ("websocket", "12"), ("websocket", "13")] {
      let req = Request::builder()
        .method(Method::CONNECT)
        .version(Version::HTTP_2)
        .uri(server.url("/ws"))
        .extension(Protocol::from_static(protocol))
        .header("sec-websocket-version", version)
        .body(Body::empty())
        .unwrap();
      let mut response = client.send_request(req).await.unwrap();
      if protocol != "websocket" || version != "13" {
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        continue;
      }
      assert_eq!(response.version(), Version::HTTP_2);
      assert_eq!(response.status(), 200);
      for name in ["upgrade", "connection", "sec-websocket-accept"] {
        assert!(!response.headers().contains_key(name));
      }
      let io = TokioIo::new(hyper::upgrade::on(&mut response).await.unwrap());
      let mut ws = WebSocketStream::from_raw_socket(io, Role::Client, None).await;
      assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("ready"));
      ws.send(Message::text("over h2")).await.unwrap();
      assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("over h2"));
      ws.close(None).await.unwrap();
      assert!(matches!(ws.next().await, Some(Ok(Message::Close(_)))));
    }
    drop(client);
    server.shutdown().await.unwrap();
    driver.await.unwrap().unwrap();
  })
  .await
  .expect("HTTP/2 handshake or frame exchange timed out");
}

#[tokio::test]
async fn split_http1_preserves_limit_close_frame_and_ping() {
  tokio::time::timeout(Duration::from_secs(5), async {
    let mut app = Router::new();
    app.websocket_with(
      "/ws",
      WebSocketLimits::new().max_message_size(64),
      split_echo,
    );
    let server = TestServer::spawn(app).await;
    let (mut ws, res) = tokio_tungstenite::connect_async(format!("ws://{}/ws", server.addr()))
      .await
      .unwrap();
    assert_eq!(res.status(), 101);
    assert_eq!(ws.next().await.unwrap().unwrap(), Message::text("ready"));
    ws.send(Message::Ping("ping".into())).await.unwrap();
    assert_eq!(
      ws.next().await.unwrap().unwrap(),
      Message::Pong("ping".into())
    );
    ws.send(Message::text("x".repeat(65))).await.unwrap();
    let Message::Close(Some(close)) = ws.next().await.unwrap().unwrap() else {
      panic!("expected close")
    };
    assert_eq!(close.code, CloseCode::Size);
    drop(ws);
    server.shutdown().await.unwrap();
  })
  .await
  .unwrap();
}
