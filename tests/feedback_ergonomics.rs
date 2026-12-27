//! Ergonomics and precedence fixes from real-application feedback:
//! status-aware response helpers, request byte/query helpers, per-path
//! body-limit and timeout overrides, configurable middleware rejections,
//! and the multipart test builder.

use std::time::Duration;

use desirable::http::StatusCode;
use desirable::test::{TestClient, TestServer};
use desirable::{
  BodyLimit, ConcurrencyLimit, Csrf, Error, Middleware, Next, RateLimit, Request, Response, Router,
  Timeout,
};

struct RewritePath;

#[async_trait::async_trait]
impl Middleware for RewritePath {
  async fn handle(&self, mut req: Request, next: Next<'_>) -> desirable::Result {
    let uri = req.hyper().uri();
    if let Some(rest) = uri.path().strip_prefix("/old/") {
      let mut path = format!("/new/{rest}");
      if let Some(query) = uri.query() {
        path.push('?');
        path.push_str(query);
      }
      let mut parts = uri.clone().into_parts();
      parts.path_and_query = Some(path.parse().expect("valid rewrite path"));
      *req.hyper_mut().uri_mut() =
        desirable::http::Uri::from_parts(parts).expect("valid rewrite uri");
    }
    next.run(req).await
  }
}

#[tokio::test]
async fn response_status_helpers_keep_status_and_content_type() {
  let json = Response::json(
    StatusCode::UNAUTHORIZED,
    serde_json::json!({ "code": 401, "message": "unauthorized" }),
  );
  assert_eq!(json.status(), StatusCode::UNAUTHORIZED);
  assert_eq!(
    json.headers()[desirable::header::CONTENT_TYPE],
    "application/json"
  );

  let text = Response::status_text(StatusCode::NOT_FOUND, "not found");
  assert_eq!(text.status(), StatusCode::NOT_FOUND);
  assert_eq!(
    text.headers()[desirable::header::CONTENT_TYPE],
    "text/plain; charset=utf-8"
  );

  // json_ok() is the explicit 200-only constructor.
  let ok = Response::json_ok(serde_json::json!({ "ok": true }));
  assert_eq!(ok.status(), StatusCode::OK);
}

