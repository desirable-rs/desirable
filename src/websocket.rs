//! WebSocket upgrade support.
//!
//! Enabled by the `websocket` cargo feature (backed by `tokio-tungstenite`,
//! no TLS — terminate WSS at a reverse proxy).
//!
//! # Example
//!
//! ```rust
//! use desirable::{Router, WebSocketConn};
//! use desirable::websocket::Message;
//!
//! let mut app = Router::new();
//! app.websocket("/ws", |mut conn: WebSocketConn| async move {
//!     while let Some(Ok(msg)) = conn.recv().await {
//!         if let Message::Text(text) = msg {
//!             conn.send_text(text.to_string()).await.unwrap();
//!         }
//!     }
//! });
//! ```

use std::sync::Arc;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt as _, StreamExt as _};
use hyper_util::rt::TokioIo;
use tokio::sync::Mutex;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::error::Error as WsError;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_util::task::TaskTracker;

use crate::body::Body;
use crate::{Request, Response, Result};

/// A WebSocket message (re-exported from `tungstenite`).
pub use tokio_tungstenite::tungstenite::Message;
/// The payload of a `Message::Close` frame: a close code and a reason
/// (re-exported from `tungstenite`).
pub use tokio_tungstenite::tungstenite::protocol::frame::CloseFrame;
/// WebSocket close codes such as `CloseCode::Normal` and `CloseCode::Size`
/// (re-exported from `tungstenite`).
pub use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

/// Limits applied to an accepted WebSocket connection.
///
/// The defaults are tungstenite's — 64 MiB per message, 16 MiB per frame,
/// no cap on the write buffer. Tighten them to what the application actually
/// exchanges so a hostile client cannot make the server buffer that much:
///
/// ```rust
/// # use desirable::{Router, WebSocketConn, WebSocketLimits};
/// # #[tokio::main]
/// # async fn main() {
/// let mut app = Router::new();
/// app.websocket_with(
///   "/ws",
///   WebSocketLimits::new().max_message_size(64 * 1024),
///   |mut conn: WebSocketConn| async move {
///     while let Some(Ok(msg)) = conn.recv().await {
///       let _ = conn.send(msg).await;
///     }
///   },
/// );
/// # }
/// ```
///
/// A message above the limit closes the connection with `1009 Message Too
/// Big` (see [`WebSocketConn::recv`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebSocketLimits {
  max_message_size: Option<usize>,
  max_frame_size: Option<usize>,
  max_write_buffer_size: usize,
}

impl Default for WebSocketLimits {
  fn default() -> Self {
    Self {
      max_message_size: Some(64 << 20),
      max_frame_size: Some(16 << 20),
      max_write_buffer_size: usize::MAX,
    }
  }
}

impl WebSocketLimits {
  /// The tungstenite defaults.
  #[must_use]
  pub fn new() -> Self {
    Self::default()
  }

  /// Caps the size of one incoming message, assembled from its frames.
  /// Default: 64 MiB.
  #[must_use]
  pub fn max_message_size(mut self, bytes: usize) -> Self {
    self.max_message_size = Some(bytes);
    self
  }

  /// Caps the payload of one incoming frame. Default: 16 MiB.
  #[must_use]
  pub fn max_frame_size(mut self, bytes: usize) -> Self {
    self.max_frame_size = Some(bytes);
    self
  }

  /// Caps the write buffer. Once pending output grows past it — which only
  /// happens when writes to the peer keep failing — sends return an error
  /// instead of letting memory grow without bound. Default: unlimited.
  #[must_use]
  pub fn max_write_buffer_size(mut self, bytes: usize) -> Self {
    self.max_write_buffer_size = bytes;
    self
  }

  fn to_config(&self) -> WebSocketConfig {
    // `WebSocketConfig` is `#[non_exhaustive]`: go through its builders.
    WebSocketConfig::default()
      .max_message_size(self.max_message_size)
      .max_frame_size(self.max_frame_size)
      .max_write_buffer_size(self.max_write_buffer_size)
  }
}

