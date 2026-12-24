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

use std::any::{Any, TypeId};
use std::fmt::{self, Write as _};
use std::future::pending;
use std::io;
use std::net::IpAddr;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt as _, StreamExt as _};
use hyper::http::Extensions;
use hyper_util::rt::TokioIo;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::error::Error as TungsteniteError;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_util::sync::CancellationToken;
use tracing::{Instrument as _, debug};

use crate::body::Body;
use crate::middleware::request_id::generate_id;
use crate::request::StateLayer;
use crate::{Params, Request, Response, Result};

/// A WebSocket message (re-exported from `tungstenite`).
pub use tokio_tungstenite::tungstenite::Message;
/// The payload of a `Message::Close` frame: a close code and a reason
/// (re-exported from `tungstenite`).
pub use tokio_tungstenite::tungstenite::protocol::frame::CloseFrame;
/// WebSocket close codes such as `CloseCode::Normal` and `CloseCode::Size`
/// (re-exported from `tungstenite`).
pub use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

const CONTROL_QUEUE_CAPACITY: usize = 32;
const DEFAULT_OUTBOUND_QUEUE_CAPACITY: usize = 64;

/// Why a non-blocking WebSocket send could not be queued.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum WebSocketTrySendError {
  /// The bounded outbound data queue is full.
  #[error("websocket outbound queue is full")]
  Full(Message),
  /// The connection is closing or its writer has stopped.
  #[error("websocket connection is closing")]
  Closed(Message),
}

impl WebSocketTrySendError {
  /// The message that could not be queued.
  #[must_use]
  pub fn message(&self) -> &Message {
    match self {
      Self::Full(message) | Self::Closed(message) => message,
    }
  }

  /// Consumes the error and returns the rejected message.
  #[must_use]
  pub fn into_message(self) -> Message {
    match self {
      Self::Full(message) | Self::Closed(message) => message,
    }
  }
}

/// An error from a WebSocket connection operation.
///
/// Framework-owned so applications do not need to depend on the underlying
/// WebSocket implementation. Errors are mapped from the transport layer;
/// `is_closed`, `is_timeout`, and `is_capacity` cover the common cases.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum WebSocketError {
  /// The connection is closed or closing.
  #[error("websocket connection closed")]
  Closed,
  /// A send, receive, or close operation timed out.
  #[error("websocket operation timed out")]
  Timeout,
  /// A message or frame exceeded the configured size/capacity limit.
  #[error("websocket capacity limit exceeded")]
  Capacity,
  /// A protocol violation or invalid frame.
  #[error("websocket protocol error: {0}")]
  Protocol(String),
  /// An underlying transport I/O error.
  #[error("websocket I/O error: {0}")]
  Io(#[from] io::Error),
  /// Any other WebSocket error.
  #[error("websocket error: {0}")]
  Other(String),
}

impl WebSocketError {
  /// Returns `true` when the connection is closed or closing.
  #[must_use]
  pub fn is_closed(&self) -> bool {
    matches!(self, Self::Closed)
  }

  /// Returns `true` when the operation timed out.
  #[must_use]
  pub fn is_timeout(&self) -> bool {
    matches!(self, Self::Timeout)
  }

  /// Returns `true` when a size or capacity limit was exceeded.
  #[must_use]
  pub fn is_capacity(&self) -> bool {
    matches!(self, Self::Capacity)
  }
}

impl From<TungsteniteError> for WebSocketError {
  fn from(err: TungsteniteError) -> Self {
    match err {
      TungsteniteError::ConnectionClosed | TungsteniteError::AlreadyClosed => Self::Closed,
      TungsteniteError::Io(error) if error.kind() == io::ErrorKind::TimedOut => Self::Timeout,
      TungsteniteError::Io(error) => Self::Io(error),
      TungsteniteError::Capacity(_) => Self::Capacity,
      TungsteniteError::Protocol(error) => Self::Protocol(error.to_string()),
      other => Self::Other(other.to_string()),
    }
  }
}

/// Why an established WebSocket connection ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebSocketCloseReason {
  /// Normal closure, typically close code `1000`.
  Normal,
  /// The server is restarting or draining, close code `1001`.
  GoingAway,
  /// No inbound frame arrived within the configured idle timeout.
  IdleTimeout,
  /// Application policy, typically close code `1008`.
  Policy,
  /// A message exceeded the configured size limit, close code `1009`.
  TooLarge,
  /// Protocol, encoding or unsupported-data error.
  Protocol,
  /// Transport failure or a connection dropped without a close handshake.
  Abnormal,
  /// Any other close code or unclassified close.
  Other,
}

impl WebSocketCloseReason {
  /// Stable lowercase label used by logs and Prometheus output.
  #[must_use]
  pub fn as_str(self) -> &'static str {
    match self {
      Self::Normal => "normal",
      Self::GoingAway => "going_away",
      Self::IdleTimeout => "idle_timeout",
      Self::Policy => "policy",
      Self::TooLarge => "too_large",
      Self::Protocol => "protocol",
      Self::Abnormal => "abnormal",
      Self::Other => "other",
    }
  }

  fn from_code(code: CloseCode) -> Self {
    match code {
      CloseCode::Normal => Self::Normal,
      CloseCode::Away | CloseCode::Restart | CloseCode::Again => Self::GoingAway,
      CloseCode::Policy => Self::Policy,
      CloseCode::Size => Self::TooLarge,
      CloseCode::Protocol | CloseCode::Unsupported | CloseCode::Invalid => Self::Protocol,
      CloseCode::Abnormal => Self::Abnormal,
      _ => Self::Other,
    }
  }
}

/// A point-in-time copy of one [`WebSocketMetrics`] handle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WebSocketMetricsSnapshot {
  /// Established connections that have not dropped yet.
  pub active_connections: i64,
  /// Connections established since the handle was created.
  pub connections_total: u64,
  /// Inbound text and binary messages.
  pub messages_in: u64,
  /// Outbound text and binary messages.
  pub messages_out: u64,
  /// Inbound text and binary payload bytes.
  pub bytes_in: u64,
  /// Outbound text and binary payload bytes.
  pub bytes_out: u64,
  /// Connections that have ended.
  pub closed: u64,
  /// Normal closures.
  pub normal_closes: u64,
  /// Shutdown or restart closures.
  pub going_away_closes: u64,
  /// Idle-timeout closures.
  pub idle_timeout_closes: u64,
  /// Explicit application-policy closures.
  pub policy_closes: u64,
  /// Oversized-message closures.
  pub too_large_closes: u64,
  /// Protocol or invalid-data closures.
  pub protocol_closes: u64,
  /// Transport failures or drops without a close handshake.
  pub abnormal_closes: u64,
  /// Other close codes.
  pub other_closes: u64,
  /// Cumulative connection lifetime in microseconds.
  pub total_duration_us: u64,
}

#[derive(Default)]
struct WebSocketMetricsState {
  active_connections: AtomicI64,
  connections_total: AtomicU64,
  messages_in: AtomicU64,
  messages_out: AtomicU64,
  bytes_in: AtomicU64,
  bytes_out: AtomicU64,
  closed: AtomicU64,
  normal_closes: AtomicU64,
  going_away_closes: AtomicU64,
  idle_timeout_closes: AtomicU64,
  policy_closes: AtomicU64,
  too_large_closes: AtomicU64,
  protocol_closes: AtomicU64,
  abnormal_closes: AtomicU64,
  other_closes: AtomicU64,
  send_timeouts: AtomicU64,
  outbound_queue_full: AtomicU64,
  duration_us: AtomicU64,
}

