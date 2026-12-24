//! Testing helpers: run a [`Router`] on an ephemeral port and talk real
//! HTTP to it — no new dependencies, no raw-socket parsing.
//!
//! The module lives behind nothing: it uses machinery the framework already
//! depends on (tokio, hyper, hyper-util), so it costs nothing until used.
//!
//! Two clients share one request surface (`get`, `post`, `request`,
//! `request_with`, `request_stream`, plus an opt-in cookie jar through
//! `cookie_jar`):
//!
//! - [`TestServer`](crate::test::TestServer) runs the real server on an
//!   ephemeral TCP port — use it for raw malformed input
//!   ([`raw_request`](crate::test::raw_request)) and WebSocket upgrades
//!   through `websocket`, `websocket_with`, `websocket_h2`, and
//!   `websocket_h2_with`.
//! - [`TestClient`](crate::test::TestClient) speaks HTTP/1.1 over an
//!   in-process duplex pipe with no socket and no port, through the same
//!   dispatch path the server uses.
//!
//! # Example
//!
//! ```rust
//! # use desirable::{Router, test::TestServer};
//! # #[tokio::main]
//! # async fn main() {
//! let mut app = Router::new();
//! app.get("/hello", |_| async { "hi" });
//!
//! let server = TestServer::spawn(app).await;
//! let res = server.get("/hello").await;
//! assert_eq!(res.status(), hyper::StatusCode::OK);
//! assert_eq!(res.text(), "hi");
//! # server.shutdown().await.unwrap();
//! # }
//! ```
//!
//! # Example: middleware, auth headers, and server configuration
//!
//! ```rust
//! # #[tokio::main]
//! # async fn main() {
//! use desirable::{Middleware, Next, Request, Response, Result, Router, test::TestServer};
//!
//! struct RequireApiKey;
//!
//! #[async_trait::async_trait]
//! impl Middleware for RequireApiKey {
//!   async fn handle(&self, req: Request, next: Next<'_>) -> Result {
//!     if req.header("x-api-key").and_then(|v| v.to_str().ok()) == Some("secret") {
//!       next.run(req).await
//!     } else {
//!       Ok(Response::builder()
//!         .status(hyper::StatusCode::UNAUTHORIZED)
//!         .text("unauthorized")?)
//!     }
//!   }
//! }
//!
//! let mut app = Router::new();
//! app.with(RequireApiKey).get("/api/me", |_| async { "me" });
//!
//! // `spawn_with` configures the Server before it binds.
//! let server = TestServer::spawn_with(app, |s| s.body_limit(64 * 1024)).await;
//!
//! let res = server.get("/api/me").await;
//! assert_eq!(res.status(), hyper::StatusCode::UNAUTHORIZED);
//!
//! // `request_with` sends extra request headers (cookies, auth, ...).
//! let res = server
//!   .request_with("GET", "/api/me", &[("x-api-key", "secret")], None)
//!   .await;
//! assert_eq!(res.status(), hyper::StatusCode::OK);
//! assert_eq!(res.text(), "me");
//!
//! server.shutdown().await.unwrap();
//! # }
//! ```

use crate::Router;
use bytes::Bytes;
#[cfg(feature = "websocket")]
use futures_util::{SinkExt as _, StreamExt as _};
use http_body_util::BodyExt as _;
use hyper_util::rt::TokioIo;
use ipnet::IpNet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
#[cfg(feature = "websocket")]
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

#[cfg(feature = "websocket")]
trait TestWebSocketIo: AsyncRead + AsyncWrite + Unpin + Send {}

#[cfg(feature = "websocket")]
impl<T> TestWebSocketIo for T where T: AsyncRead + AsyncWrite + Unpin + Send {}

#[cfg(feature = "websocket")]
type BoxedTestWebSocketIo = Box<dyn TestWebSocketIo>;

/// A connected WebSocket test client returned by [`TestServer::websocket`].
///
/// The client uses the same `websocket` feature dependencies as the server
/// and supports HTTP/1.1 Upgrade or HTTP/2 extended CONNECT.
#[cfg(feature = "websocket")]
pub struct TestWebSocket {
  inner: tokio_tungstenite::WebSocketStream<BoxedTestWebSocketIo>,
  status: hyper::StatusCode,
  headers: hyper::HeaderMap,
  driver: Option<tokio::task::JoinHandle<Result<(), hyper::Error>>>,
}

#[cfg(feature = "websocket")]
impl Drop for TestWebSocket {
  fn drop(&mut self) {
    if let Some(driver) = &self.driver {
      driver.abort();
    }
  }
}

#[cfg(feature = "websocket")]
impl TestWebSocket {
  /// The handshake response status. HTTP/1.1 uses `101`; HTTP/2 extended
  /// CONNECT uses `200`.
  #[must_use]
  pub fn status(&self) -> hyper::StatusCode {
    self.status
  }

  /// The first handshake response header with the given name.
  #[must_use]
  pub fn header(&self, name: &str) -> Option<&hyper::header::HeaderValue> {
    self.headers.get(name)
  }

  /// The negotiated WebSocket subprotocol, when the server selected one.
  #[must_use]
  pub fn protocol(&self) -> Option<&str> {
    self.header("sec-websocket-protocol")?.to_str().ok()
  }

  /// Sends one WebSocket message.
  pub async fn send(
    &mut self,
    message: crate::websocket::Message,
  ) -> std::result::Result<(), tokio_tungstenite::tungstenite::Error> {
    self.inner.send(message).await
  }

  /// Sends a UTF-8 text message.
  pub async fn send_text(
    &mut self,
    text: impl Into<String>,
  ) -> std::result::Result<(), tokio_tungstenite::tungstenite::Error> {
    self
      .send(crate::websocket::Message::text(text.into()))
      .await
  }

  /// Receives the next message. `None` means the stream ended.
  pub async fn recv(
    &mut self,
  ) -> Option<std::result::Result<crate::websocket::Message, tokio_tungstenite::tungstenite::Error>>
  {
    self.inner.next().await
  }

