//! End-to-end tests for the security middlewares (feature-free): CSRF
//! double-submit protection and SecurityHeaders.

use desirable::{Csrf, Request, Response, Router, SecurityHeaders, test::TestServer};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::net::TcpStream;

fn csrf_app() -> Router {
  let mut app = Router::new();
  app.with(Csrf::new());
  app.get("/form", |_| async { "form" });
  app.post("/submit", |_| async { "submitted" });
  app
}

fn cookie_from(res: &desirable::test::TestResponse, name: &str) -> Option<String> {
  let value = res.header("set-cookie")?.to_str().ok()?;
  let pair = value.split(';').next()?.trim();
  pair.starts_with(name).then(|| pair.to_string())
}

#[tokio::test]
async fn csrf_arms_on_first_get_and_blocks_unsafe_without_token() {
  let server = TestServer::spawn(csrf_app()).await;

  // GET arms the protection: a token cookie comes back.
  let res = server.get("/form").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  let cookie = cookie_from(&res, "csrf_token=").expect("GET must set the csrf cookie");
  let token = cookie.split_once('=').unwrap().1.to_string();
  assert_eq!(token.len(), 64);

  // POST without the header → 403 (a fresh token cookie is attached).
  let res = server.post("/submit", "").await;
  assert_eq!(res.status(), hyper::StatusCode::FORBIDDEN);
  assert!(cookie_from(&res, "csrf_token=").is_some());

  // A matching token may arrive in a later Cookie field.
  let res = server
    .request_with(
      "POST",
      "/submit",
      &[
        ("Cookie", "theme=dark"),
        ("Cookie", cookie.as_str()),
        ("X-CSRF-Token", token.as_str()),
      ],
      Some(bytes::Bytes::new()),
    )
    .await;
  assert_eq!(res.status(), hyper::StatusCode::OK, "got: {}", res.text());

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn csrf_rejects_wrong_token_and_get_is_never_blocked() {
  let server = TestServer::spawn(csrf_app()).await;

  // A tampered token is rejected with 403 even though a cookie exists.
  let res = server
    .request_with(
      "POST",
      "/submit",
      &[("Cookie", "csrf_token=aaaa"), ("X-CSRF-Token", "bbbb")],
      Some(bytes::Bytes::new()),
    )
    .await;
  assert_eq!(res.status(), hyper::StatusCode::FORBIDDEN);

  // Mismatched-but-present cookie without header: still 403.
  let res = server
    .request_with("POST", "/submit", &[("Cookie", "csrf_token=aaaa")], None)
    .await;
  assert_eq!(res.status(), hyper::StatusCode::FORBIDDEN);

  // Safe methods never blocked, even with no cookie at all.
  let res = server.get("/form").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn csrf_cookies_are_readable_and_not_httponly() {
  let server = TestServer::spawn(csrf_app()).await;
  let res = server.get("/form").await;
  let raw = res.header("set-cookie").unwrap().to_str().unwrap();
  assert!(raw.starts_with("csrf_token="));
  assert!(!raw.contains("HttpOnly"), "frontend must read the token");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn security_headers_are_applied_to_every_response() {
  let mut app = Router::new();
  app.with(
    SecurityHeaders::new()
      .nosniff()
      .frame_options_deny()
      .referrer_policy("no-referrer")
      .hsts(31_536_000)
      .content_security_policy("default-src 'self'"),
  );
  app.get("/", |_| async { "ok" });
  app.post("/", |_| async { "ok" });

  let server = TestServer::spawn(app).await;
  let res = server.get("/").await;
  assert_eq!(res.header("x-content-type-options").unwrap(), "nosniff");
  assert_eq!(res.header("x-frame-options").unwrap(), "DENY");
  assert_eq!(res.header("referrer-policy").unwrap(), "no-referrer");
  assert_eq!(
    res.header("strict-transport-security").unwrap(),
    "max-age=31536000; includeSubDomains"
  );
  assert_eq!(
    res.header("content-security-policy").unwrap(),
    "default-src 'self'"
  );

  // Headers not configured are absent.
  let bare = TestServer::spawn(Router::new()).await;
  let res = bare.get("/").await;
  assert_eq!(res.status(), hyper::StatusCode::NOT_FOUND);
  assert!(res.header("x-frame-options").is_none());
  bare.shutdown().await.unwrap();

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn session_handlers_and_csrf_coexist() {
  // Both middlewares set cookies on the same response without clobbering.
  use desirable::{SessionConfig, SessionLayer, SessionManager};

  let manager = SessionManager::new(SessionConfig::new(b"coexist-key-32-bytes-0123456789!"));
  let mut app = Router::new();
  app.with(Csrf::new());
  app.with(SessionLayer::new(manager));
  app.get("/", |req: Request| async move {
    req.session().insert("k", "v")?;
    Ok::<_, desirable::Error>(Response::builder().text("ok"))
  });

  let server = TestServer::spawn(app).await;
  let res = server.get("/").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  // Append semantics: the session cookie AND the csrf cookie both arrive.
  let set_cookies = res.header_all("set-cookie");
  assert!(
    set_cookies
      .iter()
      .any(|v| v.to_str().unwrap().starts_with("desirable_session=")),
    "session cookie missing, got: {set_cookies:?}"
  );
  assert!(
    set_cookies
      .iter()
      .any(|v| v.to_str().unwrap().starts_with("csrf_token=")),
    "csrf cookie missing, got: {set_cookies:?}"
  );
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn h2_split_cookie_fields_restore_identity_and_check_csrf() {
  use desirable::{Body, SessionConfig, SessionLayer, SessionManager};
  use http_body_util::BodyExt as _;

  let manager = SessionManager::new(SessionConfig::new(b"h2-split-cookie-key-32-bytes-000!"));
  let mut session = manager.create_session();
  session.insert("user", "alice").unwrap();
  let session_pair = format!("desirable_session={}", manager.write_session(&session));

  let mut app = Router::new();
  app.with(Csrf::new());
  app.with(SessionLayer::new(manager));
  app.get("/", |req: Request| async move {
    req
      .session()
      .get::<String>("user")
      .unwrap()
      .unwrap_or_else(|| "guest".to_owned())
  });
  app.post("/submit", |req: Request| async move {
    req
      .session()
      .get::<String>("user")
      .unwrap()
      .unwrap_or_else(|| "guest".to_owned())
  });

  let server = TestServer::spawn(app).await;
  let io = TokioIo::new(TcpStream::connect(server.addr()).await.unwrap());
  let (mut client, connection) =
    hyper::client::conn::http2::handshake::<_, _, Body>(TokioExecutor::new(), io)
      .await
      .unwrap();
  let driver = tokio::spawn(connection);
  let request = |method: &str, path: &str, headers: &[(String, String)]| {
    let mut builder = hyper::Request::builder()
      .method(method)
      .uri(server.url(path))
      .version(hyper::Version::HTTP_2);
    for (name, value) in headers {
      builder = builder.header(name.as_str(), value.as_str());
    }
    builder.body(Body::empty()).unwrap()
  };

  // Unrelated first field, signed session in the next field, later duplicate.
  let res = client
    .send_request(request(
      "GET",
      "/",
      &[
        ("cookie".into(), "theme=dark".into()),
        ("cookie".into(), session_pair.clone()),
        ("cookie".into(), "desirable_session=ignored".into()),
      ],
    ))
    .await
    .unwrap();
  assert_eq!(res.status(), hyper::StatusCode::OK);
  let csrf_cookie = res
    .headers()
    .get_all("set-cookie")
    .iter()
    .filter_map(|value| value.to_str().ok())
    .find_map(|value| value.split(';').next())
    .filter(|pair| pair.starts_with("csrf_token="))
    .expect("GET must arm the CSRF cookie")
    .to_owned();
  let token = csrf_cookie
    .split_once('=')
    .expect("csrf cookie contains a value")
    .1
    .to_owned();
  let body = res.into_body().collect().await.unwrap().to_bytes();
  assert_eq!(&body[..], b"alice");

  // The first matching CSRF cookie wins even when a later field disagrees.
  let split = vec![
    ("cookie".into(), "theme=dark".into()),
    ("cookie".into(), format!("{csrf_cookie}; {session_pair}")),
    ("cookie".into(), "csrf_token=wrong".into()),
  ];
  let mut accepted = split.clone();
  accepted.push(("x-csrf-token".into(), token));
  let res = client
    .send_request(request("POST", "/submit", &accepted))
    .await
    .unwrap();
  assert_eq!(res.status(), hyper::StatusCode::OK);
  let body = res.into_body().collect().await.unwrap().to_bytes();
  assert_eq!(&body[..], b"alice");

  // A token from the later duplicate does not replace the first matching pair.
  let mut rejected = split;
  rejected.push(("x-csrf-token".into(), "wrong".into()));
  let res = client
    .send_request(request("POST", "/submit", &rejected))
    .await
    .unwrap();
  assert_eq!(res.status(), hyper::StatusCode::FORBIDDEN);

  drop(client);
  driver.abort();
  server.shutdown().await.unwrap();
}