/// Zero-dependency metrics for upgraded WebSocket connections.
///
/// HTTP [`Metrics`](crate::Metrics) stop at response handoff. This handle
/// continues through the upgraded connection lifetime and can be shared by
/// multiple routes through [`WebSocketOptions::metrics`]. It includes
/// connection, message, byte, close, send-timeout and queue-full counters.
#[derive(Clone, Default)]
pub struct WebSocketMetrics {
  state: Arc<WebSocketMetricsState>,
}

impl fmt::Debug for WebSocketMetrics {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("WebSocketMetrics")
      .field("snapshot", &self.snapshot())
      .finish()
  }
}

impl WebSocketMetrics {
  /// Creates a fresh counter set.
  #[must_use]
  pub fn new() -> Self {
    Self::default()
  }

  /// Returns a point-in-time copy of every counter.
  #[must_use]
  pub fn snapshot(&self) -> WebSocketMetricsSnapshot {
    let s = &self.state;
    WebSocketMetricsSnapshot {
      active_connections: s.active_connections.load(Ordering::Relaxed),
      connections_total: s.connections_total.load(Ordering::Relaxed),
      messages_in: s.messages_in.load(Ordering::Relaxed),
      messages_out: s.messages_out.load(Ordering::Relaxed),
      bytes_in: s.bytes_in.load(Ordering::Relaxed),
      bytes_out: s.bytes_out.load(Ordering::Relaxed),
      closed: s.closed.load(Ordering::Relaxed),
      normal_closes: s.normal_closes.load(Ordering::Relaxed),
      going_away_closes: s.going_away_closes.load(Ordering::Relaxed),
      idle_timeout_closes: s.idle_timeout_closes.load(Ordering::Relaxed),
      policy_closes: s.policy_closes.load(Ordering::Relaxed),
      too_large_closes: s.too_large_closes.load(Ordering::Relaxed),
      protocol_closes: s.protocol_closes.load(Ordering::Relaxed),
      abnormal_closes: s.abnormal_closes.load(Ordering::Relaxed),
      other_closes: s.other_closes.load(Ordering::Relaxed),
      total_duration_us: s.duration_us.load(Ordering::Relaxed),
    }
  }

  /// Renders connection counters in Prometheus text exposition format.
  #[must_use]
  pub fn render_prometheus(&self) -> String {
    let s = self.snapshot();
    let mut text = format!(
      "# HELP desirable_websocket_connections_total Established WebSocket connections.\n\
       # TYPE desirable_websocket_connections_total counter\n\
       desirable_websocket_connections_total {}\n\
       # HELP desirable_websocket_connections_active Current WebSocket connections.\n\
       # TYPE desirable_websocket_connections_active gauge\n\
       desirable_websocket_connections_active {}\n\
       # TYPE desirable_websocket_messages_total counter\n\
       desirable_websocket_messages_total{{direction=\"in\"}} {}\n\
       desirable_websocket_messages_total{{direction=\"out\"}} {}\n\
       # TYPE desirable_websocket_message_bytes_total counter\n\
       desirable_websocket_message_bytes_total{{direction=\"in\"}} {}\n\
       desirable_websocket_message_bytes_total{{direction=\"out\"}} {}\n\
       # HELP desirable_websocket_closed_total Closed WebSocket connections by reason.\n\
       # TYPE desirable_websocket_closed_total counter\n",
      s.connections_total,
      s.active_connections,
      s.messages_in,
      s.messages_out,
      s.bytes_in,
      s.bytes_out,
    );
    for (reason, count) in [
      (WebSocketCloseReason::Normal, s.normal_closes),
      (WebSocketCloseReason::GoingAway, s.going_away_closes),
      (WebSocketCloseReason::IdleTimeout, s.idle_timeout_closes),
      (WebSocketCloseReason::Policy, s.policy_closes),
      (WebSocketCloseReason::TooLarge, s.too_large_closes),
      (WebSocketCloseReason::Protocol, s.protocol_closes),
      (WebSocketCloseReason::Abnormal, s.abnormal_closes),
      (WebSocketCloseReason::Other, s.other_closes),
    ] {
      writeln!(
        text,
        "desirable_websocket_closed_total{{reason=\"{}\"}} {count}",
        reason.as_str()
      )
      .unwrap();
    }
    writeln!(
      text,
      "# TYPE desirable_websocket_connection_duration_seconds_total counter\n\
       desirable_websocket_connection_duration_seconds_total {}",
      s.total_duration_us as f64 / 1e6
    )
    .unwrap();
    writeln!(
      text,
      "# HELP desirable_websocket_send_timeouts_total WebSocket writes cancelled by send timeout.\n\
       # TYPE desirable_websocket_send_timeouts_total counter\n\
       desirable_websocket_send_timeouts_total {}",
      self.send_timeouts()
    )
    .unwrap();
    writeln!(
      text,
      "# HELP desirable_websocket_outbound_queue_full_total Non-blocking WebSocket sends rejected by a full queue.\n\
       # TYPE desirable_websocket_outbound_queue_full_total counter\n\
       desirable_websocket_outbound_queue_full_total {}",
      self.outbound_queue_full()
    )
    .unwrap();
    text
  }

  /// Number of writes cancelled because they exceeded the configured send
  /// timeout.
  #[must_use]
  pub fn send_timeouts(&self) -> u64 {
    self.state.send_timeouts.load(Ordering::Relaxed)
  }

  /// Number of non-blocking sends rejected because a connection's outbound
  /// data queue was full.
  #[must_use]
  pub fn outbound_queue_full(&self) -> u64 {
    self.state.outbound_queue_full.load(Ordering::Relaxed)
  }

  fn opened(&self) {
    self.state.connections_total.fetch_add(1, Ordering::Relaxed);
    self
      .state
      .active_connections
      .fetch_add(1, Ordering::Relaxed);
  }

  fn inbound(&self, bytes: usize) {
    self.state.messages_in.fetch_add(1, Ordering::Relaxed);
    self
      .state
      .bytes_in
      .fetch_add(bytes as u64, Ordering::Relaxed);
  }

  fn outbound(&self, bytes: usize) {
    self.state.messages_out.fetch_add(1, Ordering::Relaxed);
    self
      .state
      .bytes_out
      .fetch_add(bytes as u64, Ordering::Relaxed);
  }

  fn closed(&self, reason: WebSocketCloseReason, duration_us: u64) {
    let s = &self.state;
    s.closed.fetch_add(1, Ordering::Relaxed);
    s.active_connections.fetch_sub(1, Ordering::Relaxed);
    s.duration_us.fetch_add(duration_us, Ordering::Relaxed);
    match reason {
      WebSocketCloseReason::Normal => &s.normal_closes,
      WebSocketCloseReason::GoingAway => &s.going_away_closes,
      WebSocketCloseReason::IdleTimeout => &s.idle_timeout_closes,
      WebSocketCloseReason::Policy => &s.policy_closes,
      WebSocketCloseReason::TooLarge => &s.too_large_closes,
      WebSocketCloseReason::Protocol => &s.protocol_closes,
      WebSocketCloseReason::Abnormal => &s.abnormal_closes,
      WebSocketCloseReason::Other => &s.other_closes,
    }
    .fetch_add(1, Ordering::Relaxed);
  }

  fn send_timed_out(&self) {
    self.state.send_timeouts.fetch_add(1, Ordering::Relaxed);
  }

  fn record_outbound_queue_full(&self) {
    self
      .state
      .outbound_queue_full
      .fetch_add(1, Ordering::Relaxed);
  }
}

type CapturedValue = Box<dyn Any + Send + Sync>;

#[derive(Clone, Copy)]
struct ExtensionCapture {
  type_id: TypeId,
  capture: fn(&Extensions) -> Option<CapturedValue>,
}

