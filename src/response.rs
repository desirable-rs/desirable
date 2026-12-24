use crate::body::Body;
use crate::{HyperResponse, Result};
use bytes::Bytes;
use hyper::StatusCode;
use hyper::header;

/// Inspect all field lines, including comma lists and opaque field values.
pub(crate) fn varies_on(headers: &hyper::HeaderMap, name: &str) -> bool {
  headers.get_all(header::VARY).iter().any(|v| {
    v.as_bytes().split(|&b| b == b',').any(|part| {
      let field = part.trim_ascii();
      field == b"*" || field.eq_ignore_ascii_case(name.as_bytes())
    })
  })
}

/// Cached content-type header value for JSON responses.
pub(crate) static CONTENT_TYPE_JSON: header::HeaderValue =
  header::HeaderValue::from_static("application/json");

/// Cached content-type header value for plain text responses.
pub(crate) static CONTENT_TYPE_TEXT: header::HeaderValue =
  header::HeaderValue::from_static("text/plain; charset=utf-8");

/// Cached content-type header value for HTML responses.
pub(crate) static CONTENT_TYPE_HTML: header::HeaderValue =
  header::HeaderValue::from_static("text/html; charset=utf-8");

/// Cached content-type header value for octet-stream responses.
pub(crate) static CONTENT_TYPE_OCTET: header::HeaderValue =
  header::HeaderValue::from_static("application/octet-stream");

/// The HTTP response type for the desirable framework.
///
/// Provides constructors for common response types and ergonomic builders.
///
/// # Example
///
/// ```rust
/// # #[derive(serde::Serialize)]
/// # struct User {
/// #   name: &'static str,
/// # }
/// use desirable::{Response, Result};
///
/// async fn handler() -> Result {
///   Ok(Response::json(&User { name: "Alice" }))
/// }
/// ```
pub struct Response {
  /// The underlying hyper response
  inner: HyperResponse,
}

impl Response {
  /// Borrows the underlying HTTP response.
  pub fn as_inner(&self) -> &HyperResponse {
    &self.inner
  }
  /// Mutably borrows the underlying HTTP response.
  pub fn as_inner_mut(&mut self) -> &mut HyperResponse {
    &mut self.inner
  }
  /// Consumes this wrapper, returning the HTTP response.
  pub fn into_inner(self) -> HyperResponse {
    self.inner
  }
  /// Borrows the response headers.
  pub fn headers(&self) -> &hyper::HeaderMap {
    self.inner.headers()
  }

  /// Creates a new Response with the given hyper response.
  fn new(response: HyperResponse) -> Self {
    Self { inner: response }
  }

  /// Returns the response status code.
  pub fn status(&self) -> StatusCode {
    self.inner.status()
  }

  /// Creates a text response with the given body.
  ///
  /// # Type Parameters
  ///
  /// * `T` - Any type that can be converted to `Bytes`
  ///
  /// # Arguments
  ///
  /// * `body` - The response body
  ///
  /// # Returns
  ///
  /// A `Result` containing the response or an error
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::Response;
  /// # fn main() {
  /// # let _ =
  /// Response::body("Hello, World!")
  /// # ;
  /// # }
  /// ```
  pub fn body<T>(body: T) -> Result<Self>
  where
    Bytes: From<T>,
  {
    let response = hyper::http::Response::builder()
      .body(Body::full(body))?
      .into();
    Ok(response)
  }

  /// Creates a `text/plain; charset=utf-8` response with a specific status code.
  ///
  /// Prefer [`Response::status_text`] for fixed `&'static str` bodies (it
  /// avoids allocating the body) and [`Response::json_with_status`] for JSON
  /// payloads.
  ///
  /// # Arguments
  ///
  /// * `status` - The HTTP status code (e.g., 200, 404, 500)
  /// * `val` - The response body as a string
  ///
  /// # Returns
  ///
  /// A `Result` containing the response or an error
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{header, Response};
  /// # fn main() {
  /// let response = Response::with_status(404, "Not Found".to_string()).unwrap();
  /// assert_eq!(response.status(), desirable::http::StatusCode::NOT_FOUND);
  /// assert_eq!(response.headers()[header::CONTENT_TYPE], "text/plain; charset=utf-8");
  /// # }
  /// ```
  pub fn with_status(status: u16, val: String) -> Result<Self> {
    let status = StatusCode::from_u16(status)?;
    Ok(Self::with_status_code(status, val))
  }

