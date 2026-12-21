use crate::Response;
use std::sync::Arc;
use std::sync::OnceLock;
use thiserror::Error;

type ErrorRenderer = Arc<dyn Fn(Error) -> Response + Send + Sync>;

static ERROR_RENDERER: OnceLock<ErrorRenderer> = OnceLock::new();

/// Sets a process-wide custom renderer for [`enum@Error`] responses.
///
/// Call this once at startup (e.g. from `main`) to render every handler
/// error through your own function — typically to emit a uniform JSON error
/// envelope. Setting it twice keeps the first renderer.
///
/// Without a custom renderer, client errors (`4xx`) keep their message and
/// server errors (`5xx`) return a generic `"internal server error"` body.
///
/// # Example
///
/// ```rust
/// use desirable::{set_error_handler, Response};
///
/// set_error_handler(|err| {
///   Response::builder()
///     .status(err.status())
///     .json(serde_json::json!({
///       "error": err.public_message(),
///       "status": err.status().as_u16(),
///     }))
/// });
/// ```
pub fn set_error_handler(renderer: impl Fn(Error) -> Response + Send + Sync + 'static) {
  let _ = ERROR_RENDERER.set(Arc::new(renderer));
}

/// Renders an error to a response via the custom renderer when installed,
/// otherwise through the default 4xx/5xx policy.
pub(crate) fn render_error(err: Error) -> Response {
  match ERROR_RENDERER.get() {
    Some(renderer) => renderer(err),
    None => default_render_error(&err),
  }
}

/// Renders an error like [`render_error`], but without the default policy's
/// log line. Used for panics, which the server logs with a dedicated event.
pub(crate) fn quiet_render_error(err: Error) -> Response {
  match ERROR_RENDERER.get() {
    Some(renderer) => renderer(err),
    None => default_error_response(&err),
  }
}

/// Creates the error reported when a handler or middleware panics. It is a
/// `Message` (a 500) so the error pipeline — including custom renderers —
/// treats it like any other server error.
pub(crate) fn panic_error(msg: &str) -> Error {
  Error::Message {
    msg: format!("panic: {msg}"),
  }
}

fn default_render_error(err: &Error) -> Response {
  let response = default_error_response(err);
  if err.is_server_error() {
    // Never leak internal details to clients; log the real error instead.
    tracing::error!(error = %err, "handler failed");
  }
  response
}

/// The default 4xx/5xx policy: client errors keep their message, server
/// errors get a generic body (still with their own 5xx status when
/// [`Error::with_status`] set one).
fn default_error_response(err: &Error) -> Response {
  use hyper::StatusCode;

  if err.is_server_error() {
    let status = err.status();
    if status == StatusCode::INTERNAL_SERVER_ERROR {
      Response::static_text(StatusCode::INTERNAL_SERVER_ERROR, "internal server error")
    } else {
      Response::with_status_code(status, "internal server error".to_string())
    }
  } else {
    Response::with_status_code(err.status(), err.to_string())
  }
}