  /// Initiates a normal client close handshake.
  pub async fn close(&mut self) -> std::result::Result<(), tokio_tungstenite::tungstenite::Error> {
    self.inner.close(None).await
  }

  /// Sends a Close frame with an explicit code and reason.
  pub async fn close_with(
    &mut self,
    code: crate::websocket::CloseCode,
    reason: impl Into<String>,
  ) -> std::result::Result<(), tokio_tungstenite::tungstenite::Error> {
    self
      .send(crate::websocket::Message::Close(Some(
        crate::websocket::CloseFrame {
          code,
          reason: reason.into().into(),
        },
      )))
      .await
  }
}

/// A running server on an ephemeral port, for integration tests.
///
/// Dropping it detaches the server task; prefer [`TestServer::shutdown`]
/// to wait for a clean drain.
pub struct TestServer {
  addr: SocketAddr,
  shutdown: CancellationToken,
  task: tokio::task::JoinHandle<crate::Result<()>>,
  cookies: Mutex<Jar>,
}

impl TestServer {
  /// Spawns `router` on `127.0.0.1:<ephemeral>` and waits until the port
  /// accepts connections.
  pub async fn spawn(router: Router) -> Self {
    Self::spawn_with(router, |server| server).await
  }

  /// Like [`TestServer::spawn`], but lets the test configure the
  /// [`Server`](crate::Server) (body limit, connection cap, ...) before it
  /// starts serving the pre-bound listener.
  pub async fn spawn_with(
    router: Router,
    configure: impl FnOnce(crate::Server) -> crate::Server,
  ) -> Self {
    // Retain the listener from bind through shutdown. A connect probe
    // can occupy a connection permit or trigger middleware-independent IO.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server =
      configure(crate::Server::try_bind(&addr.to_string()).expect("valid listener address"));
    let shutdown = CancellationToken::new();
    let token = shutdown.clone();
    let task =
      tokio::spawn(async move { server.serve_tcp(listener, router, token.cancelled()).await });
    Self {
      addr,
      shutdown,
      task,
      cookies: Mutex::new(Jar::default()),
    }
  }

  /// The address the server is listening on.
  pub fn addr(&self) -> SocketAddr {
    self.addr
  }

  /// Opens a WebSocket over HTTP/1.1 Upgrade.
  ///
  /// Panics when the handshake fails, matching the other test helpers.
  #[cfg(feature = "websocket")]
  pub async fn websocket(&self, path: &str) -> TestWebSocket {
    self.websocket_with(path, &[]).await
  }

  /// Opens a WebSocket over HTTP/1.1 with extra request headers.
  #[cfg(feature = "websocket")]
  pub async fn websocket_with(&self, path: &str, headers: &[(&str, &str)]) -> TestWebSocket {
    let stream = tokio::net::TcpStream::connect(self.addr).await.unwrap();
    let request = websocket_request(&format!("ws://{}{path}", self.addr), headers);
    let (inner, response) =
      tokio_tungstenite::client_async(request, Box::new(stream) as BoxedTestWebSocketIo)
        .await
        .expect("test WebSocket HTTP/1.1 handshake failed");
    TestWebSocket {
      inner,
      status: response.status(),
      headers: response.headers().clone(),
      driver: None,
    }
  }

  /// Opens a WebSocket over HTTP/2 extended CONNECT.
  ///
  /// The handshake response status is `200`, as required for extended
  /// CONNECT. Panics when negotiation or upgrade fails.
  #[cfg(feature = "websocket")]
  pub async fn websocket_h2(&self, path: &str) -> TestWebSocket {
    self.websocket_h2_with(path, &[]).await
  }

  /// Opens an HTTP/2 extended-CONNECT WebSocket with extra request headers.
  #[cfg(feature = "websocket")]
  pub async fn websocket_h2_with(&self, path: &str, headers: &[(&str, &str)]) -> TestWebSocket {
    let stream = tokio::net::TcpStream::connect(self.addr).await.unwrap();
    let (mut sender, connection) = hyper::client::conn::http2::handshake::<_, _, crate::Body>(
      hyper_util::rt::TokioExecutor::new(),
      TokioIo::new(stream),
    )
    .await
    .expect("HTTP/2 test handshake failed");
    let driver = tokio::spawn(connection);
    let mut builder = hyper::Request::builder()
      .method(hyper::Method::CONNECT)
      .version(hyper::Version::HTTP_2)
      .uri(self.url(path))
      .extension(hyper::ext::Protocol::from_static("websocket"))
      .header("sec-websocket-version", "13");
    for (name, value) in headers {
      builder = builder.header(*name, *value);
    }
    let request = builder
      .body(crate::Body::empty())
      .expect("static HTTP/2 WebSocket request cannot fail");
    let mut response = sender.send_request(request).await.unwrap();
    let status = response.status();
    if status != hyper::StatusCode::OK {
      driver.abort();
      panic!("HTTP/2 WebSocket handshake returned {status}");
    }
    let headers = response.headers().clone();
    let upgraded = match hyper::upgrade::on(&mut response).await {
      Ok(upgraded) => upgraded,
      Err(error) => {
        driver.abort();
        panic!("HTTP/2 WebSocket upgrade failed: {error}");
      }
    };
    let inner = tokio_tungstenite::WebSocketStream::from_raw_socket(
      Box::new(TokioIo::new(upgraded)) as BoxedTestWebSocketIo,
      tokio_tungstenite::tungstenite::protocol::Role::Client,
      None,
    )
    .await;
    TestWebSocket {
      inner,
      status,
      headers,
      driver: Some(driver),
    }
  }

