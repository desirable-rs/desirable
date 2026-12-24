//! Request failure containment: handler and middleware panics become `500`
//! responses rendered through the error pipeline, the connection stays
//! usable, and `anyhow` errors reach the router's error renderer instead of
//! leaking their text.

use desirable::http::StatusCode;
use desirable::test::TestServer;
use desirable::{Middleware, Next, Request, Response, Result, Router};
use std::any::Any;
use std::future::Future;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex;

/// Panics raised on purpose by this suite's handlers carry this prefix, so
/// their stderr report can be silenced while every other panic (a failing
/// assertion, say) still prints normally.
const EXPECTED_PANIC: &str = "expected test panic: ";

/// Serializes the tests that replace the process-wide panic hook.
static PANIC_HOOK: Mutex<()> = Mutex::const_new(());

fn is_expected(payload: &(dyn Any + Send)) -> bool {
  let message = payload
    .downcast_ref::<&'static str>()
    .copied()
    .or_else(|| payload.downcast_ref::<String>().map(String::as_str));
  message.is_some_and(|message| message.starts_with(EXPECTED_PANIC))
}

/// Unregisters the test hook once the body finishes. Skipped while the thread
/// itself is unwinding: `set_hook`/`take_hook` panic on a panicking thread,
/// which would turn a failed assertion into an abort.
struct RestoreHook;

impl Drop for RestoreHook {
  fn drop(&mut self) {
    if !std::thread::panicking() {
      let _ = std::panic::take_hook();
    }
  }
}

/// Runs `fut` with the stderr report of expected panics silenced.
async fn quiet_panics<F: Future>(fut: F) -> F::Output {
  let _serial = PANIC_HOOK.lock().await;
  let previous = std::panic::take_hook();
  std::panic::set_hook(Box::new(move |info| {
    if !is_expected(info.payload()) {
      previous(info);
    }
  }));
  let _restore = RestoreHook;
  fut.await
}

/// Reads exactly one HTTP/1.1 response (headers plus a `Content-Length`
/// body) from an open connection, leaving whatever follows unread.
async fn read_response(stream: &mut TcpStream) -> (StatusCode, String, Vec<u8>) {
  let mut buf = Vec::new();
  let mut chunk = [0u8; 4096];
  let header_end = loop {
    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
      break pos + 4;
    }
    let n = stream.read(&mut chunk).await.unwrap();
    assert!(
      n > 0,
      "connection closed before the response headers arrived"
    );
    buf.extend_from_slice(&chunk[..n]);
  };
  let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
  let content_length = head
    .lines()
    .filter_map(|line| line.split_once(':'))
    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
    .map(|(_, value)| value.trim().parse::<usize>().unwrap())
    .unwrap_or(0);
  while buf.len() < header_end + content_length {
    let n = stream.read(&mut chunk).await.unwrap();
    assert!(n > 0, "connection closed mid-body");
    buf.extend_from_slice(&chunk[..n]);
  }
  let status = head
    .lines()
    .next()
    .and_then(|line| line.split_whitespace().nth(1))
    .and_then(|code| StatusCode::from_u16(code.parse().unwrap()).ok())
    .expect("valid status line");
  (
    status,
    head,
    buf[header_end..header_end + content_length].to_vec(),
  )
}

/// A handler that always panics. Spelled as a named `async fn` because a bare
/// `async { panic!() }` block infers to `!`, which is not `IntoResponse`.
async fn panicking_handler() -> &'static str {
  panic!("{EXPECTED_PANIC}secret: index out of bounds");
}

fn panicking_router() -> Router {
  let mut app = Router::new();
  app.get("/panic", |_| panicking_handler());
  app.get("/ok", |_| async { "ok" });
  app
}

/// A JSON error envelope renderer, as an application would install one.
fn json_error_renderer(err: desirable::Error) -> Response {
  Response::builder()
    .status(err.status())
    .json(serde_json::json!({ "status": err.status().as_u16() }))
    .unwrap()
}

