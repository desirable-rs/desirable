//! Test tools: the cookie jar, the in-memory `TestClient`, and streamed
//! request bodies on both clients.

use desirable::http::StatusCode;
use desirable::http::header::{HeaderName, HeaderValue, SET_COOKIE};
use desirable::test::{TestClient, TestServer};
use desirable::{Body, Error, Middleware, Next, Request, Response, Result, Router};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Marked {
  hits: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl Middleware for Marked {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    self.hits.fetch_add(1, Ordering::SeqCst);
    let mut response = next.run(req).await?;
    response.set_header(
      HeaderName::from_static("x-marked"),
      HeaderValue::from_static("yes"),
    );
    Ok(response)
  }
}

async fn panicking(_req: Request) -> &'static str {
  panic!("in-memory panic");
}

fn cookie_response(body: &'static str, cookies: &[HeaderValue]) -> Response {
  let mut response = Response::builder()
    .text(body)
    .expect("static response builds");
  for cookie in cookies {
    response.append_header(SET_COOKIE, cookie.clone());
  }
  response
}

fn session_app() -> Router {
  let mut app = Router::new();
  app.get("/login", |_| async {
    cookie_response(
      "ok",
      &[
        HeaderValue::from_static("session=abc123; Path=/; HttpOnly"),
        HeaderValue::from_static("theme=dark; Path=/"),
      ],
    )
  });
  app.get("/logout", |_| async {
    cookie_response(
      "bye",
      &[HeaderValue::from_static("session=; Max-Age=0; Path=/")],
    )
  });
  app.get("/me", |req: Request| async move {
    let session = req
      .cookie("session")
      .map(|cookie| cookie.value().to_string())
      .unwrap_or_else(|| "none".to_string());
    let theme = req
      .cookie("theme")
      .map(|cookie| cookie.value().to_string())
      .unwrap_or_else(|| "none".to_string());
    format!("{session}/{theme}")
  });
  app.get("/cookie-header", |req: Request| async move {
    req
      .header("cookie")
      .and_then(|value| value.to_str().ok())
      .unwrap_or("-")
      .to_string()
  });
  app
}