  /// Creates a text response with a specific status code — without the
  /// per-call `u16` validation of [`Response::with_status`].
  pub(crate) fn with_status_code(status: StatusCode, val: String) -> Self {
    hyper::http::Response::builder()
      .header(header::CONTENT_TYPE, &CONTENT_TYPE_TEXT)
      .status(status)
      .body(Body::full(val))
      .expect("static status and content-type cannot fail to build")
      .into()
  }

  /// Creates a `text/plain; charset=utf-8` response with a fixed
  /// `&'static str` body — no allocation for the status, the static
  /// content-type, or the body.
  ///
  /// Useful for fixed middleware rejections and fallback responses that
  /// should not allocate per request. For JSON payloads use
  /// [`Response::json_with_status`].
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Response, http::StatusCode};
  /// let response = Response::status_text(StatusCode::UNAUTHORIZED, "unauthorized");
  /// assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
  /// assert_eq!(response.headers()[desirable::header::CONTENT_TYPE], "text/plain; charset=utf-8");
  /// ```
  pub fn status_text(status: StatusCode, body: &'static str) -> Self {
    hyper::http::Response::builder()
      .header(header::CONTENT_TYPE, &CONTENT_TYPE_TEXT)
      .status(status)
      .body(Body::full(body))
      .expect("static status and content-type cannot fail to build")
      .into()
  }

  /// Creates a JSON response with the given serializable payload and HTTP
  /// status code.
  ///
  /// Sets `Content-Type: application/json`. Like [`Response::json`], this is
  /// infallible for valid status values and serializable payloads.
  ///
  /// # Arguments
  ///
  /// * `status` - The HTTP status code (e.g. `StatusCode::CREATED`)
  /// * `payload` - The data to serialize as JSON
  ///
  /// # Panics
  ///
  /// Panics if serialization fails. This should never happen for well-formed types.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Response, http::StatusCode};
  /// let response = Response::json_with_status(
  ///   StatusCode::UNAUTHORIZED,
  ///   serde_json::json!({ "code": 401, "message": "unauthorized" }),
  /// );
  /// assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
  /// assert_eq!(response.headers()[desirable::header::CONTENT_TYPE], "application/json");
  /// ```
  pub fn json_with_status<T: serde::Serialize>(status: StatusCode, payload: T) -> Self {
    let data = serde_json::to_vec(&payload).expect("JSON serialization failed");
    hyper::http::Response::builder()
      .status(status)
      .header(header::CONTENT_TYPE, &CONTENT_TYPE_JSON)
      .body(Body::full(data))
      .unwrap()
      .into()
  }

  /// Creates a JSON response with the given serializable payload and status
  /// `200 OK`.
  ///
  /// This constructor always returns status `200 OK`. For any other status
  /// code use [`Response::json_with_status`] or
  /// `Response::builder().status(...).json(payload)`.
  ///
  /// # Type Parameters
  ///
  /// * `T` - A type that implements `serde::Serialize`
  ///
  /// # Arguments
  ///
  /// * `payload` - The data to serialize as JSON
  ///
  /// # Returns
  ///
  /// A JSON response with `Content-Type: application/json`
  ///
  /// # Panics
  ///
  /// Panics if serialization fails. This should never happen for well-formed types.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::Response;
  /// #[derive(serde::Serialize)]
  /// struct User {
  ///   id: i32,
  ///   name: String,
  /// }
  ///
  /// // Now supports references without 'static bound:
  /// let user = User { id: 1, name: "Alice".into() };
  /// # let _ =
  /// Response::json(&user)
  /// # ;
  /// ```
  pub fn json<T: serde::Serialize>(payload: T) -> Self {
    let data = serde_json::to_vec(&payload).expect("JSON serialization failed");
    warn_on_error_envelope(&data);
    hyper::http::Response::builder()
      .header(header::CONTENT_TYPE, &CONTENT_TYPE_JSON)
      .body(Body::full(data))
      .unwrap()
      .into()
  }

  /// Creates an HTML response with the given body.
  ///
  /// # Arguments
  ///
  /// * `body` - The HTML document as a string
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::Response;
  /// # fn main() {
  /// # let _ =
  /// Response::html("<h1>Hello</h1>")
  /// # ;
  /// # }
  /// ```
  pub fn html(body: impl Into<String>) -> Self {
    hyper::http::Response::builder()
      .header(header::CONTENT_TYPE, &CONTENT_TYPE_HTML)
      .body(Body::full(body.into()))
      .unwrap()
      .into()
  }

  /// Creates a redirect response to the given URL.
  ///
  /// # Arguments
  ///
  /// * `status` - The redirect status code (301, 302, 303, 307, 308)
  /// * `url` - The URL to redirect to
  ///
  /// # Returns
  ///
  /// A `Result` containing the redirect response or an error
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::Response;
  /// # fn main() {
  /// # let _ =
  /// Response::redirect(302, "/new-location")
  /// # ;
  /// # }
  /// ```
  pub fn redirect(status: u16, url: &str) -> Result<Self> {
    let response = hyper::http::Response::builder()
      .status(hyper::StatusCode::from_u16(status)?)
      .header(header::LOCATION, url)
      .body(Body::empty())?
      .into();
    Ok(response)
  }

  /// Sets a header on this response (mutable reference).
  ///
  /// # Arguments
  ///
  /// * `key` - The header name
  /// * `value` - The header value
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{header, Response};
  /// # let mut response = Response::body("x").unwrap();
  /// response.set_header(header::CONTENT_TYPE, "application/json".parse().unwrap());
  /// ```
  pub fn set_header(&mut self, key: hyper::header::HeaderName, value: hyper::header::HeaderValue) {
    self.inner.headers_mut().insert(key, value);
  }

  /// Appends a header without replacing existing values.
  ///
  /// Unlike [`Response::set_header`] (which replaces), this keeps previously
  /// set values — required for headers that may repeat, such as `Set-Cookie`.
  pub fn append_header(
    &mut self,
    key: hyper::header::HeaderName,
    value: hyper::header::HeaderValue,
  ) {
    self.inner.headers_mut().append(key, value);
  }

  /// Adds a request header name to Vary unless already covered, including by `*`.
  /// Preserves existing values and matches header names case-insensitively.
  ///
  /// ```
  /// use desirable::{Response, header};
  /// let res = Response::html("hello").vary(header::ACCEPT);
  /// assert_eq!(res.headers()[header::VARY], "accept");
  /// ```
  #[must_use]
  pub fn vary(mut self, name: header::HeaderName) -> Self {
    if !varies_on(self.headers(), name.as_str()) {
      self.append_header(header::VARY, header::HeaderValue::from(name));
    }
    self
  }

  /// Returns a mutable reference to the response headers.
  pub fn headers_mut(&mut self) -> &mut hyper::HeaderMap {
    self.inner.headers_mut()
  }

  /// Attaches a cookie to the response via the `Set-Cookie` header.
  ///
  /// Uses append semantics, so multiple cookies can be set.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::Response;
  /// # let mut response = Response::body("x").unwrap();
  /// let cookie = cookie::Cookie::build(("theme", "dark")).path("/").into();
  /// response.set_cookie(cookie);
  /// ```
  pub fn set_cookie(&mut self, cookie: cookie::Cookie<'static>) {
    let value = cookie
      .to_string()
      .parse()
      .expect("cookie string is a valid header value");
    self.append_header(hyper::header::SET_COOKIE, value);
  }

  /// Attaches a cookie that instructs the client to delete `name`.
  ///
  /// The cookie is sent with `Max-Age=0` and an empty value.
  pub fn remove_cookie(&mut self, name: &str) {
    let cookie = cookie::Cookie::build((name.to_string(), ""))
      .max_age(time::Duration::ZERO)
      .path("/")
      .build();
    self.set_cookie(cookie);
  }

  /// Builder-style header setter. Consumes self and returns Self for chaining.
  ///
  /// # Arguments
  ///
  /// * `key` - The header name
  /// * `value` - The header value
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{header, Response, Result};
  /// # fn example() -> Result {
  /// let response = Response::body("hello")?
  ///     .with_header(header::CONTENT_TYPE, "text/plain".parse().unwrap());
  /// # let _ = response;
  /// # Ok("".into())
  /// # }
  /// ```
  #[must_use]
  pub fn with_header(
    mut self,
    key: hyper::header::HeaderName,
    value: hyper::header::HeaderValue,
  ) -> Self {
    self.set_header(key, value);
    self
  }

  /// Stream an owned Tokio reader as application/octet-stream.
  /// Override Content-Type with [`Self::with_header`] when needed.
  #[must_use]
  pub fn from_reader(reader: impl tokio::io::AsyncRead + Send + 'static) -> Self {
    Self::from(Body::from_reader(reader))
      .with_header(header::CONTENT_TYPE, CONTENT_TYPE_OCTET.clone())
  }

  /// Download a reader as an attachment. Only the final filename is used.
  /// The header includes a quoted ASCII fallback and a UTF-8 filename*.
  #[must_use]
  pub fn download(reader: impl tokio::io::AsyncRead + Send + 'static, filename: &str) -> Self {
    use std::fmt::Write as _;
    let leaf = filename
      .rsplit(['/', '\\'])
      .next()
      .unwrap_or_default()
      .trim();
    let leaf = match leaf {
      "" | "." | ".." => "download",
      other => other,
    };
    let fallback: String = leaf
      .chars()
      .map(|c| {
        if c.is_ascii_alphanumeric() || " ._-".contains(c) {
          c
        } else {
          '_'
        }
      })
      .collect();
    let mut value = format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''");
    for byte in leaf.bytes() {
      if byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte) {
        value.push(byte as char);
      } else {
        write!(value, "%{byte:02X}").unwrap();
      }
    }
    Self::from_reader(reader).with_header(
      header::CONTENT_DISPOSITION,
      value.parse().expect("ASCII attachment header"),
    )
  }

  /// Wraps a streaming body in a `text/event-stream` response.
  ///
  /// Sets the standard SSE headers:
  /// `Content-Type: text/event-stream`, `Cache-Control: no-cache`, and
  /// `X-Accel-Buffering: no` (prevents nginx response buffering). Prefer
  /// [`Sse::new`](crate::Sse::new) for framing, heartbeats, and shutdown
  /// awareness.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::Response;
  /// # fn main() {
  /// let (sender, body) = desirable::Body::channel(16);
  /// // spawn producer sending "data: ...\n\n" frames
  /// # let _ = sender;
  /// # let _ =
  /// Response::event_stream(body)
  /// # ;
  /// # }
  /// ```
  #[must_use]
  pub fn event_stream(body: crate::Body) -> Self {
    hyper::Response::builder()
      .header(header::CONTENT_TYPE, "text/event-stream")
      .header(header::CACHE_CONTROL, "no-cache")
      .header("x-accel-buffering", "no")
      .body(body)
      .expect("static SSE headers cannot fail to build")
      .into()
  }

  /// Returns a [`ResponseBuilder`] for constructing a response with the
  /// builder pattern.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::http::StatusCode;
  /// # use desirable::Response;
  /// # #[derive(serde::Serialize)]
  /// # struct Data {
  /// #   ok: bool,
  /// # }
  /// # fn main() {
  /// # let my_data = Data { ok: true };
  /// # let _ =
  /// Response::builder()
  ///     .status(StatusCode::CREATED)
  ///     .header("X-Custom".parse().unwrap(), "value".parse().unwrap())
  ///     .json(&my_data)
  /// # ;
  /// # }
  /// ```
  #[must_use]
  pub fn builder() -> ResponseBuilder {
    ResponseBuilder::new()
  }
}