type Socket = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

fn origin_allowed(headers: &hyper::HeaderMap, allowed_origin: Option<&str>) -> bool {
  let mut origins = headers.get_all("origin").iter();
  origins.next().is_none_or(|origin| {
    origins.next().is_none()
      && allowed_origin.is_some_and(|allowed| origin.to_str().ok() == Some(allowed))
  })
}

fn too_large() -> Message {
  Message::Close(Some(CloseFrame {
    code: CloseCode::Size,
    reason: "message too big".into(),
  }))
}

/// Sending half of a split WebSocket. Only control-frame replies from
/// the receiver share the writer. Waiting for data never locks it.
pub struct WebSocketSender {
  sink: Arc<Mutex<SplitSink<Socket, Message>>>,
}

impl WebSocketSender {
  /// Send and flush a frame, returning any transport or protocol error.
  pub async fn send(&mut self, message: Message) -> std::result::Result<(), WsError> {
    self.sink.lock().await.send(message).await
  }

  /// Send a UTF-8 text frame.
  pub async fn send_text(&mut self, text: impl Into<String>) -> std::result::Result<(), WsError> {
    self.send(Message::from(text.into())).await
  }

  /// Initiate a close handshake.
  pub async fn close(&mut self) -> std::result::Result<(), WsError> {
    self.sink.lock().await.close().await
  }
}

/// Receiving half of a split WebSocket.
pub struct WebSocketReceiver {
  stream: SplitStream<Socket>,
  sink: Arc<Mutex<SplitSink<Socket, Message>>>,
}

impl WebSocketReceiver {
  /// Receive a frame or transport error. On overflow, send close code 1009.
  pub async fn recv(&mut self) -> Option<std::result::Result<Message, WsError>> {
    let next = self.stream.next().await;
    match &next {
      Some(Err(WsError::Capacity(_))) => {
        let _ = self.sink.lock().await.send(too_large()).await;
      }
      Some(Ok(Message::Ping(_) | Message::Close(_))) => {
        let _ = self.sink.lock().await.flush().await;
      }
      _ => {}
    }
    next
  }
}

/// An established WebSocket connection.
///
/// Returned to the handler registered via [`Router::websocket`](crate::Router::websocket)
/// or [`Router::websocket_with`](crate::Router::websocket_with).
/// Dropping the connection closes the underlying stream.
pub struct WebSocketConn {
  inner: Socket,
}

impl WebSocketConn {
  fn new(inner: WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>) -> Self {
    Self { inner }
  }

  /// Split the connection for concurrent use in separate tasks. Drop
  /// both halves to release the underlying transport.
  #[must_use]
  pub fn split(self) -> (WebSocketSender, WebSocketReceiver) {
    let (sink, stream) = self.inner.split();
    let sink = Arc::new(Mutex::new(sink));
    (
      WebSocketSender { sink: sink.clone() },
      WebSocketReceiver { stream, sink },
    )
  }

  /// Receives the next message, or `None` when the peer closed the
  /// connection.
  ///
  /// An incoming message above the connection's [`WebSocketLimits`] is
  /// reported as `Err(WsError::Capacity(..))`. Before returning that error,
  /// the connection is closed with `1009 Message Too Big`, so the peer learns
  /// why instead of seeing the socket drop.
  pub async fn recv(&mut self) -> Option<std::result::Result<Message, WsError>> {
    let next = self.inner.next().await;
    if let Some(Err(WsError::Capacity(_))) = &next {
      // tungstenite only reports the overflow; the close frame is up to us.
      let _ = self.inner.send(too_large()).await;
    }
    next
  }

  /// Sends a message.
  pub async fn send(&mut self, message: Message) -> std::result::Result<(), WsError> {
    self.inner.send(message).await
  }

