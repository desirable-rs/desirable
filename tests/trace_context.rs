//! Request-local upstream correlation and explicit response precedence.
use std::sync::{Arc, Mutex};

use desirable::test::TestClient;
use desirable::{Error, Request, Response, Router, TraceContext};
use hyper::StatusCode;
use tracing_subscriber::layer::SubscriberExt;

// Registering the request callsite on a second thread during subscriber
// installation can cache disabled interest. Serialize this binary's dispatches.
static DISPATCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const PARENT: &str = "00-0123456789abcdef0123456789abcdef-1234567890abcdef-01";

fn client() -> TestClient {
  let mut app = Router::new();
  app.with(TraceContext);
  app.get("/", |req: Request| async move {
    let m = req.trace_context().unwrap();
    format!(
      "{}:{}:{}",
      m.trace_id().unwrap_or("-"),
      m.tracestate().len(),
      m.baggage().len()
    )
  });
  app.get("/override", |_| async {
    Response::builder()
      .header(
        hyper::header::HeaderName::from_static("traceparent"),
        hyper::header::HeaderValue::from_static("explicit"),
      )
      .text("ok")
  });
  app.get("/error", |_| async {
    Err::<(), _>(Error::with_status(StatusCode::BAD_REQUEST, "invalid"))
  });
  TestClient::new(app)
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<(String, String)>>>);

impl tracing::field::Visit for Capture {
  fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
    self
      .0
      .lock()
      .unwrap()
      .push((field.name().to_owned(), format!("{value:?}")));
  }
  fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
    self
      .0
      .lock()
      .unwrap()
      .push((field.name().to_owned(), value.to_owned()));
  }
}

impl<S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>>
  tracing_subscriber::Layer<S> for Capture
{
  fn on_record(
    &self,
    id: &tracing::Id,
    values: &tracing::span::Record<'_>,
    ctx: tracing_subscriber::layer::Context<'_, S>,
  ) {
    if ctx.span(id).is_some_and(|span| span.name() == "request") {
      values.record(&mut self.clone());
    }
  }
}

#[tokio::test]
async fn records_ids_on_request_span_and_keeps_auxiliary_headers_private() {
  let _dispatch = DISPATCH.lock().await;
  let capture = Capture::default();
  let subscriber = tracing_subscriber::registry().with(capture.clone());
  let _guard = tracing::subscriber::set_default(subscriber);
  let c = client();
  let headers = [
    ("traceparent", PARENT),
    ("tracestate", "vendor=private"),
    ("baggage", "a=private"),
  ];
  let res = c.request_with("GET", "/", &headers, None).await;
  assert_eq!(res.header_str("traceparent"), Some(PARENT));
  assert!(res.header("tracestate").is_none() && res.header("baggage").is_none());
  assert_eq!(res.text(), "0123456789abcdef0123456789abcdef:1:1");
  {
    let fields = capture.0.lock().unwrap();
    assert!(
      fields.contains(&("trace_id".into(), PARENT[3..35].into())),
      "{fields:?}"
    );
    assert!(fields.contains(&("parent_span_id".into(), PARENT[36..52].into())));
    assert!(!fields.iter().any(|(_, v)| v.contains("private")));
  }
  let res = c.request_with("GET", "/override", &headers, None).await;
  assert_eq!(res.header_str("traceparent"), Some("explicit"));
  assert_eq!(res.header_all("traceparent").len(), 1);
  let res = c.request_with("GET", "/error", &headers, None).await;
  assert_eq!(res.status(), 400);
  assert_eq!(res.header_str("traceparent"), Some(PARENT));
}

#[tokio::test]
async fn malformed_or_duplicate_parents_do_not_reject_requests() {
  let _dispatch = DISPATCH.lock().await;
  let c = client();
  for parent in [
    "bad",
    "00-00000000000000000000000000000000-1234567890abcdef-01",
    "00-0123456789abcdef0123456789abcdef-0000000000000000-01",
    "01-0123456789abcdef0123456789abcdef-1234567890abcdef-01",
    "00-0123456789abcdef0123456789abcdef-1234567890abcdef-0F",
    "00-0123456789abcdef0123456789abcdef-1234567890abcdef-gg",
  ] {
    let res = c
      .request_with(
        "GET",
        "/",
        &[
          ("traceparent", parent),
          ("tracestate", "x=y"),
          ("baggage", "a=b"),
        ],
        None,
      )
      .await;
    assert_eq!(res.status(), 200);
    assert!(res.header("traceparent").is_none());
    assert_eq!(res.text(), "-:0:1");
  }
  assert_eq!(c.get("/").await.text(), "-:0:0");
  let res = c
    .request_with(
      "GET",
      "/",
      &[("traceparent", PARENT), ("traceparent", PARENT)],
      None,
    )
    .await;
  assert!(res.header("traceparent").is_none());
  let big = "a".repeat(8193);
  let res = c
    .request_with(
      "GET",
      "/",
      &[
        ("traceparent", PARENT),
        ("tracestate", &big),
        ("baggage", &big[..4096]),
        ("baggage", &big[..4096]),
      ],
      None,
    )
    .await;
  assert_eq!(res.text(), "0123456789abcdef0123456789abcdef:0:0");
}
