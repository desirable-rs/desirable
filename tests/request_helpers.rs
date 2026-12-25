//! Proxy-aware request helpers: scheme/host gating on trusted proxies and
//! `Authorization` parsing (bearer token, basic auth).

use desirable::test::TestServer;
use desirable::{Request, Router};

fn info_app() -> Router {
  let mut app = Router::new();
  app.get("/info", |req: Request| async move {
    format!("{}|{}", req.scheme(), req.host().unwrap_or("-"))
  });
  app.get("/bearer", |req: Request| async move {
    req.bearer_token().unwrap_or("-").to_string()
  });
  app.get("/basic", |req: Request| async move {
    match req.basic_auth() {
      Some((user, password)) => format!("{user}:{password}"),
      None => "-".to_string(),
    }
  });
  app
}

#[tokio::test]
async fn split_cookie_fields_preserve_order_and_padding() {
  let mut app = Router::new();
  app.get("/", |req: Request| async move {
    req
      .cookie("session")
      .map(|c| c.value().to_owned())
      .unwrap_or_default()
  });
  let client = desirable::test::TestClient::new(app);
  let res = client
    .request_with(
      "GET",
      "/",
      &[
        ("cookie", "sessionx=unrelated"),
        ("cookie", "theme=dark; session=first=="),
        ("cookie", "session=second"),
      ],
      None,
    )
    .await;
  assert_eq!(res.text(), "first==");
}

#[tokio::test]
async fn untrusted_peer_forwarded_headers_are_ignored() {
  let server = TestServer::spawn(info_app()).await;
  let res = server
    .request_with(
      "GET",
      "/info",
      &[
        ("x-forwarded-proto", "https"),
        ("x-forwarded-host", "evil.example"),
      ],
      None,
    )
    .await;
  let text = res.text();
  assert!(
    text.starts_with("http|127.0.0.1:"),
    "forwarded headers must be ignored for an untrusted peer, got: {text}"
  );
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn trusted_proxy_forwarded_headers_are_honored() {
  let server = TestServer::spawn_with(info_app(), |s| s.trusted_proxies(["127.0.0.0/8"])).await;

  // Leftmost values win among comma-separated entries.
  let res = server
    .request_with(
      "GET",
      "/info",
      &[
        ("x-forwarded-proto", "https, http"),
        ("x-forwarded-host", "api.example.com, internal:8080"),
      ],
      None,
    )
    .await;
  assert_eq!(res.text(), "https|api.example.com");

  // Scheme comparison is case-insensitive and the host falls back to Host.
  let res = server
    .request_with("GET", "/info", &[("x-forwarded-proto", "HTTPS")], None)
    .await;
  let text = res.text();
  assert!(text.starts_with("https|127.0.0.1:"), "got: {text}");

  // Unknown protocols fall through to the default.
  let res = server
    .request_with("GET", "/info", &[("x-forwarded-proto", "ftp")], None)
    .await;
  let text = res.text();
  assert!(text.starts_with("http|127.0.0.1:"), "got: {text}");

  // An explicit Host header is used when nothing forwarded overrides it.
  let res = server
    .request_with("GET", "/info", &[("host", "custom.test:99")], None)
    .await;
  assert_eq!(res.text(), "http|custom.test:99");

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn bearer_token_parsing() {
  let server = TestServer::spawn(info_app()).await;

  let res = server
    .request_with(
      "GET",
      "/bearer",
      &[("authorization", "Bearer abc.def-123")],
      None,
    )
    .await;
  assert_eq!(res.text(), "abc.def-123");

  // The scheme is case-insensitive and the token is trimmed.
  let res = server
    .request_with(
      "GET",
      "/bearer",
      &[("authorization", "bearer   spaced-token  ")],
      None,
    )
    .await;
  assert_eq!(res.text(), "spaced-token");

  // Other schemes, empty tokens, and a missing header all yield None.
  for headers in [
    vec![("authorization", "Basic dXNlcjpwYXNz")],
    vec![("authorization", "Bearer ")],
    vec![("authorization", "Bearer")],
    vec![],
  ] {
    let res = server.request_with("GET", "/bearer", &headers, None).await;
    assert_eq!(res.text(), "-", "headers: {headers:?}");
  }
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn basic_auth_parsing() {
  use base64::Engine as _;

  let encode = |text: &str| base64::engine::general_purpose::STANDARD.encode(text);
  let server = TestServer::spawn(info_app()).await;

  let header = format!("Basic {}", encode("alice:secret"));
  let res = server
    .request_with("GET", "/basic", &[("authorization", header.as_str())], None)
    .await;
  assert_eq!(res.text(), "alice:secret");

  // Empty password is allowed.
  let header = format!("Basic {}", encode("user:"));
  let res = server
    .request_with("GET", "/basic", &[("authorization", header.as_str())], None)
    .await;
  assert_eq!(res.text(), "user:");

  // Empty username, and a password containing ':' (split at the first ':').
  let header = format!("Basic {}", encode(":pa:ss"));
  let res = server
    .request_with("GET", "/basic", &[("authorization", header.as_str())], None)
    .await;
  assert_eq!(res.text(), ":pa:ss");

  // The scheme is case-insensitive.
  let header = format!("basic {}", encode("bob:pw"));
  let res = server
    .request_with("GET", "/basic", &[("authorization", header.as_str())], None)
    .await;
  assert_eq!(res.text(), "bob:pw");

  // Unpadded base64 is accepted too.
  let padded = encode("user:passw");
  assert!(padded.ends_with('='));
  let unpadded = padded.trim_end_matches('=');
  let header = format!("Basic {unpadded}");
  let res = server
    .request_with("GET", "/basic", &[("authorization", header.as_str())], None)
    .await;
  assert_eq!(res.text(), "user:passw");

  // Missing colon, invalid base64, and other schemes yield None.
  let header = format!("Basic {}", encode("userpass"));
  let res = server
    .request_with("GET", "/basic", &[("authorization", header.as_str())], None)
    .await;
  assert_eq!(res.text(), "-");

  for headers in [
    vec![("authorization", "Basic !!!not-base64!!!")],
    vec![("authorization", "Bearer dXNlcjpwYXNz")],
    vec![("authorization", "Basic")],
    vec![],
  ] {
    let res = server.request_with("GET", "/basic", &headers, None).await;
    assert_eq!(res.text(), "-", "headers: {headers:?}");
  }
  server.shutdown().await.unwrap();
}
