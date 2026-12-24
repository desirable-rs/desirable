use crate::HyperRequest;
use crate::HyperResponse;
use crate::Result;
use crate::Router;
use hyper::service::Service;
use hyper_util::rt::TokioIo;
use hyper_util::rt::TokioTimer;
use ipnet::IpNet;
use std::any::Any;
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::Instrument as _;
use tracing::{debug, info, warn};

/// Default maximum time in-flight connections are given to finish after a
/// shutdown signal before the server gives up waiting.
const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// Default maximum request-body size, enforced when a handler buffers the
/// body (`Request::body`/`body_json`/`form`). Without a default, one request
/// with a huge body could buffer the process out of memory.
pub const DEFAULT_BODY_LIMIT: usize = 2 * 1024 * 1024;

/// How much of an unread oversized request body may be drained before the
/// connection is closed anyway.
pub(crate) const OVERSIZED_DRAIN_CAP: usize = 8 * 1024 * 1024;

/// How long a drain of an unread oversized body may take. Past this the
/// connection is closed (the client then sees a reset instead of the 413 —
/// acceptable for clients still pushing that much data that fast).
pub(crate) const OVERSIZED_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a bind attempt waits to decide whether an existing Unix socket
/// has a live owner.
#[cfg(unix)]
const UNIX_SOCKET_PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// Reads and discards an unread request body, bounded by
/// [`OVERSIZED_DRAIN_CAP`] and [`OVERSIZED_DRAIN_TIMEOUT`].
///
/// Closing a connection with unread request data in flight makes the kernel
/// send a TCP reset, which can destroy the response the client hasn't read
/// yet (e.g. a 413). Draining to EOF first lets the connection close cleanly
/// so error responses actually arrive. Runs while the connection is still
/// feeding the body channel, so the drain is deterministic.
pub(crate) async fn drain_unread_body(req: &mut HyperRequest) {
  use http_body_util::BodyExt as _;

  let body = req.body_mut();
  let _ = tokio::time::timeout(
    OVERSIZED_DRAIN_TIMEOUT,
    http_body_util::Limited::new(body, OVERSIZED_DRAIN_CAP).collect(),
  )
  .await;
}

/// Maximum time a TLS handshake may take before the connection is dropped
/// (feature `tls`).
#[cfg(feature = "tls")]
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// What the server binds to.
#[derive(Clone, Debug)]
enum BindTarget {
  /// A TCP socket address.
  Tcp(SocketAddr),
  /// A Unix domain socket path (unix only).
  #[cfg(unix)]
  Unix(PathBuf),
}

/// Internal service type for hyper integration.
///
/// Adapts the router to hyper's Service trait.
pub(crate) struct Svc {
  /// The router for handling requests
  pub(crate) router: Arc<Router>,
  /// The remote address of the client (`None` for Unix domain sockets)
  pub(crate) remote_addr: Option<Arc<SocketAddr>>,
  /// Trusted proxy networks used to resolve the real client IP
  pub(crate) trusted_proxies: Arc<Vec<IpNet>>,
  /// Connection/task tracker shared with the accept loop, so spawned work
  /// (e.g. WebSocket sessions) is counted by graceful shutdown
  pub(crate) tasks: Option<Arc<crate::task::TaskScope>>,
  /// Server-level default request-body limit (`None` = unlimited)
  pub(crate) body_limit: Option<usize>,
  /// Shared shutdown and readiness signals exposed to handlers.
  pub(crate) lifecycle: Arc<crate::request::ServerLifecycle>,
}

impl Service<HyperRequest> for Svc {
  type Response = HyperResponse;
  type Error = crate::error::Error;
  type Future = Pin<Box<dyn Future<Output = Result<Self::Response>> + Send>>;

  fn call(&self, req: HyperRequest) -> Self::Future {
    let router = self.router.clone();
    let remote_addr = self.remote_addr.clone();
    let trusted = self.trusted_proxies.clone();
    let tasks = self.tasks.clone();
    let body_limit = self.body_limit;
    let lifecycle = Arc::clone(&self.lifecycle);
    let res = async move {
      dispatch(
        req,
        remote_addr,
        trusted,
        tasks,
        body_limit,
        lifecycle,
        router,
      )
      .await
    };
    Box::pin(res)
  }
}

impl Svc {
  /// A service for in-memory test dispatch (see `test::TestClient`): the
  /// given peer address, trusted proxy networks, and body limit, with fresh
  /// never-cancelled shutdown and readiness tokens.
  pub(crate) fn for_test(
    router: Arc<Router>,
    remote_addr: Option<Arc<SocketAddr>>,
    trusted_proxies: Arc<Vec<IpNet>>,
    body_limit: Option<usize>,
  ) -> Self {
    Self {
      router,
      remote_addr,
      trusted_proxies,
      tasks: None,
      body_limit,
      lifecycle: Arc::new(crate::request::ServerLifecycle::new(
        CancellationToken::new(),
        CancellationToken::new(),
      )),
    }
  }
}

/// Creates the per-request tracing span that wraps request handling, so any
/// `tracing` log emitted by handlers and middleware carries the request's
/// method, path, and (when the client or `RequestId` provides one) request
/// id. On completion the span is enriched with `http.status` and
/// `http.duration_ms`.
fn request_span(method: &hyper::Method, path: &str, request_id: Option<&str>) -> tracing::Span {
  match request_id {
    Some(id) => tracing::info_span!(
      "request",
      http.method = %method,
      http.path = %path,
      http.request_id = %id,
      trace_id = tracing::field::Empty,
      parent_span_id = tracing::field::Empty,
      http.status = tracing::field::Empty,
      http.duration_ms = tracing::field::Empty,
    ),
    None => tracing::info_span!(
      "request",
      http.method = %method,
      http.path = %path,
      http.request_id = tracing::field::Empty,
      trace_id = tracing::field::Empty,
      parent_span_id = tracing::field::Empty,
      http.status = tracing::field::Empty,
      http.duration_ms = tracing::field::Empty,
    ),
  }
}