  /// Enables the cookie jar: every `Set-Cookie` response header is stored and
  /// replayed as a `Cookie` request header on later requests that do not
  /// carry an explicit `Cookie` header. Off by default. Returns `self`, so
  /// it chains after [`TestServer::spawn`].
  ///
  /// A response removes a cookie by clearing it (an empty value, a
  /// non-positive `Max-Age`, or an `Expires` in the past); `Max-Age` wins
  /// over `Expires` when both are present, and stored cookies whose expiry
  /// passes are dropped lazily. A test client is one origin: only the name,
  /// value, and expiry are kept — `Domain`, `Path`, `Secure`, `HttpOnly`, and
  /// the other attributes are ignored.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::http::header::{HeaderValue, SET_COOKIE};
  /// # use desirable::{Response, Router, test::TestServer};
  /// # #[tokio::main]
  /// # async fn main() {
  /// # let mut app = Router::new();
  /// # app.get("/login", |_| async {
  /// #   let mut response = Response::builder().text("ok").unwrap();
  /// #   response.append_header(SET_COOKIE, HeaderValue::from_static("session=abc; HttpOnly"));
  /// #   response
  /// # });
  /// # app.get("/me", |req: desirable::Request| async move {
  /// #   req.cookie("session")
  /// #     .map(|cookie| cookie.value().to_string())
  /// #     .unwrap_or_default()
  /// # });
  /// let server = TestServer::spawn(app).await.cookie_jar();
  /// server.get("/login").await;
  /// assert_eq!(server.cookie("session").as_deref(), Some("abc"));
  /// assert_eq!(server.get("/me").await.text(), "abc"); // sent automatically
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  #[must_use]
  pub fn cookie_jar(mut self) -> Self {
    self
      .cookies
      .get_mut()
      .expect("cookie jar lock cannot be poisoned before sharing")
      .enabled = true;
    self
  }

  /// The value stored in the cookie jar for `name`, if any.
  pub fn cookie(&self, name: &str) -> Option<String> {
    self
      .cookies
      .lock()
      .expect("cookie jar lock poisoned")
      .get(name)
  }

  /// Drops every cookie stored in the jar.
  pub fn clear_cookies(&self) {
    self
      .cookies
      .lock()
      .expect("cookie jar lock poisoned")
      .entries
      .clear();
  }

  /// Absolute URL for `path` on this server.
  pub fn url(&self, path: &str) -> String {
    format!("http://{}{}", self.addr, path)
  }

  /// Sends a GET and returns the response.
  pub async fn get(&self, path: &str) -> TestResponse {
    self.request("GET", path, None).await
  }

  /// Sends a POST with a body and returns the response.
  pub async fn post(&self, path: &str, body: impl Into<Bytes>) -> TestResponse {
    self.request("POST", path, Some(body.into())).await
  }

  /// Sends a PUT with a body and returns the response.
  pub async fn put(&self, path: &str, body: impl Into<Bytes>) -> TestResponse {
    self.request("PUT", path, Some(body.into())).await
  }

  /// Sends a PATCH with a body and returns the response.
  pub async fn patch(&self, path: &str, body: impl Into<Bytes>) -> TestResponse {
    self.request("PATCH", path, Some(body.into())).await
  }

  /// Sends a bodyless DELETE and returns the response.
  ///
  /// Use [`TestServer::request`] when the endpoint needs a DELETE body.
  pub async fn delete(&self, path: &str) -> TestResponse {
    self.request("DELETE", path, None).await
  }

  /// Sends a bodyless HEAD and returns the response.
  pub async fn head(&self, path: &str) -> TestResponse {
    self.request("HEAD", path, None).await
  }

  /// Sends `method` to `path` with an optional body and returns the
  /// response. Each call opens its own connection (no keep-alive bookkeeping
  /// in tests).
  pub async fn request(&self, method: &str, path: &str, body: Option<Bytes>) -> TestResponse {
    self.request_with(method, path, &[], body).await
  }

  /// Like [`TestServer::request`], but sends extra headers — cookies,
  /// authorization, content types, and so on. When the cookie jar is enabled
  /// and `headers` carries no `Cookie` header, the stored cookies are sent.
  pub async fn request_with(
    &self,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Bytes>,
  ) -> TestResponse {
    let has_body = body.is_some();
    self
      .exchange(
        method,
        path,
        headers,
        crate::Body::full(body.unwrap_or_default()),
        has_body,
      )
      .await
  }

  /// Sends a POST with an `application/x-www-form-urlencoded` body.
  pub async fn post_form(&self, path: &str, body: impl Into<Bytes>) -> TestResponse {
    self
      .request_with(
        "POST",
        path,
        &[("content-type", "application/x-www-form-urlencoded")],
        Some(body.into()),
      )
      .await
  }

  /// Sends `method` with an `application/x-www-form-urlencoded` body.
  pub async fn request_form(
    &self,
    method: &str,
    path: &str,
    body: impl Into<Bytes>,
  ) -> TestResponse {
    self
      .request_with(
        method,
        path,
        &[("content-type", "application/x-www-form-urlencoded")],
        Some(body.into()),
      )
      .await
  }

  /// Sends a POST with a [`MultipartBody`] form and the matching
  /// `Content-Type` header (including its boundary).
  pub async fn post_multipart(&self, path: &str, form: &MultipartBody) -> TestResponse {
    let content_type = form.content_type();
    self
      .request_with(
        "POST",
        path,
        &[("content-type", content_type.as_str())],
        Some(form.body()),
      )
      .await
  }

  /// Sends `method` with a [`MultipartBody`] form.
  pub async fn request_multipart(
    &self,
    method: &str,
    path: &str,
    form: &MultipartBody,
  ) -> TestResponse {
    let content_type = form.content_type();
    self
      .request_with(
        method,
        path,
        &[("content-type", content_type.as_str())],
        Some(form.body()),
      )
      .await
  }

