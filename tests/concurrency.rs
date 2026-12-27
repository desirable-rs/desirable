//! Admission and release over HTTP/1.1 and multiplexed HTTP/2.
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use desirable::http::StatusCode;
use desirable::test::TestServer;
use desirable::{
  Body, BodySender, ConcurrencyLimit, Request, Response, Router, Timeout, error_msg,
};
use http_body::{Body as HttpBody, Frame};
use http_body_util::BodyExt as _;
use http_body_util::combinators::BoxBody;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::TcpStream;
use tokio::sync::{Barrier, Notify, mpsc};
use tokio::time::timeout;

const DEADLINE: Duration = Duration::from_secs(10);

#[tokio::test]
async fn shared_pool_rejects_before_dispatch_and_keeps_other_scopes_live() {
  timeout(DEADLINE, async {
    let limit = ConcurrencyLimit::new(2);
    let entered = Arc::new(Barrier::new(3));
    let release = Arc::new(Notify::new());
    let mut slow = Router::new();
    slow.with(limit.clone());
    slow.get("/hold", {
      let entered = entered.clone();
      let release = release.clone();
      move |_| {
        let entered = entered.clone();
        let release = release.clone();
        async move {
          let wake = release.notified();
          entered.wait().await;
          wake.await;
          "done"
        }
      }
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let mut other = Router::new();
    other.with(limit.retry_after(Duration::from_millis(1500)));
    other.get("/check", {
      let calls = calls.clone();
      move |_| {
        calls.fetch_add(1, Ordering::Relaxed);
        async { "ok" }
      }
    });
    let mut health = Router::new();
    health.with(ConcurrencyLimit::new(1));
    health.get("/live", |_| async { "alive" });
    let mut app = Router::new();
    app.nest("/work", slow).nest("/more", other).merge(health);
    let server = TestServer::spawn(app).await;
    let probe = async {
      entered.wait().await;
      let rejected = server.get("/more/check").await;
      assert_eq!(rejected.status(), 503);
      assert_eq!(rejected.header_str("retry-after"), Some("2"));
      assert_eq!(rejected.header_str("cache-control"), Some("no-store"));
      assert_eq!(calls.load(Ordering::Relaxed), 0);
      assert_eq!(server.get("/live").await.text(), "alive");
      release.notify_waiters();
    };
    let (a, b, ()) = tokio::join!(server.get("/work/hold"), server.get("/work/hold"), probe);
    assert_eq!(a.text(), "done");
    assert_eq!(b.text(), "done");
    assert_eq!(server.get("/more/check").await.status(), 200);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    server.shutdown().await.unwrap();
  })
  .await
  .unwrap();
}

async fn fail(_: Request) -> desirable::Result {
  Err(error_msg("failure"))
}
async fn panic_handler(_: Request) -> Response {
  panic!("handler panic")
}

#[tokio::test]
async fn errors_unwind_and_outer_timeout_release_the_slot() {
  let mut app = Router::new();
  app
    .with(Timeout::new(Duration::from_millis(50)))
    .with(ConcurrencyLimit::new(1));
  app
    .get("/error", fail)
    .get("/panic", panic_handler)
    .get("/timeout", |_| std::future::pending::<String>())
    .get("/ok", |_| async { "ok" });
  let server = TestServer::spawn(app).await;
  for (path, status) in [("/error", 500), ("/panic", 500), ("/timeout", 408)] {
    assert_eq!(server.get(path).await.status(), status);
    assert_eq!(server.get("/ok").await.status(), 200);
  }
  server.shutdown().await.unwrap();
}

struct OnDrop(Arc<Notify>);
impl Drop for OnDrop {
  fn drop(&mut self) {
    self.0.notify_one();
  }
}

#[tokio::test]
async fn h2_limits_streams_and_releases_on_reset_and_response_handoff() {
  timeout(DEADLINE, async {
    let entered = Arc::new(Notify::new());
    let dropped = Arc::new(Notify::new());
    let mut app = Router::new();
    app.with(ConcurrencyLimit::new(1));
    app.get("/hold", {
      let entered = entered.clone();
      let dropped = dropped.clone();
      move |_| {
        let guard = OnDrop(dropped.clone());
        let entered = entered.clone();
        async move {
          let _guard = guard;
          entered.notify_one();
          std::future::pending::<String>().await
        }
      }
    });
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    app.get("/stream", move |_| {
      let (sender, body) = Body::channel(1);
      tx.try_send(sender).unwrap();
      async move { Response::event_stream(body) }
    });
    app.get("/ok", |_| async { "ok" });
    let server = TestServer::spawn(app).await;
    let io = TokioIo::new(tokio::net::TcpStream::connect(server.addr()).await.unwrap());
    let (mut client, connection) =
      hyper::client::conn::http2::handshake::<_, _, Body>(TokioExecutor::new(), io)
        .await
        .unwrap();
    let driver = tokio::spawn(connection);
    let get = |path| {
      hyper::Request::get(server.url(path))
        .version(hyper::Version::HTTP_2)
        .body(Body::empty())
        .unwrap()
    };
    let pending = client.send_request(get("/hold"));
    entered.notified().await;
    let rejected = client.send_request(get("/ok")).await.unwrap();
    assert_eq!(rejected.status(), 503);
    assert_eq!(rejected.headers()["retry-after"], "1");
    drop(pending);
    dropped.notified().await;
    let stream = client.send_request(get("/stream")).await.unwrap();
    assert_eq!(stream.status(), 200);
    let sender = rx.recv().await.unwrap();
    assert_eq!(client.send_request(get("/ok")).await.unwrap().status(), 200);
    drop(sender);
    drop(stream);
    drop(client);
    driver.abort();
    server.shutdown().await.unwrap();
  })
  .await
  .unwrap();
}

async fn h1_open(
  server: &TestServer,
) -> (
  hyper::client::conn::http1::SendRequest<Body>,
  tokio::task::JoinHandle<()>,
) {
  let io = TokioIo::new(TcpStream::connect(server.addr()).await.unwrap());
  let (sender, connection) = hyper::client::conn::http1::handshake::<_, Body>(io)
    .await
    .unwrap();
  let driver = tokio::spawn(async move {
    let _ = connection.await;
  });
  (sender, driver)
}

fn get_request(server: &TestServer, path: &str) -> hyper::Request<Body> {
  hyper::Request::builder()
    .uri(server.url(path))
    .body(Body::empty())
    .unwrap()
}

fn add_stream_routes(
  router: &mut Router,
  tx: mpsc::UnboundedSender<BodySender>,
  calls: Arc<AtomicUsize>,
) {
  router.get("/stream", move |_| {
    let tx = tx.clone();
    async move {
      let (sender, body) = Body::channel(2);
      let _ = tx.send(sender);
      Response::event_stream(body)
    }
  });
  router.get("/ok", move |_| {
    let calls = calls.clone();
    async move {
      calls.fetch_add(1, Ordering::SeqCst);
      "ok"
    }
  });
}

async fn wait_for_stream_drop(sender: &BodySender) {
  timeout(DEADLINE, async {
    while sender.send(Bytes::from_static(b"probe")).await.is_ok() {
      tokio::task::yield_now().await;
    }
  })
  .await
  .expect("server must drop the response body before the deadline");
}

async fn wait_for_ok(server: &TestServer, path: &str) {
  timeout(DEADLINE, async {
    loop {
      let response = server.get(path).await;
      if response.status() == StatusCode::OK {
        break;
      }
      assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
      tokio::task::yield_now().await;
    }
  })
  .await
  .expect("permit must be recovered before the deadline");
}

async fn streaming_handoff_case(hold: bool, second_status: StatusCode, first_calls: usize) {
  timeout(DEADLINE, async {
    let (tx, mut rx) = mpsc::unbounded_channel::<BodySender>();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut app = Router::new();
    app.get("/health", |_| async { "alive" });
    let limit = if hold {
      ConcurrencyLimit::new(1).hold_for_streaming_body()
    } else {
      ConcurrencyLimit::new(1)
    };
    let tx_route = tx.clone();
    let calls_route = calls.clone();
    app.scope(limit, move |scoped| {
      add_stream_routes(scoped, tx_route, calls_route);
    });
    let server = TestServer::spawn(app).await;
    let (mut sender, driver) = h1_open(&server).await;
    let response = sender
      .send_request(get_request(&server, "/stream"))
      .await
      .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body_sender = timeout(DEADLINE, rx.recv()).await.unwrap().unwrap();

    let second = server.get("/ok").await;
    assert_eq!(second.status(), second_status);
    assert_eq!(calls.load(Ordering::SeqCst), first_calls);
    assert_eq!(server.get("/health").await.status(), StatusCode::OK);

    drop(body_sender);
    let _ = timeout(DEADLINE, response.into_body().collect())
      .await
      .unwrap()
      .unwrap();
    wait_for_ok(&server, "/ok").await;
    assert_eq!(calls.load(Ordering::SeqCst), first_calls + 1);

    drop(sender);
    driver.abort();
    server.shutdown().await.unwrap();
  })
  .await
  .unwrap();
}

#[tokio::test]
async fn streaming_body_releases_at_handoff_by_default() {
  streaming_handoff_case(false, StatusCode::OK, 1).await;
}

#[tokio::test]
async fn hold_for_streaming_body_keeps_slot_until_stream_ends() {
  streaming_handoff_case(true, StatusCode::SERVICE_UNAVAILABLE, 0).await;
}

#[tokio::test]
async fn h1_disconnect_drops_body_and_releases_stream_slot() {
  timeout(DEADLINE, async {
    let (tx, mut rx) = mpsc::unbounded_channel::<BodySender>();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut app = Router::new();
    let tx_route = tx.clone();
    let calls_route = calls.clone();
    app.scope(
      ConcurrencyLimit::new(1).hold_for_streaming_body(),
      move |scoped| add_stream_routes(scoped, tx_route, calls_route),
    );
    let server = TestServer::spawn(app).await;
    let (mut sender, driver) = h1_open(&server).await;
    let response = sender
      .send_request(get_request(&server, "/stream"))
      .await
      .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body_sender = timeout(DEADLINE, rx.recv()).await.unwrap().unwrap();
    assert_eq!(
      server.get("/ok").await.status(),
      StatusCode::SERVICE_UNAVAILABLE
    );

    drop(response);
    drop(sender);
    driver.abort();
    wait_for_stream_drop(&body_sender).await;
    drop(body_sender);
    wait_for_ok(&server, "/ok").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.shutdown().await.unwrap();
  })
  .await
  .unwrap();
}

#[tokio::test]
async fn h2_stream_reset_releases_slot_on_the_shared_connection() {
  timeout(DEADLINE, async {
    let (tx, mut rx) = mpsc::unbounded_channel::<BodySender>();
    let calls = Arc::new(AtomicUsize::new(0));
    let mut app = Router::new();
    let tx_route = tx.clone();
    let calls_route = calls.clone();
    app.scope(
      ConcurrencyLimit::new(1).hold_for_streaming_body(),
      move |scoped| add_stream_routes(scoped, tx_route, calls_route),
    );
    let server = TestServer::spawn(app).await;
    let io = TokioIo::new(TcpStream::connect(server.addr()).await.unwrap());
    let (mut client, connection) =
      hyper::client::conn::http2::handshake::<_, _, Body>(TokioExecutor::new(), io)
        .await
        .unwrap();
    let driver = tokio::spawn(connection);
    let request = |path: &str| {
      hyper::Request::get(server.url(path))
        .version(hyper::Version::HTTP_2)
        .body(Body::empty())
        .unwrap()
    };
    let response = client.send_request(request("/stream")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body_sender = timeout(DEADLINE, rx.recv()).await.unwrap().unwrap();
    let rejected = client.send_request(request("/ok")).await.unwrap();
    assert_eq!(rejected.status(), StatusCode::SERVICE_UNAVAILABLE);
    let _ = rejected.into_body().collect().await.unwrap();

    drop(response);
    wait_for_stream_drop(&body_sender).await;
    drop(body_sender);

    timeout(DEADLINE, async {
      loop {
        let ok = client.send_request(request("/ok")).await.unwrap();
        let status = ok.status();
        let _ = ok.into_body().collect().await.unwrap();
        if status == StatusCode::OK {
          break;
        }
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        tokio::task::yield_now().await;
      }
    })
    .await
    .expect("permit must be recovered on the shared connection");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    drop(client);
    driver.abort();
    server.shutdown().await.unwrap();
  })
  .await
  .unwrap();
}

struct TrailerBody(u8);

impl HttpBody for TrailerBody {
  type Data = Bytes;
  type Error = desirable::BoxError;

  fn poll_frame(
    self: Pin<&mut Self>,
    _cx: &mut Context<'_>,
  ) -> Poll<Option<std::result::Result<Frame<Bytes>, Self::Error>>> {
    let this = self.get_mut();
    match this.0 {
      0 => {
        this.0 = 1;
        Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b"payload")))))
      }
      1 => {
        this.0 = 2;
        let mut trailers = hyper::HeaderMap::new();
        trailers.insert(
          hyper::header::HeaderName::from_static("x-trailer"),
          hyper::header::HeaderValue::from_static("done"),
        );
        Poll::Ready(Some(Ok(Frame::trailers(trailers))))
      }
      _ => Poll::Ready(None),
    }
  }
}

