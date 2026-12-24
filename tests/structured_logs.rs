//! Verify access events at the HTTP boundary, including cancellation.
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::sync::{Notify, mpsc};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::SubscriberExt;

use desirable::http::StatusCode;
use desirable::test::TestServer;
use desirable::{
  Body, ConcurrencyLimit, Logger, Metrics, Request, RequestId, Response, Router, Timeout,
  TraceContext, error_msg,
};

#[derive(Debug, Default)]
struct Fields(BTreeMap<String, String>);

impl Visit for Fields {
  fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
    self.0.insert(field.name().into(), format!("{value:?}"));
  }
  fn record_str(&mut self, field: &Field, value: &str) {
    self.0.insert(field.name().into(), value.into());
  }
  fn record_u64(&mut self, field: &Field, value: u64) {
    self.0.insert(field.name().into(), value.to_string());
  }
}

struct Capture(mpsc::UnboundedSender<Fields>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
  fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
    if event.metadata().target() == "desirable::access" {
      assert!(event.is_root());
      assert_eq!(*event.metadata().level(), tracing::Level::INFO);
      let mut fields = Fields::default();
      event.record(&mut fields);
      self.0.send(fields).unwrap();
    }
  }
}

type Events = mpsc::UnboundedReceiver<Fields>;

async fn response(events: &mut Events, route: &str, status: u16) -> BTreeMap<String, String> {
  let Fields(fields) = events.recv().await.unwrap();
  assert_eq!(fields["route"], route);
  assert_eq!(fields["status"], status.to_string());
  assert_eq!(fields["outcome"], "response");
  assert!(fields["duration_us"].parse::<u64>().is_ok());
  assert!(!format!("{fields:?}").contains("PRIVATE"));
  fields
}

async fn rendered_responses(events: &mut Events) {
  let metrics = Metrics::new().with_route_metrics();
  let mut child = Router::new().error_handler(|_| {
    Response::builder()
      .status(StatusCode::UNPROCESSABLE_ENTITY)
      .text("invalid")
      .unwrap()
  });
  child.get("/users/:id", |_| async {
    Err::<(), _>(error_msg("PRIVATE-error"))
  });
  let mut app = Router::new();
  app
    .with(RequestId)
    .with(TraceContext)
    .with(metrics.clone())
    .with(Logger::structured());
  app.nest("/teams/:team", child);
  async fn panic_handler(_: Request) -> Response {
    panic!("PRIVATE-panic")
  }
  app.get("/panic", panic_handler);
  let mut timed = Router::new().prefix("/work");
  timed.with(Timeout::new(Duration::from_millis(20)));
  timed.get("/slow", |_| std::future::pending::<String>());
  app.merge(timed);
  let server = TestServer::spawn(app).await;
  let headers = [
    (
      "traceparent",
      "00-0123456789abcdef0123456789abcdef-0123456789abcdef-01",
    ),
    ("baggage", "a=PRIVATE-baggage"),
    ("authorization", "Bearer PRIVATE-token"),
    ("x-request-id", "PRIVATE-id"),
  ];
  for (method, path, route, status) in [
    (
      "GET",
      "/teams/PRIVATE-team/users/PRIVATE-user?q=PRIVATE-query",
      "/teams/:team/users/:id",
      422,
    ),
    ("GET", "/PRIVATE-missing", "<not_found>", 404),
    ("POST", "/panic", "<method_not_allowed>", 405),
    ("GET", "/panic", "/panic", 500),
    ("GET", "/work/slow", "/work/slow", 408),
  ] {
    let r = server.request_with(method, path, &headers, None).await;
    assert_eq!(r.status(), status);
    let fields = response(events, route, status).await;
    assert_eq!(fields["method"], method);
    assert_eq!(fields["trace_id"], "0123456789abcdef0123456789abcdef");
    assert!(!fields.contains_key("request_id"));
    let row = metrics
      .route_snapshots()
      .into_iter()
      .find(|row| row.route == route)
      .unwrap();
    assert_eq!(row.responses[usize::from(status / 100) - 1], 1);
  }
  server.shutdown().await.unwrap();
}