  /// Like [`TestServer::request_with`], but with a streamed request body.
  ///
  /// `body` is written as it is produced: each chunk becomes a chunked
  /// transfer-encoding frame as soon as it is available, with no
  /// `Content-Length`. Build one with [`Body::channel`](crate::Body::channel)
  /// (send from a spawned producer) or [`Body::stream`](crate::Body::stream).
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Body, Request, Router, test::TestServer};
  /// # #[tokio::main]
  /// # async fn main() {
  /// # let path = std::env::temp_dir().join(format!("desirable-doc-stream-{}.txt", std::process::id()));
  /// # let upload_path = path.clone();
  /// let mut app = Router::new();
  /// app.post("/upload", move |mut req: Request| {
  ///   let path = upload_path.clone();
  ///   async move {
  ///     let written = req.save_body_to(&path).await?;
  ///     Ok::<_, desirable::Error>(format!("{written} bytes"))
  ///   }
  /// });
  ///
  /// let server = TestServer::spawn(app).await;
  /// let (sender, body) = Body::channel(4);
  /// tokio::spawn(async move {
  ///   for chunk in ["hello ", "streamed ", "world"] {
  ///     if sender.send(chunk).await.is_err() {
  ///       break;
  ///     }
  ///   }
  /// });
  /// let res = server.request_stream("POST", "/upload", &[], body).await;
  /// # assert_eq!(res.status(), 200u16);
  /// # assert_eq!(res.text(), "20 bytes");
  /// # assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello streamed world");
  /// # std::fs::remove_file(&path).unwrap();
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  pub async fn request_stream(
    &self,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: crate::Body,
  ) -> TestResponse {
    self.exchange(method, path, headers, body, true).await
  }

  async fn exchange(
    &self,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: crate::Body,
    has_body: bool,
  ) -> TestResponse {
    let stream = tokio::net::TcpStream::connect(self.addr).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
      .await
      .expect("test client handshake cannot fail on a fresh connection");
    tokio::spawn(async move {
      let _ = conn.await;
    });
    let req = build_request(
      self.url(path),
      method,
      headers,
      body,
      has_body,
      &self.cookies,
    );
    send_and_collect(&mut sender, req, &self.cookies).await
  }

  /// Triggers graceful shutdown and waits for the server task to finish.
  pub async fn shutdown(self) -> crate::Result<()> {
    self.shutdown.cancel();
    self
      .task
      .await
      .expect("server task must not panic during shutdown")
  }
}

/// An in-memory test client for a [`Router`]: no socket, no port.
///
/// It speaks HTTP/1.1 over an in-process duplex pipe into the same server
/// service the accept loop uses, so requests take the full dispatch path
/// ([`Server`](crate::Server) body limits, extensions, request span, panic
/// containment) without binding anything. Because nothing is bound,
/// [`TestClient::new`] is synchronous and needs no `await`.
///
/// It speaks HTTP/1.1 only and presents the loopback peer `127.0.0.1` (so
/// `Request::client_ip()` resolves and [`TestClient::trusted_proxies`] can
/// mark that peer as a proxy). The server defaults apply — 2 MiB body limit,
/// no trusted proxies — and can be changed per client with
/// [`TestClient::body_limit`], [`TestClient::no_body_limit`], and
/// [`TestClient::trusted_proxies`]. For malformed-request tests or WebSocket
/// upgrades use [`TestServer`]; `TestClient` does not expose the raw
/// connection. Cloning a `TestClient` shares the router, the cookie jar, and
/// the configuration, so one client can be handed to several tasks.
///
/// # Example
///
/// ```rust
/// # use desirable::{Router, test::TestClient};
/// # #[tokio::main]
/// # async fn main() {
/// let mut app = Router::new();
/// app.get("/hello", |_| async { "hi" });
///
/// let client = TestClient::new(app);
/// let res = client.get("/hello").await;
/// assert_eq!(res.status(), 200u16);
/// assert_eq!(res.text(), "hi");
/// # }
/// ```
#[derive(Clone)]
pub struct TestClient {
  router: Arc<Router>,
  cookies: Arc<Mutex<Jar>>,
  peer: Arc<SocketAddr>,
  trusted_proxies: Arc<Vec<IpNet>>,
  body_limit: Option<usize>,
}

impl TestClient {
  /// Creates a client for `router`. Synchronous: there is nothing to bind.
  ///
  /// Defaults: loopback peer `127.0.0.1`, the server's 2 MiB body limit, no
  /// trusted proxies, cookie jar off.
  pub fn new(router: Router) -> Self {
    Self {
      router: Arc::new(router),
      cookies: Arc::new(Mutex::new(Jar::default())),
      peer: Arc::new(SocketAddr::from(([127, 0, 0, 1], 0))),
      trusted_proxies: Arc::new(Vec::new()),
      body_limit: Some(crate::server::DEFAULT_BODY_LIMIT),
    }
  }

  /// Sets the peer address presented to handlers in the in-memory client
  /// (default: `127.0.0.1:0`).
  ///
  /// `Request::client_ip()` and `RateLimit` keyed by IP use this peer unless a
  /// trusted-proxy header overrides it, so tests can exercise distinct-IP
  /// buckets by building one client per peer:
  ///
  /// ```rust
  /// # use desirable::{RateLimit, Request, Router, test::TestClient};
  /// # #[tokio::main]
  /// # async fn main() {
  /// let mut app = Router::new();
  /// app.with(RateLimit::per_second(1)).get("/", |_| async { "ok" });
  /// let first = TestClient::new(app).with_peer("203.0.113.1".parse().unwrap());
  /// # let res = first.get("/").await;
  /// # assert_eq!(res.status(), 200u16);
  /// # }
  /// ```
  ///
  /// # Panics
  ///
  /// Panics if `peer` is an IPv6 link-local address without a scope id; ports
  /// are preserved when present and default to `0`.
  #[must_use]
  pub fn with_peer(mut self, peer: std::net::IpAddr) -> Self {
    self.peer = Arc::new(SocketAddr::new(peer, 0));
    self
  }