/// Debug-build guard for `Response::json`: an error envelope sent with status
/// `200` is a common mistake. Only inspect the serialized bytes in debug
/// builds so release paths keep their zero-parse behavior.
fn warn_on_error_envelope(data: &[u8]) {
  #[cfg(debug_assertions)]
  if let Ok(serde_json::Value::Object(map)) = serde_json::from_slice::<serde_json::Value>(data)
    && let Some(code) = map.get("code").and_then(serde_json::Value::as_i64)
    && code >= 400
  {
    tracing::warn!(
      code,
      "Response::json returned an error-shaped payload with HTTP 200; use Response::json_with_status"
    );
  }
  #[cfg(not(debug_assertions))]
  let _ = data;
}

/// Builder for constructing HTTP responses.
///
/// Provides chainable methods for setting status, headers, and body.
/// Created via [`Response::builder()`].
pub struct ResponseBuilder {
  inner: hyper::http::response::Builder,
}

impl ResponseBuilder {
  fn new() -> Self {
    Self {
      inner: hyper::http::response::Builder::new(),
    }
  }

  /// Sets the HTTP status code.
  #[must_use]
  pub fn status(mut self, status: hyper::StatusCode) -> Self {
    self.inner = self.inner.status(status);
    self
  }

  /// Sets the HTTP status code from a `u16`.
  ///
  /// # Panics
  ///
  /// Panics if the status code is invalid (not in the range 100-999).
  #[must_use]
  pub fn status_u16(self, status: u16) -> Self {
    self.status(hyper::StatusCode::from_u16(status).expect("invalid HTTP status code"))
  }