impl fmt::Debug for ExtensionCapture {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_tuple("ExtensionCapture")
      .field(&self.type_id)
      .finish()
  }
}

fn capture_extension_value<T>(extensions: &Extensions) -> Option<CapturedValue>
where
  T: Clone + Send + Sync + 'static,
{
  extensions
    .get::<T>()
    .cloned()
    .map(|value| Box::new(value) as CapturedValue)
}

#[derive(Default)]
struct CapturedExtensions(Vec<(TypeId, CapturedValue)>);

impl CapturedExtensions {
  fn capture(extensions: &Extensions, captures: &[ExtensionCapture]) -> Self {
    let mut values = Vec::with_capacity(captures.len());
    for capture in captures {
      if let Some(value) = (capture.capture)(extensions) {
        values.push((capture.type_id, value));
      }
    }
    Self(values)
  }

  fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
    self
      .0
      .iter()
      .find(|(type_id, _)| *type_id == TypeId::of::<T>())
      .and_then(|(_, value)| value.downcast_ref())
  }
}

struct HandshakeSnapshot {
  method: hyper::Method,
  uri: hyper::Uri,
  headers: hyper::HeaderMap,
  params: Params,
  state: Option<StateLayer>,
  extensions: CapturedExtensions,
}

impl HandshakeSnapshot {
  fn capture(req: &Request, captures: &[ExtensionCapture]) -> Self {
    Self {
      method: req.method().clone(),
      uri: req.uri().clone(),
      headers: req.hyper().headers().clone(),
      params: req.params().clone(),
      state: req.extensions().get::<StateLayer>().cloned(),
      extensions: CapturedExtensions::capture(req.extensions(), captures),
    }
  }
}

/// Metadata, handshake data and server signals captured for one upgraded
/// connection.
#[derive(Clone)]
pub struct WebSocketContext {
  connection_id: Arc<str>,
  request_id: Option<Arc<str>>,
  protocol: Option<Arc<str>>,
  client_ip: Option<IpAddr>,
  shutdown: Option<CancellationToken>,
  ready: Option<CancellationToken>,
  handshake: Arc<AssertUnwindSafe<HandshakeSnapshot>>,
}

impl fmt::Debug for WebSocketContext {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("WebSocketContext")
      .field("connection_id", &self.connection_id)
      .field("request_id", &self.request_id)
      .field("protocol", &self.protocol)
      .field("client_ip", &self.client_ip)
      .field("path", &self.handshake.0.uri.path())
      .field("shutdown", &self.shutdown.is_some())
      .field("ready", &self.ready.is_some())
      .finish()
  }
}

impl WebSocketContext {
  fn new(
    request_id: Option<String>,
    protocol: Option<String>,
    client_ip: Option<IpAddr>,
    shutdown: Option<CancellationToken>,
    ready: Option<CancellationToken>,
    handshake: HandshakeSnapshot,
  ) -> Self {
    Self {
      connection_id: Arc::from(generate_id()),
      request_id: request_id.map(Arc::from),
      protocol: protocol.map(Arc::from),
      client_ip,
      shutdown,
      ready,
      handshake: Arc::new(AssertUnwindSafe(handshake)),
    }
  }

  /// A random 32-character lowercase hex identifier for this connection.
  #[must_use]
  pub fn connection_id(&self) -> &str {
    &self.connection_id
  }

  /// The HTTP request ID installed by [`RequestId`](crate::RequestId).
  #[must_use]
  pub fn request_id(&self) -> Option<&str> {
    self.request_id.as_deref()
  }

  /// The WebSocket subprotocol selected during the handshake, when any.
  #[must_use]
  pub fn protocol(&self) -> Option<&str> {
    self.protocol.as_deref()
  }

  /// The proxy-aware client address captured before the upgrade.
  #[must_use]
  pub fn client_ip(&self) -> Option<IpAddr> {
    self.client_ip
  }

  /// The HTTP method of the validated handshake request.
  #[must_use]
  pub fn method(&self) -> &hyper::Method {
    &self.handshake.0.method
  }

  /// The URI of the validated handshake request.
  #[must_use]
  pub fn uri(&self) -> &hyper::Uri {
    &self.handshake.0.uri
  }

  /// The path component of the handshake URI.
  #[must_use]
  pub fn path(&self) -> &str {
    self.handshake.0.uri.path()
  }

  /// The query component of the handshake URI, when present.
  #[must_use]
  pub fn query(&self) -> Option<&str> {
    self.handshake.0.uri.query()
  }

  /// All headers captured from the validated handshake request.
  #[must_use]
  pub fn headers(&self) -> &hyper::HeaderMap {
    &self.handshake.0.headers
  }

  /// The first handshake request header with the given name.
  #[must_use]
  pub fn header(&self, name: &str) -> Option<&hyper::http::HeaderValue> {
    self.handshake.0.headers.get(name)
  }

  /// The first handshake request header with the given name as text.
  #[must_use]
  pub fn header_str(&self, name: &str) -> Option<&str> {
    self.header(name)?.to_str().ok()
  }

  /// Route and enclosing mount captures from the handshake request.
  #[must_use]
  pub fn params(&self) -> &Params {
    &self.handshake.0.params
  }

  /// One raw route or mount capture from the handshake request.
  #[must_use]
  pub fn param(&self, name: &str) -> Option<&str> {
    self.handshake.0.params.find(name)
  }

  /// Shared application state visible to the WebSocket route by type.
  ///
  /// Nested-router lookup and inner-wins precedence match
  /// [`Request::state`](crate::Request::state).
  #[must_use]
  pub fn state<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
    self.handshake.0.state.as_ref()?.get::<T>()
  }

  /// A request extension explicitly selected with
  /// [`WebSocketOptions::capture_extension`].
  #[must_use]
  pub fn extension<T: Send + Sync + 'static>(&self) -> Option<&T> {
    self.handshake.0.extensions.get::<T>()
  }

  /// The listener drain token, cancelled when connections begin draining.
  #[must_use]
  pub fn shutdown(&self) -> Option<CancellationToken> {
    self.shutdown.clone()
  }

  /// Whether the listener still considers itself ready for new traffic.
  ///
  /// This flips at the start of a configured
  /// [`Server::drain_notice`](crate::Server::drain_notice) window.
  #[must_use]
  pub fn is_ready(&self) -> bool {
    self
      .ready
      .as_ref()
      .is_none_or(|token| !token.is_cancelled())
  }
}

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

/// Lifecycle configuration for an accepted WebSocket connection.
///
/// [`WebSocketLimits`] continues to configure protocol resource bounds.
/// Options add heartbeats, idle expiry, bounded writes and queues,
/// subprotocol negotiation, metrics and graceful-drain behavior.
///
/// ```rust
/// # use std::time::Duration;
/// # #[derive(Clone)]
/// # struct CurrentUser(u64);
/// use desirable::websocket::{WebSocketLimits, WebSocketOptions};
///
/// let options = WebSocketOptions::new()
///   .limits(WebSocketLimits::new().max_message_size(64 * 1024))
///   .heartbeat_interval(Duration::from_secs(15))
///   .idle_timeout(Duration::from_secs(45))
///   .send_timeout(Duration::from_secs(10))
///   .outbound_queue_capacity(64)
///   .subprotocols(["chat.v2", "chat.v1"])
///   .capture_extension::<CurrentUser>();
/// ```
#[derive(Clone, Debug)]
pub struct WebSocketOptions {
  limits: WebSocketLimits,
  heartbeat_interval: Option<Duration>,
  idle_timeout: Option<Duration>,
  send_timeout: Option<Duration>,
  outbound_queue_capacity: usize,
  subprotocols: Vec<String>,
  extension_captures: Vec<ExtensionCapture>,
  metrics: Option<WebSocketMetrics>,
  close_on_shutdown: bool,
}