  /// Sends a POST with an `application/x-www-form-urlencoded` body.
  ///
  /// The body is the exact bytes supplied; set the content type header with
  /// [`TestClient::request_with`] if the endpoint checks it.
  pub async fn post_form(&self, path: &str, body: impl Into<Bytes>) -> TestResponse {
    self
      .request_with(
        "POST",
        path,
        &[("content-type", "application/x-www-form-urlencoded")],
        Some(body.into()),
      )
      .await
  }

  /// Sends `method` with an `application/x-www-form-urlencoded` body.
  pub async fn request_form(
    &self,
    method: &str,
    path: &str,
    body: impl Into<Bytes>,
  ) -> TestResponse {
    self
      .request_with(
        method,
        path,
        &[("content-type", "application/x-www-form-urlencoded")],
        Some(body.into()),
      )
      .await
  }

  /// Sets the request-body limit the in-memory server path enforces
  /// (default: 2 MiB, the server default).
  #[must_use]
  pub fn body_limit(mut self, max_bytes: usize) -> Self {
    self.body_limit = Some(max_bytes);
    self
  }

  /// Removes the request-body limit for this client.
  #[must_use]
  pub fn no_body_limit(mut self) -> Self {
    self.body_limit = None;
    self
  }

  /// Marks peers matching `proxies` (CIDR networks or bare IP addresses) as
  /// trusted proxies for this client, exactly like
  /// [`Server::trusted_proxies`](crate::Server::trusted_proxies): the
  /// client presents the loopback peer `127.0.0.1`, so `127.0.0.0/8` makes
  /// `X-Forwarded-For`, `X-Forwarded-Proto`, and `X-Forwarded-Host` count.
  ///
  /// # Panics
  ///
  /// Panics on an entry that is neither an IP network nor an IP address
  /// (the same contract as `Server::trusted_proxies`).
  #[must_use]
  pub fn trusted_proxies<I, S>(mut self, proxies: I) -> Self
  where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
  {
    self.trusted_proxies = Arc::new(crate::server::parse_trusted_proxies(proxies));
    self
  }

  /// Enables the cookie jar: every `Set-Cookie` response header is stored and
  /// replayed as a `Cookie` request header on later requests that do not
  /// carry an explicit `Cookie` header. Off by default; see
  /// [`TestServer::cookie_jar`].
  #[must_use]
  pub fn cookie_jar(self) -> Self {
    self
      .cookies
      .lock()
      .expect("cookie jar lock poisoned")
      .enabled = true;
    self
  }

  /// The value stored in the cookie jar for `name`, if any.
  pub fn cookie(&self, name: &str) -> Option<String> {
    self
      .cookies
      .lock()
      .expect("cookie jar lock poisoned")
      .get(name)
  }

  /// Drops every cookie stored in the jar.
  pub fn clear_cookies(&self) {
    self
      .cookies
      .lock()
      .expect("cookie jar lock poisoned")
      .entries
      .clear();
  }

  /// Sends a GET and returns the response.
  pub async fn get(&self, path: &str) -> TestResponse {
    self.request("GET", path, None).await
  }

  /// Sends a POST with a body and returns the response.
  pub async fn post(&self, path: &str, body: impl Into<Bytes>) -> TestResponse {
    self.request("POST", path, Some(body.into())).await
  }

  /// Sends a PUT with a body and returns the response.
  pub async fn put(&self, path: &str, body: impl Into<Bytes>) -> TestResponse {
    self.request("PUT", path, Some(body.into())).await
  }

  /// Sends a PATCH with a body and returns the response.
  pub async fn patch(&self, path: &str, body: impl Into<Bytes>) -> TestResponse {
    self.request("PATCH", path, Some(body.into())).await
  }

  /// Sends a bodyless DELETE and returns the response.
  ///
  /// Use [`TestClient::request`] when the endpoint needs a DELETE body.
  pub async fn delete(&self, path: &str) -> TestResponse {
    self.request("DELETE", path, None).await
  }

  /// Sends a bodyless HEAD and returns the response.
  pub async fn head(&self, path: &str) -> TestResponse {
    self.request("HEAD", path, None).await
  }

  /// Sends `method` to `path` with an optional body and returns the
  /// response. Each call opens its own in-memory connection.
  pub async fn request(&self, method: &str, path: &str, body: Option<Bytes>) -> TestResponse {
    self.request_with(method, path, &[], body).await
  }

  /// Like [`TestClient::request`], but sends extra headers. When the cookie
  /// jar is enabled and `headers` carries no `Cookie` header, the stored
  /// cookies are sent.
  pub async fn request_with(
    &self,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Bytes>,
  ) -> TestResponse {
    let has_body = body.is_some();
    self
      .exchange(
        method,
        path,
        headers,
        crate::Body::full(body.unwrap_or_default()),
        has_body,
      )
      .await
  }

  /// Sends a POST with a [`MultipartBody`] form and the matching
  /// `Content-Type` header (including its boundary).
  pub async fn post_multipart(&self, path: &str, form: &MultipartBody) -> TestResponse {
    let content_type = form.content_type();
    self
      .request_with(
        "POST",
        path,
        &[("content-type", content_type.as_str())],
        Some(form.body()),
      )
      .await
  }

  /// Sends `method` with a [`MultipartBody`] form.
  pub async fn request_multipart(
    &self,
    method: &str,
    path: &str,
    form: &MultipartBody,
  ) -> TestResponse {
    let content_type = form.content_type();
    self
      .request_with(
        method,
        path,
        &[("content-type", content_type.as_str())],
        Some(form.body()),
      )
      .await
  }

  /// Like [`TestClient::request_with`], but with a streamed request body;
  /// see [`TestServer::request_stream`].
  pub async fn request_stream(
    &self,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: crate::Body,
  ) -> TestResponse {
    self.exchange(method, path, headers, body, true).await
  }