  /// Sets a header on the response.
  #[must_use]
  pub fn header(
    mut self,
    key: hyper::header::HeaderName,
    value: hyper::header::HeaderValue,
  ) -> Self {
    self.inner = self.inner.header(key, value);
    self
  }

  /// Sets a header from string-like values.
  ///
  /// Invalid names or values are recorded by the underlying HTTP builder and
  /// returned by the terminal [`ResponseBuilder::body`] or
  /// [`ResponseBuilder::text`] call. [`ResponseBuilder::json`] returns
  /// `Response` directly and panics on builder errors like its other
  /// infallible terminal path.
  ///
  /// ```rust
  /// # use desirable::Response;
  /// let response = Response::builder()
  ///   .header_str("x-service", "catalog")
  ///   .text("ok")
  ///   .unwrap();
  /// assert_eq!(response.headers()["x-service"], "catalog");
  /// ```
  #[must_use]
  pub fn header_str(mut self, name: impl AsRef<str>, value: impl AsRef<str>) -> Self {
    self.inner = self.inner.header(name.as_ref(), value.as_ref());
    self
  }

  /// Sets the response body as plain text with `Content-Type: text/plain; charset=utf-8`.
  ///
  /// # Returns
  ///
  /// A `Result` containing the response or an HTTP builder error.
  pub fn text<T>(self, body: T) -> Result<Response>
  where
    T: Into<crate::body::Body>,
  {
    let response = self
      .inner
      .header(header::CONTENT_TYPE, &CONTENT_TYPE_TEXT)
      .body(body.into())?
      .into();
    Ok(response)
  }

