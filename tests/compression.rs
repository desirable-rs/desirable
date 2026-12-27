//! Response compression: streamed and buffered bodies, plus the HTTP caching
//! semantics compression brings with it (`Vary`, `206`, ETag strength).

#![cfg(feature = "compression")]

use bytes::Bytes;
use desirable::header::{self, HeaderValue};
use desirable::http::StatusCode;
use desirable::test::TestServer;
use desirable::{Body, Compression, Response, Router, ServeDir};
use futures_core::Stream;
use http_body_util::BodyExt as _;
use hyper_util::rt::TokioIo;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;

const GZIP: &[(&str, &str)] = &[("accept-encoding", "gzip")];

/// 100 KiB of text: compressible, and well above the minimum size.
const BIG_LEN: usize = 100 * 1024;

const SMALL_LEN: usize = 100;

async fn gunzip(bytes: Vec<u8>) -> Vec<u8> {
  gunzip_result(bytes).await.unwrap()
}

async fn gunzip_result(bytes: Vec<u8>) -> std::io::Result<Vec<u8>> {
  use tokio::io::AsyncWriteExt as _;

  let mut decoder = async_compression::tokio::write::GzipDecoder::new(Vec::new());
  decoder.write_all(&bytes).await?;
  decoder.shutdown().await?;
  Ok(decoder.into_inner())
}

/// The response's `Content-Length`, parsed.
fn content_length(res: &desirable::test::TestResponse) -> usize {
  res
    .header("content-length")
    .expect("a content-length header")
    .to_str()
    .unwrap()
    .parse()
    .unwrap()
}

/// A directory with one big and one small text file, served at `/static/*`.
/// One directory per test: they run in parallel.
fn static_dir(test: &str) -> PathBuf {
  let dir = std::env::temp_dir().join(format!(
    "desirable-compression-{}-{test}",
    std::process::id()
  ));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  std::fs::write(dir.join("big.txt"), "a".repeat(BIG_LEN)).unwrap();
  std::fs::write(dir.join("small.txt"), "s".repeat(SMALL_LEN)).unwrap();
  dir
}

fn remove_dir(dir: &PathBuf) {
  let _ = std::fs::remove_dir_all(dir);
}