  /// Sends a text message.
  pub async fn send_text(&mut self, text: impl Into<String>) -> std::result::Result<(), WsError> {
    self.send(Message::from(text.into())).await
  }

  /// Completes the closing handshake.
  ///
  /// Call this after receiving a `Close` message: `tungstenite` has already
  /// queued the reply, and this flushes it before the stream is dropped.
  pub async fn close(&mut self) -> std::result::Result<(), WsError> {
    self.inner.flush().await
  }
}

/// A validated WebSocket upgrade request.
///
/// Produced by [`WebSocketUpgrade::from_request`]; consumed by
/// [`WebSocketUpgrade::on_upgrade`], which replies 101 on HTTP/1.1 or 200 on HTTP/2
/// and hands the established connection to the callback.
pub struct WebSocketUpgrade {
  key: Option<String>,
}

impl WebSocketUpgrade {
  /// Validates a request as a WebSocket handshake.
  ///
  /// Requires version 13 and either an HTTP/1.1 GET with Upgrade and
  /// Sec-WebSocket-Key or an HTTP/2 CONNECT with protocol websocket. Requests
  /// carrying an `Origin` header are rejected; use
  /// [`Self::from_request_with_origin`] to allow one trusted browser origin.
  /// Returns a 400 response for an invalid handshake.
  pub fn from_request(req: &Request) -> std::result::Result<Self, Box<Response>> {
    Self::from_request_with_origin_policy(req, None)
  }

  /// Validates a WebSocket handshake and allows requests from exactly `origin`.
  ///
  /// `origin` must be a single HTTP(S) origin (scheme, host, and optional port,
  /// with no path). Requests without an `Origin` header, such as native
  /// WebSocket clients, remain allowed.
  ///
  /// # Panics
  ///
  /// Panics if `origin` is not a valid HTTP(S) origin.
  pub fn from_request_with_origin(
    req: &Request,
    origin: &str,
  ) -> std::result::Result<Self, Box<Response>> {
    assert!(
      crate::cors::valid_origin(origin),
      "invalid WebSocket origin"
    );
    Self::from_request_with_origin_policy(req, Some(origin))
  }

  fn from_request_with_origin_policy(
    req: &Request,
    allowed_origin: Option<&str>,
  ) -> std::result::Result<Self, Box<Response>> {
    let bad_request = || {
      Box::new(Response::with_status_code(
        hyper::StatusCode::BAD_REQUEST,
        "expected a websocket upgrade".to_string(),
      ))
    };
    if !origin_allowed(req.inner.headers(), allowed_origin) {
      return Err(bad_request());
    }
    let is_websocket = req
      .header("upgrade")
      .and_then(|v| v.to_str().ok())
      .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    let version_ok = req
      .header("sec-websocket-version")
      .and_then(|v| v.to_str().ok())
      .is_some_and(|v| v.trim() == "13");
    if req.inner.version() == hyper::Version::HTTP_2 {
      if req.method() == hyper::Method::CONNECT
        && version_ok
        && req
          .extensions()
          .get::<hyper::ext::Protocol>()
          .is_some_and(|p| p.as_str() == "websocket")
      {
        return Ok(Self { key: None });
      }
      return Err(bad_request());
    }
    if req.method() != hyper::Method::GET || req.inner.version() != hyper::Version::HTTP_11 {
      return Err(bad_request());
    }
    let Some(key) = req
      .header("sec-websocket-key")
      .and_then(|v| v.to_str().ok())
      .map(str::trim)
      .filter(|k| !k.is_empty())
    else {
      return Err(bad_request());
    };
    if !is_websocket || !version_ok {
      return Err(bad_request());
    }
    Ok(Self {
      key: Some(key.to_string()),
    })
  }