/// Dispatches a hyper request through the router.
///
/// Internal: converts hyper types to framework types and routes the request
/// through the application router.
///
/// # Arguments
///
/// * `req` - The incoming hyper request
/// * `remote_addr` - The client's socket address (`None` for Unix sockets)
/// * `trusted_proxies` - Proxy networks trusted to set `X-Forwarded-For`
/// * `tasks` - Listener task scope
/// * `body_limit` - Server-level default request-body limit
/// * `lifecycle` - Shared shutdown and readiness signals
/// * `router` - The application router
///
/// # Returns
///
/// The hyper response or an error
// Each argument is a per-connection copy made by `Svc::call`; bundling them
// into a struct would only move the same list of clones one level up.
#[allow(clippy::too_many_arguments)]
async fn dispatch(
  req: HyperRequest,
  remote_addr: Option<Arc<SocketAddr>>,
  trusted_proxies: Arc<Vec<IpNet>>,
  tasks: Option<Arc<crate::task::TaskScope>>,
  body_limit: Option<usize>,
  lifecycle: Arc<crate::request::ServerLifecycle>,
  router: Arc<Router>,
) -> Result<HyperResponse> {
  let mut req = req;
  // Server-level default body limit. An explicit `BodyLimit` middleware,
  // installed later in the chain, replaces this value via its own insert.
  if let Some(max) = body_limit {
    req
      .extensions_mut()
      .insert(crate::middleware::body_limit::ServerBodyLimitValue(max));
  }
  let trusted_peer = remote_addr.as_ref().is_some_and(|addr| {
    !trusted_proxies.is_empty() && trusted_proxies.iter().any(|net| net.contains(&addr.ip()))
  });
  if let Some(addr) = &remote_addr {
    let client_ip = resolve_client_ip(addr.ip(), req.headers(), &trusted_proxies);
    req
      .extensions_mut()
      .insert(crate::request::ClientIp(client_ip));
  }
  req
    .extensions_mut()
    .insert(crate::request::ServerContext::new(
      lifecycle,
      trusted_peer,
      tasks,
    ));
  // `tracing` has not been initialized, so no subscriber can observe a
  // request span. Skip span creation, future instrumentation and duration
  // measurement entirely. `has_been_set` also covers scoped dispatchers
  // installed with `subscriber::with_default`.
  let span = tracing::dispatcher::has_been_set()
    .then(|| {
      request_span(
        req.method(),
        req.uri().path(),
        req
          .headers()
          .get("x-request-id")
          .and_then(|v| v.to_str().ok()),
      )
    })
    .filter(|span| !span.is_disabled());
  let started = span.as_ref().map(|_| std::time::Instant::now());
  // A propagated `Err` (middleware failure, invalid status code, ...) is
  // rendered like any other error — returning it raw would close the
  // connection with no response at all. A panic is caught at this boundary
  // too, so a bug in one handler costs a 500, not the connection: hyper
  // receives a normal response and keeps serving. (The chain borrows the
  // router and its middleware, hence `AssertUnwindSafe`; unwinding leaves
  // nothing of the framework's own state behind in the request path.)
  let mut req = crate::Request::from(req);
  let boundary = router.may_observe().then(|| {
    crate::middleware::completion::Boundary::install(
      &mut req,
      span.clone().unwrap_or_else(tracing::Span::none),
    )
  });
  let fut = router.dispatch(req, remote_addr);
  let outcome = match span.clone() {
    Some(span) => catch_panic(fut.instrument(span)).await,
    None => catch_panic(fut).await,
  };
  let (mut response, panic) = match outcome {
    Ok(Ok(resp)) => (resp, None),
    Ok(Err(err)) => (router.render_error(err), None),
    Err(payload) => {
      let msg = panic_message(payload.as_ref());
      let response = router.render_panic(crate::error::panic_error(msg));
      (response, Some(msg.to_string()))
    }
  };
  if let Some(boundary) = boundary {
    boundary.finish(&mut response);
  }
  // Enrich the span with the outcome, so structured subscribers see every
  // request as one complete record (method, path, request id, status, time).
  // A panic is logged here, inside the request span, exactly once.
  if let Some(span) = span {
    let _entered = span.enter();
    if let Some(msg) = panic {
      tracing::error!(panic = %msg, "request handler panicked");
    }
    span.record("http.status", response.status().as_u16());
    span.record(
      "http.duration_ms",
      started
        .expect("active request span has a start time")
        .elapsed()
        .as_millis() as u64,
    );
  } else if let Some(msg) = panic {
    // The info-level request span may be filtered out while error events are
    // still enabled. Preserve the panic log in that case.
    tracing::error!(panic = %msg, "request handler panicked");
  }
  Ok(response.into_inner())
}

/// Awaits `fut`, turning a panic inside it into `Err(payload)`.
///
/// std has no `catch_unwind` for futures (`futures-util` has, but it is an
/// optional dependency here), so every poll is wrapped by hand: no extra
/// allocation, no extra task. Shared with nested routers, which catch at
/// their own boundary so the child's error renderer applies.
pub(crate) async fn catch_panic<F: Future>(
  fut: F,
) -> std::result::Result<F::Output, Box<dyn Any + Send>> {
  #[cfg(panic = "abort")]
  {
    // A panic terminates the process under panic=abort, so there is no
    // unwind boundary to catch. Avoid wrapping every poll in catch_unwind.
    Ok(fut.await)
  }
  #[cfg(panic = "unwind")]
  {
    // Pinned into this async function's own state, so it stays put across polls.
    let mut fut = std::pin::pin!(fut);
    std::future::poll_fn(move |cx| {
      // The chain borrows the router and its middleware, hence `AssertUnwindSafe`.
      let polled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| fut.as_mut().poll(cx)));
      match polled {
        Ok(Poll::Ready(output)) => Poll::Ready(Ok(output)),
        Ok(Poll::Pending) => Poll::Pending,
        Err(payload) => Poll::Ready(Err(payload)),
      }
    })
    .await
  }
}

/// Extracts the message carried by a panic payload: `&'static str` or
/// `String` as-is, a placeholder for anything else.
pub(crate) fn panic_message(payload: &(dyn Any + Send)) -> &str {
  if let Some(msg) = payload.downcast_ref::<&'static str>() {
    msg
  } else if let Some(msg) = payload.downcast_ref::<String>() {
    msg.as_str()
  } else {
    "non-string panic payload"
  }
}

/// Resolves the real client IP: the first non-trusted address walking the
/// `X-Forwarded-For` chain from right to left. Falls back to the peer
/// address when absent, malformed, or entirely trusted.
fn resolve_client_ip(
  peer: std::net::IpAddr,
  headers: &hyper::HeaderMap,
  trusted: &[IpNet],
) -> std::net::IpAddr {
  use std::net::IpAddr;

  // The X-Forwarded-For chain is only honored when the immediate peer is a
  // trusted proxy. A direct client can set the header to anything, so
  // without this gate the client IP is fully attacker-controlled. The
  // common no-proxies deployment short-circuits here.
  if trusted.is_empty() || !trusted.iter().any(|net| net.contains(&peer)) {
    return peer;
  }

  let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) else {
    return peer;
  };
  let mut client = peer;
  for part in xff.split(',').rev().map(str::trim) {
    match part.parse::<IpAddr>() {
      Ok(ip) => {
        if trusted.iter().any(|net| net.contains(&ip)) {
          client = ip; // trusted hop: keep walking left
        } else {
          return ip; // first untrusted address from the right
        }
      }
      Err(_) => break, // malformed entry: stop trusting the chain
    }
  }
  client
}

/// Whether a connection error occurred during normal serving or while
/// draining after a shutdown signal (see [`Server::on_connection_error`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConnectionPhase {
  /// The server was still accepting/serving normally.
  Serving,
  /// Graceful shutdown is in progress.
  Draining,
}

