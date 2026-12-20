//! End-to-end browser policy configuration.
use desirable::http::header::{self, HeaderValue};
use desirable::test::{TestClient, TestServer};
use desirable::{Cors, Csrf, Response, Router, SecurityHeaders};

const APP: &str = "https://app.example.org";
const ADMIN: &str = "https://admin.example.org:8443";

fn cors_app(cors: Cors) -> Router {
  let mut app = Router::new();
  app.with(cors).get("/", |_| async {
    Response::builder()
      .header(header::VARY, HeaderValue::from_static("Accept-Encoding"))
      .header(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
      )
      .text("ok")
  });
  app
}

#[tokio::test]
async fn allowlist_varies_hits_and_misses_and_preserves_other_vary_fields() {
  let server = TestServer::spawn(cors_app(
    Cors::new()
      .allow_origins([APP, ADMIN])
      .allow_credentials(true),
  ))
  .await;
  for method in ["GET", "OPTIONS"] {
    for origin in [
      APP,
      ADMIN,
      "https://app.example.org.attacker.test",
      "null",
      "",
    ] {
      let mut headers = Vec::new();
      if !origin.is_empty() {
        headers.push(("Origin", origin));
      }
      if method == "OPTIONS" {
        headers.push(("Access-Control-Request-Method", "GET"));
      }
      let r = server.request_with(method, "/", &headers, None).await;
      assert_eq!(r.status(), if method == "GET" { 200 } else { 204 });
      let allowed = origin == APP || origin == ADMIN;
      assert_eq!(
        r.header_str("access-control-allow-origin"),
        allowed.then_some(origin)
      );
      assert_eq!(
        r.header_str("access-control-allow-credentials"),
        allowed.then_some("true")
      );
      let vary = r.header_all("vary");
      assert_eq!(vary.iter().filter(|v| v.as_bytes() == b"Origin").count(), 1);
      if method == "GET" {
        assert!(vary.iter().any(|v| v.as_bytes() == b"Accept-Encoding"));
      }
    }
  }
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn predicate_sees_only_single_http_origins() {
  let client =
    TestClient::new(cors_app(Cors::new().allow_origin_if(|s| {
      s.starts_with("https://") && s.ends_with(".example.org")
    })));
  for (origin, allowed) in [
    (APP, true),
    ("https://example.org", false),
    ("https://bad.test/.example.org", false),
    ("https://a@b.example.org", false),
    ("https://a.example.org https://b.example.org", false),
  ] {
    let r = client
      .request_with("GET", "/", &[("Origin", origin)], None)
      .await;
    assert_eq!(
      r.header_str("access-control-allow-origin"),
      allowed.then_some(origin)
    );
  }
  let r = client
    .request_with("GET", "/", &[("Origin", APP), ("Origin", APP)], None)
    .await;
  assert!(r.header("access-control-allow-origin").is_none());
  let client = TestClient::new(cors_app(
    Cors::new().allow_origin_if(|_| false).allow_origin(APP),
  ));
  assert_eq!(
    client
      .get("/")
      .await
      .header_str("access-control-allow-origin"),
    Some(APP)
  );
}

#[tokio::test]
async fn strict_csrf_rejects_missing_conflicting_and_duplicate_evidence() {
  let mut app = Router::new();
  app
    .with(Csrf::new().verify_origin(APP))
    .any("/", |_| async { "ok" });
  let c = TestClient::new(app);
  let origin = ("Origin", APP);
  let site = ("Sec-Fetch-Site", "same-origin");
  for headers in [vec![origin], vec![site], vec![site, origin]] {
    let r = c.request_with("POST", "/", &headers, None).await;
    assert_eq!(r.status(), 200);
    assert!(r.header("set-cookie").is_none());
  }
  for headers in [
    vec![],
    vec![origin, origin],
    vec![site, site],
    vec![site, ("Origin", ADMIN)],
    vec![("Origin", "null")],
    vec![origin, ("Sec-Fetch-Site", "cross-site")],
    vec![("Sec-Fetch-Site", "same-site")],
  ] {
    assert_eq!(
      c.request_with("DELETE", "/", &headers, None).await.status(),
      403
    );
  }
  assert_eq!(c.get("/").await.status(), 200);
  assert!(c.get("/").await.header("set-cookie").is_none());
}

#[tokio::test]
async fn token_header_and_exact_mount_relative_exemptions() {
  let mut child = Router::new();
  child.with(Csrf::new().header_name("X-App-Csrf").exempt_path("/hook"));
  for path in ["/hook", "/hook/child", "/edit"] {
    child.post(path, |_| async { "ok" });
  }
  let mut app = Router::new();
  app.nest("/v1", child);
  let c = TestClient::new(app);
  assert_eq!(c.post("/v1/hook?x=1", "").await.status(), 200);
  for path in ["/v1/hook/", "/v1/hook/child", "/v1/edit"] {
    assert_eq!(c.post(path, "").await.status(), 403);
  }
  let cookie = ("Cookie", "csrf_token=abc");
  let token = ("x-app-csrf", "abc");
  for (headers, expected) in [
    (vec![cookie, token], 200),
    (vec![cookie, ("x-csrf-token", "abc")], 403),
    (vec![cookie, token, token], 403),
    (vec![("Cookie", "csrf_token="), ("x-app-csrf", "")], 403),
  ] {
    assert_eq!(
      c.request_with("POST", "/v1/edit", &headers, None)
        .await
        .status(),
      expected
    );
  }
}

#[tokio::test]
async fn isolation_headers_apply_to_fallbacks_and_short_circuits() {
  let mut app = Router::new();
  app
    .with(
      SecurityHeaders::new()
        .permissions_policy("camera=()")
        .cross_origin_opener_policy("same-origin")
        .cross_origin_embedder_policy("require-corp")
        .cross_origin_resource_policy("same-site"),
    )
    .with(Csrf::new());
  let c = TestClient::new(app);
  for r in [c.get("/missing").await, c.post("/", "").await] {
    for (name, value) in [
      ("permissions-policy", "camera=()"),
      ("cross-origin-opener-policy", "same-origin"),
      ("cross-origin-embedder-policy", "require-corp"),
      ("cross-origin-resource-policy", "same-site"),
    ] {
      assert_eq!(r.header_str(name), Some(value));
    }
  }
}
