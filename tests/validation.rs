//! Request validation and scoped middleware through the public API.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use desirable::http::StatusCode;
use desirable::test::{TestClient, TestServer};
use desirable::{
  BodyLimit, Error, Request, RequireContentType, Response, Result, Router, SecurityHeaders,
  Validate, Validation, guard,
};
use serde_json::json;

#[tokio::test]
async fn invalid_path_parameter_reports_the_name_not_the_value() {
  let mut app = Router::new().error_handler(|err| {
    let Error::InvalidParam { name, .. } = err else {
      panic!("unexpected error: {err}")
    };
    Response::text(StatusCode::BAD_REQUEST, name)
  });
  app.get("/user/:id", |req: Request| async move {
    Ok::<_, Error>(req.param::<u64>("id")?.to_string())
  });
  let response = TestClient::new(app).get("/user/private-input").await;
  assert_eq!(response.status(), 400);
  assert_eq!(response.text(), "id");
}

#[derive(serde::Deserialize)]
struct Window {
  start: u32,
  end: u32,
}

impl Validate for Window {
  fn validate(&self) -> Result<()> {
    if self.start >= self.end {
      return Err(Error::validation("end", "end must follow start"));
    }
    Ok(())
  }
}

async fn json_window(mut req: Request) -> Result {
  let input: Window = req.validated_json().await?;
  Ok(input.end.to_string().into())
}