impl Default for WebSocketOptions {
  fn default() -> Self {
    Self {
      limits: WebSocketLimits::default(),
      heartbeat_interval: None,
      idle_timeout: None,
      send_timeout: None,
      outbound_queue_capacity: DEFAULT_OUTBOUND_QUEUE_CAPACITY,
      subprotocols: Vec::new(),
      extension_captures: Vec::new(),
      metrics: None,
      close_on_shutdown: true,
    }
  }
}

impl WebSocketOptions {
  /// Creates options with default limits, no heartbeat or idle timeout,
  /// metrics disabled and automatic `1001` closure during listener drain.
  #[must_use]
  pub fn new() -> Self {
    Self::default()
  }

  /// Sets the message, frame and write-buffer limits.
  #[must_use]
  pub fn limits(mut self, limits: WebSocketLimits) -> Self {
    self.limits = limits;
    self
  }

  /// Sends an empty Ping when the receive side has waited this interval.
  ///
  /// The timer runs while [`WebSocketConn::recv`] or
  /// [`WebSocketReceiver::recv`] is polled. Panics on a zero duration.
  #[must_use]
  pub fn heartbeat_interval(mut self, interval: Duration) -> Self {
    assert!(
      !interval.is_zero(),
      "WebSocket heartbeat interval must be positive"
    );
    self.heartbeat_interval = Some(interval);
    self
  }

  /// Closes an idle connection with `1008 Policy Violation` and reason
  /// `idle timeout`.
  ///
  /// Every inbound frame, including Pong, refreshes the deadline. The timer
  /// runs while the receive side is polled. Panics on a zero duration.
  #[must_use]
  pub fn idle_timeout(mut self, timeout: Duration) -> Self {
    assert!(
      !timeout.is_zero(),
      "WebSocket idle timeout must be positive"
    );
    self.idle_timeout = Some(timeout);
    self
  }

  /// Bounds the complete wait for one outbound write, including queue
  /// admission, waiting behind earlier messages and flushing to the
  /// transport.
  ///
  /// A timed-out write closes the connection and wakes a blocked receiver.
  /// Disabled by default. Panics on a zero duration.
  #[must_use]
  pub fn send_timeout(mut self, timeout: Duration) -> Self {
    assert!(
      !timeout.is_zero(),
      "WebSocket send timeout must be positive"
    );
    self.send_timeout = Some(timeout);
    self
  }

  /// Sets the maximum number of data messages waiting behind the active
  /// transport write. Default: 64.
  ///
  /// Blocking `send` calls wait for queue capacity. Non-blocking `try_send`
  /// calls return [`WebSocketTrySendError::Full`] instead. Panics when
  /// `capacity` is zero.
  #[must_use]
  pub fn outbound_queue_capacity(mut self, capacity: usize) -> Self {
    assert!(
      capacity > 0,
      "WebSocket outbound queue capacity must be positive"
    );
    self.outbound_queue_capacity = capacity;
    self
  }

  /// Configures accepted WebSocket subprotocols in server-preference order.
  ///
  /// When the list is non-empty, the first configured protocol also offered
  /// by the client is selected. A handshake with no matching protocol is
  /// rejected with `400 Bad Request`.
  ///
  /// # Panics
  ///
  /// Panics when a value is not an RFC 6455 HTTP token or the list contains
  /// duplicates.
  #[must_use]
  pub fn subprotocols<I, S>(mut self, protocols: I) -> Self
  where
    I: IntoIterator<Item = S>,
    S: Into<String>,
  {
    let protocols = protocols.into_iter().map(Into::into).collect::<Vec<_>>();
    for (index, protocol) in protocols.iter().enumerate() {
      assert!(valid_subprotocol(protocol), "invalid WebSocket subprotocol");
      assert!(
        !protocols[..index].contains(protocol),
        "duplicate WebSocket subprotocol"
      );
    }
    self.subprotocols = protocols;
    self
  }

  /// Captures a clone of request extension `T` for
  /// [`WebSocketContext::extension`].
  ///
  /// This is opt-in so request-scoped middleware objects are not retained for
  /// the lifetime of every upgraded connection. Repeating the same type is
  /// idempotent.
  ///
  /// The captured value is a snapshot made at upgrade time. Cleanup or
  /// persistence owned by request middleware does not continue into the
  /// WebSocket callback.
  #[must_use]
  pub fn capture_extension<T>(mut self) -> Self
  where
    T: Clone + Send + Sync + 'static,
  {
    let type_id = TypeId::of::<T>();
    if !self
      .extension_captures
      .iter()
      .any(|capture| capture.type_id == type_id)
    {
      self.extension_captures.push(ExtensionCapture {
        type_id,
        capture: capture_extension_value::<T>,
      });
    }
    self
  }

  /// Shares connection counters across one or more WebSocket routes.
  #[must_use]
  pub fn metrics(mut self, metrics: WebSocketMetrics) -> Self {
    self.metrics = Some(metrics);
    self
  }

  /// Enables or disables automatic `1001 Going Away` on listener drain.
  /// Default: enabled.
  #[must_use]
  pub fn close_on_shutdown(mut self, yes: bool) -> Self {
    self.close_on_shutdown = yes;
    self
  }
}

type Socket = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

fn valid_subprotocol(value: &str) -> bool {
  !value.is_empty()
    && value.bytes().all(|byte| {
      matches!(
        byte,
        b'!'
          | b'#'
          | b'$'
          | b'%'
          | b'&'
          | b'\''
          | b'*'
          | b'+'
          | b'-'
          | b'.'
          | b'^'
          | b'_'
          | b'`'
          | b'|'
          | b'~'
          | b'0'..=b'9'
          | b'A'..=b'Z'
          | b'a'..=b'z'
      )
    })
}

fn requested_subprotocols(headers: &hyper::HeaderMap) -> Option<Vec<&str>> {
  let mut requested = Vec::new();
  for value in headers.get_all("sec-websocket-protocol") {
    let value = value.to_str().ok()?;
    for protocol in value.split(',') {
      let protocol = protocol.trim();
      if !valid_subprotocol(protocol) {
        return None;
      }
      requested.push(protocol);
    }
  }
  Some(requested)
}

fn select_subprotocol<'a>(
  headers: &hyper::HeaderMap,
  configured: &'a [String],
) -> std::result::Result<Option<&'a str>, ()> {
  let requested = requested_subprotocols(headers).ok_or(())?;
  if configured.is_empty() {
    return Ok(None);
  }
  configured
    .iter()
    .find(|protocol| requested.contains(&protocol.as_str()))
    .map(|protocol| Some(protocol.as_str()))
    .ok_or(())
}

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

fn close_message(code: CloseCode, reason: impl Into<String>) -> Message {
  Message::Close(Some(CloseFrame {
    code,
    reason: reason.into().into(),
  }))
}

fn data_len(message: &Message) -> Option<usize> {
  (message.is_text() || message.is_binary()).then(|| message.len())
}

fn closed_error() -> WebSocketError {
  WebSocketError::Closed
}

fn send_timeout_error() -> WebSocketError {
  WebSocketError::Timeout
}

type OutboundResult = std::result::Result<(), WebSocketError>;

enum OutboundCommand {
  Send {
    message: Message,
    deadline: Option<Instant>,
    response: Option<oneshot::Sender<OutboundResult>>,
  },
  Flush {
    response: oneshot::Sender<OutboundResult>,
  },
  Close {
    response: oneshot::Sender<OutboundResult>,
  },
}