#[tokio::test]
async fn test_client_serves_requests_without_a_socket() {
  let mut app = Router::new();
  app.get("/hello", |_| async { "hi" });
  app.post("/echo", |mut req: Request| async move {
    let body: serde_json::Value = req.json().await?;
    Ok::<_, Error>(Response::json_ok(body))
  });
  app.get("/hdr", |req: Request| async move {
    req
      .header("x-test")
      .and_then(|value| value.to_str().ok())
      .unwrap_or("-")
      .to_string()
  });

  let client = TestClient::new(app);

  let res = client.get("/hello").await;
  assert_eq!(res.status(), StatusCode::OK);
  assert_eq!(res.text(), "hi");

  let res = client.post("/echo", r#"{"a":1}"#).await;
  assert_eq!(
    res.json::<serde_json::Value>(),
    serde_json::json!({ "a": 1 })
  );

  let res = client
    .request_with("GET", "/hdr", &[("x-test", "yes")], None)
    .await;
  assert_eq!(res.text(), "yes");

  assert_eq!(client.get("/missing").await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_client_runs_middleware_state_and_panic_containment() {
  let hits = Arc::new(AtomicUsize::new(0));
  let mut app = Router::new().with_state(42u32);
  app.with(Marked {
    hits: Arc::clone(&hits),
  });
  app.get("/state", |req: Request| async move {
    format!("{}", req.state::<u32>().map(|value| *value).unwrap_or(0))
  });
  app.get("/panic", panicking);

  let client = TestClient::new(app);

  let res = client.get("/state").await;
  assert_eq!(
    res.header("x-marked").and_then(|value| value.to_str().ok()),
    Some("yes")
  );
  assert_eq!(res.text(), "42");
  assert_eq!(hits.load(Ordering::SeqCst), 1);

  // A panicking handler becomes a 500 through the server's containment.
  let res = client.get("/panic").await;
  assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
  assert_eq!(res.text(), "internal server error");

  // The client keeps working afterwards (the panic request ran the
  // middleware too, so this is the third hit).
  assert_eq!(client.get("/state").await.text(), "42");
  assert_eq!(hits.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn cookie_jar_on_test_server_stores_replays_and_deletes() {
  let server = TestServer::spawn(session_app()).await.cookie_jar();

  // Nothing stored yet.
  assert_eq!(server.cookie("session"), None);
  assert_eq!(server.get("/me").await.text(), "none/none");

  // Login stores both Set-Cookie values.
  server.get("/login").await;
  assert_eq!(server.cookie("session").as_deref(), Some("abc123"));
  assert_eq!(server.cookie("theme").as_deref(), Some("dark"));

  // The jar replays them as one Cookie header.
  assert_eq!(server.get("/me").await.text(), "abc123/dark");
  assert_eq!(
    server.get("/cookie-header").await.text(),
    "session=abc123; theme=dark"
  );

  // An explicit Cookie header wins wholesale.
  let res = server
    .request_with("GET", "/cookie-header", &[("Cookie", "manual=1")], None)
    .await;
  assert_eq!(res.text(), "manual=1");

  // Max-Age=0 deletes the named cookie; the others stay.
  server.get("/logout").await;
  assert_eq!(server.cookie("session"), None);
  assert_eq!(server.cookie("theme").as_deref(), Some("dark"));
  assert_eq!(server.get("/me").await.text(), "none/dark");

  // clear_cookies empties the jar.
  server.clear_cookies();
  assert_eq!(server.cookie("theme"), None);
  assert_eq!(server.get("/cookie-header").await.text(), "-");

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn cookie_jar_is_off_by_default() {
  let server = TestServer::spawn(session_app()).await;
  server.get("/login").await;
  assert_eq!(server.cookie("session"), None);
  assert_eq!(server.get("/me").await.text(), "none/none");
  assert_eq!(server.get("/cookie-header").await.text(), "-");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn cookie_jar_on_test_client() {
  let client = TestClient::new(session_app()).cookie_jar();
  assert_eq!(client.get("/me").await.text(), "none/none");

  client.get("/login").await;
  assert_eq!(client.cookie("session").as_deref(), Some("abc123"));
  assert_eq!(client.get("/me").await.text(), "abc123/dark");

  client.get("/logout").await;
  assert_eq!(client.cookie("session"), None);
  assert_eq!(client.get("/me").await.text(), "none/dark");

  client.clear_cookies();
  assert_eq!(client.cookie("theme"), None);

  // Without the jar, nothing is stored or replayed.
  let plain = TestClient::new(session_app());
  plain.get("/login").await;
  assert_eq!(plain.cookie("session"), None);
  assert_eq!(plain.get("/me").await.text(), "none/none");
}

fn stream_app() -> Router {
  let mut app = Router::new();
  app.post("/count", |mut req: Request| async move {
    let mut stream = std::pin::pin!(req.body_stream());
    let (mut chunks, mut total) = (0u32, 0usize);
    loop {
      let next = std::future::poll_fn(|cx| {
        use futures_core::Stream as _;
        std::pin::Pin::new(&mut stream).poll_next(cx)
      })
      .await;
      match next {
        Some(Ok(chunk)) => {
          chunks += 1;
          total += chunk.len();
        }
        Some(Err(err)) => return Err(err),
        None => break,
      }
    }
    Ok::<_, Error>(Response::builder().text(format!("{chunks}:{total}")))
  });
  app
}

/// `request_stream` bodies arrive in order and complete; chunk coalescing by
/// the transport is allowed, so only the total is asserted exactly.
#[tokio::test]
async fn request_stream_works_on_test_server() {
  let server = TestServer::spawn(stream_app()).await;
  let (sender, body) = Body::channel(2);
  tokio::spawn(async move {
    for chunk in ["hello ", "streamed ", "world"] {
      if sender.send(chunk).await.is_err() {
        break;
      }
    }
  });
  let res = server.request_stream("POST", "/count", &[], body).await;
  assert_eq!(res.status(), StatusCode::OK);
  let text = res.text();
  let (chunks, total) = text.split_once(':').expect("chunks:total");
  assert_eq!(total, "20");
  assert!(chunks.parse::<u32>().unwrap() >= 1, "got: {text}");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn request_stream_works_on_test_client() {
  let client = TestClient::new(stream_app());
  let (sender, body) = Body::channel(2);
  tokio::spawn(async move {
    for chunk in ["hello ", "streamed ", "world"] {
      if sender.send(chunk).await.is_err() {
        break;
      }
    }
  });
  let res = client.request_stream("POST", "/count", &[], body).await;
  assert_eq!(res.status(), StatusCode::OK);
  let text = res.text();
  let (_, total) = text.split_once(':').expect("chunks:total");
  assert_eq!(total, "20");
}

#[tokio::test]
async fn test_client_clones_share_the_cookie_jar() {
  let client = TestClient::new(session_app()).cookie_jar();
  let clone = client.clone();

  // A login on one clone is visible to the other and to the original.
  clone.get("/login").await;
  assert_eq!(client.cookie("session").as_deref(), Some("abc123"));
  assert_eq!(client.get("/me").await.text(), "abc123/dark");

  // Clones can be moved into tasks.
  let handle = tokio::spawn(async move { clone.get("/me").await.text() });
  assert_eq!(handle.await.unwrap(), "abc123/dark");
}

#[tokio::test]
async fn test_client_enforces_the_server_body_limit() {
  let mut app = Router::new();
  app.post("/echo", |mut req: Request| async move {
    let body: serde_json::Value = req.json().await?;
    Ok::<_, Error>(Response::json_ok(body))
  });
  let client = TestClient::new(app);

  // The default 2 MiB server limit applies through the in-memory path too.
  let big = vec![b'x'; 3 * 1024 * 1024];
  let res = client.post("/echo", big).await;
  assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn cookie_jar_honors_expires() {
  let mut app = Router::new();
  app.get("/set", |req: Request| async move {
    let mode = req
      .query::<std::collections::HashMap<String, String>>()
      .ok()
      .flatten()
      .and_then(|query| query.get("mode").cloned())
      .unwrap_or_default();
    match mode.as_str() {
      "past" => cookie_response(
        "ok",
        &[HeaderValue::from_static(
          "session=; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
        )],
      ),
      "future" => cookie_response(
        "ok",
        &[HeaderValue::from_static(
          "theme=dark; Expires=Wed, 21 Oct 2099 07:28:00 GMT",
        )],
      ),
      _ => cookie_response("ok", &[HeaderValue::from_static("session=abc; Path=/")]),
    }
  });
  app.get("/echo", |req: Request| async move {
    let session = req
      .cookie("session")
      .map(|cookie| cookie.value().to_string())
      .unwrap_or_else(|| "-".to_string());
    let theme = req
      .cookie("theme")
      .map(|cookie| cookie.value().to_string())
      .unwrap_or_else(|| "-".to_string());
    format!("{session}/{theme}")
  });

  let client = TestClient::new(app).cookie_jar();
  client.get("/set").await;
  assert_eq!(client.cookie("session").as_deref(), Some("abc"));

  // A future Expires is stored and replayed.
  client.get("/set?mode=future").await;
  assert_eq!(client.cookie("theme").as_deref(), Some("dark"));
  assert_eq!(client.get("/echo").await.text(), "abc/dark");

  // A past Expires deletes the stored cookie.
  client.get("/set?mode=past").await;
  assert_eq!(client.cookie("session"), None);
  assert_eq!(client.get("/echo").await.text(), "-/dark");
}

#[tokio::test]
async fn test_client_body_limit_knobs() {
  let client = TestClient::new(stream_app()).body_limit(64 * 1024);
  let res = client.post("/count", vec![b'x'; 128 * 1024]).await;
  assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);

  let client = TestClient::new(stream_app()).no_body_limit();
  let big = vec![b'x'; 3 * 1024 * 1024];
  let res = client.post("/count", big).await;
  assert_eq!(res.status(), StatusCode::OK);
  let text = res.text();
  let (_, total) = text.split_once(':').expect("chunks:total");
  assert_eq!(total, "3145728");
}

#[tokio::test]
async fn test_client_trusted_proxies_and_client_ip() {
  fn app() -> Router {
    let mut app = Router::new();
    app.get("/info", |req: Request| async move {
      format!(
        "{}|{}|{}",
        req.scheme(),
        req.host().unwrap_or("-"),
        req
          .client_ip()
          .map(|ip| ip.to_string())
          .unwrap_or_else(|| "-".to_string())
      )
    });
    app
  }

  let forwarded = [
    ("x-forwarded-proto", "https"),
    ("x-forwarded-host", "api.example.com"),
  ];

  // Default client: loopback peer, no trusted proxies — forwarded headers
  // are ignored, and client_ip() is the loopback peer.
  let client = TestClient::new(app());
  let res = client.request_with("GET", "/info", &forwarded, None).await;
  assert_eq!(res.text(), "http|localhost|127.0.0.1");

  // Trusted proxies: the loopback peer is trusted, so forwarded headers and
  // X-Forwarded-For resolve.
  let client = TestClient::new(app()).trusted_proxies(["127.0.0.0/8"]);
  let res = client.request_with("GET", "/info", &forwarded, None).await;
  assert_eq!(res.text(), "https|api.example.com|127.0.0.1");
  let res = client
    .request_with("GET", "/info", &[("x-forwarded-for", "203.0.113.7")], None)
    .await;
  assert_eq!(res.text(), "http|localhost|203.0.113.7");
}