  /// Sets the response body as JSON with `Content-Type: application/json`.
  ///
  /// # Panics
  ///
  /// Panics if serialization fails.
  pub fn json<T: serde::Serialize>(self, payload: T) -> Response {
    // The status is whatever `.status(...)` set on the builder (200 by
    // default), so `builder().status(...).json(...)` is the explicit form for
    // error/status-bearing responses.

    let data = serde_json::to_vec(&payload).expect("JSON serialization failed");
    self
      .inner
      .header(header::CONTENT_TYPE, &CONTENT_TYPE_JSON)
      .body(Body::full(data))
      .unwrap()
      .into()
  }

  /// Sets the response body without modifying headers.
  ///
  /// # Returns
  ///
  /// A `Result` containing the response or an HTTP builder error.
  pub fn body<T>(self, body: T) -> Result<Response>
  where
    T: Into<crate::body::Body>,
  {
    let response = self.inner.body(body.into())?.into();
    Ok(response)
  }
}

impl From<Body> for Response {
  fn from(body: Body) -> Self {
    hyper::Response::builder()
      .body(body)
      .expect("default parts cannot fail to build")
      .into()
  }
}

impl From<HyperResponse> for Response {
  fn from(response: HyperResponse) -> Self {
    Response::new(response)
  }
}