/// Streams 64 one-KiB lines of hex digits as `text/plain`.
fn add_stream_route(app: &mut Router) {
  app.get("/stream", |_| async {
    let (sender, body) = Body::channel(4);
    tokio::spawn(async move {
      let line: Bytes = "0123456789abcdef".repeat(64).into();
      for _ in 0..64 {
        if sender.send(line.clone()).await.is_err() {
          break;
        }
      }
    });
    Response::builder()
      .header(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"))
      .body(body)
      .unwrap()
  });
}

fn stream_text() -> Vec<u8> {
  "0123456789abcdef".repeat(64).into_bytes().repeat(64)
}

#[tokio::test]
async fn streaming_response_is_gzipped() {
  let mut app = Router::new();
  app.with(Compression::new());
  add_stream_route(&mut app);

  let server = TestServer::spawn(app).await;
  let res = server.request_with("GET", "/stream", GZIP, None).await;
  assert_eq!(res.status(), StatusCode::OK);
  assert_eq!(res.header("content-encoding").unwrap(), "gzip");
  assert!(
    res.header("content-length").is_none(),
    "the encoded size is not known in advance"
  );
  assert_eq!(res.header("vary").unwrap(), "Accept-Encoding");
  let body = res.bytes().to_vec();
  assert!(
    body.len() < stream_text().len(),
    "compressed body ({}) should be smaller than the original ({})",
    body.len(),
    stream_text().len()
  );
  assert_eq!(gunzip(body).await, stream_text());
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn stream_without_gzip_support_is_untouched() {
  let mut app = Router::new();
  app.with(Compression::new());
  add_stream_route(&mut app);

  let server = TestServer::spawn(app).await;
  let res = server.get("/stream").await;
  assert!(res.header("content-encoding").is_none());
  assert_eq!(res.header_str("vary"), Some("Accept-Encoding"));
  assert_eq!(res.bytes().to_vec(), stream_text());
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn static_file_streams_are_gzipped_and_lose_content_length() {
  let dir = static_dir("static");
  let mut app = Router::new();
  app.with(Compression::new());
  app.get("/static/*file", ServeDir::new(dir.clone()));

  let server = TestServer::spawn(app).await;

  // Client accepts gzip: the file is encoded on the fly.
  let res = server
    .request_with("GET", "/static/big.txt", GZIP, None)
    .await;
  assert_eq!(res.status(), StatusCode::OK);
  assert_eq!(res.header("content-encoding").unwrap(), "gzip");
  assert!(res.header("content-length").is_none());
  let body = res.bytes().to_vec();
  assert_eq!(gunzip(body).await, "a".repeat(BIG_LEN).as_bytes());

  // Client without gzip: byte-exact, with the exact length.
  let res = server.get("/static/big.txt").await;
  assert!(res.header("content-encoding").is_none());
  assert_eq!(content_length(&res), BIG_LEN);
  assert_eq!(res.bytes().len(), BIG_LEN);

  server.shutdown().await.unwrap();
  remove_dir(&dir);
}

#[tokio::test]
async fn small_known_size_stream_is_not_compressed() {
  let dir = static_dir("small");
  let mut app = Router::new();
  app.with(Compression::new());
  app.get("/static/*file", ServeDir::new(dir.clone()));

  let server = TestServer::spawn(app).await;
  let res = server
    .request_with("GET", "/static/small.txt", GZIP, None)
    .await;
  assert!(res.header("content-encoding").is_none());
  assert_eq!(content_length(&res), SMALL_LEN);
  assert_eq!(res.bytes().len(), SMALL_LEN);
  server.shutdown().await.unwrap();
  remove_dir(&dir);
}

#[tokio::test]
async fn event_streams_are_not_compressed() {
  let mut app = Router::new();
  app.with(Compression::new());
  app.get("/events", |_| async {
    let (sender, body) = Body::channel(4);
    tokio::spawn(async move {
      for i in 0..64 {
        let _ = i;
        if sender
          .send(Bytes::from(format!("data: tick {i}\n\n").repeat(16)))
          .await
          .is_err()
        {
          break;
        }
      }
    });
    Response::event_stream(body)
  });

  let server = TestServer::spawn(app).await;
  let res = server.request_with("GET", "/events", GZIP, None).await;
  assert_eq!(res.header("content-type").unwrap(), "text/event-stream");
  assert!(
    res.header("content-encoding").is_none(),
    "a gzip stream would delay events"
  );
  assert!(res.text().starts_with("data: tick 0"));
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn vary_merges_with_existing_values() {
  let mut app = Router::new();
  app.with(Compression::new());
  app.get("/cors", |_| async {
    Response::builder()
      .header(header::VARY, HeaderValue::from_static("Origin"))
      .text("a".repeat(1024))
      .unwrap()
  });
  app.get("/already", |_| async {
    Response::builder()
      .header(header::VARY, HeaderValue::from_static("accept-encoding"))
      .text("a".repeat(1024))
      .unwrap()
  });

  let server = TestServer::spawn(app).await;
  let res = server.request_with("GET", "/cors", GZIP, None).await;
  let vary = res.header_all("vary");
  assert_eq!(vary.len(), 1, "one merged header");
  assert_eq!(vary[0], "Origin, Accept-Encoding");

  let res = server.request_with("GET", "/already", GZIP, None).await;
  let vary = res.header_all("vary");
  assert_eq!(vary.len(), 1);
  assert_eq!(vary[0], "accept-encoding");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn partial_content_is_never_compressed() {
  let dir = static_dir("range");
  let mut app = Router::new();
  app.with(Compression::new());
  app.get("/range", |_| async {
    Response::builder()
      .status(StatusCode::PARTIAL_CONTENT)
      .header(
        header::CONTENT_RANGE,
        HeaderValue::from_static("bytes 0-1023/2048"),
      )
      .text("b".repeat(1024))
      .unwrap()
  });
  app.get("/static/*file", ServeDir::new(dir.clone()));

  let server = TestServer::spawn(app).await;

  // A handler-produced 206: byte-exact, `Content-Range` intact.
  let res = server.request_with("GET", "/range", GZIP, None).await;
  assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
  assert!(res.header("content-encoding").is_none());
  assert_eq!(res.header("content-range").unwrap(), "bytes 0-1023/2048");
  assert_eq!(res.bytes().to_vec(), "b".repeat(1024).into_bytes());

  // A static-file range: the slice must be the file's own bytes.
  let res = server
    .request_with("GET", "/static/big.txt", GZIP, None)
    .await;
  assert_eq!(res.header("content-encoding").unwrap(), "gzip");
  let res = server
    .request_with(
      "GET",
      "/static/big.txt",
      &[("accept-encoding", "gzip"), ("range", "bytes=0-1023")],
      None,
    )
    .await;
  assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
  assert!(res.header("content-encoding").is_none());
  assert_eq!(res.bytes().len(), 1024);

  server.shutdown().await.unwrap();
  remove_dir(&dir);
}

#[tokio::test]
async fn strong_etag_is_weakened_when_encoded() {
  let mut app = Router::new();
  app.with(Compression::new());
  for (path, etag) in [("/strong", "\"abc123\""), ("/weak", "W/\"abc123\"")] {
    app.get(path, move |_| async move {
      Response::builder()
        .header(header::ETAG, HeaderValue::from_static(etag))
        .text("a".repeat(1024))
        .unwrap()
    });
  }

  let server = TestServer::spawn(app).await;
  let res = server.request_with("GET", "/strong", GZIP, None).await;
  assert_eq!(res.header("content-encoding").unwrap(), "gzip");
  assert_eq!(res.header("etag").unwrap(), "W/\"abc123\"");

  let res = server.request_with("GET", "/weak", GZIP, None).await;
  assert_eq!(res.header("etag").unwrap(), "W/\"abc123\"");

  // Not encoded: the strong validator stays strong.
  let res = server.get("/strong").await;
  assert!(res.header("content-encoding").is_none());
  assert_eq!(res.header("etag").unwrap(), "\"abc123\"");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn streaming_can_be_turned_off() {
  let dir = static_dir("off");
  let mut app = Router::new();
  app.with(Compression::builder().streaming(false).build());
  app.get("/static/*file", ServeDir::new(dir.clone()));
  app.get("/text", |_| async {
    Response::builder().text("a".repeat(1024)).unwrap()
  });

  let server = TestServer::spawn(app).await;

  // Streamed (static file): untouched, exact length kept — as before 3.10.
  let res = server
    .request_with("GET", "/static/big.txt", GZIP, None)
    .await;
  assert!(res.header("content-encoding").is_none());
  assert_eq!(content_length(&res), BIG_LEN);
  assert_eq!(res.bytes().len(), BIG_LEN);

  // Buffered: still compressed.
  let res = server.request_with("GET", "/text", GZIP, None).await;
  assert_eq!(res.header("content-encoding").unwrap(), "gzip");
  server.shutdown().await.unwrap();
  remove_dir(&dir);
}

#[tokio::test]
async fn empty_and_single_chunk_streams_are_valid_gzip() {
  let mut app = Router::new();
  app.with(Compression::new());
  app.get("/empty", |_| async {
    let (_sender, body) = Body::channel(1);
    Response::builder()
      .header(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"))
      .body(body)
      .unwrap()
  });
  app.get("/one", |_| async {
    let (sender, body) = Body::channel(1);
    tokio::spawn(async move {
      let _ = sender
        .send(Bytes::from_static(
          b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ))
        .await;
    });
    Response::builder()
      .header(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"))
      .body(body)
      .unwrap()
  });

  let server = TestServer::spawn(app).await;

  let res = server.request_with("GET", "/one", GZIP, None).await;
  assert_eq!(res.header("content-encoding").unwrap(), "gzip");
  assert_eq!(
    gunzip(res.bytes().to_vec()).await,
    b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
  );

  // An empty stream has no exact size, so it is encoded into a valid (empty)
  // gzip member.
  let res = server.request_with("GET", "/empty", GZIP, None).await;
  assert_eq!(res.header("content-encoding").unwrap(), "gzip");
  assert!(gunzip(res.bytes().to_vec()).await.is_empty());
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn client_disconnect_stops_the_producer() {
  let stopped = Arc::new(AtomicBool::new(false));

  let mut app = Router::new();
  app.with(Compression::new());
  let flag = Arc::clone(&stopped);
  app.get("/endless", move |_| {
    let stopped = Arc::clone(&flag);
    async move {
      let (sender, body) = Body::channel(2);
      tokio::spawn(async move {
        let line: Bytes = "x".repeat(1024).into();
        loop {
          if sender.send(line.clone()).await.is_err() {
            stopped.store(true, Ordering::SeqCst);
            break;
          }
        }
      });
      Response::builder()
        .header(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"))
        .body(body)
        .unwrap()
    }
  });

  let server = TestServer::spawn(app).await;
  let mut stream = TcpStream::connect(server.addr()).await.unwrap();
  stream
    .write_all(b"GET /endless HTTP/1.1\r\nHost: localhost\r\nAccept-Encoding: gzip\r\n\r\n")
    .await
    .unwrap();
  // Read a little of the encoded stream, then hang up.
  let mut buf = vec![0u8; 256];
  let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf))
    .await
    .expect("the stream must start")
    .unwrap();
  assert!(read > 0);
  drop(stream);

  for _ in 0..500 {
    if stopped.load(Ordering::SeqCst) {
      break;
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
  }
  assert!(
    stopped.load(Ordering::SeqCst),
    "the producer must observe the disconnect and stop"
  );

  tokio::time::timeout(Duration::from_secs(5), server.shutdown())
    .await
    .expect("the server must drain")
    .unwrap();
}

#[tokio::test]
async fn delayed_producer_with_empty_and_large_chunks_decodes_byte_for_byte() {
  let gate = Arc::new(Notify::new());
  let mut app = Router::new();
  app.with(Compression::new());
  let large = Bytes::from(vec![b'a'; 192 * 1024]);
  let payload = {
    let mut payload = large.to_vec();
    payload.extend_from_slice(b"end");
    payload
  };
  app.get("/delayed", {
    let gate = Arc::clone(&gate);
    move |_| {
      let gate = Arc::clone(&gate);
      let large = large.clone();
      async move {
        let (sender, body) = Body::channel(4);
        tokio::spawn(async move {
          gate.notified().await;
          for chunk in [
            Bytes::new(),
            large,
            Bytes::new(),
            Bytes::from_static(b"end"),
          ] {
            if sender.send(chunk).await.is_err() {
              break;
            }
          }
        });
        Response::builder()
          .header(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"))
          .body(body)
          .unwrap()
      }
    }
  });

  let server = TestServer::spawn(app).await;
  let io = TokioIo::new(TcpStream::connect(server.addr()).await.unwrap());
  let (mut sender, connection) = hyper::client::conn::http1::handshake::<_, Body>(io)
    .await
    .unwrap();
  let driver = tokio::spawn(async move {
    let _ = connection.await;
  });
  let request = hyper::Request::builder()
    .uri(server.url("/delayed"))
    .header("accept-encoding", "gzip")
    .body(Body::empty())
    .unwrap();
  let response = sender.send_request(request).await.unwrap();
  assert_eq!(response.status(), StatusCode::OK);
  assert_eq!(response.headers()["content-encoding"], "gzip");
  // Headers arrive before the producer starts; release it now.
  gate.notify_one();
  let encoded = response.into_body().collect().await.unwrap().to_bytes();
  assert_eq!(gunzip(encoded.to_vec()).await, payload);

  drop(sender);
  driver.abort();
  server.shutdown().await.unwrap();
}

struct FailingStream(u8);

impl Stream for FailingStream {
  type Item = Result<Bytes, std::io::Error>;

  fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
    let this = self.get_mut();
    match this.0 {
      0 => {
        this.0 = 1;
        Poll::Ready(Some(Ok(Bytes::from(vec![b'z'; 192 * 1024]))))
      }
      1 => {
        this.0 = 2;
        Poll::Ready(Some(Err(std::io::Error::other("upstream failed"))))
      }
      _ => Poll::Ready(None),
    }
  }
}

#[tokio::test]
async fn upstream_failure_terminates_without_a_gzip_completion_trailer() {
  let mut app = Router::new();
  app.with(Compression::new());
  app.get("/failing", |_| async {
    Response::builder()
      .header(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"))
      .body(Body::stream(FailingStream(0)))
      .unwrap()
  });

  let server = TestServer::spawn(app).await;
  let io = TokioIo::new(TcpStream::connect(server.addr()).await.unwrap());
  let (mut sender, connection) = hyper::client::conn::http1::handshake::<_, Body>(io)
    .await
    .unwrap();
  let driver = tokio::spawn(async move {
    let _ = connection.await;
  });
  let request = hyper::Request::builder()
    .uri(server.url("/failing"))
    .header("accept-encoding", "gzip")
    .body(Body::empty())
    .unwrap();
  let response = sender.send_request(request).await.unwrap();
  assert_eq!(response.status(), StatusCode::OK);
  assert_eq!(response.headers()["content-encoding"], "gzip");
  let mut body = response.into_body();
  let mut encoded = Vec::new();
  let mut error = None;
  while let Some(frame) = body.frame().await {
    match frame {
      Ok(frame) => {
        if let Ok(data) = frame.into_data() {
          encoded.extend_from_slice(&data);
        }
      }
      Err(err) => {
        error = Some(err);
        break;
      }
    }
  }
  assert!(
    error.is_some(),
    "the upstream failure must reach the client"
  );
  assert!(
    !encoded.is_empty(),
    "some output should precede the failure"
  );
  assert!(
    gunzip_result(encoded).await.is_err(),
    "an errored stream must not carry a valid gzip trailer"
  );

  drop(sender);
  driver.abort();
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn negotiate_dynamic_encoding() {
  let mut app = Router::new();
  app.with(Compression);
  app.get("/", |_| async { "x".repeat(4096) });
  let server = TestServer::spawn(app).await;
  for value in [
    "gzip;q=0",
    "gzipfoo",
    "gzip;q=0, *;q=1",
    "identity;q=1,gzip;q=0.5",
    "gzip;q=bad",
  ] {
    let r = server
      .request_with("GET", "/", &[("accept-encoding", value)], None)
      .await;
    assert!(r.header("content-encoding").is_none(), "{value}");
    assert_eq!(r.header_str("vary"), Some("Accept-Encoding"));
    assert_eq!(r.text(), "x".repeat(4096));
  }
  for value in ["*", "GZip ; Q=0.001"] {
    let r = server
      .request_with(
        "GET",
        "/",
        &[("accept-encoding", "br"), ("accept-encoding", value)],
        None,
      )
      .await;
    assert_eq!(r.header_str("content-encoding"), Some("gzip"));
  }
  server.shutdown().await.unwrap();
}