type ConnectionErrorObserver =
  dyn Fn(&(dyn std::error::Error + Send + Sync + 'static), ConnectionPhase) + Send + Sync;
type ConnectionErrorHandler = Arc<ConnectionErrorObserver>;

/// The HTTP server.
///
/// Binds to a socket address (TCP, or a Unix domain socket on unix) and
/// serves requests using a router.
///
/// # Example
///
/// ```rust,no_run
/// use desirable::{Router, Result};
///
/// #[tokio::main]
/// async fn main() -> Result<()> {
///   let mut router = Router::new();
///   router.get("/", |_| async { "Hello!" });
///
///   let server = desirable::new("127.0.0.1:8080");
///   server.run(router).await
/// }
/// ```
pub struct Server {
  /// What to bind to
  target: BindTarget,
  /// Maximum time in-flight connections are given to finish after shutdown
  drain_timeout: Duration,
  /// Proxy networks trusted to set `X-Forwarded-For`
  trusted_proxies: Vec<IpNet>,
  /// Maximum time to wait for the client to send complete request headers
  header_read_timeout: Option<Duration>,
  /// HTTP/2 keep-alive PING interval and acknowledgement timeout
  /// (`None` = disabled, hyper's default)
  http2_keep_alive: Option<(Duration, Duration)>,
  /// HTTP/2 `SETTINGS_MAX_CONCURRENT_STREAMS` (`None` = hyper's default, 200)
  http2_max_concurrent_streams: Option<u32>,
  /// HTTP/1 keep-alive (`None` = enabled, hyper's default)
  http1_keep_alive: Option<bool>,
  /// Default request-body limit for handlers that buffer the body
  body_limit: Option<usize>,
  /// Hard cap on concurrent connections (`None` = unbounded)
  max_connections: Option<usize>,
  /// TLS configuration (feature `tls`)
  #[cfg(feature = "tls")]
  tls: Option<Arc<tokio_rustls::rustls::ServerConfig>>,
  /// The public shutdown trigger, exposed through
  /// [`Server::shutdown_token`]. Cancelling it starts the shutdown sequence.
  shutdown: CancellationToken,
  /// How long the server keeps serving after the trigger while already
  /// reporting unready (see [`Server::drain_notice`]). Zero means none.
  drain_notice: Duration,
  /// Optional observer invoked for every connection error (including benign
  /// client disconnects), alongside the framework's level-based logging.
  on_connection_error: Option<ConnectionErrorHandler>,
}

impl Server {
  /// Creates a new server bound to the given address.
  ///
  /// # Arguments
  ///
  /// * `addr` - A string representation of the socket address (e.g., "127.0.0.1:8080")
  ///
  /// # Returns
  ///
  /// A new Server instance
  ///
  /// # Panics
  ///
  /// Panics if the address string is invalid
  pub fn bind(addr: &str) -> Self {
    Server::try_bind(addr).unwrap()
  }

  /// Creates a new server from the given address, returning an error instead
  /// of panicking when the address string is invalid.
  pub fn try_bind(addr: &str) -> Result<Self> {
    let addr: SocketAddr = addr.parse()?;
    Ok(Self::with_target(BindTarget::Tcp(addr)))
  }

  /// Creates a server with default settings bound to `target`.
  fn with_target(target: BindTarget) -> Self {
    Server {
      target,
      drain_timeout: DEFAULT_DRAIN_TIMEOUT,
      trusted_proxies: Vec::new(),
      header_read_timeout: None,
      http2_keep_alive: None,
      http2_max_concurrent_streams: None,
      http1_keep_alive: None,
      body_limit: Some(DEFAULT_BODY_LIMIT),
      max_connections: None,
      #[cfg(feature = "tls")]
      tls: None,
      shutdown: CancellationToken::new(),
      drain_notice: Duration::ZERO,
      on_connection_error: None,
    }
  }

  /// Creates a new server bound to a Unix domain socket (unix only).
  ///
  /// A stale socket at `path` is replaced. Active sockets, regular files,
  /// directories, and symlinks are never removed. Graceful exit removes the
  /// socket only if the path still names the socket this server bound.
  #[cfg(unix)]
  #[must_use]
  pub fn bind_unix(path: impl Into<PathBuf>) -> Self {
    Self::with_target(BindTarget::Unix(path.into()))
  }

  /// Returns the TCP address this server binds to, when configured for TCP.
  pub fn tcp_addr(&self) -> Option<SocketAddr> {
    match &self.target {
      BindTarget::Tcp(addr) => Some(*addr),
      #[cfg(unix)]
      BindTarget::Unix(_) => None,
    }
  }

  /// Returns the server's shutdown trigger as a `CancellationToken`.
  ///
  /// Cancelling the returned token starts the same shutdown sequence as
  /// Ctrl+C/SIGTERM: readiness flips first (see
  /// [`Server::drain_notice`]), then the accept loop stops, in-flight
  /// connections drain, and handlers observe the drain through
  /// [`Request::shutdown`](crate::Request::shutdown). Clone it freely.
  ///
  /// A `Server` instance owns one token for its lifetime; run each server
  /// instance once.
  #[must_use]
  pub fn shutdown_token(&self) -> CancellationToken {
    self.shutdown.clone()
  }

  /// Keeps serving for `notice` after the shutdown trigger, while already
  /// reporting unready.
  ///
  /// The shutdown sequence becomes: flip readiness —
  /// [`Health::ready`](crate::Health::ready) answers `503` and
  /// [`Request::is_ready`](crate::Request::is_ready) is `false` — keep
  /// accepting and serving for `notice`, then stop accepting and drain as
  /// usual. Load balancers that probe readiness stop routing during the
  /// notice, so few or no requests arrive at a closing listener; long-poll
  /// handlers keep running because [`Request::shutdown`](crate::Request::shutdown)
  /// fires only when draining starts.
  ///
  /// Pick a little longer than the probe interval times the number of failed
  /// probes your balancer needs (commonly a few seconds). Default: none —
  /// readiness flips at the moment of shutdown.
  ///
  /// The notice applies whichever way the sequence starts (signal, or
  /// cancelling [`Server::shutdown_token`]).
  #[must_use]
  pub fn drain_notice(mut self, notice: Duration) -> Self {
    self.drain_notice = notice;
    self
  }

  /// Registers an observer invoked for every connection-level error, after
  /// the framework logs it. Useful for metrics or custom logging.
  ///
  /// The phase distinguishes normal serving from draining after shutdown:
  /// during [`ConnectionPhase::Draining`] errors are expected (clients
  /// closing long-lived connections) and are logged at `debug` level.
  /// Benign disconnects during serving (`IncompleteMessage`, closed/reset/
  /// broken-pipe connections, client timeouts) are also logged at `debug`;
  /// true protocol or response-write failures stay at `warn`.
  ///
  /// The error reference can be downcast to `hyper::Error` when the failure
  /// originated in hyper. The callback runs on the connection task and
  /// should be cheap and non-blocking.
  #[must_use]
  pub fn on_connection_error<F>(mut self, handler: F) -> Self
  where
    F:
      Fn(&(dyn std::error::Error + Send + Sync + 'static), ConnectionPhase) + Send + Sync + 'static,
  {
    self.on_connection_error = Some(Arc::new(handler));
    self
  }

  /// Bounds the shared wait for connections and tracked tasks after drain
  /// starts. Expiration stops waiting without aborting unfinished work.
  ///
  /// Default: 10 seconds.
  #[must_use]
  pub fn drain_timeout(mut self, timeout: Duration) -> Self {
    self.drain_timeout = timeout;
    self
  }

  /// Sets the maximum time to wait for a client to send complete request
  /// headers.
  ///
  /// Protects against slow-loris style clients. Default: 30 seconds
  /// (hyper's built-in default); this setter customizes it.
  #[must_use]
  pub fn http1_header_read_timeout(mut self, timeout: Duration) -> Self {
    self.header_read_timeout = Some(timeout);
    self
  }

  /// Enables or disables HTTP/1 keep-alive. With keep-alive off every
  /// response carries `Connection: close` and the connection ends after one
  /// request — the standard mitigation for a client pool that holds idle
  /// connections for too long.
  ///
  /// Default: enabled.
  #[must_use]
  pub fn http1_keep_alive(mut self, yes: bool) -> Self {
    self.http1_keep_alive = Some(yes);
    self
  }

  /// Enables HTTP/2 keep-alive: a PING frame every `interval` while a stream
  /// is open and the connection has been quiet, with the connection closed
  /// when a PING is not acknowledged within `timeout`.
  ///
  /// This keeps long-lived streams (server-sent events, long polling, slow
  /// downloads) alive through proxies and load balancers with idle timeouts.
  /// hyper never pings a connection without open streams, so this does not
  /// keep unused connections open.
  ///
  /// Default: disabled.
  #[must_use]
  pub fn http2_keep_alive(mut self, interval: Duration, timeout: Duration) -> Self {
    self.http2_keep_alive = Some((interval, timeout));
    self
  }

  /// Caps the number of concurrent streams on each HTTP/2 connection
  /// (`SETTINGS_MAX_CONCURRENT_STREAMS`), bounding per-connection fan-out.
  ///
  /// Default: hyper's 200.
  #[must_use]
  pub fn http2_max_concurrent_streams(mut self, max: u32) -> Self {
    self.http2_max_concurrent_streams = Some(max);
    self
  }

  /// Overrides the default request-body limit (2 MiB, see
  /// [`DEFAULT_BODY_LIMIT`]) enforced when a handler buffers the body via
  /// [`Request::body`](crate::Request::body) / `body_json` / `form`.
  /// Exceeding it yields `413 Payload Too Large`.
  ///
  /// An explicit [`BodyLimit`](crate::BodyLimit) middleware takes precedence
  /// over this server-level default.
  #[must_use]
  pub fn body_limit(mut self, max_bytes: usize) -> Self {
    self.body_limit = Some(max_bytes);
    self
  }

  /// Disables the server-level request-body limit, restoring fully
  /// unbounded buffering (not recommended: one request can exhaust memory).
  #[must_use]
  pub fn no_body_limit(mut self) -> Self {
    self.body_limit = None;
    self
  }

  /// Caps the number of concurrently handled connections. When the cap is
  /// reached, new connections are closed immediately (fail fast) instead of
  /// being queued; a debug-level log records each rejection.
  ///
  /// Default: unbounded.
  #[must_use]
  pub fn max_connections(mut self, max: usize) -> Self {
    self.max_connections = Some(max);
    self
  }

  /// Returns the TLS acceptor when TLS is configured (feature `tls`).
  #[cfg(feature = "tls")]
  fn tls_acceptor(&self) -> Option<tokio_rustls::TlsAcceptor> {
    self
      .tls
      .as_ref()
      .map(|config| tokio_rustls::TlsAcceptor::from(Arc::clone(config)))
  }

  /// Enables TLS on the TCP listener with the given rustls configuration.
  ///
  /// Set `alpn_protocols` to `["h2", "http/1.1"]` (as
  /// [`tls::server_config_from_pem`](crate::tls::server_config_from_pem)
  /// does) to negotiate HTTP/2 alongside HTTP/1.1. Unix domain socket
  /// listeners are unaffected.
  #[cfg(feature = "tls")]
  #[must_use]
  pub fn tls_config(mut self, config: Arc<tokio_rustls::rustls::ServerConfig>) -> Self {
    self.tls = Some(config);
    self
  }

  /// Declares proxy networks trusted to set `X-Forwarded-For`.
  ///
  /// Accepts CIDR strings and bare IPs. The `X-Forwarded-For` chain is
  /// honored ONLY when the immediate peer is inside a trusted network; the
  /// resolved client IP (first non-trusted address from the right) is
  /// exposed via [`Request::client_ip`](crate::Request::client_ip) and used
  /// by the [`RateLimit`](crate::RateLimit) middleware.
  ///
  /// Off by default: without trusted proxies the header is never trusted,
  /// and spoofed values cannot influence `client_ip()` or rate limiting.
  ///
  /// # Panics
  ///
  /// Panics if an entry is not a valid IP or CIDR string.
  #[must_use]
  pub fn trusted_proxies<I, S>(mut self, proxies: I) -> Self
  where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
  {
    self.trusted_proxies = parse_trusted_proxies(proxies);
    self
  }

  /// Starts the server and serves requests until shutdown signal.
  ///
  /// Delegates to [`Server::run_graceful`]. Listens for Ctrl+C (SIGINT) —
  /// and SIGTERM on unix — then drains connections gracefully.
  ///
  /// # Arguments
  ///
  /// * `router` - The application router to handle requests
  ///
  /// # Returns
  ///
  /// `Ok(())` on normal shutdown, or an error on failure
  pub async fn run(&self, router: Router) -> Result<()> {
    self.run_graceful(router).await
  }

  /// Starts the server with graceful shutdown on Ctrl+C (SIGINT) / SIGTERM.
  ///
  /// On shutdown the server stops accepting new connections, signals existing
  /// connections to finish their in-flight requests, and waits (up to the
  /// configured [`Server::drain_timeout`]) for them to complete.
  pub async fn run_graceful(&self, router: Router) -> Result<()> {
    self.run_with_shutdown(router, shutdown_signal()).await
  }

  /// Starts the server and serves requests until the given `signal` future
  /// resolves, then drains connections gracefully.
  ///
  /// This is the programmable form of [`Server::run_graceful`]: use it when
  /// you need to trigger shutdown yourself (tests, orchestration, custom
  /// signals).
  ///
  /// # Arguments
  ///
  /// * `router` - The application router to handle requests
  /// * `signal` - A future whose completion triggers graceful shutdown
  ///
  /// # Example
  ///
  /// ```rust,no_run
  /// # use desirable::{Router, Server};
  /// # #[tokio::main]
  /// # async fn main() -> desirable::Result<()> {
  /// # let router = Router::new();
  /// # let server = Server::try_bind("127.0.0.1:0")?;
  /// let (tx, rx) = tokio::sync::oneshot::channel::<()>();
  /// server.run_with_shutdown(router, async move {
  ///   let _ = rx.await;
  /// }).await?;
  /// # Ok(())
  /// # }
  /// ```
  pub async fn run_with_shutdown(
    &self,
    router: Router,
    signal: impl Future<Output = ()>,
  ) -> Result<()> {
    match &self.target {
      BindTarget::Tcp(addr) => {
        let listener = TcpListener::bind(*addr).await?;
        let bound = listener.local_addr().unwrap_or(*addr);
        info!("Listening on http://{}", bound);
        self.serve_listener(listener, router, signal).await
      }
      #[cfg(unix)]
      BindTarget::Unix(path) => {
        let (listener, _socket) = bind_unix(path).await?;
        info!("Listening on unix://{}", path.display());
        self.serve_listener(listener, router, signal).await
      }
    }
  }

  /// Starts the server on an already-bound TCP listener and serves requests
  /// until a shutdown signal (Ctrl+C / SIGTERM), then drains connections.
  ///
  /// Useful for systemd socket activation, tests, or serving multiple
  /// listeners: spawn one task per listener sharing a shutdown signal.
  pub async fn run_tcp_listener(&self, router: Router, listener: TcpListener) -> Result<()> {
    self.serve_tcp(listener, router, shutdown_signal()).await
  }

  // A pre-bound listener and a caller-owned signal let TestServer start
  // without installing process signal handlers or opening a probe socket.
  pub(crate) async fn serve_tcp(
    &self,
    listener: TcpListener,
    router: Router,
    signal: impl Future<Output = ()>,
  ) -> Result<()> {
    self.serve_listener(listener, router, signal).await
  }

  /// Core serve loop shared by every entry point: accepts connections on
  /// `listener` until the signal resolves, then drains.
  async fn serve_listener<L>(
    &self,
    listener: L,
    router: Router,
    signal: impl Future<Output = ()>,
  ) -> Result<()>
  where
    L: Listener,
  {
    info!("Listening on {}", listener.describe());
    let router = Arc::new(router);
    let tracker = Arc::new(TaskTracker::new());

    // Three tokens drive a shutdown:
    // - `trigger` is the public `Server::shutdown_token()`. Cancelling it, or
    //   the signal firing, starts the sequence.
    // - `unready` is a child of `trigger`: readiness probes fail from here on.
    // - `stop` ends the accept loop and starts the drain. With a drain notice
    //   it is cancelled only after the notice, so load balancers stop routing
    //   while the server still serves.
    let trigger = self.shutdown.clone();
    let unready = trigger.child_token();
    let stop = CancellationToken::new();
    let _stop_on_drop = stop.clone().drop_guard();
    let notice = self.drain_notice;
    let trusted = Arc::new(self.trusted_proxies.clone());
    let connection_permits = self
      .max_connections
      .map(|max| Arc::new(Semaphore::new(max)));
    let config = ConnConfig {
      body_limit: self.body_limit,
      header_read_timeout: self.header_read_timeout,
      http2_keep_alive: self.http2_keep_alive,
      http2_max_concurrent_streams: self.http2_max_concurrent_streams,
      http1_keep_alive: self.http1_keep_alive,
      ready: unready.clone(),
      connection_permits,
      #[cfg(feature = "tls")]
      tls_acceptor: self.tls_acceptor(),
      on_connection_error: self.on_connection_error.clone(),
    };

    let mut accept = std::pin::pin!(accept_loop(
      listener,
      router,
      Arc::clone(&tracker),
      stop.clone(),
      Arc::clone(&trusted),
      config,
    ));
    let mut accept_result: Option<Result<()>> = None;
    let triggered = tokio::select! {
      result = accept.as_mut() => {
        accept_result = Some(result);
        false
      }
      _ = signal => {
        trigger.cancel();
        true
      }
      _ = trigger.cancelled() => true,
    };

    if triggered {
      if !notice.is_zero() {
        info!(
          notice = ?notice,
          "Shutdown signal received: reporting unready while routes drain"
        );
        // Keep accepting and serving through the notice.
        tokio::select! {
          result = accept.as_mut() => { accept_result = Some(result); }
          _ = tokio::time::sleep(notice) => {}
        }
      }
      info!("Draining connections...");
    }
    // Stop accepting and tell the connections to finish. Also reached when
    // the accept loop failed on its own: its in-flight connections then
    // drain properly instead of lingering until the drain timeout.
    stop.cancel();
    let accept_result = match accept_result {
      Some(result) => result,
      None => accept.as_mut().await,
    };

    tracker.close();
    match tokio::time::timeout(self.drain_timeout, tracker.wait()).await {
      Ok(()) => info!("All connections and tracked tasks drained, shutdown complete"),
      Err(_) => warn!(
        "Drain timeout of {:?} elapsed, stopped waiting for connections and tracked tasks",
        self.drain_timeout
      ),
    }
    accept_result
  }
}

/// Trait unifying TCP and Unix listeners for the accept loop.
trait Listener: Send {
  fn describe(&self) -> String;
  fn accept(
    &self,
  ) -> impl Future<Output = std::io::Result<(AcceptedIo, Option<Arc<SocketAddr>>)>> + Send;
}

impl Listener for TcpListener {
  fn describe(&self) -> String {
    format!(
      "http://{}",
      self.local_addr().map(|a| a.to_string()).unwrap_or_default()
    )
  }

  fn accept(
    &self,
  ) -> impl Future<Output = std::io::Result<(AcceptedIo, Option<Arc<SocketAddr>>)>> + Send {
    let fut = TcpListener::accept(self);
    async move {
      let (stream, addr) = fut.await?;
      // Reduce latency for small request/response pairs; failure is benign.
      if let Err(err) = stream.set_nodelay(true) {
        debug!("Failed to set TCP_NODELAY: {}", err);
      }
      let remote_addr = Some(Arc::new(addr));
      Ok((AcceptedIo::Tcp(stream), remote_addr))
    }
  }
}

#[cfg(unix)]
impl Listener for tokio::net::UnixListener {
  fn describe(&self) -> String {
    format!(
      "unix://{}",
      self
        .local_addr()
        .map(|a| a
          .as_pathname()
          .map(|p| p.display().to_string())
          .unwrap_or_default())
        .unwrap_or_default()
    )
  }

  fn accept(
    &self,
  ) -> impl Future<Output = std::io::Result<(AcceptedIo, Option<Arc<SocketAddr>>)>> + Send {
    let fut = tokio::net::UnixListener::accept(self);
    async move {
      let (stream, _addr) = fut.await?;
      Ok((AcceptedIo::Unix(stream), None))
    }
  }
}

#[cfg(unix)]
struct UnixSocketGuard {
  path: PathBuf,
  device: u64,
  inode: u64,
}

#[cfg(unix)]
impl UnixSocketGuard {
  fn capture(path: &Path) -> std::io::Result<Self> {
    use std::os::unix::fs::MetadataExt as _;

    let metadata = std::fs::symlink_metadata(path)?;
    Ok(Self {
      path: path.to_owned(),
      device: metadata.dev(),
      inode: metadata.ino(),
    })
  }
}

#[cfg(unix)]
impl Drop for UnixSocketGuard {
  fn drop(&mut self) {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};

    let Ok(metadata) = std::fs::symlink_metadata(&self.path) else {
      return;
    };
    if metadata.file_type().is_socket()
      && metadata.dev() == self.device
      && metadata.ino() == self.inode
    {
      let _ = std::fs::remove_file(&self.path);
    }
  }
}

#[cfg(unix)]
fn unix_path_conflict(err: &std::io::Error) -> bool {
  matches!(
    err.kind(),
    std::io::ErrorKind::AddrInUse | std::io::ErrorKind::AlreadyExists
  )
}

#[cfg(unix)]
async fn bind_unix(path: &Path) -> std::io::Result<(tokio::net::UnixListener, UnixSocketGuard)> {
  use std::os::unix::fs::FileTypeExt as _;

  let listener = match tokio::net::UnixListener::bind(path) {
    Ok(listener) => listener,
    Err(first) if unix_path_conflict(&first) => {
      let metadata = match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => metadata,
        Err(_) => return Err(first),
      };
      if !metadata.file_type().is_socket() {
        return Err(first);
      }

      // A successful connection proves another process owns the socket.
      // Refused/NotFound means the file is stale; timeout and permission
      // failures preserve it because ownership is not established.
      match tokio::time::timeout(
        UNIX_SOCKET_PROBE_TIMEOUT,
        tokio::net::UnixStream::connect(path),
      )
      .await
      {
        Ok(Ok(_)) => return Err(first),
        Ok(Err(err))
          if matches!(
            err.kind(),
            std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
          ) => {}
        _ => return Err(first),
      }

      match tokio::fs::remove_file(path).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(first),
      }
      tokio::net::UnixListener::bind(path)?
    }
    Err(err) => return Err(err),
  };

  match UnixSocketGuard::capture(path) {
    Ok(guard) => Ok((listener, guard)),
    Err(err) => {
      let _ = std::fs::remove_file(path);
      Err(err)
    }
  }
}

/// A freshly accepted connection (pre-TLS handshake).
enum AcceptedIo {
  Tcp(tokio::net::TcpStream),
  #[cfg(unix)]
  Unix(tokio::net::UnixStream),
}

/// A connection IO from any listener kind, post-TLS.
enum AnyStream {
  Tcp(TokioIo<tokio::net::TcpStream>),
  #[cfg(unix)]
  Unix(TokioIo<tokio::net::UnixStream>),
  #[cfg(feature = "tls")]
  TlsTcp(TokioIo<Box<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>>),
}

impl hyper::rt::Read for AnyStream {
  fn poll_read(
    self: Pin<&mut Self>,
    cx: &mut Context<'_>,
    buf: hyper::rt::ReadBufCursor<'_>,
  ) -> Poll<std::io::Result<()>> {
    match self.get_mut() {
      AnyStream::Tcp(io) => Pin::new(io).poll_read(cx, buf),
      #[cfg(unix)]
      AnyStream::Unix(io) => Pin::new(io).poll_read(cx, buf),
      #[cfg(feature = "tls")]
      AnyStream::TlsTcp(io) => Pin::new(io).poll_read(cx, buf),
    }
  }
}

impl hyper::rt::Write for AnyStream {
  fn poll_write(
    self: Pin<&mut Self>,
    cx: &mut Context<'_>,
    buf: &[u8],
  ) -> Poll<std::io::Result<usize>> {
    match self.get_mut() {
      AnyStream::Tcp(io) => Pin::new(io).poll_write(cx, buf),
      #[cfg(unix)]
      AnyStream::Unix(io) => Pin::new(io).poll_write(cx, buf),
      #[cfg(feature = "tls")]
      AnyStream::TlsTcp(io) => Pin::new(io).poll_write(cx, buf),
    }
  }

  fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
    match self.get_mut() {
      AnyStream::Tcp(io) => Pin::new(io).poll_flush(cx),
      #[cfg(unix)]
      AnyStream::Unix(io) => Pin::new(io).poll_flush(cx),
      #[cfg(feature = "tls")]
      AnyStream::TlsTcp(io) => Pin::new(io).poll_flush(cx),
    }
  }

  fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
    match self.get_mut() {
      AnyStream::Tcp(io) => Pin::new(io).poll_shutdown(cx),
      #[cfg(unix)]
      AnyStream::Unix(io) => Pin::new(io).poll_shutdown(cx),
      #[cfg(feature = "tls")]
      AnyStream::TlsTcp(io) => Pin::new(io).poll_shutdown(cx),
    }
  }
}

