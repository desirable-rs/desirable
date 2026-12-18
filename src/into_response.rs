use crate::body::Body;
use crate::response::{CONTENT_TYPE_OCTET, CONTENT_TYPE_TEXT};
use crate::{Error, Result};
use bytes::{Bytes, BytesMut};
use http_body_util::Full;
use hyper::header;
use std::borrow::Cow;

/// Trait for types that can be converted into an HTTP response.
///
/// This is the core trait for handler return types in the framework.
/// Many standard types implement this trait automatically, allowing
/// handlers to return strings, JSON data, responses, errors, and more.
///
/// # Implementors
///
/// The following types implement `IntoResponse`:
/// - [`crate::Response`] - Pass-through
/// - `()` - Empty response with status 200
/// - `&'static str` - Text response
/// - `String` - Text response
/// - [`Error`] - propagated to the active router/server error renderer (status varies by variant: 400/413/500)
/// - `anyhow::Error` - propagated as [`Error::Any`], so handlers may return `anyhow::Result`
/// - `Bytes` / `BytesMut` - Raw bytes with octet-stream content type
/// - `(StatusCode, &str)` / `(StatusCode, String)` - Status with body
/// - `(u16, &str)` / `(u16, String)` - Status code with body
/// - `Result<T, E>` where T, E: IntoResponse - Flattens the result
///
/// # Example
///
/// ```rust,ignore
/// use desirable::IntoResponse;
///
/// async fn handler() -> impl IntoResponse {
///   "Hello, World!"
/// }
///
/// async fn json_handler() -> impl IntoResponse {
///   serde_json::json!({ "message": "Hello" })
/// }
///
/// async fn error_handler() -> impl IntoResponse {
///   desirable::Error::Message {
///     msg: "Something went wrong".to_string()
///   }
/// }
/// ```
pub trait IntoResponse {
  /// Converts this type into a response.
  ///
  /// # Returns
  ///
  /// A `Result` containing the response or an error
  fn into_response(self) -> Result;
}

/// Shared constructor for the builtin `IntoResponse` impls: builds a
/// response with an optional static content-type and a full body.
fn build_response(
  status: hyper::StatusCode,
  content_type: Option<&'static header::HeaderValue>,
  body: impl Into<Body>,
) -> Result {
  let mut builder = hyper::http::Response::builder().status(status);
  if let Some(ct) = content_type {
    builder = builder.header(header::CONTENT_TYPE, ct);
  }
  let response = builder.body(body.into())?.into();
  Ok(response)
}

impl IntoResponse for Body {
  fn into_response(self) -> Result {
    Ok(crate::Response::from(self))
  }
}

impl IntoResponse for Full<Bytes> {
  fn into_response(self) -> Result {
    build_response(hyper::StatusCode::OK, None, self)
  }
}

impl IntoResponse for &'static str {
  fn into_response(self) -> Result {
    Cow::Borrowed(self).into_response()
  }
}

impl IntoResponse for String {
  fn into_response(self) -> Result {
    Cow::<'static, str>::Owned(self).into_response()
  }
}

impl IntoResponse for Cow<'static, str> {
  fn into_response(self) -> Result {
    build_response(hyper::StatusCode::OK, Some(&CONTENT_TYPE_TEXT), self)
  }
}

impl<T, E> IntoResponse for std::result::Result<T, E>
where
  T: IntoResponse,
  E: IntoResponse,
{
  fn into_response(self) -> Result {
    match self {
      Ok(response) => response.into_response(),
      Err(err) => err.into_response(),
    }
  }
}

impl IntoResponse for Error {
  fn into_response(self) -> Result {
    // Propagate to the router/server boundary so the active router's
    // error renderer (or the process-wide default) handles it uniformly,
    // including for handlers that return `Result` directly.
    Err(self)
  }
}

impl IntoResponse for anyhow::Error {
  fn into_response(self) -> Result {
    // Same boundary as `Error`: wrapped as `Error::Any` (a 500), never
    // rendered eagerly, so the active router's error renderer applies.
    Err(Error::Any(self))
  }
}