impl OutboundCommand {
  fn into_message(self) -> Message {
    match self {
      Self::Send { message, .. } => message,
      Self::Flush { .. } | Self::Close { .. } => unreachable!("non-message outbound command"),
    }
  }
}

struct Outbound {
  data: mpsc::Sender<OutboundCommand>,
  control: mpsc::Sender<OutboundCommand>,
}

struct ControlState {
  last_inbound: Instant,
  next_ping: Option<Instant>,
}

struct ConnectionState {
  context: WebSocketContext,
  heartbeat_interval: Option<Duration>,
  idle_timeout: Option<Duration>,
  send_timeout: Option<Duration>,
  outbound: Outbound,
  close_on_shutdown: bool,
  metrics: Option<WebSocketMetrics>,
  control: StdMutex<ControlState>,
  closing: AtomicBool,
  terminal: CancellationToken,
  close_reason: StdMutex<Option<WebSocketCloseReason>>,
  opened: Instant,
}

impl ConnectionState {
  fn new(context: WebSocketContext, options: WebSocketOptions, outbound: Outbound) -> Self {
    let opened = Instant::now();
    let next_ping = options.heartbeat_interval.map(|interval| opened + interval);
    if let Some(metrics) = &options.metrics {
      metrics.opened();
    }
    debug!(
      connection_id = context.connection_id(),
      request_id = context.request_id().unwrap_or("-"),
      protocol = context.protocol().unwrap_or("-"),
      client_ip = ?context.client_ip(),
      "websocket connected"
    );
    Self {
      context,
      heartbeat_interval: options.heartbeat_interval,
      idle_timeout: options.idle_timeout,
      send_timeout: options.send_timeout,
      outbound,
      close_on_shutdown: options.close_on_shutdown,
      metrics: options.metrics,
      control: StdMutex::new(ControlState {
        last_inbound: opened,
        next_ping,
      }),
      closing: AtomicBool::new(false),
      terminal: CancellationToken::new(),
      close_reason: StdMutex::new(None),
      opened,
    }
  }

  fn context(&self) -> &WebSocketContext {
    &self.context
  }

  fn is_closing(&self) -> bool {
    self.closing.load(Ordering::Acquire)
  }

  fn close_reason(&self) -> Option<WebSocketCloseReason> {
    *self
      .close_reason
      .lock()
      .expect("close reason mutex poisoned")
  }

  fn mark_reason(&self, reason: WebSocketCloseReason) {
    let mut current = self
      .close_reason
      .lock()
      .expect("close reason mutex poisoned");
    if current.is_none() {
      *current = Some(reason);
    }
  }

  fn claim_close(&self) -> bool {
    if self.closing.swap(true, Ordering::AcqRel) {
      return false;
    }
    self.terminal.cancel();
    true
  }

  fn record_inbound(&self, message: &Message) {
    self
      .control
      .lock()
      .expect("WebSocket control mutex poisoned")
      .last_inbound = Instant::now();
    if let Some(bytes) = data_len(message)
      && let Some(metrics) = &self.metrics
    {
      metrics.inbound(bytes);
    }
    if let Message::Close(frame) = message {
      self.closing.store(true, Ordering::Release);
      self.terminal.cancel();
      self.mark_reason(frame.as_ref().map_or(WebSocketCloseReason::Other, |frame| {
        WebSocketCloseReason::from_code(frame.code)
      }));
    }
  }

  fn record_outbound(&self, bytes: usize) {
    if let Some(metrics) = &self.metrics {
      metrics.outbound(bytes);
    }
  }

  fn record_abnormal(&self) {
    self.mark_reason(WebSocketCloseReason::Abnormal);
  }

  fn abort_transport(&self, reason: WebSocketCloseReason) {
    self.closing.store(true, Ordering::Release);
    self.terminal.cancel();
    self.mark_reason(reason);
  }

  fn send_timed_out(&self) {
    self.abort_transport(WebSocketCloseReason::Abnormal);
    if let Some(metrics) = &self.metrics {
      metrics.send_timed_out();
    }
  }

  fn deadlines(&self) -> (Option<Instant>, Option<Instant>) {
    let control = self
      .control
      .lock()
      .expect("WebSocket control mutex poisoned");
    (
      control.next_ping,
      self
        .idle_timeout
        .map(|timeout| control.last_inbound + timeout),
    )
  }

  fn heartbeat_sent(&self) {
    if let Some(interval) = self.heartbeat_interval {
      self
        .control
        .lock()
        .expect("WebSocket control mutex poisoned")
        .next_ping = Some(Instant::now() + interval);
    }
  }

  fn send_deadline(&self) -> Option<Instant> {
    self.send_timeout.map(|timeout| Instant::now() + timeout)
  }

  async fn enqueue(
    &self,
    sender: &mpsc::Sender<OutboundCommand>,
    command: OutboundCommand,
    deadline: Option<Instant>,
  ) -> OutboundResult {
    match deadline {
      Some(deadline) => match tokio::time::timeout_at(deadline, sender.send(command)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(closed_error()),
        Err(_) => {
          self.send_timed_out();
          Err(send_timeout_error())
        }
      },
      None => sender.send(command).await.map_err(|_| closed_error()),
    }
  }

  async fn await_response(&self, response: oneshot::Receiver<OutboundResult>) -> OutboundResult {
    response.await.map_err(|_| closed_error())?
  }

  async fn send_data_message(&self, message: Message) -> OutboundResult {
    if self.is_closing() {
      return Err(closed_error());
    }
    self.send_ordered_message(message).await
  }

  async fn send_ordered_message(&self, message: Message) -> OutboundResult {
    let (response, receiver) = oneshot::channel();
    let deadline = self.send_deadline();
    self
      .enqueue(
        &self.outbound.data,
        OutboundCommand::Send {
          message,
          deadline,
          response: Some(response),
        },
        deadline,
      )
      .await?;
    self.await_response(receiver).await
  }

  fn try_send_message(&self, message: Message) -> std::result::Result<(), WebSocketTrySendError> {
    if message.is_close() || self.is_closing() {
      return Err(WebSocketTrySendError::Closed(message));
    }
    let control = message.is_ping() || message.is_pong();
    let sender = if control {
      &self.outbound.control
    } else {
      &self.outbound.data
    };
    match sender.try_send(OutboundCommand::Send {
      message,
      deadline: None,
      response: None,
    }) {
      Ok(()) => Ok(()),
      Err(mpsc::error::TrySendError::Full(command)) => {
        if let Some(metrics) = &self.metrics {
          metrics.record_outbound_queue_full();
        }
        Err(WebSocketTrySendError::Full(command.into_message()))
      }
      Err(mpsc::error::TrySendError::Closed(command)) => {
        Err(WebSocketTrySendError::Closed(command.into_message()))
      }
    }
  }

  async fn send_control_message(&self, message: Message) -> OutboundResult {
    let (response, receiver) = oneshot::channel();
    let deadline = self.send_deadline();
    self
      .enqueue(
        &self.outbound.control,
        OutboundCommand::Send {
          message,
          deadline,
          response: Some(response),
        },
        deadline,
      )
      .await?;
    self.await_response(receiver).await
  }

  async fn flush_control(&self) -> OutboundResult {
    let (response, receiver) = oneshot::channel();
    let deadline = self.send_deadline();
    self
      .enqueue(
        &self.outbound.control,
        OutboundCommand::Flush { response },
        deadline,
      )
      .await?;
    self.await_response(receiver).await
  }

