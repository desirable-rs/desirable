//! Combining request limits with logging and compression.
//!
//! Run: `cargo run -p example-middleware-tour`, then try:
//!
//! ```sh
//! curl -i http://127.0.0.1:3000/              # watch the request id + CORS headers
//! for i in 1 2 3 4 5 6; do curl -s -o /dev/null -w "%{http_code}\n" http://127.0.0.1:3000/; done
//!                                             # 6th call → 429 (rate limit)
//! curl -i -X POST --data-binary @bigfile http://127.0.0.1:3000/upload   # → 413
//! ```
//!
//! Check the access event for a route template and a trace ID.
//! ```sh
//! curl -i -H 'traceparent: 00-0123456789abcdef0123456789abcdef-0123456789abcdef-01' 'http://127.0.0.1:3000/items/42?debug=yes'
//! ```
//!
//! Try two overlapping requests on a fresh server. One gets a 503 immediately.
//! ```sh
//! curl -i http://127.0.0.1:3000/slow &
//! curl -i http://127.0.0.1:3000/slow
//! wait
//! ```
//!
//! `with` covers the entire router. `scope` covers the block passed to it.

use std::time::Duration;

use desirable::{
  BodyLimit, ConcurrencyLimit, Cors, Logger, RateLimit, Request, RequestId, Response, Router,
  Timeout, TraceContext,
};

#[tokio::main]
async fn main() -> desirable::Result<()> {
  tracing_subscriber::fmt().compact().init();
  let mut app = Router::new().with_state(std::collections::HashMap::<String, String>::new());

  app.with(RequestId); // echoes X-Request-Id on every response
  app.with(TraceContext);
  app.with(Logger::structured()); // Include rejections, omit raw paths and request IDs.
  app.with(Cors::new().allow_origin("http://localhost:5173"));
  app.with(Timeout::new(Duration::from_secs(30))); // slow handler → 408
  app.with(BodyLimit::new(1024 * 1024)); // >1 MiB body → 413
  app.with(RateLimit::per_second(5)); // burst of 5, then 429 + Retry-After
  app.with(desirable::Compression::new()); // gzip eligible responses (feature)

  app.get("/", |_| async { "middleware tour" });

  app.get("/items/:id", |_| async { "item" });

  app.post("/upload", |mut req: Request| async move {
    let _value: serde_json::Value = req.json().await?;
    Ok::<_, desirable::Error>(Response::builder().text("uploaded"))
  });

  // Only this route uses the single worker. The homepage stays responsive.
  app.scope(ConcurrencyLimit::new(1), |app| {
    app.get("/slow", |_| async {
      tokio::time::sleep(Duration::from_secs(1)).await;
      "finished"
    });
  });

  desirable::new("127.0.0.1:3000").run(app).await
}