/// Wraps a plain accepted connection into the served stream form.
fn accepted_to_served(io: AcceptedIo) -> AnyStream {
  match io {
    AcceptedIo::Tcp(stream) => AnyStream::Tcp(TokioIo::new(stream)),
    #[cfg(unix)]
    AcceptedIo::Unix(stream) => AnyStream::Unix(TokioIo::new(stream)),
  }
}

pub(crate) fn parse_trusted_proxies<I, S>(proxies: I) -> Vec<IpNet>
where
  I: IntoIterator<Item = S>,
  S: AsRef<str>,
{
  proxies
    .into_iter()
    .map(|s| {
      let raw = s.as_ref();
      match raw.parse::<IpNet>() {
        Ok(net) => net,
        Err(_) => {
          // Bare IP: treat as a /32 (v4) or /128 (v6) host route.
          let ip: std::net::IpAddr = raw
            .parse()
            .unwrap_or_else(|_| panic!("invalid trusted proxy: {raw:?}"));
          IpNet::new(ip, if ip.is_ipv4() { 32 } else { 128 }).expect("host prefix is valid")
        }
      }
    })
    .collect()
}

/// Per-connection serving configuration threaded from `Server` into the
/// accept loop.
struct ConnConfig {
  body_limit: Option<usize>,
  header_read_timeout: Option<Duration>,
  http2_keep_alive: Option<(Duration, Duration)>,
  http2_max_concurrent_streams: Option<u32>,
  http1_keep_alive: Option<bool>,
  /// Cancelled once the server should stop receiving traffic.
  ready: CancellationToken,
  connection_permits: Option<Arc<Semaphore>>,
  #[cfg(feature = "tls")]
  tls_acceptor: Option<tokio_rustls::TlsAcceptor>,
  on_connection_error: Option<ConnectionErrorHandler>,
}