#[tokio::test]
async fn request_bytes_reads_raw_body_under_the_limit() {
  let mut app = Router::new();
  app.put("/raw", |mut req: Request| async move {
    let bytes = req.bytes().await?;
    Ok::<_, Error>(format!("{}", bytes.len()))
  });
  let client = TestClient::new(app).body_limit(16);

  let ok = client.put("/raw", "0123456789").await;
  assert_eq!(ok.status(), StatusCode::OK);
  assert_eq!(ok.text(), "10");

  let too_big = client.put("/raw", "x".repeat(64)).await;
  assert_eq!(too_big.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn request_query_required_rejects_missing_query_with_400() {
  #[derive(serde::Deserialize)]
  struct Search {
    q: String,
  }

  let mut app = Router::new();
  app.get("/search", |req: Request| async move {
    let query: Search = req.query_required()?;
    Ok::<_, Error>(format!("q={}", query.q))
  });
  let client = TestClient::new(app);

  let ok = client.get("/search?q=rust").await;
  assert_eq!(ok.status(), StatusCode::OK);
  assert_eq!(ok.text(), "q=rust");

  let missing = client.get("/search").await;
  assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn router_body_limit_for_overrides_outer_middleware_for_matching_paths() {
  let mut app = Router::new();
  app.with(BodyLimit::new(1024));
  app.body_limit_for("/uploads/*", 4096);
  app.post("/uploads/:key", |mut req: Request| async move {
    Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
  });
  app.post("/api", |mut req: Request| async move {
    Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
  });
  app.post("/upload-other", |mut req: Request| async move {
    Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
  });

  let client = TestClient::new(app);
  let body = vec![b'x'; 2048];
  assert_eq!(
    client
      .post("/uploads/file.bin", body.clone())
      .await
      .status(),
    StatusCode::OK
  );
  // Boundary check: `/upload-other` does not match `/uploads/*`.
  assert_eq!(
    client.post("/upload-other", body.clone()).await.status(),
    StatusCode::PAYLOAD_TOO_LARGE
  );
  assert_eq!(
    client.post("/api", body).await.status(),
    StatusCode::PAYLOAD_TOO_LARGE
  );
}

#[tokio::test]
async fn body_limit_for_path_on_the_middleware_raises_specific_paths() {
  let mut app = Router::new();
  app.with(BodyLimit::new(1024).for_path("/uploads/*", 4096));
  app.post("/uploads/:key", |mut req: Request| async move {
    Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
  });
  app.post("/api", |mut req: Request| async move {
    Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
  });

  let client = TestClient::new(app);
  let body = vec![b'x'; 2048];
  assert_eq!(
    client.post("/uploads/a", body.clone()).await.status(),
    StatusCode::OK
  );
  assert_eq!(
    client.post("/api", body).await.status(),
    StatusCode::PAYLOAD_TOO_LARGE
  );
}

#[tokio::test]
async fn multiple_body_limits_never_raise_the_smallest_limit() {
  let mut app = Router::new();
  app.with(BodyLimit::new(512));
  app.scope(BodyLimit::new(4096), |app| {
    app.post("/upload", |mut req: Request| async move {
      Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
    });
  });

  let client = TestClient::new(app);
  let response = client.post("/upload", vec![b'x'; 1024]).await;
  assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn nested_router_body_limit_cannot_raise_the_parent_limit() {
  let mut child = Router::new();
  child.with(BodyLimit::new(4096));
  child.post("/upload", |mut req: Request| async move {
    Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
  });

  let mut app = Router::new();
  app.with(BodyLimit::new(512));
  app.nest("/child", child);

  let client = TestClient::new(app);
  let response = client.post("/child/upload", vec![b'x'; 1024]).await;
  assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn router_timeout_for_extends_matching_paths_on_the_same_router() {
  let mut app = Router::new();
  app.with(Timeout::new(Duration::from_millis(40)));
  app.timeout_for("/slow", Duration::from_secs(2));
  app.get("/slow", |_| async {
    tokio::time::sleep(Duration::from_millis(120)).await;
    "slow-done"
  });
  app.get("/fast", |_| async {
    tokio::time::sleep(Duration::from_millis(120)).await;
    "fast-done"
  });

  let client = TestClient::new(app);
  let slow = client.get("/slow").await;
  assert_eq!(slow.status(), StatusCode::OK);
  assert_eq!(slow.text(), "slow-done");
  let fast = client.get("/fast").await;
  assert_eq!(fast.status(), StatusCode::REQUEST_TIMEOUT);
}

#[tokio::test]
async fn timeout_for_path_on_the_middleware_extends_matching_paths() {
  let mut app = Router::new();
  app.with(Timeout::new(Duration::from_millis(40)).for_path("/slow", Duration::from_secs(2)));
  app.get("/slow", |_| async {
    tokio::time::sleep(Duration::from_millis(120)).await;
    "slow-done"
  });
  app.get("/fast", |_| async {
    tokio::time::sleep(Duration::from_millis(120)).await;
    "fast-done"
  });

  let client = TestClient::new(app);
  assert_eq!(client.get("/slow").await.status(), StatusCode::OK);
  assert_eq!(
    client.get("/fast").await.status(),
    StatusCode::REQUEST_TIMEOUT
  );
}

#[tokio::test]
async fn prefixed_router_override_patterns_apply_the_prefix() {
  let mut app = Router::new().prefix("/v1");
  app.with(BodyLimit::new(512));
  app.body_limit_for("/uploads/*", 4096);
  app.post("/uploads/:key", |mut req: Request| async move {
    Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
  });
  app.post("/api", |mut req: Request| async move {
    Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
  });

  let client = TestClient::new(app);
  let body = vec![b'x'; 1024];
  assert_eq!(
    client.post("/v1/uploads/a", body.clone()).await.status(),
    StatusCode::OK
  );
  assert_eq!(
    client.post("/v1/api", body).await.status(),
    StatusCode::PAYLOAD_TOO_LARGE
  );
}

#[tokio::test]
async fn router_error_handler_renders_middleware_rejections_as_json() {
  let mut app = Router::new().error_handler(|err| {
    Response::json(
      err.status(),
      serde_json::json!({ "code": err.status().as_u16(), "message": err.public_message() }),
    )
  });
  app.with(
    RateLimit::new(1, 0.0)
      .key_by(|req| Some(req.header_str("tenant").unwrap_or_default().to_owned())),
  );
  app.with(BodyLimit::new(64));
  app.post("/items", |mut req: Request| async move {
    let body = req.bytes().await?;
    Ok::<_, Error>(format!("{}", body.len()))
  });

  let client = TestClient::new(app);
  // Body limit rejection (declared Content-Length path).
  let res = client
    .request_with(
      "POST",
      "/items",
      &[("tenant", "a")],
      Some(vec![b'x'; 1024].into()),
    )
    .await;
  assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
  assert_eq!(res.header_str("content-type"), Some("application/json"));
  assert_eq!(
    res.json::<serde_json::Value>(),
    serde_json::json!({ "code": 413, "message": "request body too large" })
  );

  // Rate-limit rejection through the same renderer, Retry-After preserved.
  assert_eq!(
    client
      .request_with("POST", "/items", &[("tenant", "b")], None)
      .await
      .status(),
    StatusCode::OK
  );
  let limited = client
    .request_with("POST", "/items", &[("tenant", "b")], None)
    .await;
  assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
  assert_eq!(limited.header_str("retry-after"), Some("1"));
  assert_eq!(
    limited.json::<serde_json::Value>(),
    serde_json::json!({ "code": 429, "message": "too many requests" })
  );
}

#[tokio::test]
async fn timeout_rejection_uses_the_router_error_handler() {
  let mut app = Router::new().error_handler(|err| {
    Response::json(
      err.status(),
      serde_json::json!({ "code": err.status().as_u16(), "message": err.public_message() }),
    )
  });
  app.with(Timeout::new(Duration::from_millis(30)));
  app.get("/slow", |_| std::future::pending::<&'static str>());

  let res = TestClient::new(app).get("/slow").await;
  assert_eq!(res.status(), StatusCode::REQUEST_TIMEOUT);
  assert_eq!(
    res.json::<serde_json::Value>(),
    serde_json::json!({ "code": 408, "message": "request timeout" })
  );
}

#[tokio::test]
async fn csrf_rejection_uses_the_router_error_handler_and_keeps_the_cookie() {
  let mut app = Router::new().error_handler(|err| {
    Response::json(
      err.status(),
      serde_json::json!({ "error": err.public_message() }),
    )
  });
  app.with(Csrf::new());
  app.post("/submit", |_| async { "ok" });

  let res = TestClient::new(app).post("/submit", "").await;
  assert_eq!(res.status(), StatusCode::FORBIDDEN);
  assert_eq!(
    res.json::<serde_json::Value>(),
    serde_json::json!({ "error": "csrf check failed" })
  );
  assert!(
    res
      .header("set-cookie")
      .is_some_and(|value| value.to_str().unwrap().starts_with("csrf_token=")),
    "CSRF token cookie must still be attached to the rendered rejection"
  );
}

#[tokio::test]
async fn concurrency_rejection_uses_the_router_error_handler_and_keeps_headers() {
  let entered = std::sync::Arc::new(tokio::sync::Notify::new());
  let release = std::sync::Arc::new(tokio::sync::Notify::new());
  let mut app = Router::new().error_handler(|err| {
    Response::json(
      err.status(),
      serde_json::json!({ "error": err.public_message() }),
    )
  });
  app.with(ConcurrencyLimit::new(1).retry_after(Duration::from_secs(2)));
  app.get("/hold", {
    let entered = entered.clone();
    let release = release.clone();
    move |_| {
      let entered = entered.clone();
      let release = release.clone();
      async move {
        let wake = release.notified();
        entered.notify_one();
        wake.await;
        "done"
      }
    }
  });

  let server = TestServer::spawn(app).await;
  let client = reqwest_get(server.addr(), "/hold");
  let probe = async {
    entered.notified().await;
    let res = server.get("/hold").await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(res.header_str("retry-after"), Some("2"));
    assert_eq!(res.header_str("cache-control"), Some("no-store"));
    assert_eq!(
      res.json::<serde_json::Value>(),
      serde_json::json!({ "error": "internal server error" })
    );
    release.notify_waiters();
  };
  let (held, ()) = tokio::join!(client, probe);
  assert_eq!(held, StatusCode::OK);
  server.shutdown().await.unwrap();
}

async fn reqwest_get(addr: std::net::SocketAddr, path: &str) -> StatusCode {
  let request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
  let raw = desirable::test::raw_request(addr, &request).await;
  let status_line = raw.lines().next().unwrap_or_default();
  let code = status_line
    .split_whitespace()
    .nth(1)
    .and_then(|value| value.parse::<u16>().ok())
    .expect("valid HTTP status line");
  StatusCode::from_u16(code).unwrap()
}

#[tokio::test]
async fn default_middleware_rejections_keep_static_text_when_no_renderer_is_set() {
  let mut app = Router::new();
  app.with(BodyLimit::new(16));
  app.post("/items", |mut req: Request| async move {
    Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
  });

  let res = TestClient::new(app).post("/items", "x".repeat(64)).await;
  assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
  assert_eq!(
    res.header_str("content-type"),
    Some("text/plain; charset=utf-8")
  );
  assert_eq!(res.text(), "payload too large");
}

#[cfg(feature = "multipart")]
#[tokio::test]
async fn test_clients_build_multipart_forms_and_field_errors_use_question_mark() {
  #[derive(serde::Deserialize, serde::Serialize)]
  struct Summary {
    note: String,
    file_name: String,
    size: usize,
  }

  let build = || {
    let mut app = Router::new();
    app.post("/upload", |mut req: Request| async move {
      let mut mp = req.multipart()?;
      let (mut note, mut file_name, mut size) = (String::new(), String::new(), 0);
      while let Some(mut field) = mp.next_field().await? {
        match field.name() {
          Some("note") => note = field.text().await?,
          Some("file") => {
            file_name = field.file_name().unwrap_or_default().to_string();
            while let Some(chunk) = field.chunk().await? {
              size += chunk.len();
            }
          }
          _ => {}
        }
      }
      Ok::<_, Error>(Response::json_ok(Summary {
        note,
        file_name,
        size,
      }))
    });
    app
  };

  let form = desirable::test::MultipartBody::new()
    .text("note", "hello")
    .file("file", "data.txt", "text/plain", b"content");
  let expected = serde_json::json!({
    "note": "hello",
    "file_name": "data.txt",
    "size": 7,
  });

  let client = TestClient::new(build());
  let res = client.post_multipart("/upload", &form).await;
  assert_eq!(res.status(), StatusCode::OK);
  assert_eq!(res.json::<serde_json::Value>(), expected);

  let server = TestServer::spawn(build()).await;
  let res = server.post_multipart("/upload", &form).await;
  assert_eq!(res.status(), StatusCode::OK);
  assert_eq!(res.json::<serde_json::Value>(), expected);
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn nested_router_body_limit_override_extends_up_the_mount() {
  let mut child = Router::new();
  child.with(BodyLimit::new(512));
  child.body_limit_for("/uploads/*", 4096);
  child.post("/uploads/:key", |mut req: Request| async move {
    Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
  });
  child.post("/api", |mut req: Request| async move {
    Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
  });

  let mut app = Router::new();
  // Parent has the same default 512 limit; the child override must win for
  // the mounted uploads path.
  app.with(BodyLimit::new(512));
  app.nest("/child", child);

  let client = TestClient::new(app);
  let body = vec![b'x'; 1024];
  assert_eq!(
    client.post("/child/uploads/a", body.clone()).await.status(),
    StatusCode::OK
  );
  assert_eq!(
    client.post("/child/api", body).await.status(),
    StatusCode::PAYLOAD_TOO_LARGE
  );
}

#[tokio::test]
async fn middle_wildcard_body_limit_matches_zero_one_and_many_segments() {
  let mut app = Router::new();
  app.with(BodyLimit::new(1024));
  app.body_limit_for("/api/pay/*/notify", 4096);
  for path in [
    "/api/pay/notify",
    "/api/pay/alipay/notify",
    "/api/pay/a/b/notify",
    "/api/pay/alipay/other",
  ] {
    app.post(path, |mut req: Request| async move {
      Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
    });
  }

  let client = TestClient::new(app);
  let body = vec![b'x'; 2048];
  for path in [
    "/api/pay/notify",
    "/api/pay/alipay/notify",
    "/api/pay/a/b/notify",
  ] {
    assert_eq!(
      client.post(path, body.clone()).await.status(),
      StatusCode::OK,
      "{path}"
    );
  }
  assert_eq!(
    client.post("/api/pay/alipay/other", body).await.status(),
    StatusCode::PAYLOAD_TOO_LARGE
  );
}

#[tokio::test]
async fn middle_wildcard_timeout_matches_zero_one_and_many_segments() {
  let mut app = Router::new();
  app.with(
    Timeout::new(Duration::from_millis(30)).for_path("/api/pay/*/notify", Duration::from_secs(2)),
  );
  for path in [
    "/api/pay/notify",
    "/api/pay/alipay/notify",
    "/api/pay/a/b/notify",
    "/api/pay/alipay/other",
  ] {
    app.get(path, |_| async {
      tokio::time::sleep(Duration::from_millis(80)).await;
      "ok"
    });
  }

  let client = TestClient::new(app);
  for path in [
    "/api/pay/notify",
    "/api/pay/alipay/notify",
    "/api/pay/a/b/notify",
  ] {
    assert_eq!(client.get(path).await.status(), StatusCode::OK, "{path}");
  }
  assert_eq!(
    client.get("/api/pay/alipay/other").await.status(),
    StatusCode::REQUEST_TIMEOUT
  );
}

#[tokio::test]
async fn merged_router_overrides_keep_parent_precedence() {
  async fn size(mut req: Request) -> Result<String, Error> {
    Ok(format!("{}", req.bytes().await?.len()))
  }
  let mut child = Router::new();
  child.body_limit_for("/uploads/*", 2048);
  child.body_limit_for("/child-only/*", 2048);
  child.post("/uploads/:key", size);
  child.post("/child-only/:key", size);

  let mut app = Router::new();
  app.with(BodyLimit::new(1024));
  app.body_limit_for("/uploads/*", 4096);
  app.merge(child);

  let client = TestClient::new(app);
  let body = vec![b'x'; 3000];
  assert_eq!(
    client.post("/uploads/a", body.clone()).await.status(),
    StatusCode::OK
  );
  assert_eq!(
    client.post("/child-only/a", body).await.status(),
    StatusCode::PAYLOAD_TOO_LARGE
  );
}

#[tokio::test]
async fn uri_rewriting_never_reuses_segments_from_the_previous_path() {
  let mut app = Router::new();
  app.with(RewritePath);
  app.with(BodyLimit::new(1024).for_path("/new/*", 4096));
  app.post("/old/:key", |mut req: Request| async move {
    Ok::<_, Error>(format!("{}", req.bytes().await?.len()))
  });

  let client = TestClient::new(app);
  let res = client.post("/old/a?x=1", vec![b'x'; 2048]).await;
  assert_eq!(res.status(), StatusCode::OK);
  assert_eq!(res.text(), "2048");
}
