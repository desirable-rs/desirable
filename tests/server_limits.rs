//! End-to-end tests for server-level protections introduced in 3.2.0:
//! the default request-body limit and the concurrent-connection cap.

use desirable::{BodyLimit, Request, Response, Router, test::TestServer};

/// POSTs `body` to /echo on a handler that buffers and parses the body.
async fn echo_status(server: &TestServer, body: String) -> hyper::StatusCode {
  server.post("/echo", body).await.status()
}

#[tokio::test]
async fn default_body_limit_rejects_oversized_bodies_with_413() {
  // Default server: 2 MiB limit. Send 3 MiB (of valid JSON — the limit
  // trips while buffering, before parsing matters).
  let mut app = Router::new();
  app.post("/echo", |mut req: Request| async move {
    let value: serde_json::Value = req.json().await?;
    Ok::<_, desirable::Error>(Response::builder().text(format!("{}", value.is_object())))
  });

  let server = TestServer::spawn(app).await;
  let big = serde_json::json!({ "data": "x".repeat(3 * 1024 * 1024) }).to_string();
  assert_eq!(
    echo_status(&server, big).await,
    hyper::StatusCode::PAYLOAD_TOO_LARGE
  );
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn body_limit_setter_lowers_and_raises_the_cap() {
  fn app() -> Router {
    let mut app = Router::new();
    app.post("/echo", |mut req: Request| async move {
      let _: serde_json::Value = req.json().await?;
      Ok::<_, desirable::Error>(Response::builder().text("ok"))
    });
    app
  }

  let body = serde_json::json!({ "data": "y".repeat(32) }).to_string();

  // 16-byte server limit: the ~50-byte JSON body is rejected.
  let server = TestServer::spawn_with(app(), |s| s.body_limit(16)).await;
  assert_eq!(
    echo_status(&server, body.clone()).await,
    hyper::StatusCode::PAYLOAD_TOO_LARGE
  );
  server.shutdown().await.unwrap();

  // Raised limit: the same body parses and succeeds.
  let server = TestServer::spawn_with(app(), |s| s.body_limit(64)).await;
  assert_eq!(echo_status(&server, body).await, hyper::StatusCode::OK);
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn body_limit_middleware_overrides_the_server_default() {
  // Server limit 10 bytes, middleware limit 1 MiB: the middleware's value
  // replaces the server's extension, so a ~50-byte body passes.
  let mut app = Router::new();
  app.with(BodyLimit::new(1024 * 1024));
  app.post("/echo", |mut req: Request| async move {
    let _: serde_json::Value = req.json().await?;
    Ok::<_, desirable::Error>(Response::builder().text("ok"))
  });

  let server = TestServer::spawn_with(app, |s| s.body_limit(10)).await;
  let body = serde_json::json!({ "data": "z".repeat(16) }).to_string();
  assert_eq!(echo_status(&server, body).await, hyper::StatusCode::OK);
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn max_connections_rejects_overflow_and_recovers() {
  let mut app = Router::new();
  app.get("/", |_| async { "ok" });

  let server = TestServer::spawn_with(app, |s| s.max_connections(2)).await;

  // Two idle connections occupy both permits (they are accepted and then
  // wait for a request).
  use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
  let mut holders = Vec::new();
  for _ in 0..2 {
    holders.push(tokio::net::TcpStream::connect(server.addr()).await.unwrap());
  }

  // Wait until both holders are counted: once both permits are taken, a
  // probe connection is rejected — the server closes it without a single
  // response byte. Retry instead of sleeping, so a loaded test runner cannot
  // race the accept loop. A probe that is not rejected yet is dropped before
  // the next attempt (freeing whatever permit it briefly held).
  let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
  let mut rejected = false;
  while tokio::time::Instant::now() < deadline {
    let mut probe = tokio::net::TcpStream::connect(server.addr()).await.unwrap();
    let _ = probe.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").await;
    let mut buf = Vec::new();
    let read = tokio::time::timeout(
      std::time::Duration::from_millis(200),
      probe.read_to_end(&mut buf),
    )
    .await;
    // A rejected connection ends with EOF or a reset depending on whether
    // our write raced the close; either way the read finishes (is_ok) and not
    // a single response byte arrives. A probe that was accepted instead gets
    // a response (buffer non-empty), and one that is merely slow hits the
    // timeout (Err), so both retry.
    if read.is_ok() && buf.is_empty() {
      rejected = true;
      break;
    }
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
  }
  assert!(
    rejected,
    "overflow connection must be closed with no response"
  );

  // Dropping the holders frees the permits; wait until the server answers
  // normally again.
  drop(holders);
  let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
  let mut served = false;
  while tokio::time::Instant::now() < deadline {
    let Ok(mut stream) = tokio::net::TcpStream::connect(server.addr()).await else {
      continue;
    };
    let _ = stream
      .write_all(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
      .await;
    let mut raw = String::new();
    let _ = stream.read_to_string(&mut raw).await;
    if raw.starts_with("HTTP/1.1 200") && raw.ends_with("ok") {
      served = true;
      break;
    }
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
  }
  assert!(served, "the server must serve again once permits are freed");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn no_body_limit_restores_unbounded_buffering() {
  let mut app = Router::new();
  app.post("/echo", |mut req: Request| async move {
    let _: serde_json::Value = req.json().await?;
    Ok::<_, desirable::Error>(Response::builder().text("ok"))
  });

  // A 64 KiB body far above any test-sized limit succeeds when the limit
  // is disabled (proving the server default is really off).
  let server = TestServer::spawn_with(app, |s| s.no_body_limit()).await;
  let body = serde_json::json!({ "data": "w".repeat(64 * 1024) }).to_string();
  assert_eq!(echo_status(&server, body).await, hyper::StatusCode::OK);
  server.shutdown().await.unwrap();
}