  async fn exchange(
    &self,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: crate::Body,
    has_body: bool,
  ) -> TestResponse {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let svc = crate::server::Svc::for_test(
      Arc::clone(&self.router),
      Some(Arc::clone(&self.peer)),
      Arc::clone(&self.trusted_proxies),
      self.body_limit,
    );
    tokio::spawn(async move {
      let builder =
        hyper_util::server::conn::auto::Builder::new(hyper_util::rt::TokioExecutor::new());
      let conn = builder.serve_connection_with_upgrades(TokioIo::new(server_io), svc);
      let _ = conn.await;
    });
    let (mut sender, conn) =
      hyper::client::conn::http1::handshake::<_, crate::Body>(TokioIo::new(client_io))
        .await
        .expect("in-memory client handshake cannot fail on a fresh duplex");
    tokio::spawn(async move {
      let _ = conn.await;
    });
    let req = build_request(
      format!("http://localhost{path}"),
      method,
      headers,
      body,
      has_body,
      &self.cookies,
    );
    send_and_collect(&mut sender, req, &self.cookies).await
  }
}

/// The cookie jar behind [`TestServer::cookie_jar`] and
/// [`TestClient::cookie_jar`]: the first `name=value` pair of every
/// `Set-Cookie` response header, replayed as one `Cookie` request header. A
/// test client is one origin, so `Domain` and `Path` are ignored. Expiry is
/// honored: `Max-Age` wins over `Expires`, a non-positive `Max-Age` or a past
/// `Expires` deletes the cookie, and expired entries are dropped lazily.
#[derive(Default)]
struct Jar {
  enabled: bool,
  entries: Vec<JarEntry>,
}

struct JarEntry {
  name: String,
  value: String,
  /// `None` for a session cookie (no `Max-Age`/`Expires` attribute).
  expires: Option<SystemTime>,
}

impl Jar {
  /// Stores (or deletes) the cookies a response set.
  fn record(&mut self, headers: &hyper::HeaderMap) {
    self.record_at(headers, SystemTime::now());
  }

  fn record_at(&mut self, headers: &hyper::HeaderMap, now: SystemTime) {
    if !self.enabled {
      return;
    }
    for value in headers.get_all(hyper::header::SET_COOKIE) {
      let Ok(text) = value.to_str() else { continue };
      let mut parts = text.split(';');
      let Some((name, value)) = parts.next().and_then(|pair| pair.split_once('=')) else {
        continue;
      };
      let name = name.trim();
      let value = value.trim();
      if name.is_empty() {
        continue;
      }
      // RFC 6265: `Max-Age` wins over `Expires` when both are present.
      let mut max_age: Option<i64> = None;
      let mut expires: Option<SystemTime> = None;
      for attribute in parts {
        let Some((key, val)) = attribute.split_once('=') else {
          continue;
        };
        let key = key.trim();
        let val = val.trim();
        if key.eq_ignore_ascii_case("max-age")
          && let Ok(seconds) = val.parse::<i64>()
        {
          max_age = Some(seconds);
        } else if key.eq_ignore_ascii_case("expires")
          && let Ok(at) = httpdate::parse_http_date(val)
        {
          expires = Some(at);
        }
      }
      let expiry = match max_age {
        Some(seconds) if seconds <= 0 => {
          self.remove(name);
          continue;
        }
        Some(seconds) => now
          .checked_add(Duration::from_secs(seconds.unsigned_abs()))
          .or(expires),
        None => expires,
      };
      if value.is_empty() || expiry.is_some_and(|at| at <= now) {
        self.remove(name);
        continue;
      }
      if let Some(slot) = self.entries.iter_mut().find(|entry| entry.name == name) {
        slot.value = value.to_string();
        slot.expires = expiry;
      } else {
        self.entries.push(JarEntry {
          name: name.to_string(),
          value: value.to_string(),
          expires: expiry,
        });
      }
    }
  }

  fn remove(&mut self, name: &str) {
    self.entries.retain(|entry| entry.name != name);
  }

  fn purge(&mut self, now: SystemTime) {
    self
      .entries
      .retain(|entry| entry.expires.is_none_or(|at| at > now));
  }

  fn header_value(&mut self) -> Option<String> {
    self.header_value_at(SystemTime::now())
  }

  fn header_value_at(&mut self, now: SystemTime) -> Option<String> {
    if !self.enabled {
      return None;
    }
    self.purge(now);
    if self.entries.is_empty() {
      return None;
    }
    let mut header = String::new();
    for (index, entry) in self.entries.iter().enumerate() {
      if index > 0 {
        header.push_str("; ");
      }
      header.push_str(&entry.name);
      header.push('=');
      header.push_str(&entry.value);
    }
    Some(header)
  }

  fn get(&mut self, name: &str) -> Option<String> {
    self.get_at(name, SystemTime::now())
  }

  fn get_at(&mut self, name: &str, now: SystemTime) -> Option<String> {
    self.purge(now);
    self
      .entries
      .iter()
      .find(|entry| entry.name == name)
      .map(|entry| entry.value.clone())
  }
}

/// Builder for a `multipart/form-data` request body in tests.
///
/// Produces a deterministic boundary and body bytes so upload endpoints can be
/// tested without a real browser or curl. Works with either test client via
/// `post_multipart` / `request_multipart`.
///
/// ```rust
/// # #[cfg(feature = "multipart")]
/// # mod demo {
/// # use desirable::{Request, Router, test::TestClient};
/// # use desirable::test::MultipartBody;
/// # #[tokio::main]
/// # async fn main() {
/// let mut app = Router::new();
/// app.post("/upload", |mut req: Request| async move {
///   let mut mp = req.multipart()?;
///   let mut size = 0;
///   while let Some(mut field) = mp.next_field().await? {
///     if field.name() == Some("file") {
///       size = field.bytes().await?.len();
///     }
///   }
///   Ok::<_, desirable::Error>(format!("{size}"))
/// });
/// let client = TestClient::new(app);
/// let form = MultipartBody::new()
///   .text("note", "hello")
///   .file("file", "data.txt", "text/plain", b"content".as_slice());
/// let res = client.post_multipart("/upload", &form).await;
/// # assert_eq!(res.status(), 200u16);
/// # assert_eq!(res.text(), "7");
/// # }
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct MultipartBody {
  boundary: String,
  body: Vec<u8>,
}