  async fn send_close_message(&self, message: Message) -> OutboundResult {
    if !self.claim_close() {
      return Ok(());
    }
    let reason = match &message {
      Message::Close(Some(frame)) => WebSocketCloseReason::from_code(frame.code),
      _ => WebSocketCloseReason::Other,
    };
    let result = self.send_ordered_message(message).await;
    self.mark_reason(if result.is_ok() {
      reason
    } else {
      WebSocketCloseReason::Abnormal
    });
    result
  }

  async fn initiate_close(
    &self,
    code: CloseCode,
    reason: impl Into<String>,
    close_reason: WebSocketCloseReason,
  ) -> std::result::Result<(), WebSocketError> {
    if !self.claim_close() {
      return Ok(());
    }
    let result = self.send_ordered_message(close_message(code, reason)).await;
    self.mark_reason(if result.is_ok() {
      close_reason
    } else {
      WebSocketCloseReason::Abnormal
    });
    result
  }

  async fn close_transport(&self) -> OutboundResult {
    if !self.claim_close() {
      return Ok(());
    }
    let (response, receiver) = oneshot::channel();
    let deadline = self.send_deadline();
    self
      .enqueue(
        &self.outbound.data,
        OutboundCommand::Close { response },
        deadline,
      )
      .await?;
    let result = self.await_response(receiver).await;
    self.mark_reason(if result.is_ok() {
      WebSocketCloseReason::Normal
    } else {
      WebSocketCloseReason::Abnormal
    });
    result
  }
}

impl Drop for ConnectionState {
  fn drop(&mut self) {
    let reason = self
      .close_reason()
      .unwrap_or(WebSocketCloseReason::Abnormal);
    let duration_us = u64::try_from(self.opened.elapsed().as_micros()).unwrap_or(u64::MAX);
    if let Some(metrics) = &self.metrics {
      metrics.closed(reason, duration_us);
    }
    debug!(
      connection_id = self.context.connection_id(),
      request_id = self.context.request_id().unwrap_or("-"),
      client_ip = ?self.context.client_ip(),
      close_reason = reason.as_str(),
      duration_ms = duration_us / 1000,
      "websocket disconnected"
    );
  }
}

async fn run_outbound_write<F>(
  future: F,
  deadline: Option<Instant>,
  fallback: Option<Duration>,
  state: &Weak<ConnectionState>,
) -> OutboundResult
where
  F: std::future::Future<Output = OutboundResult>,
{
  let timeout = match deadline {
    Some(deadline) => Some(deadline.saturating_duration_since(Instant::now())),
    None => fallback,
  };
  match timeout {
    Some(timeout) => match tokio::time::timeout(timeout, future).await {
      Ok(result) => result,
      Err(_) => {
        if let Some(state) = state.upgrade() {
          state.send_timed_out();
        }
        Err(send_timeout_error())
      }
    },
    None => future.await,
  }
}

async fn process_outbound_command(
  sink: &mut SplitSink<Socket, Message>,
  command: OutboundCommand,
  state: &Weak<ConnectionState>,
) -> bool {
  let fallback = state.upgrade().and_then(|state| state.send_timeout);
  match command {
    OutboundCommand::Send {
      message,
      deadline,
      response,
    } => {
      let bytes = data_len(&message);
      let result = run_outbound_write(
        async { sink.send(message).await.map_err(WebSocketError::from) },
        deadline,
        fallback,
        state,
      )
      .await;
      let failed = result.is_err();
      if result.is_ok()
        && let Some(bytes) = bytes
        && let Some(state) = state.upgrade()
      {
        state.record_outbound(bytes);
      }
      if let Some(response) = response {
        let _ = response.send(result);
      }
      if failed {
        if let Some(state) = state.upgrade() {
          state.abort_transport(WebSocketCloseReason::Abnormal);
        }
        return false;
      }
      true
    }
    OutboundCommand::Flush { response } => {
      let result = run_outbound_write(
        async { sink.flush().await.map_err(WebSocketError::from) },
        None,
        fallback,
        state,
      )
      .await;
      let failed = result.is_err();
      let _ = response.send(result);
      if failed {
        if let Some(state) = state.upgrade() {
          state.abort_transport(WebSocketCloseReason::Abnormal);
        }
        return false;
      }
      true
    }
    OutboundCommand::Close { response } => {
      let result = run_outbound_write(
        async { sink.close().await.map_err(WebSocketError::from) },
        None,
        fallback,
        state,
      )
      .await;
      let failed = result.is_err();
      let _ = response.send(result);
      if failed {
        if let Some(state) = state.upgrade() {
          state.abort_transport(WebSocketCloseReason::Abnormal);
        }
        return false;
      }
      true
    }
  }
}

async fn writer_loop(
  mut sink: SplitSink<Socket, Message>,
  mut data: mpsc::Receiver<OutboundCommand>,
  mut control: mpsc::Receiver<OutboundCommand>,
  state: Weak<ConnectionState>,
) {
  let mut data_open = true;
  let mut control_open = true;
  loop {
    let command = tokio::select! {
      biased;
      command = control.recv(), if control_open => match command {
        Some(command) => command,
        None => {
          control_open = false;
          if !data_open {
            break;
          }
          continue;
        }
      },
      command = data.recv(), if data_open => match command {
        Some(command) => command,
        None => {
          data_open = false;
          if !control_open {
            break;
          }
          continue;
        }
      },
      else => break,
    };
    if !process_outbound_command(&mut sink, command, &state).await {
      break;
    }
  }
}

/// Sending half of a split WebSocket.
///
/// Clones share one writer and one terminal connection state, so separate
/// tasks can produce messages without an application-side lock. Closing any
/// clone closes the shared connection. The writer owns a bounded per-connection
/// queue; use [`WebSocketSender::try_send`] for non-blocking fan-out.
#[derive(Clone)]
pub struct WebSocketSender {
  state: Arc<ConnectionState>,
}

impl WebSocketSender {
  /// Metadata and listener signals for this connection.
  #[must_use]
  pub fn context(&self) -> &WebSocketContext {
    self.state.context()
  }

  /// The terminal close reason recorded so far.
  #[must_use]
  pub fn close_reason(&self) -> Option<WebSocketCloseReason> {
    self.state.close_reason()
  }

  /// Send and flush a frame, returning any transport or protocol error.
  pub async fn send(&mut self, message: Message) -> std::result::Result<(), WebSocketError> {
    send_message(&self.state, message).await
  }

  /// Send a UTF-8 text frame.
  pub async fn send_text(
    &mut self,
    text: impl Into<String>,
  ) -> std::result::Result<(), WebSocketError> {
    self.send(Message::from(text.into())).await
  }

  /// Queues one message without waiting for queue capacity or the socket
  /// write. Close frames must use [`WebSocketSender::close_with`].
  ///
  /// Success reports queue admission only. Transport failures are reflected
  /// asynchronously in [`WebSocketSender::close_reason`] and metrics.
  pub fn try_send(&self, message: Message) -> std::result::Result<(), WebSocketTrySendError> {
    self.state.try_send_message(message)
  }

  /// Queues one UTF-8 text message without waiting.
  pub fn try_send_text(
    &self,
    text: impl Into<String>,
  ) -> std::result::Result<(), WebSocketTrySendError> {
    self.try_send(Message::from(text.into()))
  }

  /// Send a Ping control frame.
  pub async fn ping(
    &mut self,
    payload: impl Into<Vec<u8>>,
  ) -> std::result::Result<(), WebSocketError> {
    self.send(Message::Ping(payload.into().into())).await
  }

  /// Send an unsolicited Pong control frame.
  pub async fn pong(
    &mut self,
    payload: impl Into<Vec<u8>>,
  ) -> std::result::Result<(), WebSocketError> {
    self.send(Message::Pong(payload.into().into())).await
  }

  /// Initiate a close handshake.
  pub async fn close(&mut self) -> std::result::Result<(), WebSocketError> {
    self.state.close_transport().await
  }