  /// Replies with 101 (HTTP/1.1) or 200 (extended CONNECT) and runs `callback` with the
  /// established connection once the HTTP upgrade completes.
  ///
  /// The connection uses the default [`WebSocketLimits`]; see
  /// [`WebSocketUpgrade::on_upgrade_with`] for custom limits.
  ///
  /// The callback runs on a spawned task; this method returns immediately
  /// with the handshake response.
  pub fn on_upgrade<F, Fut>(self, req: Request, callback: F) -> Result<Response>
  where
    F: FnOnce(WebSocketConn) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
  {
    self.on_upgrade_with(WebSocketLimits::default(), req, callback)
  }

  /// Like [`WebSocketUpgrade::on_upgrade`], applying `limits` to the
  /// established connection.
  pub fn on_upgrade_with<F, Fut>(
    self,
    limits: WebSocketLimits,
    req: Request,
    callback: F,
  ) -> Result<Response>
  where
    F: FnOnce(WebSocketConn) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
  {
    // Grab the connection task tracker (if the server provided one) before
    // moving the request into the session future.
    let tracker = req.extensions().get::<Arc<TaskTracker>>().cloned();
    let mut inner = req.inner;
    let ws_fut = async move {
      let Ok(upgraded) = hyper::upgrade::on(&mut inner).await else {
        // The request or connection was aborted before the handshake
        // completed; nothing to do.
        return;
      };
      let ws = WebSocketStream::from_raw_socket(
        TokioIo::new(upgraded),
        Role::Server,
        Some(limits.to_config()),
      )
      .await;
      callback(WebSocketConn::new(ws)).await;
    };

    // Run the session on the connection TaskTracker when one is available
    // (graceful shutdown then waits for live WebSocket sessions).
    if let Some(tracker) = tracker {
      tracker.spawn(ws_fut);
    } else {
      tokio::spawn(ws_fut);
    }

    let builder = hyper::Response::builder();
    let builder = match self.key {
      Some(key) => builder
        .status(hyper::StatusCode::SWITCHING_PROTOCOLS)
        .header(hyper::header::CONNECTION, "upgrade")
        .header(hyper::header::UPGRADE, "websocket")
        .header("Sec-WebSocket-Accept", derive_accept_key(key.as_bytes())),
      None => builder.status(hyper::StatusCode::OK),
    };
    let response: hyper::Response<Body> = builder.body(Body::empty())?;
    Ok(response.into())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn origin_policy_rejects_untrusted_and_ambiguous_origins() {
    let mut headers = hyper::HeaderMap::new();
    assert!(origin_allowed(&headers, None));
    assert!(origin_allowed(&headers, Some("https://app.example")));

    headers.insert("origin", "https://app.example".parse().unwrap());
    assert!(!origin_allowed(&headers, None));
    assert!(origin_allowed(&headers, Some("https://app.example")));
    assert!(!origin_allowed(&headers, Some("https://other.example")));

    headers.append("origin", "https://app.example".parse().unwrap());
    assert!(!origin_allowed(&headers, Some("https://app.example")));
  }

  #[test]
  fn test_default_limits_match_tungstenite() {
    let ours = WebSocketLimits::default().to_config();
    let theirs = WebSocketConfig::default();
    assert_eq!(ours.max_message_size, theirs.max_message_size);
    assert_eq!(ours.max_frame_size, theirs.max_frame_size);
    assert_eq!(ours.max_write_buffer_size, theirs.max_write_buffer_size);
    assert_eq!(ours.read_buffer_size, theirs.read_buffer_size);
  }

  #[test]
  fn test_limits_map_to_the_connection_config() {
    let limits = WebSocketLimits::new()
      .max_message_size(64 * 1024)
      .max_frame_size(16 * 1024)
      .max_write_buffer_size(128 * 1024);
    let config = limits.to_config();
    assert_eq!(config.max_message_size, Some(64 * 1024));
    assert_eq!(config.max_frame_size, Some(16 * 1024));
    assert_eq!(config.max_write_buffer_size, 128 * 1024);
  }
}