impl Default for MultipartBody {
  fn default() -> Self {
    Self::new()
  }
}

impl MultipartBody {
  /// Creates an empty multipart form with a fresh deterministic boundary.
  #[must_use]
  pub fn new() -> Self {
    Self {
      boundary: format!("desirable-test-boundary-{}", std::process::id()),
      body: Vec::new(),
    }
  }

  /// Sets a custom boundary string.
  #[must_use]
  pub fn boundary(mut self, boundary: impl Into<String>) -> Self {
    let boundary = boundary.into();
    assert!(!boundary.is_empty(), "multipart boundary must not be empty");
    self.boundary = boundary;
    self
  }

  /// Adds a plain text form field.
  #[must_use]
  pub fn text(mut self, name: &str, value: impl AsRef<[u8]>) -> Self {
    self.push_part(name, None, None, value.as_ref());
    self
  }

  /// Adds a file field with filename, content type, and bytes.
  #[must_use]
  pub fn file(
    mut self,
    name: &str,
    file_name: &str,
    content_type: &str,
    data: impl AsRef<[u8]>,
  ) -> Self {
    self.push_part(name, Some(file_name), Some(content_type), data.as_ref());
    self
  }

  fn push_part(
    &mut self,
    name: &str,
    file_name: Option<&str>,
    content_type: Option<&str>,
    data: &[u8],
  ) {
    let boundary = self.boundary.as_bytes();
    self.body.extend_from_slice(b"--");
    self.body.extend_from_slice(boundary);
    self
      .body
      .extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
    self.body.extend_from_slice(escape_quoted(name).as_bytes());
    self.body.push(b'"');
    if let Some(file_name) = file_name {
      self.body.extend_from_slice(b"; filename=\"");
      self
        .body
        .extend_from_slice(escape_quoted(file_name).as_bytes());
      self.body.push(b'"');
    }
    self.body.extend_from_slice(b"\r\n");
    if let Some(content_type) = content_type {
      self.body.extend_from_slice(b"Content-Type: ");
      self.body.extend_from_slice(content_type.as_bytes());
      self.body.extend_from_slice(b"\r\n");
    }
    self.body.extend_from_slice(b"\r\n");
    self.body.extend_from_slice(data);
    self.body.extend_from_slice(b"\r\n");
  }

  /// The `Content-Type` header value including the boundary parameter.
  #[must_use]
  pub fn content_type(&self) -> String {
    format!("multipart/form-data; boundary={}", self.boundary)
  }

  /// The encoded body bytes, including the closing boundary.
  #[must_use]
  pub fn body(&self) -> Bytes {
    let mut body = self.body.clone();
    body.extend_from_slice(b"--");
    body.extend_from_slice(self.boundary.as_bytes());
    body.extend_from_slice(b"--\r\n");
    Bytes::from(body)
  }
}