#[tokio::test]
async fn validation_distinguishes_parse_failures_limits_and_business_rules() {
  let mut app = Router::new();
  app.with(BodyLimit::new(48));
  app.get("/", |req: Request| async move {
    let input: Window = req.validated_query()?;
    Ok::<_, Error>(input.end.to_string())
  });
  app.post("/json", json_window);
  app.post("/form", |mut req: Request| async move {
    let input: Window = req.validated_form().await?;
    Ok::<_, Error>(input.end.to_string())
  });
  app.post("/plain", |mut req: Request| async move {
    let input: Window = req.json().await?;
    Ok::<_, Error>(input.end.to_string())
  });
  let server = TestServer::spawn(app).await;
  for path in ["/", "/?start=1", "/?start=secret&end=5"] {
    let res = server.get(path).await;
    assert_eq!(res.status(), 400);
    assert_eq!(res.text(), "bad request");
  }
  assert_eq!(server.get("/?start=1&end=5").await.text(), "5");
  assert_eq!(server.get("/?start=6&end=5").await.status(), 422);
  assert_eq!(server.post_form("/form", "start=2&end=3").await.text(), "3");
  assert_eq!(
    server.post_form("/form", "start=2&end=2").await.status(),
    422
  );
  assert_eq!(
    server.post_form("/form", "start=bad&end=5").await.status(),
    400
  );
  for body in ["{", "{}", r#"{"start":"secret","end":3}"#] {
    let res = server.post("/json", body).await;
    assert_eq!(res.status(), 400);
    assert_eq!(res.text(), "bad request");
  }
  let reversed = r#"{"start":7,"end":4}"#;
  assert_eq!(server.post("/plain", reversed).await.text(), "4");
  let res = server.post("/json", reversed).await;
  assert_eq!(res.status(), 422);
  assert_eq!(res.text(), "end must follow start");
  for path in ["/json", "/form"] {
    assert_eq!(server.post(path, "a".repeat(49)).await.status(), 413);
  }
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn media_guards_are_scoped_and_leave_the_body_for_the_handler() {
  let mut app = Router::new();
  app.scope(RequireContentType::json(), |api| {
    api.post("/json", json_window);
  });
  app.scope(RequireContentType::form(), |api| {
    api.post("/form", |mut req: Request| async move {
      let input: Window = req.validated_form().await?;
      Ok::<_, Error>(input.start.to_string())
    });
  });
  app.get("/health", |_| async { "healthy" });
  let server = TestServer::spawn(app).await;
  assert_eq!(server.get("/health").await.status(), 200);
  assert_eq!(server.get("/json").await.status(), 405);
  assert_eq!(server.post("/missing", "").await.status(), 404);
  assert_eq!(server.request("POST", "/json", None).await.status(), 415);
  for content_type in [
    "application/json",
    "Application/Problem+JSON; charset=UTF-8",
    r#"application/json; profile="a,b;c""#,
  ] {
    let res = server
      .request_with(
        "POST",
        "/json",
        &[("content-type", content_type)],
        Some(r#"{"start":1,"end":5}"#.into()),
      )
      .await;
    assert_eq!(res.status(), 200, "{content_type}");
    assert_eq!(res.text(), "5");
  }
  for content_type in [
    "text/json",
    "application/+json",
    "application/*+json",
    "application/jsonish",
    "application/json, text/plain",
    "application/json; charset",
    "application/json; a=1; a=2",
    "application/x-www-form-urlencoded",
  ] {
    let res = server
      .request_with("POST", "/json", &[("content-type", content_type)], None)
      .await;
    assert_eq!(res.status(), 415, "{content_type}");
    assert_eq!(res.text(), "unsupported media type");
  }
  let duplicate = [("content-type", "application/json"); 2];
  assert_eq!(
    server
      .request_with("POST", "/json", &duplicate, None)
      .await
      .status(),
    415
  );
  assert_eq!(server.post_form("/form", "start=3&end=4").await.text(), "3");
  assert_eq!(server.post("/form", "start=3&end=4").await.status(), 415);
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn guards_short_circuit_with_the_nested_renderer_and_outer_headers() {
  let calls = Arc::new(AtomicUsize::new(0));
  let seen = calls.clone();
  let mut child = Router::new().error_handler(|err| {
    let field = match &err {
      Error::Validation { field, .. } => Some(*field),
      _ => None,
    };
    Response::json(
      err.status(),
      json!({"field": field, "message": err.public_message()}),
    )
  });
  child.with(guard(|req| {
    if req.param::<u32>("id")? == 0 {
      return Err(Error::validation("id", "id must be positive"));
    }
    Ok(())
  }));
  child.with(RequireContentType::json());
  child.post("/:id", move |req| {
    seen.fetch_add(1, Ordering::Relaxed);
    json_window(req)
  });
  let mut app = Router::new();
  app
    .with(SecurityHeaders::new().nosniff())
    .nest("/api", child);
  let client = TestClient::new(app);
  let res = client.post("/api/0", "private payload").await;
  assert_eq!(res.status(), 422);
  assert_eq!(res.header_str("x-content-type-options"), Some("nosniff"));
  assert_eq!(
    res.json::<serde_json::Value>(),
    json!({"field":"id","message":"id must be positive"})
  );
  let res = client.post("/api/1", "").await;
  assert_eq!(res.status(), 415);
  assert_eq!(
    res.json::<serde_json::Value>()["message"],
    "unsupported media type"
  );
  assert_eq!(calls.load(Ordering::Relaxed), 0);
  let headers = [("content-type", "application/json")];
  let res = client
    .request_with(
      "POST",
      "/api/1",
      &headers,
      Some(r#"{"start":2,"end":1}"#.into()),
    )
    .await;
  assert_eq!(res.status(), 422);
  assert_eq!(res.json::<serde_json::Value>()["field"], "end");
  assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[derive(serde::Deserialize)]
struct Booking {
  #[serde(default)]
  name: String,
  start: u32,
  end: u32,
}

impl Validate for Booking {
  fn validate(&self) -> Result<()> {
    Validation::new()
      .required("name", &self.name)
      .length("name", &self.name, 2..=8)
      .range("start", self.start, 0..24)
      .check(
        "end",
        self.end > self.start,
        "after_start",
        "end must follow start",
      )
      .finish()
  }
}

#[tokio::test]
async fn field_details_are_ordered_and_safe_for_custom_renderers() {
  let mut app = Router::new().error_handler(|err| {
    Response::json(
      err.status(),
      json!({
        "message": err.public_message(),
        "errors": err.validation_errors()
      }),
    )
  });
  app.post("/", |mut req: Request| async move {
    let input: Booking = req.validated_json().await?;
    Ok::<_, Error>(input.name)
  });
  let client = TestClient::new(app);
  let res = client.post("/", r#"{"start":24,"end":3}"#).await;
  assert_eq!(res.status(), 422);
  assert_eq!(
    res.json::<serde_json::Value>(),
    json!({
      "message":"validation failed",
      "errors":[
        {"field":"name","code":"required","message":"must not be blank"},
        {"field":"start","code":"range","message":"out of range"},
        {"field":"end","code":"after_start","message":"end must follow start"}
      ]
    })
  );
  let res = client
    .post("/", r#"{"name":"private input","start":0,"end":1}"#)
    .await;
  assert_eq!(res.status(), 422);
  assert!(!res.text().contains("private"));
  let res = client.post("/", r#"{"start":"private input"}"#).await;
  assert_eq!(res.status(), 400);
  assert_eq!(
    res.json::<serde_json::Value>(),
    json!({"message":"bad request","errors":[]})
  );
  let res = client
    .post("/", r#"{"name":"東京","start":0,"end":1}"#)
    .await;
  assert_eq!(res.text(), "東京");
}

struct Id(u32);

impl std::str::FromStr for Id {
  type Err = std::num::ParseIntError;

  fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
    s.parse().map(Id)
  }
}

impl Validate for Id {
  fn validate(&self) -> Result<()> {
    Validation::new().range("id", self.0, 1..).finish()
  }
}

#[tokio::test]
async fn path_and_optional_query_preserve_parse_and_validation_statuses() {
  let mut app = Router::new();
  app.get("/:id", |req: Request| async move {
    let id: Id = req.validated_param("id")?;
    let window: Option<Window> = req.validated_optional_query()?;
    Ok::<_, Error>(format!("{}:{}", id.0, window.is_some()))
  });
  let client = TestClient::new(app);
  assert_eq!(client.get("/5").await.text(), "5:false");
  assert_eq!(client.get("/5?start=1&end=2").await.text(), "5:true");
  assert_eq!(client.get("/5?start=2&end=1").await.status(), 422);
  assert_eq!(client.get("/5?start=x").await.status(), 400);
  assert_eq!(client.get("/oops").await.status(), 400);
  let res = client.get("/0").await;
  assert_eq!(res.status(), 422);
  assert_eq!(res.text(), "validation failed");
}
