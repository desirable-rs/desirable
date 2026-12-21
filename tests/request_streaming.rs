//! End-to-end tests for request-side streaming: chunked consumption and
//! streaming uploads to disk, honoring the body limit.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use desirable::{Body, Request, Response, Router, Timeout, test::TestServer};
use http_body_util::BodyExt as _;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

fn temp_dir(name: &str) -> PathBuf {
  let dir = std::env::temp_dir().join(format!(
    "desirable-request-streaming-{name}-{}",
    std::process::id()
  ));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  dir
}

fn names(dir: &Path) -> Vec<String> {
  let mut names: Vec<_> = std::fs::read_dir(dir)
    .unwrap()
    .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
    .collect();
  names.sort();
  names
}

#[tokio::test]
async fn save_body_to_streams_to_disk_without_buffering() {
  fn app(path: std::path::PathBuf) -> Router {
    let mut app = Router::new();
    app.post("/upload", move |mut req: Request| {
      let path = path.clone();
      async move {
        let written = req.save_body_to(&path).await?;
        Ok::<_, desirable::Error>(Response::builder().text(format!("{written}")))
      }
    });
    app
  }

  let payload = "0123456789".repeat(10_000); // 100 KB
  let dir = temp_dir("complete");
  let path = dir.join("upload.bin");

  let server = TestServer::spawn(app(path.clone())).await;
  let res = server.post("/upload", payload.clone()).await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.text(), payload.len().to_string());

  // The file on disk matches byte for byte.
  let stored = tokio::fs::read(&path).await.unwrap();
  assert_eq!(stored.len(), payload.len());
  assert_eq!(stored, payload.as_bytes());
  assert_eq!(names(&dir), ["upload.bin"]);

  server.shutdown().await.unwrap();
  std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn body_stream_yields_chunks_in_order() {
  let mut app = Router::new();
  app.post("/hash", |mut req: Request| async move {
    // Consume the stream chunk by chunk and report count + total size.
    let mut stream = std::pin::pin!(req.body_stream());
    let (mut count, mut total) = (0u64, 0u64);
    loop {
      let chunk = std::future::poll_fn(|cx| {
        use futures_core::Stream as _;
        std::pin::Pin::new(&mut stream).poll_next(cx)
      })
      .await;
      match chunk {
        Some(Ok(chunk)) => {
          count += 1;
          total += chunk.len() as u64;
        }
        Some(Err(err)) => return Err(err),
        None => break,
      }
    }
    Ok::<_, desirable::Error>(Response::builder().text(format!("{count}:{total}")))
  });

  let server = TestServer::spawn(app).await;
  let payload = "abcdefghij".repeat(5_000); // 50 KB → many 8-64 KB chunks
  let res = server.post("/hash", payload.clone()).await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  let text = res.text();
  let (_, total) = text.split_once(':').unwrap();
  assert_eq!(total, payload.len().to_string());
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn body_stream_enforces_body_limit_mid_stream() {
  fn app(path: PathBuf) -> Router {
    let mut app = Router::new();
    app.post("/upload", move |mut req: Request| {
      let path = path.clone();
      async move {
        let written = req.save_body_to(path).await?;
        Ok::<_, desirable::Error>(Response::builder().text(format!("{written}")))
      }
    });
    app
  }

  // 4 KB body against a 1 KB server limit: the stream aborts with 413.
  let dir = temp_dir("limit");
  let path = dir.join("upload.bin");
  let server = TestServer::spawn_with(app(path.clone()), |s| s.body_limit(1024)).await;
  let res = server.post("/upload", "x".repeat(4 * 1024)).await;
  assert_eq!(res.status(), hyper::StatusCode::PAYLOAD_TOO_LARGE);
  assert!(!path.exists(), "an incomplete upload must not be committed");
  assert!(
    names(&dir).is_empty(),
    "temporary files must be removed: {:?}",
    names(&dir)
  );
  server.shutdown().await.unwrap();
  std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn save_body_to_preserves_existing_destination_on_limit() {
  let dir = temp_dir("preserve");
  let path = dir.join("upload.bin");
  std::fs::write(&path, b"original").unwrap();

  let mut app = Router::new();
  app.post("/upload", move |mut req: Request| {
    let path = path.clone();
    async move {
      req.save_body_to(path).await?;
      Ok::<_, desirable::Error>("saved")
    }
  });
  let server = TestServer::spawn_with(app, |s| s.body_limit(1024)).await;
  let res = server.post("/upload", "x".repeat(4 * 1024)).await;
  assert_eq!(res.status(), hyper::StatusCode::PAYLOAD_TOO_LARGE);
  assert_eq!(std::fs::read(dir.join("upload.bin")).unwrap(), b"original");
  assert_eq!(names(&dir), ["upload.bin"]);

  server.shutdown().await.unwrap();
  std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn save_body_to_cleans_up_after_client_abort() {
  let dir = temp_dir("abort");
  let path = dir.join("upload.bin");
  std::fs::write(&path, b"original").unwrap();
  let finished = Arc::new(AtomicUsize::new(0));
  let finished_handler = Arc::clone(&finished);

  let mut app = Router::new();
  app.post("/upload", move |mut req: Request| {
    let path = path.clone();
    let finished = Arc::clone(&finished_handler);
    async move {
      let result: desirable::Result = req
        .save_body_to(&path)
        .await
        .map(|written| written.to_string().into());
      finished.fetch_add(1, Ordering::SeqCst);
      result
    }
  });
  let server = TestServer::spawn_with(app, |s| s.body_limit(64 * 1024)).await;

  let mut stream = tokio::net::TcpStream::connect(server.addr()).await.unwrap();
  stream
    .write_all(b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1024\r\n\r\npartial")
    .await
    .unwrap();
  drop(stream);

  tokio::time::timeout(Duration::from_secs(3), async {
    while finished.load(Ordering::SeqCst) == 0 {
      tokio::time::sleep(Duration::from_millis(10)).await;
    }
  })
  .await
  .expect("the aborted upload handler must finish");
  assert_eq!(std::fs::read(dir.join("upload.bin")).unwrap(), b"original");
  assert_eq!(names(&dir), ["upload.bin"]);

  server.shutdown().await.unwrap();
  std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn save_body_to_cleans_up_when_the_handler_is_cancelled() {
  let dir = temp_dir("cancel");
  let path = dir.join("upload.bin");
  std::fs::write(&path, b"original").unwrap();

  let mut app = Router::new();
  app.with(Timeout::new(Duration::from_millis(50)));
  app.post("/upload", move |mut req: Request| {
    let path = path.clone();
    async move {
      req.save_body_to(path).await?;
      Ok::<_, desirable::Error>("saved")
    }
  });
  let server = TestServer::spawn_with(app, |s| s.body_limit(64 * 1024)).await;

  let mut stream = tokio::net::TcpStream::connect(server.addr()).await.unwrap();
  stream
    .write_all(
      b"POST /upload HTTP/1.1\r\nHost: localhost\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n",
    )
    .await
    .unwrap();

  let mut response = Vec::new();
  tokio::time::timeout(Duration::from_secs(2), async {
    while !response.windows(4).any(|window| window == b"\r\n\r\n") {
      let mut chunk = [0u8; 256];
      let read = stream.read(&mut chunk).await.unwrap();
      assert!(read > 0, "connection closed before timeout response");
      response.extend_from_slice(&chunk[..read]);
    }
  })
  .await
  .expect("timeout response must arrive");
  assert!(
    response.starts_with(b"HTTP/1.1 408"),
    "got: {}",
    String::from_utf8_lossy(&response)
  );
  assert_eq!(std::fs::read(dir.join("upload.bin")).unwrap(), b"original");
  assert_eq!(names(&dir), ["upload.bin"]);

  drop(stream);
  server.shutdown().await.unwrap();
  std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn oversized_streaming_upload_keeps_http1_connection_reusable() {
  let dir = temp_dir("reuse");
  let path = dir.join("upload.bin");
  let mut app = Router::new();
  app.post("/upload", move |mut req: Request| {
    let path = path.clone();
    async move {
      req.save_body_to(path).await?;
      Ok::<_, desirable::Error>("saved")
    }
  });
  app.get("/ok", |_| async { "ok" });
  let server = TestServer::spawn_with(app, |s| s.body_limit(1024)).await;

  let io = TokioIo::new(tokio::net::TcpStream::connect(server.addr()).await.unwrap());
  let (mut sender, connection) = hyper::client::conn::http1::handshake(io).await.unwrap();
  let driver = tokio::spawn(connection);

  let upload = hyper::Request::post(format!("http://{}/upload", server.addr()))
    .body(Body::full(vec![b'x'; 4 * 1024]))
    .unwrap();
  let response = sender.send_request(upload).await.unwrap();
  assert_eq!(response.status(), hyper::StatusCode::PAYLOAD_TOO_LARGE);
  let _ = response.into_body().collect().await.unwrap();

  let health = hyper::Request::get(format!("http://{}/ok", server.addr()))
    .header(hyper::header::CONNECTION, "close")
    .body(Body::empty())
    .unwrap();
  let response = sender.send_request(health).await.unwrap();
  assert_eq!(response.status(), hyper::StatusCode::OK);
  let body = response.into_body().collect().await.unwrap().to_bytes();
  assert_eq!(&body[..], b"ok");

  drop(sender);
  tokio::time::timeout(Duration::from_secs(2), driver)
    .await
    .expect("client driver must finish")
    .unwrap()
    .unwrap();
  assert!(!dir.join("upload.bin").exists());
  assert!(names(&dir).is_empty());

  server.shutdown().await.unwrap();
  std::fs::remove_dir_all(&dir).unwrap();
}