impl From<()> for Response {
  fn from(_: ()) -> Self {
    hyper::http::Response::builder()
      .header(header::CONTENT_TYPE, &CONTENT_TYPE_TEXT)
      .body(Body::empty())
      .unwrap()
      .into()
  }
}

impl From<String> for Response {
  fn from(val: String) -> Self {
    hyper::http::Response::builder()
      .header(header::CONTENT_TYPE, &CONTENT_TYPE_TEXT)
      .body(Body::full(val))
      .unwrap()
      .into()
  }
}

impl From<&'static str> for Response {
  fn from(val: &'static str) -> Self {
    hyper::http::Response::builder()
      .header(header::CONTENT_TYPE, &CONTENT_TYPE_TEXT)
      .body(Body::full(val))
      .unwrap()
      .into()
  }
}

impl From<anyhow::Error> for Response {
  /// Renders through the error pipeline, exactly like `Error::Any`: the
  /// generic `500` body (never the raw error text), or whatever a custom
  /// global renderer produces.
  fn from(e: anyhow::Error) -> Self {
    crate::error::render_error(crate::Error::Any(e))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[tokio::test]
  async fn test_anyhow_error_response_does_not_leak_details() {
    use http_body_util::BodyExt as _;

    let response: Response = anyhow::anyhow!("secret-db-password").into();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = response.inner.collect().await.unwrap().to_bytes();
    let text = String::from_utf8(body.to_vec()).unwrap();
    assert!(!text.contains("secret-db-password"), "got: {text}");
    assert_eq!(text, "internal server error");
  }

  #[test]
  fn test_response_status() {
    let response = Response::with_status(200, "OK".to_string()).unwrap();
    assert_eq!(response.status(), StatusCode::OK);
  }

  #[test]
  fn test_response_with_status() {
    let response = Response::with_status(404, "Not Found".to_string()).unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
  }

  #[test]
  fn test_response_body() {
    let response = Response::body("Hello").unwrap();
    assert_eq!(response.status(), StatusCode::OK);
  }

  #[test]
  fn test_response_json() {
    #[derive(serde::Serialize)]
    struct TestData {
      name: String,
      value: i32,
    }
    let data = TestData {
      name: "test".to_string(),
      value: 42,
    };
    let response = Response::json(data);
    assert_eq!(response.status(), StatusCode::OK);
  }

  #[test]
  fn test_response_json_ref() {
    #[derive(serde::Serialize)]
    struct TestData {
      name: String,
    }
    let data = TestData {
      name: "ref".to_string(),
    };
    // Can now pass references without 'static bound
    let response = Response::json(&data);
    assert_eq!(response.status(), StatusCode::OK);
  }

  #[test]
  fn test_response_redirect() {
    let response = Response::redirect(302, "/redirected").unwrap();
    assert_eq!(response.status(), StatusCode::FOUND);
  }

  #[test]
  fn test_response_from_string() {
    let response: Response = "hello".into();
    assert_eq!(response.status(), StatusCode::OK);
  }

  #[test]
  fn test_response_from_static_str() {
    let response: Response = "static".into();
    assert_eq!(response.status(), StatusCode::OK);
  }

  #[test]
  fn test_response_from_unit() {
    let response: Response = ().into();
    assert_eq!(response.status(), StatusCode::OK);
  }

  #[test]
  fn test_response_set_header() {
    let mut response = Response::body("test").unwrap();
    response.set_header(
      hyper::header::HeaderName::from_static("x-custom"),
      hyper::header::HeaderValue::from_static("value"),
    );
    assert_eq!(response.inner.headers().get("x-custom").unwrap(), "value");
  }

  #[test]
  fn test_response_with_header() {
    let response = Response::body("test").unwrap().with_header(
      hyper::header::HeaderName::from_static("x-custom"),
      hyper::header::HeaderValue::from_static("chained"),
    );
    assert_eq!(response.inner.headers().get("x-custom").unwrap(), "chained");
  }

  #[test]
  fn test_response_builder_json() {
    #[derive(serde::Serialize)]
    struct Msg {
      msg: String,
    }
    let response = Response::builder()
      .status(hyper::StatusCode::CREATED)
      .json(Msg {
        msg: "created".into(),
      });
    assert_eq!(response.status(), hyper::StatusCode::CREATED);
  }

  #[test]
  fn test_response_builder_text() {
    let response = Response::builder()
      .status(hyper::StatusCode::NOT_FOUND)
      .text("not found")
      .unwrap();
    assert_eq!(response.status(), hyper::StatusCode::NOT_FOUND);
  }

  #[test]
  fn test_response_builder_body() {
    let response = Response::builder()
      .status_u16(200)
      .body("raw body")
      .unwrap();
    assert_eq!(response.status(), hyper::StatusCode::OK);
  }

  #[test]
  fn test_response_builder_header() {
    let response = Response::builder()
      .header(
        hyper::header::HeaderName::from_static("x-custom"),
        hyper::header::HeaderValue::from_static("builder-value"),
      )
      .text("ok")
      .unwrap();
    assert_eq!(
      response.inner.headers().get("x-custom").unwrap(),
      "builder-value"
    );
  }

  #[test]
  fn test_response_builder_header_str_and_invalid_error() {
    let response = Response::builder()
      .header_str("x-builder", "string-value")
      .text("ok")
      .unwrap();
    assert_eq!(response.headers()["x-builder"], "string-value");

    let invalid = Response::builder()
      .header_str("bad header", "value")
      .text("ok");
    assert!(invalid.is_err());
  }

  #[test]
  fn test_response_html() {
    let response = Response::html("<h1>Hello</h1>");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
      response.inner.headers().get(header::CONTENT_TYPE).unwrap(),
      "text/html; charset=utf-8"
    );
  }