#[tokio::test]
async fn panicking_handler_gets_500_and_the_connection_survives() {
  quiet_panics(async {
    let mut app = panicking_router();
    app.with(desirable::TraceContext);
    let server = TestServer::spawn(app).await;
    let mut stream = TcpStream::connect(server.addr()).await.unwrap();

    // HTTP/1.1 keep-alive: no `Connection: close` on the request.
    stream
      .write_all(b"GET /panic HTTP/1.1\r\nHost: localhost\r\ntraceparent: 00-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-bbbbbbbbbbbbbbbb-01\r\n\r\n")
      .await
      .unwrap();
    let (status, headers, body) = read_response(&mut stream).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(headers.contains("00-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-bbbbbbbbbbbbbbbb-01"));
    assert_eq!(body, b"internal server error");
    assert!(
      !headers.to_ascii_lowercase().contains("connection: close"),
      "got: {headers}"
    );

    // Same connection: the panic cost a 500, not the connection.
    stream
      .write_all(b"GET /ok HTTP/1.1\r\nHost: localhost\r\n\r\n")
      .await
      .unwrap();
    let (status, headers, body) = read_response(&mut stream).await;
    assert!(!headers.to_lowercase().contains("traceparent"));
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"ok");

    drop(stream);
    tokio::time::timeout(Duration::from_secs(5), server.shutdown())
      .await
      .expect("server shuts down cleanly after a panic")
      .unwrap();
  })
  .await;
}

struct PanicBefore;

#[async_trait::async_trait]
impl Middleware for PanicBefore {
  async fn handle(&self, _req: Request, _next: Next<'_>) -> Result {
    panic!("{EXPECTED_PANIC}middleware panicked before the handler");
  }
}

struct PanicAfter;

#[async_trait::async_trait]
impl Middleware for PanicAfter {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    let _response = next.run(req).await;
    panic!("{EXPECTED_PANIC}middleware panicked after the handler");
  }
}

#[tokio::test]
async fn panicking_middleware_gets_500_before_and_after_the_handler() {
  quiet_panics(async {
    let mut before = Router::new();
    before
      .with(PanicBefore)
      .get("/", |_| async { "never reached" });
    let mut after = Router::new();
    after.with(PanicAfter).get("/", |_| async { "already ran" });

    for app in [before, after] {
      let server = TestServer::spawn(app).await;
      let res = server.get("/").await;
      assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
      assert_eq!(res.text(), "internal server error");
      server.shutdown().await.unwrap();
    }
  })
  .await;
}

#[tokio::test]
async fn router_error_handler_renders_panics() {
  quiet_panics(async {
    let mut app = Router::new().error_handler(json_error_renderer);
    app.get("/panic", |_| panicking_handler());

    let server = TestServer::spawn(app).await;
    let res = server.get("/panic").await;
    assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
      res.json::<serde_json::Value>(),
      serde_json::json!({ "status": 500 })
    );
    server.shutdown().await.unwrap();
  })
  .await;
}

#[tokio::test]
async fn metrics_in_flight_gauge_recovers_from_a_panic() {
  use desirable::Metrics;

  quiet_panics(async {
    let metrics = Metrics::new();
    let mut app = Router::new();
    app.with(metrics.clone());
    app.get("/panic", |_| panicking_handler());
    app.get("/ok", |_| async { "ok" });

    let server = TestServer::spawn(app).await;
    assert_eq!(
      server.get("/panic").await.status(),
      StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(metrics.snapshot().in_flight, 0);

    // And the server keeps counting normally afterwards.
    assert_eq!(server.get("/ok").await.status(), StatusCode::OK);
    let snapshot = metrics.snapshot();
    assert_eq!(snapshot.in_flight, 0);
    assert_eq!(snapshot.ok, 1);
    assert_eq!(snapshot.server_errors, 1);
    server.shutdown().await.unwrap();
  })
  .await;
}

#[tokio::test]
async fn anyhow_result_handlers_reach_the_error_renderer() {
  async fn boom(_req: Request) -> std::result::Result<Response, anyhow::Error> {
    Err(anyhow::anyhow!("db password hunter2"))
  }

  let mut plain = Router::new();
  plain.get("/boom", boom);
  let server = TestServer::spawn(plain).await;
  let res = server.get("/boom").await;
  assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
  let body = res.text();
  assert_eq!(body, "internal server error");
  assert!(
    !body.contains("hunter2"),
    "anyhow text must not leak: {body}"
  );
  server.shutdown().await.unwrap();

  let mut rendered = Router::new().error_handler(json_error_renderer);
  rendered.get("/boom", boom);
  let server = TestServer::spawn(rendered).await;
  let res = server.get("/boom").await;
  assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
  assert_eq!(
    res.json::<serde_json::Value>(),
    serde_json::json!({ "status": 500 })
  );
  server.shutdown().await.unwrap();
}