/// Accepts connections in a loop until the listener is closed, an error
/// occurs, or `stop` is cancelled.
async fn accept_loop<L: Listener>(
  listener: L,
  router: Arc<Router>,
  tracker: Arc<TaskTracker>,
  stop: CancellationToken,
  trusted: Arc<Vec<IpNet>>,
  config: ConnConfig,
) -> Result<()> {
  let tasks = Arc::new(crate::task::TaskScope::new(tracker.clone(), stop.clone()));
  let ConnConfig {
    body_limit,
    header_read_timeout,
    http2_keep_alive,
    http2_max_concurrent_streams,
    http1_keep_alive,
    ready,
    connection_permits,
    #[cfg(feature = "tls")]
    tls_acceptor,
    on_connection_error,
  } = config;
  let lifecycle = Arc::new(crate::request::ServerLifecycle::new(
    stop.clone(),
    ready.clone(),
  ));

  loop {
    let accept_result = tokio::select! {
      accepted = listener.accept() => {
        match accepted {
          Ok(ok) => ok,
          // Transient accept failures (interrupted, aborted by the client)
          // are logged and retried instead of killing the loop.
          Err(err) if matches!(
            err.kind(),
            std::io::ErrorKind::ConnectionAborted
              | std::io::ErrorKind::Interrupted
              | std::io::ErrorKind::WouldBlock
          ) => {
            warn!("Transient accept error: {}", err);
            continue;
          }
          Err(err) => return Err(err.into()),
        }
      }
      _ = stop.cancelled() => {
        return Ok(());
      }
    };
    let (io, remote_addr) = accept_result;
    // Concurrency cap: fail fast when full — the permit lives inside the
    // connection task, so it frees up as soon as the connection finishes
    // (including failed TLS handshakes).
    let permit = match connection_permits.as_ref().map(Arc::clone) {
      Some(sem) => match sem.try_acquire_owned() {
        Ok(permit) => Some(permit),
        Err(_) => {
          debug!(
            "connection limit reached, rejecting peer {:?}",
            remote_addr.as_deref().map(|a| a.to_string())
          );
          continue; // drops `io`: the client sees a closed connection
        }
      },
      None => None,
    };
    let router = Arc::clone(&router);
    let trusted = Arc::clone(&trusted);
    let shutdown = stop.clone();
    let conn_tracker = Arc::clone(&tracker);
    #[cfg(feature = "tls")]
    let tls_acceptor = tls_acceptor.clone();
    let svc_tasks = Arc::clone(&tasks);
    let svc_lifecycle = Arc::clone(&lifecycle);
    let error_handler = on_connection_error.clone();
    conn_tracker.spawn(async move {
      // Hold the permit for the whole connection lifetime.
      let _permit = permit;
      // preface is auto-detected), plus WebSocket upgrade support.
      let mut builder =
        hyper_util::server::conn::auto::Builder::new(hyper_util::rt::TokioExecutor::new());
      {
        let h1 = &mut builder.http1();
        h1.timer(TokioTimer::new());
        if let Some(d) = header_read_timeout {
          h1.header_read_timeout(Some(d));
        }
        if let Some(yes) = http1_keep_alive {
          h1.keep_alive(yes);
        }
      }
      {
        let h2 = &mut builder.http2();
        h2.timer(TokioTimer::new());
        #[cfg(feature = "websocket")]
        h2.enable_connect_protocol();
        if let Some((interval, timeout)) = http2_keep_alive {
          h2.keep_alive_interval(Some(interval));
          h2.keep_alive_timeout(timeout);
        }
        if let Some(max) = http2_max_concurrent_streams {
          h2.max_concurrent_streams(Some(max));
        }
      }
      // TLS handshake (feature `tls`): bounded by a handshake timeout and
      // interrupted by shutdown; failures just drop the connection.
      #[cfg(feature = "tls")]
      let io = match (tls_acceptor, io) {
        (Some(acceptor), AcceptedIo::Tcp(tcp)) => {
          let handshake = async {
            let tls_stream = acceptor.accept(tcp).await?;
            debug!(
              "TLS established, alpn: {:?}",
              tls_stream.get_ref().1.alpn_protocol()
            );
            Ok::<_, std::io::Error>(AnyStream::TlsTcp(TokioIo::new(Box::new(tls_stream))))
          };
          tokio::select! {
            _ = shutdown.cancelled() => {
              debug!("TLS handshake cancelled during shutdown");
              return;
            }
            result = tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, handshake) => {
              match result {
                Ok(Ok(stream)) => stream,
                Ok(Err(err)) => {
                  debug!("TLS handshake failed: {}", err);
                  return;
                }
                Err(_) => {
                  debug!("TLS handshake timed out");
                  return;
                }
              }
            }
          }
        }
        (None, other) => accepted_to_served(other),
        #[cfg(unix)]
        (_, other @ AcceptedIo::Unix(_)) => accepted_to_served(other),
      };
      #[cfg(not(feature = "tls"))]
      let io = accepted_to_served(io);
      let conn = builder.serve_connection_with_upgrades(
        io,
        Svc {
          router,
          remote_addr,
          trusted_proxies: Arc::clone(&trusted),
          tasks: Some(svc_tasks),
          body_limit,
          lifecycle: svc_lifecycle,
        },
      );
      tokio::pin!(conn);
      tokio::select! {
        result = &mut conn => {
          if let Err(err) = result {
            log_connection_error(
              err.as_ref(),
              ConnectionPhase::Serving,
              error_handler.as_deref(),
            );
          }
        }
        _ = shutdown.cancelled() => {
          // Stop keep-alive, finish the in-flight request, then exit.
          conn.as_mut().graceful_shutdown();
          if let Err(err) = conn.as_mut().await {
            log_connection_error(
              err.as_ref(),
              ConnectionPhase::Draining,
              error_handler.as_deref(),
            );
          }
        }
      }
    });
  }
}