  /// Send a Close frame with an explicit code and reason.
  ///
  /// Repeated local close attempts are suppressed after the first one.
  pub async fn close_with(
    &mut self,
    code: CloseCode,
    reason: impl Into<String>,
  ) -> std::result::Result<(), WebSocketError> {
    self
      .state
      .send_close_message(close_message(code, reason))
      .await
  }
}

/// Receiving half of a split WebSocket.
pub struct WebSocketReceiver {
  stream: SplitStream<Socket>,
  state: Arc<ConnectionState>,
}

impl WebSocketReceiver {
  /// Metadata and listener signals for this connection.
  #[must_use]
  pub fn context(&self) -> &WebSocketContext {
    self.state.context()
  }

  /// The terminal close reason recorded so far.
  #[must_use]
  pub fn close_reason(&self) -> Option<WebSocketCloseReason> {
    self.state.close_reason()
  }

  /// Receive a frame or transport error.
  ///
  /// On overflow this sends close code `1009`. Configured heartbeat, idle
  /// timeout and drain handling run while this future is polled. Locally
  /// initiated idle and drain closures return `None`.
  pub async fn recv(&mut self) -> Option<std::result::Result<Message, WebSocketError>> {
    recv_next(&mut self.stream, &self.state).await
  }
}

/// An established WebSocket connection.
///
/// Returned to the handler registered via [`Router::websocket`](crate::Router::websocket)
/// or [`Router::websocket_with`](crate::Router::websocket_with).
/// Dropping the connection closes the underlying stream.
pub struct WebSocketConn {
  stream: SplitStream<Socket>,
  state: Arc<ConnectionState>,
}

impl WebSocketConn {
  fn from_parts(stream: SplitStream<Socket>, state: Arc<ConnectionState>) -> Self {
    Self { stream, state }
  }

  /// Metadata and listener signals for this connection.
  #[must_use]
  pub fn context(&self) -> &WebSocketContext {
    self.state.context()
  }

  /// The terminal close reason recorded so far.
  #[must_use]
  pub fn close_reason(&self) -> Option<WebSocketCloseReason> {
    self.state.close_reason()
  }

  /// Split the connection for concurrent use in separate tasks. Drop
  /// both halves to release the underlying transport.
  #[must_use]
  pub fn split(self) -> (WebSocketSender, WebSocketReceiver) {
    (
      WebSocketSender {
        state: Arc::clone(&self.state),
      },
      WebSocketReceiver {
        stream: self.stream,
        state: self.state,
      },
    )
  }

  /// Receives the next message, or `None` when the peer closed the
  /// connection.
  ///
  /// An incoming message above the connection's [`WebSocketLimits`] is
  /// reported as `Err(WebSocketError::Capacity)`. Before returning that error,
  /// the connection is closed with `1009 Message Too Big`, so the peer learns
  /// why instead of seeing the socket drop.
  pub async fn recv(&mut self) -> Option<std::result::Result<Message, WebSocketError>> {
    recv_next(&mut self.stream, &self.state).await
  }

  /// Sends a message.
  pub async fn send(&mut self, message: Message) -> std::result::Result<(), WebSocketError> {
    send_message(&self.state, message).await
  }

  /// Sends a text message.
  pub async fn send_text(
    &mut self,
    text: impl Into<String>,
  ) -> std::result::Result<(), WebSocketError> {
    self.send(Message::from(text.into())).await
  }

  /// Queues one message without waiting for queue capacity or the socket
  /// write. Close frames must use [`WebSocketConn::close_with`].
  ///
  /// Success reports queue admission only. Transport failures are reflected
  /// asynchronously in [`WebSocketConn::close_reason`] and metrics.
  pub fn try_send(&self, message: Message) -> std::result::Result<(), WebSocketTrySendError> {
    self.state.try_send_message(message)
  }

  /// Queues one UTF-8 text message without waiting.
  pub fn try_send_text(
    &self,
    text: impl Into<String>,
  ) -> std::result::Result<(), WebSocketTrySendError> {
    self.try_send(Message::from(text.into()))
  }

  /// Send a Ping control frame.
  pub async fn ping(
    &mut self,
    payload: impl Into<Vec<u8>>,
  ) -> std::result::Result<(), WebSocketError> {
    self.send(Message::Ping(payload.into().into())).await
  }

  /// Send an unsolicited Pong control frame.
  pub async fn pong(
    &mut self,
    payload: impl Into<Vec<u8>>,
  ) -> std::result::Result<(), WebSocketError> {
    self.send(Message::Pong(payload.into().into())).await
  }

  /// Completes the closing handshake.
  ///
  /// Call this after receiving a `Close` message: `tungstenite` has already
  /// queued the reply, and this flushes it before the stream is dropped.
  pub async fn close(&mut self) -> std::result::Result<(), WebSocketError> {
    self.state.flush_control().await
  }

  /// Send a Close frame with an explicit code and reason.
  ///
  /// Repeated local close attempts are suppressed after the first one.
  pub async fn close_with(
    &mut self,
    code: CloseCode,
    reason: impl Into<String>,
  ) -> std::result::Result<(), WebSocketError> {
    self
      .state
      .send_close_message(close_message(code, reason))
      .await
  }
}

async fn send_message(
  state: &ConnectionState,
  message: Message,
) -> std::result::Result<(), WebSocketError> {
  if message.is_close() {
    return state.send_close_message(message).await;
  }
  if state.is_closing() {
    return Err(closed_error());
  }
  let result = if message.is_ping() || message.is_pong() {
    state.send_control_message(message).await
  } else {
    state.send_data_message(message).await
  };
  if result.is_err() {
    state.record_abnormal();
  }
  result
}

async fn sleep_optional(deadline: Option<Instant>) {
  match deadline {
    Some(deadline) => sleep_until(deadline).await,
    None => pending::<()>().await,
  }
}

async fn wait_for_shutdown(token: Option<CancellationToken>, enabled: bool) {
  match (enabled, token) {
    (true, Some(token)) => token.cancelled().await,
    _ => pending::<()>().await,
  }
}

async fn recv_next(
  stream: &mut SplitStream<Socket>,
  state: &ConnectionState,
) -> Option<std::result::Result<Message, WebSocketError>> {
  loop {
    if state.is_closing() {
      return None;
    }
    let (next_ping, idle_at) = state.deadlines();
    let shutdown = state.context().shutdown();
    tokio::select! {
      next = stream.next() => {
        match next {
          Some(Ok(message)) => {
            state.record_inbound(&message);
            if message.is_ping() || message.is_close() {
              let flush = state.flush_control().await;
              if message.is_ping()
                && let Err(error) = flush
              {
                return Some(Err(error));
              }
            }
            return Some(Ok(message));
          }
          Some(Err(TungsteniteError::Capacity(_))) => {
            let _ = state.send_close_message(too_large()).await;
            return Some(Err(WebSocketError::Capacity));
          }
          Some(Err(error)) => {
            state.record_abnormal();
            return Some(Err(error.into()));
          }
          None => {
            state.record_abnormal();
            return None;
          }
        }
      }
      _ = sleep_optional(next_ping) => {
        if let Err(error) = send_message(state, Message::Ping(Vec::new().into())).await {
          return Some(Err(error));
        }
        state.heartbeat_sent();
      }
      _ = sleep_optional(idle_at) => {
        let _ = state
          .initiate_close(
            CloseCode::Policy,
            "idle timeout",
            WebSocketCloseReason::IdleTimeout,
          )
          .await;
        return None;
      }
      _ = wait_for_shutdown(shutdown, state.close_on_shutdown) => {
        let _ = state
          .initiate_close(
            CloseCode::Away,
            "server shutting down",
            WebSocketCloseReason::GoingAway,
          )
          .await;
        return None;
      }
      _ = state.terminal.cancelled() => {
        return None;
      }
    }
  }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
  fn drop(&mut self) {
    self.0.abort();
  }
}