async fn retained_request(events: &mut Events) {
  let (tx, mut rx) = mpsc::channel(1);
  let mut app = Router::new();
  app
    .with(RequestId)
    .with(Logger::structured())
    .with(Logger::structured().with_request_id());
  app.get("/", move |req: Request| {
    tx.try_send(req).unwrap();
    async { "ok" }
  });
  let server = TestServer::spawn(app).await;
  let r = server.get("/").await;
  let held = rx.recv().await.unwrap();
  let first = response(events, "/", 200).await;
  assert!(!first.contains_key("request_id") && !first.contains_key("trace_id"));
  let second = response(events, "/", 200).await;
  assert_eq!(second["request_id"], r.header_str("x-request-id").unwrap());
  drop(held);
  server.shutdown().await.unwrap();
  assert!(events.is_empty());
}

async fn reset_and_overload(events: &mut Events) {
  let entered = Arc::new(Notify::new());
  let metrics = Metrics::new().with_route_metrics();
  let mut app = Router::new();
  app
    .with(Logger::structured())
    .with(metrics.clone())
    .with(ConcurrencyLimit::new(1));
  app.get("/hold", {
    let entered = entered.clone();
    move |_| {
      let entered = entered.clone();
      async move {
        entered.notify_one();
        std::future::pending::<String>().await
      }
    }
  });
  let server = TestServer::spawn(app).await;
  let io = TokioIo::new(tokio::net::TcpStream::connect(server.addr()).await.unwrap());
  let (mut client, conn) =
    hyper::client::conn::http2::handshake::<_, _, Body>(TokioExecutor::new(), io)
      .await
      .unwrap();
  let driver = tokio::spawn(conn);
  let held = client.send_request(
    hyper::Request::get(server.url("/hold"))
      .version(hyper::Version::HTTP_2)
      .body(Body::empty())
      .unwrap(),
  );
  entered.notified().await;
  assert_eq!(server.get("/hold").await.status(), 503);
  response(events, "/hold", 503).await;
  drop(held);
  let Fields(fields) = events.recv().await.unwrap();
  assert_eq!(fields["outcome"], "cancelled");
  assert_eq!(fields["route"], "/hold");
  assert!(!fields.contains_key("status"));
  let row = &metrics.route_snapshots()[0];
  assert_eq!((row.requests, row.completed, row.responses[4]), (2, 1, 1));
  drop(client);
  driver.abort();
  server.shutdown().await.unwrap();
}

#[cfg(feature = "websocket")]
async fn upgrade(events: &mut Events) {
  let mut app = Router::new();
  let metrics = Metrics::new().with_route_metrics();
  app.with(Logger::structured()).with(metrics.clone());
  app.websocket("/ws", |mut conn| async move {
    let _ = conn.recv().await;
  });
  let server = TestServer::spawn(app).await;
  let (mut ws, r) = tokio_tungstenite::connect_async(format!("ws://{}/ws", server.addr()))
    .await
    .unwrap();
  assert_eq!(r.status(), 101);
  response(events, "/ws", 101).await;
  assert_eq!(metrics.route_snapshots()[0].responses[0], 1);
  ws.close(None).await.unwrap();
  server.shutdown().await.unwrap();
}

// Keep one thread-local subscriber for this binary so callsite interest stays stable.
#[tokio::test]
async fn structured_access_events() {
  let (tx, mut events) = mpsc::unbounded_channel();
  let _guard = tracing::subscriber::set_default(tracing_subscriber::registry().with(Capture(tx)));
  tokio::time::timeout(Duration::from_secs(15), async {
    rendered_responses(&mut events).await;
    retained_request(&mut events).await;
    reset_and_overload(&mut events).await;
    #[cfg(feature = "websocket")]
    upgrade(&mut events).await;
    assert!(events.is_empty());
  })
  .await
  .expect("access event or HTTP operation timed out");
}