fn escape_quoted(value: &str) -> String {
  value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Builds a test request: method, absolute `url`, caller headers, jar cookies
/// (unless the caller passed a `Cookie` header), and the default
/// `application/octet-stream` content type when a body is present.
fn build_request(
  url: String,
  method: &str,
  headers: &[(&str, &str)],
  body: crate::Body,
  has_body: bool,
  cookies: &Mutex<Jar>,
) -> hyper::Request<crate::Body> {
  let mut builder = hyper::Request::builder()
    .method(method)
    .uri(url)
    .header(hyper::header::CONNECTION, "close");
  for (name, value) in headers {
    builder = builder.header(*name, *value);
  }
  let has_header = |wanted: &str| {
    headers
      .iter()
      .any(|(name, _)| name.eq_ignore_ascii_case(wanted))
  };
  if !has_header("cookie")
    && let Some(cookie) = cookies
      .lock()
      .expect("cookie jar lock poisoned")
      .header_value()
  {
    builder = builder.header(hyper::header::COOKIE, cookie);
  }
  if has_body && !has_header("content-type") {
    builder = builder.header(hyper::header::CONTENT_TYPE, "application/octet-stream");
  }
  builder
    .body(body)
    .expect("static test request cannot fail to build")
}

#[cfg(feature = "websocket")]
fn websocket_request(url: &str, headers: &[(&str, &str)]) -> hyper::Request<()> {
  use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

  let mut request = url
    .into_client_request()
    .expect("static test WebSocket URL cannot fail");
  for (name, value) in headers {
    request.headers_mut().append(
      hyper::header::HeaderName::from_bytes(name.as_bytes())
        .expect("static test WebSocket header name cannot fail"),
      hyper::header::HeaderValue::from_str(value)
        .expect("static test WebSocket header value cannot fail"),
    );
  }
  request
}

/// Sends `req`, collects the response, and records its cookies in the jar.
async fn send_and_collect(
  sender: &mut hyper::client::conn::http1::SendRequest<crate::Body>,
  req: hyper::Request<crate::Body>,
  cookies: &Mutex<Jar>,
) -> TestResponse {
  let res = sender
    .send_request(req)
    .await
    .expect("in-process test server always answers");
  let status = res.status();
  let headers = res.headers().clone();
  let body = res.into_body().collect().await.unwrap().to_bytes();
  cookies
    .lock()
    .expect("cookie jar lock poisoned")
    .record(&headers);
  TestResponse {
    status,
    headers,
    body,
  }
}

/// A response from a [`TestServer`] or [`TestClient`].
pub struct TestResponse {
  status: hyper::StatusCode,
  headers: hyper::HeaderMap,
  body: Bytes,
}

impl TestResponse {
  /// The response status code.
  pub fn status(&self) -> hyper::StatusCode {
    self.status
  }

  /// The first value of the named response header.
  pub fn header(&self, name: &str) -> Option<&hyper::header::HeaderValue> {
    self.headers.get(name)
  }

  /// The first value of the named response header as text, when present and
  /// visible ASCII — the common assertion form without the `HeaderValue`
  /// detour.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Router, test::TestClient};
  /// # #[tokio::main]
  /// # async fn main() {
  /// # let mut app = Router::new();
  /// app.get("/ping", |_| async { "pong" });
  /// let client = TestClient::new(app);
  /// let res = client.get("/ping").await;
  /// assert_eq!(res.header_str("content-type"), Some("text/plain; charset=utf-8"));
  /// # }
  /// ```
  pub fn header_str(&self, name: &str) -> Option<&str> {
    self.header(name)?.to_str().ok()
  }

  /// Every value of the named response header (e.g. multiple `Set-Cookie`).
  pub fn header_all(&self, name: &str) -> Vec<&hyper::header::HeaderValue> {
    self.headers.get_all(name).iter().collect()
  }

  /// The response body.
  pub fn bytes(self) -> Bytes {
    self.body
  }

  /// The response body as UTF-8 (lossy).
  pub fn text(self) -> String {
    String::from_utf8_lossy(&self.body).into_owned()
  }

  /// Deserializes the response body as JSON.
  ///
  /// # Panics
  ///
  /// Panics if the body is not the expected JSON shape — acceptable in a
  /// test assertion.
  pub fn json<T: serde::de::DeserializeOwned>(&self) -> T {
    serde_json::from_slice(&self.body).expect("test response body must be the expected JSON")
  }
}

/// Sends a raw HTTP/1.1 request string over a fresh connection and returns
/// the full response as text — for exercising malformed input, exact header
/// bytes, and other cases a client abstraction would sanitize.
pub async fn raw_request(addr: SocketAddr, request: &str) -> String {
  use tokio::io::{AsyncReadExt, AsyncWriteExt};

  let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
  stream.write_all(request.as_bytes()).await.unwrap();
  let mut buf = Vec::new();
  // Connection: close in the request makes read_to_end terminate.
  stream.read_to_end(&mut buf).await.unwrap();
  String::from_utf8(buf).expect("response is utf-8")
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::Router;

  #[tokio::test]
  async fn test_server_get_roundtrip() {
    let mut app = Router::new();
    app.get("/hello", |_| async { "hi there" });

    let server = TestServer::spawn(app).await;
    let res = server.get("/hello").await;
    assert_eq!(res.status(), hyper::StatusCode::OK);
    assert_eq!(res.text(), "hi there");
    server.shutdown().await.unwrap();
  }

  #[tokio::test]
  async fn test_server_post_body() {
    use serde_json::json;

    let mut app = Router::new();
    app.post("/echo", |mut req: crate::Request| async move {
      let value: serde_json::Value = req.body().await?;
      Ok::<_, crate::Error>(crate::Response::json(value))
    });

    let server = TestServer::spawn(app).await;
    let res = server
      .post("/echo", json!({"msg": "round trip"}).to_string())
      .await;
    assert_eq!(res.status(), hyper::StatusCode::OK);
    assert_eq!(
      res.json::<serde_json::Value>(),
      json!({"msg": "round trip"})
    );
    server.shutdown().await.unwrap();
  }

  #[tokio::test]
  async fn test_server_404() {
    let app = Router::new();
    let server = TestServer::spawn(app).await;
    let res = server.get("/nope").await;
    assert_eq!(res.status(), hyper::StatusCode::NOT_FOUND);
    server.shutdown().await.unwrap();
  }

  #[test]
  fn jar_honors_expires_max_age_precedence_and_purges_expired() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let mut jar = Jar {
      enabled: true,
      entries: Vec::new(),
    };
    let record = |jar: &mut Jar, cookie: &str| {
      let mut headers = hyper::HeaderMap::new();
      headers.insert(hyper::header::SET_COOKIE, cookie.parse().unwrap());
      jar.record_at(&headers, now);
    };
    let past = httpdate::fmt_http_date(now - Duration::from_secs(60));
    let future = httpdate::fmt_http_date(now + Duration::from_secs(3600));

    // A session cookie is stored without an expiry.
    record(&mut jar, "session=abc; Path=/");
    // A past Expires on a fresh cookie deletes instead of storing.
    record(
      &mut jar,
      "theme=dark; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
    );
    assert_eq!(jar.get_at("theme", now), None);
    // A future Expires stores.
    record(&mut jar, &format!("theme=dark; Expires={future}"));
    // Max-Age wins over a conflicting Expires in either direction.
    record(&mut jar, &format!("prefs=ig; Max-Age=30; Expires={past}"));
    record(&mut jar, &format!("early=1; Max-Age=5; Expires={future}"));

    assert_eq!(jar.get_at("session", now).as_deref(), Some("abc"));
    assert_eq!(jar.get_at("theme", now).as_deref(), Some("dark"));
    assert_eq!(jar.get_at("prefs", now).as_deref(), Some("ig"));
    assert_eq!(
      jar.header_value_at(now).as_deref(),
      Some("session=abc; theme=dark; prefs=ig; early=1")
    );

    // Expired entries disappear lazily on the next read.
    assert_eq!(
      jar
        .header_value_at(now + Duration::from_secs(11))
        .as_deref(),
      Some("session=abc; theme=dark; prefs=ig")
    );
    assert_eq!(
      jar
        .header_value_at(now + Duration::from_secs(31))
        .as_deref(),
      Some("session=abc; theme=dark")
    );

    // A past Expires removes a live cookie too.
    record(&mut jar, &format!("theme=; Expires={past}"));
    assert_eq!(jar.get_at("theme", now + Duration::from_secs(31)), None);
    // A non-positive Max-Age likewise.
    record(&mut jar, "session=gone; Max-Age=-1");
    assert_eq!(jar.get_at("session", now + Duration::from_secs(31)), None);
  }
}