async fn watch_shutdown(shutdown: CancellationToken, state: Arc<ConnectionState>) {
  shutdown.cancelled().await;
  if state.close_on_shutdown {
    let _ = state
      .initiate_close(
        CloseCode::Away,
        "server shutting down",
        WebSocketCloseReason::GoingAway,
      )
      .await;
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
      Box::new(Response::text(
        hyper::StatusCode::BAD_REQUEST,
        "expected a websocket upgrade".to_string(),
      ))
    };
    if !origin_allowed(req.hyper().headers(), allowed_origin) {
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
    if req.hyper().version() == hyper::Version::HTTP_2 {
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
    if req.method() != hyper::Method::GET || req.hyper().version() != hyper::Version::HTTP_11 {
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
    self.on_upgrade_with_options(WebSocketOptions::default(), req, callback)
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
    self.on_upgrade_with_options(WebSocketOptions::new().limits(limits), req, callback)
  }

  /// Like [`WebSocketUpgrade::on_upgrade`], applying lifecycle `options` to
  /// the established connection.
  pub fn on_upgrade_with_options<F, Fut>(
    self,
    options: WebSocketOptions,
    req: Request,
    callback: F,
  ) -> Result<Response>
  where
    F: FnOnce(WebSocketConn) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
  {
    let protocol = match select_subprotocol(req.hyper().headers(), &options.subprotocols) {
      Ok(protocol) => protocol.map(str::to_owned),
      Err(()) => {
        return Ok(Response::text(
          hyper::StatusCode::BAD_REQUEST,
          "websocket subprotocol negotiation failed".to_string(),
        ));
      }
    };
    // Grab the connection task tracker and lifecycle signals before moving
    // the request into the session future.
    let server = req.server_context().cloned();
    let tracker = server
      .as_ref()
      .and_then(|context| context.tasks.as_ref())
      .map(|scope| Arc::clone(&scope.tracker));
    let shutdown = server
      .as_ref()
      .map(|context| context.lifecycle.shutdown.clone());
    let ready = server
      .as_ref()
      .map(|context| context.lifecycle.ready.clone());
    let request_id = req.request_id().map(str::to_owned);
    let client_ip = req.client_ip();
    let request_span = tracing::Span::current();
    let handshake = HandshakeSnapshot::capture(&req, &options.extension_captures);
    let (mut inner, params, remote_addr) = req.into_parts();
    let _ = (params, remote_addr);
    let context_protocol = protocol.clone();
    let ws_fut = async move {
      let Ok(upgraded) = hyper::upgrade::on(&mut inner).await else {
        // The request or connection was aborted before the handshake
        // completed; nothing to do.
        return;
      };
      let ws = WebSocketStream::from_raw_socket(
        TokioIo::new(upgraded),
        Role::Server,
        Some(options.limits.to_config()),
      )
      .await;
      let context = WebSocketContext::new(
        request_id,
        context_protocol,
        client_ip,
        shutdown.clone(),
        ready,
        handshake,
      );
      let (data, data_rx) = mpsc::channel(options.outbound_queue_capacity);
      let (control, control_rx) = mpsc::channel(CONTROL_QUEUE_CAPACITY);
      let outbound = Outbound { data, control };
      let state = Arc::new(ConnectionState::new(context, options, outbound));
      let (sink, stream) = ws.split();
      let _writer = tokio::spawn(writer_loop(
        sink,
        data_rx,
        control_rx,
        Arc::downgrade(&state),
      ));
      let _watcher = if state.close_on_shutdown {
        shutdown.map(|token| AbortOnDrop(tokio::spawn(watch_shutdown(token, Arc::clone(&state)))))
      } else {
        None
      };
      callback(WebSocketConn::from_parts(stream, state)).await;
    };

    // Run the session on the connection TaskTracker when one is available
    // (graceful shutdown then waits for live WebSocket sessions).
    if let Some(tracker) = tracker {
      tracker.spawn(ws_fut.instrument(request_span));
    } else {
      tokio::spawn(ws_fut.instrument(request_span));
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
    let builder = match protocol {
      Some(protocol) => builder.header("Sec-WebSocket-Protocol", protocol),
      None => builder,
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
  fn subprotocol_tokens_follow_rfc_6455() {
    assert!(valid_subprotocol("chat.v2"));
    assert!(valid_subprotocol("im+json"));
    assert!(!valid_subprotocol(""));
    assert!(!valid_subprotocol("chat v2"));
    assert!(!valid_subprotocol("chat,v2"));
  }

  #[test]
  fn subprotocol_selection_uses_server_preference() {
    let mut headers = hyper::HeaderMap::new();
    headers.insert(
      "sec-websocket-protocol",
      "chat.v1, chat.v2".parse().unwrap(),
    );
    let configured = vec!["chat.v2".to_string(), "chat.v1".to_string()];
    assert_eq!(
      select_subprotocol(&headers, &configured),
      Ok(Some("chat.v2"))
    );
    assert_eq!(
      select_subprotocol(&headers, &["im.v1".to_string()]),
      Err(())
    );
    assert_eq!(select_subprotocol(&headers, &[]), Ok(None));
  }

  #[test]
  fn malformed_subprotocol_offer_is_rejected() {
    let mut headers = hyper::HeaderMap::new();
    headers.insert("sec-websocket-protocol", "chat v1".parse().unwrap());
    assert_eq!(
      select_subprotocol(&headers, &["chat.v1".to_string()]),
      Err(())
    );
  }

  #[test]
  fn captured_extensions_are_typed_and_idempotent() {
    #[derive(Clone, Debug, PartialEq)]
    struct User(u32);

    let options = WebSocketOptions::new()
      .capture_extension::<User>()
      .capture_extension::<User>();
    assert_eq!(options.extension_captures.len(), 1);

    let mut extensions = Extensions::new();
    extensions.insert(User(42));
    let captured = CapturedExtensions::capture(&extensions, &options.extension_captures);
    assert_eq!(captured.get::<User>(), Some(&User(42)));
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

  #[test]
  #[should_panic(expected = "WebSocket heartbeat interval must be positive")]
  fn heartbeat_interval_rejects_zero() {
    let _ = WebSocketOptions::new().heartbeat_interval(Duration::ZERO);
  }

  #[test]
  #[should_panic(expected = "WebSocket idle timeout must be positive")]
  fn idle_timeout_rejects_zero() {
    let _ = WebSocketOptions::new().idle_timeout(Duration::ZERO);
  }

  #[test]
  #[should_panic(expected = "WebSocket send timeout must be positive")]
  fn send_timeout_rejects_zero() {
    let _ = WebSocketOptions::new().send_timeout(Duration::ZERO);
  }

  #[test]
  #[should_panic(expected = "WebSocket outbound queue capacity must be positive")]
  fn outbound_queue_capacity_rejects_zero() {
    let _ = WebSocketOptions::new().outbound_queue_capacity(0);
  }

  #[test]
  #[should_panic(expected = "invalid WebSocket subprotocol")]
  fn subprotocol_rejects_invalid_token() {
    let _ = WebSocketOptions::new().subprotocols(["chat v2"]);
  }

  #[test]
  #[should_panic(expected = "duplicate WebSocket subprotocol")]
  fn subprotocol_rejects_duplicates() {
    let _ = WebSocketOptions::new().subprotocols(["chat.v1", "chat.v1"]);
  }
}