/// The error type for the desirable framework.
///
/// Represents all possible errors that can occur during request handling.
/// Uses `thiserror` for ergonomic error definitions and conversions.
///
/// # Example
///
/// ```rust
/// use desirable::Error;
///
/// async fn handler() -> Result<String, Error> {
///   Err(Error::Message {
///     msg: "Something went wrong".to_string(),
///   })
/// }
/// ```
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
  /// Explicit HTTP status and display message. The default renderer masks 5xx messages.
  #[error("{message}")]
  Status {
    status: hyper::StatusCode,
    message: String,
  },
  /// A request-started task could not be admitted.
  #[error(transparent)]
  Spawn(#[from] crate::SpawnError),
  /// Hyper I/O error
  #[error("hyper error {0:?}")]
  Hyper(#[from] hyper::Error),
  /// HTTP protocol error
  #[error("http error {0:?}")]
  HTTP(#[from] hyper::http::Error),
  /// JSON serialization/deserialization error
  #[error("json error {0:?}")]
  Json(#[from] serde_json::Error),
  /// I/O error (file operations, etc.)
  #[error("IO error {0:?}")]
  IO(#[from] std::io::Error),
  /// Generic error wrapped in anyhow
  #[error("{0}")]
  Any(#[from] anyhow::Error),
  /// URL query string parsing error
  #[error("query error {0:?}")]
  Urlencoded(#[from] serde_urlencoded::de::Error),
  /// Socket address parsing error
  #[error("addr parse error {0:?}")]
  AddrParse(#[from] std::net::AddrParseError),
  /// Invalid HTTP status code
  #[error("InvalidStatusCode {0:?}")]
  InvalidStatusCode(#[from] hyper::http::status::InvalidStatusCode),
  /// Missing URL path parameter
  #[error("missing url param {name:?}")]
  MissingParam { name: String },
  /// Invalid path parameter value
  #[error("invalid param {name:?} as {expected:?}, {err:?}")]
  InvalidParam {
    /// The parameter name
    name: String,
    /// The expected type
    expected: &'static str,
    /// The parse error
    err: String,
  },
  /// Custom error message
  #[error("error msg {msg:?}")]
  Message { msg: String },
  /// Session error
  #[error("session error {0:?}")]
  Session(#[from] crate::session::SessionError),
  /// Request body exceeded the configured size limit
  #[error("request body too large")]
  BodyTooLarge,
  /// Request media type not supported by the endpoint (HTTP 415)
  #[error("unsupported media type")]
  UnsupportedMediaType,
  /// Malformed `multipart/form-data` request (feature `multipart`)
  #[cfg(feature = "multipart")]
  #[error("multipart error {0:?}")]
  Multipart(#[from] multer::Error),
}

impl Error {
  /// Creates an error that renders with `status` and `message`.
  ///
  /// Use it with `?` for domain errors that deserve a specific HTTP status:
  ///
  /// ```rust
  /// # use desirable::http::StatusCode;
  /// # use desirable::{Error, Request, Response, Router, test::TestServer};
  /// # #[tokio::main]
  /// # async fn main() {
  /// # let mut app = Router::new();
  /// app.post("/users", |_req: Request| async {
  ///   Err::<Response, Error>(Error::with_status(StatusCode::CONFLICT, "email taken"))
  /// });
  /// # let server = TestServer::spawn(app).await;
  /// # let res = server.post("/users", "{}").await;
  /// # assert_eq!(res.status(), StatusCode::CONFLICT);
  /// # assert_eq!(res.text(), "email taken");
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  ///
  /// Under the default renderer a non-5xx status sends `message` as the
  /// response body and is not logged as an error; a 5xx status keeps the
  /// generic `internal server error` body and is logged like any other server
  /// error, so `message` never reaches the client. A custom renderer
  /// ([`set_error_handler`] or
  /// [`Router::error_handler`](crate::Router::error_handler)) receives the
  /// original error. Use [`Error::public_message`] for client-facing text.
  pub fn with_status(status: hyper::StatusCode, message: impl Into<String>) -> Self {
    Self::Status {
      status,
      message: message.into(),
    }
  }

  /// Returns the HTTP status code that best represents this error.
  ///
  /// Client errors (bad parameters, malformed payloads, oversized bodies)
  /// map to `4xx`; an error created with [`Error::with_status`] returns the
  /// status it carries. A task rejected during drain maps to 503. Everything else maps to `500 Internal Server Error`.
  pub fn status(&self) -> hyper::StatusCode {
    use hyper::StatusCode;
    match self {
      Error::MissingParam { .. }
      | Error::InvalidParam { .. }
      | Error::Urlencoded(_)
      | Error::Json(_) => StatusCode::BAD_REQUEST,
      Error::Session(crate::session::SessionError::Backend(_)) => StatusCode::SERVICE_UNAVAILABLE,
      Error::Spawn(crate::SpawnError::Draining) => StatusCode::SERVICE_UNAVAILABLE,
      Error::BodyTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
      Error::UnsupportedMediaType => StatusCode::UNSUPPORTED_MEDIA_TYPE,
      #[cfg(feature = "multipart")]
      Error::Multipart(_) => StatusCode::BAD_REQUEST,
      Self::Status { status, .. } => *status,
      _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
  }

  /// Returns a borrowed message for a custom error response.
  ///
  /// Explicit 4xx messages from [`Self::with_status`] are returned verbatim.
  /// Only put client-appropriate text in those messages. Framework-generated
  /// client errors use short descriptions without parser details. Every 5xx
  /// returns `internal server error`. Other statuses return `request failed`.
  ///
  /// This opt-in policy leaves the default renderer and `Display` unchanged.
  ///
  /// ```
  /// use desirable::{Error, http::StatusCode};
  ///
  /// let err = Error::with_status(StatusCode::BAD_GATEWAY, "private upstream");
  /// assert_eq!(err.public_message(), "internal server error");
  /// assert_eq!(err.to_string(), "private upstream");
  /// ```
  #[must_use]
  pub fn public_message(&self) -> &str {
    match self {
      Self::Status { status, message } if status.is_client_error() => message,
      Self::BodyTooLarge => "request body too large",
      Self::UnsupportedMediaType => "unsupported media type",
      _ => match self.status().as_u16() {
        400..=499 => "bad request",
        500..=599 => "internal server error",
        _ => "request failed",
      },
    }
  }

  /// Returns `true` for server-side errors whose details should not be
  /// leaked to clients (every `5xx` status, including custom ones created
  /// with [`Error::with_status`]).
  pub fn is_server_error(&self) -> bool {
    self.status().is_server_error()
  }
}

/// Creates a `MissingParam` error.
///
/// # Arguments
///
/// * `name` - The name of the missing parameter
///
/// # Returns
///
/// An `Error::MissingParam` variant
///
/// # Example
///
/// ```rust
/// # use desirable::missing_param;
/// # fn example() -> Result<(), desirable::Error> {
/// Err(missing_param("user_id"))
/// # }
/// ```
pub fn missing_param(name: &str) -> Error {
  Error::MissingParam {
    name: name.to_string(),
  }
}

/// Creates a `Message` error with a custom message.
///
/// # Arguments
///
/// * `msg` - The error message
///
/// # Returns
///
/// An `Error::Message` variant
///
/// # Example
///
/// ```rust
/// # use desirable::error_msg;
/// # fn example() -> Result<(), desirable::Error> {
/// Err(error_msg("Custom error occurred"))
/// # }
/// ```
pub fn error_msg(msg: &str) -> Error {
  Error::Message {
    msg: msg.to_string(),
  }
}

/// Creates an `InvalidParam` error for parameter parsing failures.
///
/// # Arguments
///
/// * `name` - The parameter name
/// * `expected` - The expected type description
/// * `err` - The parse error
///
/// # Returns
///
/// An `Error::InvalidParam` variant
///
/// # Example
///
/// ```rust
/// # use desirable::invalid_param;
/// # fn example() -> Result<(), desirable::Error> {
/// # let e = "x".parse::<i32>().unwrap_err();
/// Err(invalid_param("id", "i32", e))
/// # }
/// ```
pub fn invalid_param(
  name: impl ToString,
  expected: &'static str,
  err: impl std::error::Error,
) -> Error {
  Error::InvalidParam {
    name: name.to_string(),
    expected,
    err: err.to_string(),
  }
}

impl From<Error> for Response {
  fn from(err: Error) -> Self {
    render_error(err)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn public_messages_only_forward_explicit_client_errors() {
    use hyper::StatusCode;

    for code in [400, 409, 413, 499] {
      let err = Error::with_status(StatusCode::from_u16(code).unwrap(), "domain message");
      assert_eq!(err.public_message(), "domain message");
    }
    for code in [500, 503, 599] {
      let err = Error::with_status(StatusCode::from_u16(code).unwrap(), "private");
      assert_eq!(err.public_message(), "internal server error");
      assert_eq!(err.to_string(), "private");
    }
    assert_eq!(
      Error::with_status(StatusCode::FOUND, "private").public_message(),
      "request failed"
    );
    assert_eq!(
      Error::BodyTooLarge.public_message(),
      "request body too large"
    );
    assert_eq!(
      Error::UnsupportedMediaType.public_message(),
      "unsupported media type"
    );
    assert_eq!(missing_param("private").public_message(), "bad request");
    assert_eq!(
      Error::Any(anyhow::anyhow!("private")).public_message(),
      "internal server error"
    );
  }

  #[test]
  fn test_missing_param() {
    let err = missing_param("user_id");
    assert!(matches!(err, Error::MissingParam { .. }));
    if let Error::MissingParam { name } = err {
      assert_eq!(name, "user_id");
    }
  }

  #[test]
  fn test_error_msg() {
    let err = error_msg("test message");
    assert!(matches!(err, Error::Message { .. }));
    if let Error::Message { msg } = err {
      assert_eq!(msg, "test message");
    }
  }

  #[test]
  fn test_invalid_param() {
    use std::num::ParseIntError;
    let parse_err: ParseIntError = "invalid digit".parse::<u32>().unwrap_err();
    let err = invalid_param("age", "u32", parse_err);
    assert!(matches!(err, Error::InvalidParam { .. }));
    if let Error::InvalidParam {
      name,
      expected,
      err: err_msg,
    } = err
    {
      assert_eq!(name, "age");
      assert_eq!(expected, "u32");
      assert!(err_msg.contains("invalid"));
    }
  }

  #[test]
  fn test_error_display() {
    let err = missing_param("id");
    let display = format!("{}", err);
    assert!(display.contains("missing url param"));
    assert!(display.contains("id"));
  }

  #[test]
  fn test_error_status_codes() {
    use hyper::StatusCode;

    // Client errors map to 4xx.
    assert_eq!(missing_param("id").status(), StatusCode::BAD_REQUEST);
    assert_eq!(Error::BodyTooLarge.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let parse_err: std::num::ParseIntError = "x".parse::<u32>().unwrap_err();
    assert_eq!(
      invalid_param("age", "u32", parse_err).status(),
      StatusCode::BAD_REQUEST
    );

    // Everything else stays a server error.
    assert_eq!(
      error_msg("boom").status(),
      StatusCode::INTERNAL_SERVER_ERROR
    );
  }

  #[tokio::test]
  async fn test_server_errors_do_not_leak_details() {
    use http_body_util::BodyExt as _;

    let response: Response = error_msg("secret-db-password").into();
    let body = response.into_inner().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(body.to_vec()).unwrap();
    assert!(!text.contains("secret-db-password"));
    assert_eq!(text, "internal server error");
  }

  #[tokio::test]
  async fn test_client_errors_keep_message() {
    use http_body_util::BodyExt as _;

    let response: Response = missing_param("user_id").into();
    let body = response.into_inner().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(body.to_vec()).unwrap();
    assert!(text.contains("user_id"), "got: {}", text);
  }
}