  #[test]
  fn test_response_set_cookie() {
    let mut response = Response::body("test").unwrap();
    let cookie = cookie::Cookie::build(("theme", "dark")).path("/").build();
    response.set_cookie(cookie);
    assert_eq!(
      response.inner.headers().get(header::SET_COOKIE).unwrap(),
      "theme=dark; Path=/"
    );
  }

  #[test]
  fn test_response_set_multiple_cookies() {
    let mut response = Response::body("test").unwrap();
    response.set_cookie(cookie::Cookie::new("a", "1"));
    response.set_cookie(cookie::Cookie::new("b", "2"));
    // Append semantics: both survive.
    assert_eq!(
      response
        .inner
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .count(),
      2
    );
  }

  #[test]
  fn test_response_remove_cookie() {
    let mut response = Response::body("test").unwrap();
    response.remove_cookie("session");
    let value = response.inner.headers().get(header::SET_COOKIE).unwrap();
    assert!(value.to_str().unwrap().starts_with("session=;"));
    assert!(value.to_str().unwrap().contains("Max-Age=0"));
  }

  #[test]
  fn test_response_append_header() {
    let mut response = Response::body("test").unwrap();
    let name = hyper::header::HeaderName::from_static("x-multi");
    response.append_header(name.clone(), hyper::header::HeaderValue::from_static("1"));
    response.append_header(name, hyper::header::HeaderValue::from_static("2"));
    assert_eq!(
      response.inner.headers().get_all("x-multi").iter().count(),
      2
    );
  }
}