#[tokio::test]
async fn hold_for_streaming_body_forwards_trailers_and_releases_on_empty_stream() {
  timeout(DEADLINE, async {
    let calls = Arc::new(AtomicUsize::new(0));
    let mut app = Router::new();
    let calls_route = calls.clone();
    app.scope(
      ConcurrencyLimit::new(1).hold_for_streaming_body(),
      move |scoped| {
        scoped.get("/empty", |_| async {
          let (sender, body) = Body::channel(1);
          drop(sender);
          Response::event_stream(body)
        });
        scoped.get("/trailers", |_| async {
          Response::builder()
            .header_str("content-type", "text/plain")
            .header_str("trailer", "x-trailer")
            .body(Body::Streaming(BoxBody::new(TrailerBody(0))))
            .unwrap()
        });
        scoped.get("/ok", {
          let calls = calls_route.clone();
          move |_| {
            let calls = calls.clone();
            async move {
              calls.fetch_add(1, Ordering::SeqCst);
              "ok"
            }
          }
        });
      },
    );
    let server = TestServer::spawn(app).await;

    let empty = server.get("/empty").await;
    assert_eq!(empty.status(), StatusCode::OK);
    assert!(empty.bytes().is_empty());
    assert_eq!(server.get("/ok").await.status(), StatusCode::OK);

    let (mut sender, driver) = h1_open(&server).await;
    let request = hyper::Request::builder()
      .uri(server.url("/trailers"))
      .header("te", "trailers")
      .body(Body::empty())
      .unwrap();
    let response = sender.send_request(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let mut data = Vec::new();
    let mut trailer = None;
    while let Some(frame) = body.frame().await {
      let frame = frame.unwrap();
      if let Some(chunk) = frame.data_ref() {
        data.extend_from_slice(chunk);
      }
      if let Some(trailers) = frame.trailers_ref() {
        trailer = trailers
          .get("x-trailer")
          .and_then(|value| value.to_str().ok())
          .map(str::to_owned);
      }
    }
    assert_eq!(data, b"payload");
    assert_eq!(trailer.as_deref(), Some("done"));
    assert_eq!(server.get("/ok").await.status(), StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    drop(sender);
    driver.abort();
    server.shutdown().await.unwrap();
  })
  .await
  .unwrap();
}

#[tokio::test]
async fn hold_for_streaming_body_releases_on_failure_unwind_and_timeout() {
  let mut app = Router::new();
  app
    .with(Timeout::new(Duration::from_millis(50)))
    .with(ConcurrencyLimit::new(1).hold_for_streaming_body());
  app
    .get("/error", fail)
    .get("/panic", panic_handler)
    .get("/timeout", |_| std::future::pending::<String>())
    .get("/ok", |_| async { "ok" });
  let server = TestServer::spawn(app).await;
  for (path, status) in [
    ("/error", StatusCode::INTERNAL_SERVER_ERROR),
    ("/panic", StatusCode::INTERNAL_SERVER_ERROR),
    ("/timeout", StatusCode::REQUEST_TIMEOUT),
  ] {
    assert_eq!(server.get(path).await.status(), status);
    assert_eq!(server.get("/ok").await.status(), StatusCode::OK);
  }
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn hold_for_streaming_body_releases_at_handoff_for_head_and_bodyless_statuses() {
  timeout(DEADLINE, async {
    let (tx, mut rx) = mpsc::unbounded_channel::<BodySender>();
    let mut app = Router::new();
    let tx_stream = tx.clone();
    let tx_no_content = tx.clone();
    let tx_not_modified = tx.clone();
    app.scope(
      ConcurrencyLimit::new(1).hold_for_streaming_body(),
      move |scoped| {
        scoped.get("/stream", {
          let tx = tx_stream.clone();
          move |_| {
            let tx = tx.clone();
            async move {
              let (sender, body) = Body::channel(2);
              let _ = tx.send(sender);
              Response::event_stream(body)
            }
          }
        });
        scoped.get("/no-content", {
          let tx = tx_no_content.clone();
          move |_| {
            let tx = tx.clone();
            async move {
              let (sender, body) = Body::channel(2);
              let _ = tx.send(sender);
              Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(body)
                .unwrap()
            }
          }
        });
        scoped.get("/not-modified", {
          let tx = tx_not_modified.clone();
          move |_| {
            let tx = tx.clone();
            async move {
              let (sender, body) = Body::channel(2);
              let _ = tx.send(sender);
              Response::builder()
                .status(StatusCode::NOT_MODIFIED)
                .body(body)
                .unwrap()
            }
          }
        });
        scoped.get("/ok", |_| async { "ok" });
        #[cfg(feature = "websocket")]
        scoped.websocket("/ws", |mut conn: desirable::WebSocketConn| async move {
          while conn.recv().await.is_some() {}
        });
      },
    );
    let server = TestServer::spawn(app).await;

    // HEAD is served by the GET route but must not hold the stream slot.
    let head = server.head("/stream").await;
    assert_eq!(head.status(), StatusCode::OK);
    let stream_sender = timeout(DEADLINE, rx.recv()).await.unwrap().unwrap();
    assert_eq!(server.get("/ok").await.status(), StatusCode::OK);
    drop(stream_sender);

    for (path, status) in [
      ("/no-content", StatusCode::NO_CONTENT),
      ("/not-modified", StatusCode::NOT_MODIFIED),
    ] {
      let response = server.get(path).await;
      assert_eq!(response.status(), status, "{path}");
      let sender = timeout(DEADLINE, rx.recv()).await.unwrap().unwrap();
      assert_eq!(server.get("/ok").await.status(), StatusCode::OK, "{path}");
      drop(sender);
    }

    #[cfg(feature = "websocket")]
    {
      let mut ws = server.websocket("/ws").await;
      assert_eq!(ws.status(), StatusCode::SWITCHING_PROTOCOLS);
      assert_eq!(server.get("/ok").await.status(), StatusCode::OK);
      let _ = ws.close().await;
      drop(ws);
      let mut ws = server.websocket_h2("/ws").await;
      assert_eq!(ws.status(), StatusCode::OK);
      assert_eq!(server.get("/ok").await.status(), StatusCode::OK);
      let _ = ws.close().await;
      drop(ws);
    }

    server.shutdown().await.unwrap();
  })
  .await
  .unwrap();
}

#[cfg(feature = "compression")]
async fn compressed_stream_case(limiter_outside_compression: bool) {
  use desirable::Compression;
  use desirable::header::{self, HeaderValue};

  timeout(DEADLINE, async {
    let (tx, mut rx) = mpsc::unbounded_channel::<BodySender>();
    let calls = Arc::new(AtomicUsize::new(0));
    let limit = ConcurrencyLimit::new(1).hold_for_streaming_body();
    let add_routes =
      |router: &mut Router, tx: mpsc::UnboundedSender<BodySender>, calls: Arc<AtomicUsize>| {
        router.get("/stream", move |_| {
          let tx = tx.clone();
          async move {
            let (sender, body) = Body::channel(2);
            let _ = tx.send(sender);
            Response::builder()
              .header(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"))
              .body(body)
              .unwrap()
          }
        });
        router.get("/check", move |_| {
          let calls = calls.clone();
          async move {
            calls.fetch_add(1, Ordering::SeqCst);
            "ok"
          }
        });
      };
    let mut app = Router::new();
    let tx_for_routes = tx.clone();
    let calls_for_routes = calls.clone();
    if limiter_outside_compression {
      app.scope(limit, move |outer| {
        let tx = tx_for_routes.clone();
        let calls = calls_for_routes.clone();
        outer.scope(Compression::new(), move |inner| {
          add_routes(inner, tx.clone(), calls.clone());
        });
      });
    } else {
      app.scope(Compression::new(), move |outer| {
        let tx = tx_for_routes.clone();
        let calls = calls_for_routes.clone();
        outer.scope(limit, move |inner| {
          add_routes(inner, tx.clone(), calls.clone());
        });
      });
    }

    let server = TestServer::spawn(app).await;
    let (mut sender, driver) = h1_open(&server).await;
    let request = hyper::Request::builder()
      .uri(server.url("/stream"))
      .header("accept-encoding", "gzip")
      .body(Body::empty())
      .unwrap();
    let response = sender.send_request(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-encoding"], "gzip");
    let body_sender = timeout(DEADLINE, rx.recv()).await.unwrap().unwrap();
    assert_eq!(
      server.get("/check").await.status(),
      StatusCode::SERVICE_UNAVAILABLE
    );

    let payload = Bytes::from(vec![b'p'; 1024]);
    body_sender.send(payload.clone()).await.unwrap();
    drop(body_sender);
    let encoded = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(gunzip_bytes(encoded.to_vec()).await, payload.to_vec());
    assert_eq!(server.get("/check").await.status(), StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    drop(sender);
    driver.abort();
    server.shutdown().await.unwrap();
  })
  .await
  .unwrap();
}

#[cfg(feature = "compression")]
#[tokio::test]
async fn limiter_outside_compression_holds_until_encoded_stream_ends() {
  compressed_stream_case(true).await;
}

#[cfg(feature = "compression")]
#[tokio::test]
async fn limiter_inside_compression_holds_until_encoded_stream_ends() {
  compressed_stream_case(false).await;
}

#[cfg(feature = "compression")]
async fn gunzip_bytes(bytes: Vec<u8>) -> Vec<u8> {
  use tokio::io::AsyncWriteExt as _;

  let mut decoder = async_compression::tokio::write::GzipDecoder::new(Vec::new());
  decoder.write_all(&bytes).await.unwrap();
  decoder.shutdown().await.unwrap();
  decoder.into_inner()
}
