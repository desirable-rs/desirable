use desirable::http::StatusCode;
use desirable::{Cors, Request, Response, Router, header, test::TestServer};

const JSON: &str = "application/json";
const HTML: &str = "text/html; charset=utf-8";

async fn page(req: Request) -> desirable::Result {
  let response = match req.preferred_media_type(&[JSON, HTML]) {
    Some(JSON) => Response::json_ok(serde_json::json!({"title":"hello"})),
    Some(HTML) => Response::html("<h1>hello</h1>"),
    _ => Response::status_text(StatusCode::NOT_ACCEPTABLE, "no representation"),
  };
  Ok(response.vary(header::ACCEPT))
}

#[tokio::test]
async fn selection_handles_weights_specificity_and_refusal_over_http() {
  let mut app = Router::new();
  app.get("/", page);
  let server = TestServer::spawn(app).await;
  for (input, want) in [
    (None, Some(JSON)),
    (Some(""), None),
    (Some("*/*"), Some(JSON)),
    (Some("application/json;q=0,*/*;q=1"), Some(HTML)),
    (Some("text/*;q=0.8, application/json;q=0.4"), Some(HTML)),
    (Some("text/html,application/json"), Some(JSON)),
    (Some("text/html;charset=UTF-8;q=0,text/*"), None),
    (Some("text/html; charset=\"UTF-8\""), Some(HTML)),
    (Some("text/html; charset=iso-8859-1"), None),
    (Some("image/png"), None),
    (Some("*/*;q=0"), None),
    (Some("text/html;q=invalid, application/json;q=0"), None),
    (Some("bad, TEXT/HTML"), Some(HTML)),
  ] {
    let headers: Vec<_> = input.into_iter().map(|v| ("accept", v)).collect();
    let r = server.request_with("GET", "/", &headers, None).await;
    assert_eq!(r.header_str("vary"), Some("accept"));
    if let Some(expected) = want {
      assert_eq!(r.status(), 200, "{input:?}");
      assert_eq!(r.header_str("content-type"), Some(expected), "{input:?}");
    } else {
      assert_eq!(r.status(), 406, "{input:?}");
    }
  }
  let r = server
    .request_with(
      "HEAD",
      "/",
      &[("accept", "*/*"), ("accept", "application/json;q=0")],
      None,
    )
    .await;
  assert_eq!(r.status(), 200);
  assert_eq!(r.header_str("content-type"), Some(HTML));
  assert_eq!(r.header_str("vary"), Some("accept"));
  assert!(r.bytes().is_empty());
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn cors_preserves_vary_on_not_modified_and_wildcard() {
  let mut app = Router::new();
  app.with(Cors::new().allow_origins(["https://site.test"]));
  app.get("/cached", |_| async {
    Response::builder()
      .status(StatusCode::NOT_MODIFIED)
      .body("")
      .unwrap()
      .vary(header::ACCEPT)
      .vary(header::ACCEPT)
  });
  app.get("/all", |_| async {
    Response::from("all")
      .with_header(header::VARY, "*".parse().unwrap())
      .vary(header::ACCEPT)
  });
  let server = TestServer::spawn(app).await;
  let cached = server.get("/cached").await;
  assert_eq!(cached.status(), 304);
  let fields = cached.header_all("vary");
  assert_eq!(fields.len(), 2);
  assert!(fields.iter().any(|v| *v == "accept"));
  assert!(fields.iter().any(|v| *v == "Origin"));
  let all = server.get("/all").await;
  assert_eq!(all.header_all("vary").len(), 1);
  assert_eq!(all.header_str("vary"), Some("*"));
  server.shutdown().await.unwrap();
}

#[cfg(feature = "compression")]
#[tokio::test]
async fn compression_and_cors_preserve_all_variation_in_both_orders() {
  use desirable::Compression;
  for compression_first in [true, false] {
    let cors = Cors::new().allow_origins(["https://site.test"]);
    let mut app = Router::new();
    if compression_first {
      app.with(Compression).with(cors);
    } else {
      app.with(cors).with(Compression);
    }
    app.get("/", |req: Request| async move {
      assert_eq!(req.preferred_media_type(&[HTML]), Some(HTML));
      Response::html("ok".repeat(512)).vary(header::ACCEPT)
    });
    let server = TestServer::spawn(app).await;
    for encoding in ["gzip", "identity"] {
      let r = server
        .request_with(
          "GET",
          "/",
          &[
            ("origin", "https://site.test"),
            ("accept", "text/*"),
            ("accept-encoding", encoding),
          ],
          None,
        )
        .await;
      assert_eq!(r.status(), 200);
      assert_eq!(
        r.header_str("content-encoding"),
        (encoding == "gzip").then_some("gzip")
      );
      let mut names: Vec<_> = r
        .header_all("vary")
        .into_iter()
        .flat_map(|v| v.to_str().unwrap().split(','))
        .map(|v| v.trim().to_ascii_lowercase())
        .collect();
      names.sort();
      assert_eq!(names, ["accept", "accept-encoding", "origin"]);
    }
    server.shutdown().await.unwrap();
  }
}

#[test]
fn vary_keeps_opaque_fields_and_recognizes_tokens_on_later_lines() {
  let mut res = Response::from("ok");
  res.append_header(
    header::VARY,
    header::HeaderValue::from_bytes(b"x-\xff").unwrap(),
  );
  res.append_header(header::VARY, "Cookie, AcCePt".parse().unwrap());
  let res = res
    .vary(header::ACCEPT)
    .vary(header::ORIGIN)
    .vary(header::ORIGIN);
  let values: Vec<_> = res
    .headers()
    .get_all(header::VARY)
    .iter()
    .map(|v| v.as_bytes())
    .collect();
  assert_eq!(values, [b"x-\xff".as_slice(), b"Cookie, AcCePt", b"origin"]);
}