impl IntoResponse for () {
  fn into_response(self) -> Result {
    build_response(hyper::StatusCode::OK, None, Bytes::new())
  }
}

impl IntoResponse for (hyper::StatusCode, String) {
  fn into_response(self) -> Result {
    build_response(self.0, Some(&CONTENT_TYPE_TEXT), self.1)
  }
}

impl IntoResponse for (hyper::StatusCode, &'static str) {
  fn into_response(self) -> Result {
    build_response(self.0, Some(&CONTENT_TYPE_TEXT), self.1)
  }
}

impl IntoResponse for (u16, String) {
  fn into_response(self) -> Result {
    let status = hyper::StatusCode::from_u16(self.0)?;
    build_response(status, Some(&CONTENT_TYPE_TEXT), self.1)
  }
}

impl IntoResponse for (u16, &'static str) {
  fn into_response(self) -> Result {
    let status = hyper::StatusCode::from_u16(self.0)?;
    build_response(status, Some(&CONTENT_TYPE_TEXT), self.1)
  }
}

impl IntoResponse for Bytes {
  fn into_response(self) -> Result {
    build_response(hyper::StatusCode::OK, Some(&CONTENT_TYPE_OCTET), self)
  }
}

impl IntoResponse for BytesMut {
  fn into_response(self) -> Result {
    self.freeze().into_response()
  }
}

impl IntoResponse for crate::Response {
  fn into_response(self) -> Result {
    Ok(self)
  }
}

impl IntoResponse for serde_json::Value {
  fn into_response(self) -> Result {
    Ok(crate::Response::json(self))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_into_response_static_str() {
    let response: Result = "hello".into_response();
    assert!(response.is_ok());
    assert_eq!(response.unwrap().status(), hyper::StatusCode::OK);
  }

  #[test]
  fn test_into_response_string() {
    let response: Result = String::from("hello").into_response();
    assert!(response.is_ok());
  }

  #[test]
  fn test_into_response_unit() {
    let response: Result = ().into_response();
    assert!(response.is_ok());
  }

  #[test]
  fn test_into_response_status_code_and_str() {
    let response: Result = (hyper::StatusCode::NOT_FOUND, "Not Found").into_response();
    assert!(response.is_ok());
    assert_eq!(response.unwrap().status(), hyper::StatusCode::NOT_FOUND);
  }

  #[test]
  fn test_into_response_u16_and_str() {
    let response: Result = (404, "Not Found").into_response();
    assert!(response.is_ok());
    assert_eq!(response.unwrap().status(), hyper::StatusCode::NOT_FOUND);
  }

  #[test]
  fn test_into_response_result_ok() {
    let response: Result = Ok::<&str, &str>("ok").into_response();
    assert!(response.is_ok());
  }

  #[test]
  fn test_into_response_result_err() {
    let response: Result = Err::<(), &str>("error").into_response();
    assert!(response.is_ok());
  }

  #[test]
  fn test_into_response_bytes() {
    let bytes: Bytes = Bytes::from(vec![1, 2, 3]);
    let response: Result = bytes.into_response();
    assert!(response.is_ok());
  }

  #[test]
  fn test_into_response_json_value() {
    let value = serde_json::json!({"msg": "hello"});
    let response: Result = value.into_response();
    assert!(response.is_ok());
    assert_eq!(response.unwrap().status(), hyper::StatusCode::OK);
  }

  #[test]
  fn test_into_response_anyhow_error_propagates() {
    let response: Result = anyhow::anyhow!("boom").into_response();
    match response {
      Err(err) => {
        assert_eq!(err.status(), hyper::StatusCode::INTERNAL_SERVER_ERROR);
        assert!(matches!(err, Error::Any(_)));
      }
      Ok(_) => panic!("anyhow errors must propagate to the error boundary"),
    }
  }
}