/// Classifies a connection error as an expected client-side disconnect.
///
/// These are routine with browsers, probes, long-polling and SSE clients:
/// closing the socket mid-request or mid-response is reported by hyper as
/// `IncompleteMessage`, a closed/cancelled channel, an aborted body write,
/// or an underlying reset/broken-pipe IO error.
fn is_benign_connection_error(err: &(dyn std::error::Error + 'static)) -> bool {
  if let Some(hyper_err) = err.downcast_ref::<hyper::Error>()
    && (hyper_err.is_incomplete_message()
      || hyper_err.is_closed()
      || hyper_err.is_canceled()
      || hyper_err.is_timeout()
      || hyper_err.is_shutdown()
      || hyper_err.is_body_write_aborted())
  {
    return true;
  }
  if let Some(io) = err.downcast_ref::<std::io::Error>() {
    return is_benign_io_error(io);
  }
  let mut source = err.source();
  while let Some(cause) = source {
    if let Some(hyper_err) = cause.downcast_ref::<hyper::Error>()
      && (hyper_err.is_incomplete_message()
        || hyper_err.is_closed()
        || hyper_err.is_canceled()
        || hyper_err.is_timeout()
        || hyper_err.is_shutdown()
        || hyper_err.is_body_write_aborted())
    {
      return true;
    }
    if let Some(io) = cause.downcast_ref::<std::io::Error>()
      && is_benign_io_error(io)
    {
      return true;
    }
    source = cause.source();
  }
  false
}

fn is_benign_io_error(io: &std::io::Error) -> bool {
  use std::io::ErrorKind;
  matches!(
    io.kind(),
    ErrorKind::ConnectionReset
      | ErrorKind::ConnectionAborted
      | ErrorKind::BrokenPipe
      | ErrorKind::UnexpectedEof
      | ErrorKind::NotConnected
      | ErrorKind::TimedOut
  )
}

/// Logs a connection error at a level matching its severity, then invokes
/// the optional application observer.
fn log_connection_error(
  err: &(dyn std::error::Error + Send + Sync + 'static),
  phase: ConnectionPhase,
  observer: Option<&ConnectionErrorObserver>,
) {
  if phase == ConnectionPhase::Draining {
    debug!(phase = "draining", error = ?err, "connection closed during drain");
  } else if is_benign_connection_error(err) {
    debug!(phase = "serving", error = ?err, "client disconnected");
  } else {
    warn!(phase = "serving", error = ?err, "connection error");
  }
  if let Some(observer) = observer {
    observer(err, phase);
  }
}

/// Waits for a shutdown signal: Ctrl+C (SIGINT) or SIGTERM on Unix,
/// Ctrl+C elsewhere.
async fn shutdown_signal() {
  #[cfg(unix)]
  {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("failed to install SIGTERM handler");
    tokio::select! {
      _ = tokio::signal::ctrl_c() => {}
      _ = term.recv() => {}
    }
  }
  #[cfg(not(unix))]
  {
    tokio::signal::ctrl_c()
      .await
      .expect("failed to install Ctrl+C handler");
  }
}

#[cfg(test)]
mod tests {
  use super::{Server, parse_trusted_proxies};
  use std::net::IpAddr;

  fn trusted() -> Vec<IpNet> {
    parse_trusted_proxies(["10.0.0.0/8", "127.0.0.1"])
  }

  fn request_with_xff(value: &str) -> hyper::HeaderMap {
    let mut headers = hyper::HeaderMap::new();
    headers.insert("x-forwarded-for", value.parse().unwrap());
    headers
  }

  #[test]
  fn test_request_span_records_method_path_and_request_id() {
    use std::sync::{Arc, Mutex};

    /// (span id, name, initial fields) + post-creation records.
    type CapturedSpans = Vec<(tracing::Id, String, Vec<(String, String)>)>;

    // Captures span creation (name + initial fields) and later `record`
    // calls (e.g. the request id, which is attached after creation).
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Captured>>);

    #[derive(Default)]
    struct Captured {
      spans: CapturedSpans,
      records: Vec<(tracing::Id, String, String)>,
    }

    impl<S> tracing_subscriber::Layer<S> for Capture
    where
      S: tracing::Subscriber,
    {
      fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        id: &tracing::Id,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
      ) {
        struct Visitor(Vec<(String, String)>);
        impl tracing::field::Visit for Visitor {
          fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self
              .0
              .push((field.name().to_string(), format!("{value:?}")));
          }
        }
        let mut visitor = Visitor(Vec::new());
        attrs.record(&mut visitor);
        let mut state = self.0.lock().unwrap();
        state
          .spans
          .push((id.clone(), attrs.metadata().name().to_string(), visitor.0));
      }

      fn on_record(
        &self,
        id: &tracing::Id,
        values: &tracing::span::Record<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
      ) {
        struct Visitor(Vec<(String, String)>);
        impl tracing::field::Visit for Visitor {
          fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self
              .0
              .push((field.name().to_string(), format!("{value:?}")));
          }
        }
        let mut visitor = Visitor(Vec::new());
        values.record(&mut visitor);
        let mut state = self.0.lock().unwrap();
        for (field, value) in visitor.0 {
          state.records.push((id.clone(), field, value));
        }
      }
    }

    let captured = Capture::default();
    use tracing_subscriber::layer::SubscriberExt as _;
    let subscriber = tracing_subscriber::registry().with(captured.clone());
    tracing::subscriber::with_default(subscriber, || {
      let _a = request_span(&hyper::Method::GET, "/users/42", Some("abc-1"));
      let _b = request_span(&hyper::Method::POST, "/login", None);
    });

    let state = captured.0.lock().unwrap();
    assert_eq!(state.spans.len(), 2);
    let (_id0, name0, fields0) = &state.spans[0];
    assert_eq!(name0, "request");
    assert!(fields0.contains(&("http.method".to_string(), "GET".to_string())));
    assert!(fields0.contains(&("http.path".to_string(), "/users/42".to_string())));
    // Incoming request id is part of the span at creation time.
    assert!(fields0.contains(&("http.request_id".to_string(), "abc-1".to_string())));
    // No incoming request id on the second span: the field stays empty.
    assert!(!state.spans[1].2.iter().any(|(f, _)| f == "http.request_id"));
  }

  #[test]
  fn test_request_span_records_completion_fields() {
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<(String, String)>>>);

    impl<S> tracing_subscriber::Layer<S> for Capture
    where
      S: tracing::Subscriber,
    {
      fn on_record(
        &self,
        _id: &tracing::Id,
        values: &tracing::span::Record<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
      ) {
        struct Visitor(Vec<(String, String)>);
        impl tracing::field::Visit for Visitor {
          fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self
              .0
              .push((field.name().to_string(), format!("{value:?}")));
          }
        }
        let mut visitor = Visitor(Vec::new());
        values.record(&mut visitor);
        self.0.lock().unwrap().extend(visitor.0);
      }
    }

    let captured = Capture(Arc::new(Mutex::default()));
    use tracing_subscriber::layer::SubscriberExt as _;
    let subscriber = tracing_subscriber::registry().with(captured.clone());
    tracing::subscriber::with_default(subscriber, || {
      // Mirror dispatch: create the span, then record completion fields
      // while the span is entered.
      let span = request_span(&hyper::Method::GET, "/health", None);
      let _guard = span.enter();
      span.record("http.status", 200);
      span.record("http.duration_ms", 3);
    });

    let fields = captured.0.lock().unwrap().clone();
    assert!(fields.contains(&("http.status".to_string(), "200".to_string())));
    assert!(fields.contains(&("http.duration_ms".to_string(), "3".to_string())));
  }

  #[test]
  fn test_client_ip_direct_peer_without_xff() {
    let peer: IpAddr = "203.0.113.5".parse().unwrap();
    let headers = hyper::HeaderMap::new();
    assert_eq!(resolve_client_ip(peer, &headers, &trusted()), peer);
  }

  #[test]
  fn test_client_ip_untrusted_peer_xff_is_ignored() {
    // Peer is NOT in trusted networks: spoofed XFF must be ignored.
    let peer: IpAddr = "203.0.113.5".parse().unwrap();
    let req = request_with_xff("9.9.9.9");
    assert_eq!(resolve_client_ip(peer, &req, &trusted()), peer);
  }

  #[test]
  fn test_client_ip_trusted_peer_resolves_xff() {
    // Peer 127.0.0.1 is trusted: rightmost untrusted entry wins.
    let peer: IpAddr = "127.0.0.1".parse().unwrap();
    let req = request_with_xff("203.0.113.7, 10.0.0.1");
    assert_eq!(
      resolve_client_ip(peer, &req, &trusted()),
      "203.0.113.7".parse::<IpAddr>().unwrap()
    );
  }

  #[test]
  fn test_client_ip_chain_all_trusted_falls_to_leftmost() {
    let peer: IpAddr = "127.0.0.1".parse().unwrap();
    let req = request_with_xff("10.0.0.1, 10.0.0.2");
    assert_eq!(
      resolve_client_ip(peer, &req, &trusted()),
      "10.0.0.1".parse::<IpAddr>().unwrap()
    );
  }

  #[test]
  fn test_client_ip_untrusted_entry_wins_over_malformed_left() {
    // Rightmost entry is untrusted -> it is the client; the malformed
    // entry further left is never reached.
    let peer: IpAddr = "127.0.0.1".parse().unwrap();
    let req = request_with_xff("not-an-ip, 203.0.113.7");
    assert_eq!(
      resolve_client_ip(peer, &req, &trusted()),
      "203.0.113.7".parse::<IpAddr>().unwrap()
    );
  }

  #[test]
  fn test_client_ip_malformed_rightmost_falls_back_to_peer() {
    let peer: IpAddr = "127.0.0.1".parse().unwrap();
    let req = request_with_xff("garbage");
    assert_eq!(resolve_client_ip(peer, &req, &trusted()), peer);
  }

  #[test]
  fn test_client_ip_empty_trusted_list_never_trusts() {
    let peer: IpAddr = "127.0.0.1".parse().unwrap();
    let req = request_with_xff("9.9.9.9");
    assert_eq!(resolve_client_ip(peer, &req, &[]), peer);
  }

  use super::*;

  #[test]
  fn test_panic_message_extracts_string_payloads() {
    assert_eq!(panic_message(&"static boom"), "static boom");
    assert_eq!(panic_message(&String::from("owned boom")), "owned boom");
    assert_eq!(panic_message(&42_u8), "non-string panic payload");
  }

  #[test]
  fn test_protocol_knobs_default_to_hyper_and_are_recorded() {
    let defaults = Server::bind("127.0.0.1:8080");
    assert_eq!(defaults.http2_keep_alive, None);
    assert_eq!(defaults.http2_max_concurrent_streams, None);
    assert_eq!(defaults.http1_keep_alive, None);

    let tuned = Server::bind("127.0.0.1:8081")
      .http2_keep_alive(Duration::from_secs(30), Duration::from_secs(5))
      .http2_max_concurrent_streams(64)
      .http1_keep_alive(false);
    assert_eq!(
      tuned.http2_keep_alive,
      Some((Duration::from_secs(30), Duration::from_secs(5)))
    );
    assert_eq!(tuned.http2_max_concurrent_streams, Some(64));
    assert_eq!(tuned.http1_keep_alive, Some(false));
  }

  #[test]
  fn test_server_bind() {
    let server = Server::bind("127.0.0.1:8080");
    assert_eq!(server.tcp_addr().unwrap().to_string(), "127.0.0.1:8080");
  }

  #[test]
  fn test_server_bind_different_ports() {
    let server1 = Server::bind("0.0.0.0:3000");
    let server2 = Server::bind("0.0.0.0:8080");
    assert_eq!(server1.tcp_addr().unwrap().port(), 3000);
    assert_eq!(server2.tcp_addr().unwrap().port(), 8080);
  }

  #[test]
  fn test_server_bind_unix() {
    #[cfg(unix)]
    {
      let server = Server::bind_unix("/tmp/desirable-test.sock");
      assert!(server.tcp_addr().is_none());
    }
  }
}
