use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::ffi::OsString;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use bytes::{Buf, Bytes};
use foldhash::fast::FixedState;
use http_body::Body as _;
use hyper::http::Extensions;
use rand::Rng as _;
use tracing::debug;

use crate::error::{invalid_param, missing_param};
use crate::{HyperRequest, Params, Result};

/// Extension carrying the resolved client IP (see
/// [`Request::client_ip`](Request::client_ip)).
#[derive(Debug, Clone, Copy)]
pub struct ClientIp(pub IpAddr);

/// Shared listener lifecycle signals. Cloning `CancellationToken` touches its
/// internal handle counter under a lock, so requests share one `Arc` instead.
pub(crate) struct ServerLifecycle {
  pub(crate) shutdown: tokio_util::sync::CancellationToken,
  pub(crate) ready: tokio_util::sync::CancellationToken,
}

impl ServerLifecycle {
  pub(crate) fn new(
    shutdown: tokio_util::sync::CancellationToken,
    ready: tokio_util::sync::CancellationToken,
  ) -> Self {
    Self { shutdown, ready }
  }
}

/// Internal server state attached to every request from a running listener.
///
/// Keeping these values in one extension avoids four hash-map inserts on the
/// hot path. Public extensions such as [`ClientIp`] and
/// [`BodyLimitValue`](crate::middleware::body_limit::BodyLimitValue) remain
/// separate for compatibility.
#[derive(Clone)]
pub(crate) struct ServerContext {
  pub(crate) lifecycle: Arc<ServerLifecycle>,
  pub(crate) trusted_peer: bool,
  pub(crate) tasks: Option<Arc<crate::task::TaskScope>>,
}

impl ServerContext {
  pub(crate) fn new(
    lifecycle: Arc<ServerLifecycle>,
    trusted_peer: bool,
    tasks: Option<Arc<crate::task::TaskScope>>,
  ) -> Self {
    Self {
      lifecycle,
      trusted_peer,
      tasks,
    }
  }
}

/// Extension carrying the matched router prefix length for fallback
/// handlers, so root/fallback static services can resolve paths relative to
/// the prefixed router.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RouterPrefixLen(pub(crate) usize);

/// Extension carrying a router's typed state map, chained to any outer layer
/// already on the request (a parent router's, when nested). Read by
/// [`Request::state`].
#[derive(Clone)]
pub(crate) struct StateLayer {
  pub(crate) states: Arc<StateMap>,
  pub(crate) outer: Option<Arc<StateLayer>>,
}

pub(crate) type StateMap = HashMap<TypeId, Arc<dyn Any + Send + Sync>, FixedState>;

impl StateLayer {
  pub(crate) fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
    let mut layer = Some(self);
    while let Some(current) = layer {
      if let Some(value) = current.states.get(&TypeId::of::<T>()) {
        return Arc::clone(value).downcast::<T>().ok();
      }
      layer = current.outer.as_deref();
    }
    None
  }
}

/// The HTTP request type for the desirable framework.
///
/// Contains the underlying hyper request, route parameters, and remote address.
/// Provides ergonomic accessors for common request data.
///
/// # Example
///
/// ```rust
/// use desirable::{Request, Result};
///
/// async fn handler(req: Request) -> Result {
///   let method = req.method();
///   let path = req.path();
///   let user_id: i32 = req.param("id")?;
///   Ok(format!("Hello {} at {}", user_id, path).into())
/// }
/// ```
#[derive(Debug)]
pub struct Request {
  /// The underlying hyper request
  inner: HyperRequest,
  /// Named path captures. See [`Self::params`] for nesting and shadowing.
  params: Params,
  /// The remote socket address of the client
  remote_addr: Option<Arc<SocketAddr>>,
}

impl Request {
  /// Creates a new Request with the given hyper request and remote address.
  ///
  /// # Arguments
  ///
  /// * `request` - The underlying hyper request
  /// * `remote_addr` - The client's socket address, if available
  pub fn new(request: HyperRequest, remote_addr: Option<Arc<SocketAddr>>) -> Self {
    Self {
      inner: request,
      params: Params::new(),
      remote_addr,
    }
  }

  pub(crate) fn server_context(&self) -> Option<&ServerContext> {
    self.inner.extensions().get::<ServerContext>()
  }

  /// Returns a reference to the HTTP method.
  pub fn method(&self) -> &hyper::Method {
    self.inner.method()
  }

  /// Returns a reference to the URI.
  pub fn uri(&self) -> &hyper::Uri {
    self.inner.uri()
  }

  /// Returns the path component of the URI.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::Request;
  /// # fn handler(req: Request) {
  /// let path = req.path(); // "/users/123"
  /// # let _ = path;
  /// # }
  /// ```
  pub fn path(&self) -> &str {
    self.inner.uri().path()
  }

  /// Selects a concrete response media type from `offers` using every Accept field.
  ///
  /// The return value borrows the original offer, including its parameters.
  /// An absent header accepts the first valid offer. Empty or invalid fields
  /// alone, no offers or no acceptable match return `None`. Wildcards and
  /// quality weights belong in Accept, not in offers.
  ///
  /// More specific matching ranges override less specific ones. Equally
  /// specific ranges for an offer use the lowest weight. Invalid weights
  /// count as zero. Equal effective weights keep server offer order.
  /// Media types and charset values match case-insensitively. Other
  /// parameter values are case-sensitive. Invalid offers are skipped.
  ///
  /// ```
  /// use desirable::Request;
  /// fn select(req: &Request) -> Option<&'static str> {
  ///   req.preferred_media_type(&["application/json", "text/html; charset=utf-8"])
  /// }
  /// ```
  ///
  /// Call [`Response::vary`](crate::Response::vary) on all affected responses,
  /// including any 406 chosen by the application.
  #[must_use]
  pub fn preferred_media_type<'a>(&self, offers: &[&'a str]) -> Option<&'a str> {
    crate::media::preferred(self.inner.headers(), offers)
  }

  /// Returns a reference to the route parameters.
  ///
  /// Includes `:param` captures from enclosing [`Router::nest`](crate::Router::nest)
  /// mount prefixes; a route parameter overrides a mount parameter of the
  /// same name.
  pub fn params(&self) -> &Params {
    &self.params
  }

  /// Returns a reference to the request extensions.
  ///
  /// Extensions can be used to share data between middleware and handlers.
  pub fn extensions(&self) -> &Extensions {
    self.inner.extensions()
  }

  /// Returns a mutable reference to the request extensions.
  ///
  /// Extensions can be used to share data between middleware and handlers.
  pub fn extensions_mut(&mut self) -> &mut Extensions {
    self.inner.extensions_mut()
  }

  pub(crate) fn params_mut(&mut self) -> &mut Params {
    &mut self.params
  }

  pub(crate) fn remote_addr_mut(&mut self) -> &mut Option<Arc<SocketAddr>> {
    &mut self.remote_addr
  }

  /// Borrows the underlying hyper request.
  pub fn hyper(&self) -> &HyperRequest {
    &self.inner
  }

  /// Mutably borrows the underlying hyper request.
  pub fn hyper_mut(&mut self) -> &mut HyperRequest {
    &mut self.inner
  }

  /// Splits the request into its underlying hyper request, route parameters,
  /// and remote socket address.
  pub fn into_parts(self) -> (HyperRequest, Params, Option<Arc<SocketAddr>>) {
    (self.inner, self.params, self.remote_addr)
  }

  /// Returns the remote socket address of the client.
  pub fn remote_addr(&self) -> Option<&SocketAddr> {
    self.remote_addr.as_deref()
  }

  /// Deserializes the request body as JSON into type `T`.
  ///
  /// Reads the body (honoring the body limit) and parses it with
  /// `serde_json`. Each request body can be consumed once; use
  /// [`Request::bytes`] for the raw payload, [`Request::form`] for
  /// `application/x-www-form-urlencoded`, or [`Request::multipart`] for
  /// `multipart/form-data` instead.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Result};
  /// #[derive(serde::Deserialize)]
  /// struct User {
  ///   name: String,
  ///   email: String,
  /// }
  ///
  /// async fn create_user(mut req: Request) -> Result {
  ///   let user: User = req.json().await?;
  ///   Ok(format!("Created {}", user.name).into())
  /// }
  /// ```
  pub async fn json<T>(&mut self) -> Result<T>
  where
    T: serde::de::DeserializeOwned + Send + Sync + 'static,
  {
    let inner = self.hyper_mut();
    let bytes = Self::collect_body_limited(inner).await?;
    let payload: T = serde_json::from_reader(bytes.reader()).map_err(crate::error::Error::Json)?;
    Ok(payload)
  }

  /// Collects the request body, honoring a [`BodyLimitValue`] extension when
  /// the [`crate::BodyLimit`] middleware is installed.
  ///
  /// Exceeding the limit yields `Error::BodyTooLarge` (HTTP 413).
  async fn collect_body_limited(
    req: &mut HyperRequest,
  ) -> std::result::Result<Bytes, crate::Error> {
    use http_body_util::BodyExt as _;

    let limit = effective_body_limit(req);
    let body = req.body_mut();
    let collected = match limit {
      Some(max) => match http_body_util::Limited::new(body, max).collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(err) => {
          if err
            .downcast_ref::<http_body_util::LengthLimitError>()
            .is_some()
          {
            // The connection is about to close with most of the body
            // unread; drain what's left (bounded) so the kernel doesn't
            // reset it and destroy the 413 before the client reads it.
            crate::server::drain_unread_body(req).await;
            return Err(crate::Error::BodyTooLarge);
          }
          return Err(crate::Error::Any(anyhow::anyhow!(
            "failed to read request body: {err}"
          )));
        }
      },
      None => body
        .collect()
        .await
        .map_err(crate::Error::Hyper)?
        .to_bytes(),
    };
    Ok(collected)
  }

  /// Returns the request body as a stream of chunks, honoring the
  /// body limit (server default or [`crate::BodyLimit`]) — exceeding it
  /// yields [`crate::Error::BodyTooLarge`] (413).
  ///
  /// Use this to handle large uploads without buffering them into memory:
  /// write each chunk to disk, pipe it to object storage, or hash it while
  /// it arrives. The stream borrows the request, so keep `req` alive while
  /// consuming it. Consume it before other body reads — the body can only
  /// be read once. Exceeding the limit discards a bounded suffix so the
  /// resulting `413` can be delivered without resetting the connection.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Response, Result};
  /// # use tokio::io::AsyncWriteExt as _;
  /// async fn upload(mut req: Request) -> Result {
  ///   use futures_core::Stream as _;
  ///   let mut file = tokio::fs::File::create("/tmp/upload.bin").await?;
  ///   let mut stream = std::pin::pin!(req.body_stream());
  ///   while let Some(chunk) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
  ///     file.write_all(&chunk?).await?;
  ///   }
  ///   Ok(Response::builder().text("saved")?)
  /// }
  /// ```
  pub fn body_stream(&mut self) -> RequestBodyStream<'_> {
    let limit = effective_body_limit(&self.inner);
    RequestBodyStream {
      body: self.inner.body_mut(),
      limit,
      read: 0,
      drain_bytes: 0,
      drain_deadline: None,
      finished: false,
    }
  }

  /// Streams the request body straight to a file at `path` and returns the
  /// number of bytes written — the memory cost is one chunk, regardless of
  /// upload size.
  ///
  /// The body limit (server default or [`crate::BodyLimit`]) still applies:
  /// exceeding it aborts with [`crate::Error::BodyTooLarge`] (413).
  ///
  /// The destination is committed atomically. Data is written to a unique
  /// sibling temporary file, flushed, and renamed only after the complete
  /// body succeeds. A read, limit, write, flush, or rename failure leaves an
  /// existing destination unchanged. Cancellation removes the temporary file
  /// on a best-effort basis.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Response, Result};
  /// async fn upload(mut req: Request) -> Result {
  ///   let written = req.save_body_to("/tmp/upload.bin").await?;
  ///   Ok(Response::builder().text(format!("{written} bytes saved"))?)
  /// }
  /// ```
  pub async fn save_body_to(&mut self, path: impl AsRef<std::path::Path>) -> Result<u64> {
    use tokio::io::AsyncWriteExt as _;

    let mut upload = AtomicUpload::create(path.as_ref()).await?;
    let mut stream = std::pin::pin!(self.body_stream());
    let mut written = 0u64;
    loop {
      let chunk =
        std::future::poll_fn(|cx| futures_core::stream::Stream::poll_next(stream.as_mut(), cx))
          .await;
      match chunk {
        Some(Ok(chunk)) => {
          upload.file_mut().write_all(&chunk).await?;
          written += chunk.len() as u64;
        }
        Some(Err(err)) => return Err(err),
        None => break,
      }
    }
    upload.commit().await?;
    Ok(written)
  }

  /// Parses the request as `multipart/form-data` (feature `multipart`) and
  /// returns an iterator over its fields. Parsing is streaming: file fields
  /// can be consumed chunk by chunk via
  /// [`MultipartField::chunk`](crate::multipart::MultipartField::chunk)
  /// without buffering the upload in memory.
  ///
  /// The body limit still applies — an oversized upload aborts with 413
  /// mid-parse. Call this at most once per request (the body is consumed).
  ///
  /// # Errors
  ///
  /// Returns [`crate::Error::UnsupportedMediaType`] (415) when the request
  /// is not `multipart/form-data`, and [`crate::Error::Multipart`] (400) for
  /// malformed multipart bodies (e.g. a missing boundary).
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Response, Result};
  /// use tokio::io::AsyncWriteExt as _;
  ///
  /// async fn upload(mut req: Request) -> Result {
  ///   let mut mp = req.multipart()?;
  ///   while let Some(mut field) = mp.next_field().await? {
  ///     if let Some(filename) = field.file_name().map(str::to_string) {
  ///       let mut file = tokio::fs::File::create(filename).await?;
  ///       while let Some(chunk) = field.chunk().await? {
  ///         file.write_all(&chunk).await?;
  ///       }
  ///     }
  ///   }
  ///   Ok(Response::builder().text("uploaded")?)
  /// }
  /// ```
  #[cfg(feature = "multipart")]
  pub fn multipart(&mut self) -> Result<crate::multipart::Multipart<'_>> {
    let content_type = self
      .inner
      .headers()
      .get(hyper::header::CONTENT_TYPE)
      .and_then(|v| v.to_str().ok())
      .unwrap_or_default()
      .to_string();
    if !content_type.starts_with("multipart/form-data") {
      return Err(crate::Error::UnsupportedMediaType);
    }
    let limit = effective_body_limit(&self.inner);
    let stream = RequestBodyStream {
      body: self.inner.body_mut(),
      limit,
      read: 0,
      drain_bytes: 0,
      drain_deadline: None,
      finished: false,
    };
    let boundary = multer::parse_boundary(content_type)
      .map_err(|err| crate::Error::Multipart(crate::multipart::MultipartError::new(err)))?;
    Ok(crate::multipart::Multipart {
      inner: multer::Multipart::new(stream, boundary),
    })
  }

  /// Parses the query string into type `T`.
  ///
  /// # Type Parameters
  ///
  /// * `T` - A type that implements `serde::DeserializeOwned`
  ///
  /// # Returns
  ///
  /// `Ok(Some(T))` if a query string exists and parsing succeeds,
  /// `Ok(None)` if no query string exists,
  /// or an error if parsing fails
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Result};
  /// #[derive(serde::Deserialize)]
  /// struct Pagination {
  ///   page: u32,
  ///   limit: u32,
  /// }
  ///
  /// async fn list_items(mut req: Request) -> Result {
  ///   if let Some(pagination) = req.query::<Pagination>()? {
  ///     // Use pagination.page and pagination.limit
  ///     let _ = (pagination.page, pagination.limit);
  ///   }
  ///   Ok("ok".into())
  /// }
  /// ```
  pub fn query<T>(&self) -> Result<Option<T>>
  where
    T: serde::de::DeserializeOwned,
  {
    if let Some(query) = self.uri().query() {
      let result =
        serde_urlencoded::from_str::<T>(query).map_err(crate::error::Error::Urlencoded)?;
      Ok(Some(result))
    } else {
      Ok(None)
    }
  }

  /// Parses the query string into type `T`, requiring a query string to be
  /// present.
  ///
  /// Unlike [`Request::query`], a request without a query string is rejected
  /// with [`crate::Error::MissingParam`] (`400 Bad Request`) instead of
  /// returning `Ok(None)`. Use this when the query parameters are mandatory;
  /// parse failures from an invalid query also map to `400`.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Result};
  /// #[derive(serde::Deserialize)]
  /// struct Search {
  ///   q: String,
  /// }
  ///
  /// async fn search(req: Request) -> Result {
  ///   let query: Search = req.query_required()?;
  ///   Ok(format!("query={}", query.q).into())
  /// }
  /// ```
  pub fn query_required<T>(&self) -> Result<T>
  where
    T: serde::de::DeserializeOwned,
  {
    match self.uri().query() {
      Some(query) => {
        serde_urlencoded::from_str::<T>(query).map_err(crate::error::Error::Urlencoded)
      }
      None => Err(missing_param("query")),
    }
  }

  /// Retrieves a path parameter and parses it into type `T`.
  ///
  /// # Type Parameters
  ///
  /// * `T` - A type that implements `FromStr`
  ///
  /// # Arguments
  ///
  /// * `param` - The name of the parameter to retrieve
  ///
  /// # Returns
  ///
  /// The parsed parameter value, or an error if the parameter is missing or invalid
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Result};
  /// // Route: /users/:id
  /// async fn get_user(mut req: Request) -> Result {
  ///   let id: i32 = req.param("id")?;
  ///   Ok(format!("User {}", id).into())
  /// }
  /// ```
  pub fn param<T>(&self, param: &str) -> Result<T>
  where
    T: std::str::FromStr,
    <T as std::str::FromStr>::Err: std::error::Error,
  {
    match self.params.find(param) {
      Some(param) => param
        .parse()
        .map_err(|e| invalid_param(param, std::any::type_name::<T>(), e)),
      None => Err(missing_param(param)),
    }
  }

  /// Retrieves a path parameter as a `String` without requiring a type annotation.
  ///
  /// This is a convenience method for the common case of extracting string parameters.
  ///
  /// # Arguments
  ///
  /// * `name` - The name of the parameter to retrieve
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Result};
  /// // Route: /files/:filename
  /// async fn get_file(req: Request) -> Result {
  ///   let filename = req.param_str("filename")?;
  ///   // No ::<String> turbofish needed
  ///   Ok(format!("File: {}", filename).into())
  /// }
  /// ```
  pub fn param_str(&self, name: &str) -> Result<String> {
    self.param::<String>(name)
  }

  /// Parses the query string into type `T`, returning `T::default()` when
  /// no query string is present.
  ///
  /// Unlike [`Request::query`], this method never returns `None`.
  ///
  /// # Type Parameters
  ///
  /// * `T` - A type that implements `serde::DeserializeOwned` and `Default`
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Result};
  /// #[derive(serde::Deserialize, Default)]
  /// struct Pagination {
  ///   page: u32,  // defaults to 0
  ///   limit: u32, // defaults to 0
  /// }
  ///
  /// async fn list_items(req: Request) -> Result {
  ///   let pagination = req.query_or_default::<Pagination>()?;
  ///   // Always has a value — no Option handling needed
  ///   Ok(format!("page {}", pagination.page).into())
  /// }
  /// ```
  pub fn query_or_default<T>(&self) -> Result<T>
  where
    T: serde::de::DeserializeOwned + Default,
  {
    if let Some(query) = self.uri().query() {
      Ok(serde_urlencoded::from_str::<T>(query)?)
    } else {
      Ok(T::default())
    }
  }

  /// Reads the raw request body as [`Bytes`], honoring the body limit.
  ///
  /// Unlike [`Request::json`], this does not parse JSON: it returns the exact
  /// bytes sent by the client. The body limit — server default or
  /// [`BodyLimit`](crate::BodyLimit) — applies; exceeding it yields
  /// [`crate::Error::BodyTooLarge`] (`413`).
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Response};
  /// async fn upload(mut req: Request) -> desirable::Result {
  ///   let bytes = req.bytes().await?;
  ///   Ok(Response::builder().text(format!("{} bytes", bytes.len()))?)
  /// }
  /// ```
  pub async fn bytes(&mut self) -> Result<Bytes> {
    let inner = self.hyper_mut();
    Self::collect_body_limited(inner).await
  }

  /// Deserializes an `application/x-www-form-urlencoded` request body into type `T`.
  ///
  /// Reads the full body and parses it with `serde_urlencoded`. Intended for
  /// HTML form submissions (`<form method="post">` without `enctype`).
  ///
  /// # Type Parameters
  ///
  /// * `T` - A type that implements `serde::DeserializeOwned`
  ///
  /// # Errors
  ///
  /// Returns an error if the body cannot be read or does not deserialize
  /// into `T`. The Content-Type header is not strictly validated; the body
  /// is always parsed as urlencoded.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Result};
  /// #[derive(serde::Deserialize)]
  /// struct Login {
  ///   username: String,
  ///   password: String,
  /// }
  ///
  /// async fn login(mut req: Request) -> Result {
  ///   let form: Login = req.form().await?;
  ///   Ok(format!("Hi {}", form.username).into())
  /// }
  /// ```
  pub async fn form<T>(&mut self) -> Result<T>
  where
    T: serde::de::DeserializeOwned,
  {
    let inner = self.hyper_mut();
    let bytes = Self::collect_body_limited(inner).await?;
    let payload = serde_urlencoded::from_bytes(&bytes).map_err(crate::error::Error::Urlencoded)?;
    Ok(payload)
  }

  /// Reads an `application/x-www-form-urlencoded` request body into ordered
  /// `(name, value)` pairs, preserving duplicate keys and their order.
  ///
  /// Unlike [`Request::form`], which deserializes into a type (structs or maps
  /// collapse duplicate keys), this returns every field as it appeared. Use it
  /// for signature verification (for example Alipay/WeChat callbacks) where
  /// duplicate or repeated `sign` fields must be inspected or rejected rather
  /// than silently overwritten.
  ///
  /// The body limit — server default or [`BodyLimit`](crate::BodyLimit) —
  /// applies. Decoding is permissive in the same way as HTML form parsing:
  /// `+` becomes a space and percent escapes are decoded as UTF-8 with
  /// replacement for invalid sequences.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Result};
  /// async fn callback(mut req: Request) -> Result {
  ///   let pairs = req.form_pairs().await?;
  ///   if pairs.iter().filter(|(k, _)| k == "sign").count() != 1 {
  ///     return Err(desirable::Error::with_status(
  ///       desirable::http::StatusCode::BAD_REQUEST,
  ///       "invalid sign field",
  ///     ));
  ///   }
  ///   Ok("ok".into())
  /// }
  /// ```
  pub async fn form_pairs(&mut self) -> Result<Vec<(String, String)>> {
    let inner = self.hyper_mut();
    let bytes = Self::collect_body_limited(inner).await?;
    let pairs: Vec<(String, String)> =
      serde_urlencoded::from_bytes(&bytes).map_err(crate::error::Error::Urlencoded)?;
    Ok(pairs)
  }

  /// Returns the first value of the given request header.
  ///
  /// # Arguments
  ///
  /// * `name` - The header name (case-insensitive per HTTP semantics)
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::Request;
  /// # fn handler(req: Request) {
  /// let auth = req.header("Authorization");
  /// # let _ = auth;
  /// # }
  /// ```
  pub fn header(&self, name: &str) -> Option<&hyper::header::HeaderValue> {
    self.inner.headers().get(name)
  }

  /// Returns the first value of a header when it is valid visible ASCII.
  ///
  /// This is the borrowing string view of [`Request::header`] and mirrors
  /// [`TestResponse::header_str`](crate::test::TestResponse::header_str).
  ///
  /// ```rust
  /// # use desirable::{Request, Router, test::TestClient};
  /// # #[tokio::main]
  /// # async fn main() {
  /// # let mut app = Router::new();
  /// app.get("/", |req: Request| async move {
  ///   req.header_str("x-language").unwrap_or("en").to_string()
  /// });
  /// # let client = TestClient::new(app);
  /// # let res = client
  /// #   .request_with("GET", "/", &[("x-language", "zh")], None)
  /// #   .await;
  /// # assert_eq!(res.text(), "zh");
  /// # }
  /// ```
  pub fn header_str(&self, name: &str) -> Option<&str> {
    self.header(name)?.to_str().ok()
  }

  /// Returns the cookie with the given name from the request's `Cookie` header.
  ///
  /// Names are compared with a zero-allocation scan; only the matching
  /// cookie is parsed, so the cost does not grow with the number of cookies
  /// the client sends.
  ///
  /// # Arguments
  ///
  /// * `name` - The cookie name
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::Request;
  /// # fn handler(req: Request) {
  /// if let Some(theme) = req.cookie("theme") {
  ///   println!("theme = {}", theme.value());
  /// }
  /// # }
  /// ```
  pub fn cookie(&self, name: &str) -> Option<cookie::Cookie<'static>> {
    let header = self.inner.headers().get(hyper::header::COOKIE)?;
    cookie_from_header(header, name)
  }

  /// Returns the resolved client IP.
  ///
  /// When the server was configured with
  /// [`Server::trusted_proxies`](crate::Server::trusted_proxies) and the
  /// request came through a trusted proxy carrying `X-Forwarded-For`, this
  /// is the first non-trusted address of the chain. Otherwise it is the
  /// immediate peer address.
  pub fn client_ip(&self) -> Option<std::net::IpAddr> {
    if let Some(client) = self.inner.extensions().get::<ClientIp>() {
      return Some(client.0);
    }
    Some(self.remote_addr.as_deref()?.ip())
  }

  /// Whether the immediate peer is a trusted proxy (marked by the server when
  /// the peer matches [`Server::trusted_proxies`](crate::Server::trusted_proxies)).
  fn via_trusted_proxy(&self) -> bool {
    self
      .server_context()
      .is_some_and(|context| context.trusted_peer)
  }

  /// Returns the request's URL scheme: `"http"` or `"https"`.
  ///
  /// `X-Forwarded-Proto` is honored only when the immediate peer is a trusted
  /// proxy (see [`Server::trusted_proxies`](crate::Server::trusted_proxies));
  /// the first (leftmost) comma-separated value wins, and only `http` or
  /// `https` (case-insensitive) are accepted — anything else falls through.
  /// A direct client's header is ignored. Without a forwarded scheme, an
  /// absolute-form request URI's scheme is used if present, else `"http"`.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Router, test::TestServer};
  /// # #[tokio::main]
  /// # async fn main() {
  /// # let mut app = Router::new();
  /// app.get("/whoami", |req: Request| async move { req.scheme() });
  /// # let server = TestServer::spawn(app).await;
  /// # assert_eq!(server.get("/whoami").await.text(), "http");
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  pub fn scheme(&self) -> &'static str {
    if self.via_trusted_proxy()
      && let Some(proto) = first_header_token(self, "x-forwarded-proto")
    {
      if proto.eq_ignore_ascii_case("https") {
        return "https";
      }
      if proto.eq_ignore_ascii_case("http") {
        return "http";
      }
    }
    if self
      .uri()
      .scheme_str()
      .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https"))
    {
      "https"
    } else {
      "http"
    }
  }

  /// Returns the request's host (`host[:port]`).
  ///
  /// `X-Forwarded-Host` is honored only when the immediate peer is a trusted
  /// proxy; the first (leftmost) comma-separated value wins. Otherwise this
  /// is the `Host` header, then the request URI's authority.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Router, test::TestServer};
  /// # #[tokio::main]
  /// # async fn main() {
  /// # let mut app = Router::new();
  /// app.get("/host", |req: Request| async move {
  ///   req.host().unwrap_or("unknown").to_string()
  /// });
  /// # let server = TestServer::spawn(app).await;
  /// # let host = server.get("/host").await.text();
  /// # assert!(host.starts_with("127.0.0.1:"), "got: {host}");
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  pub fn host(&self) -> Option<&str> {
    if self.via_trusted_proxy()
      && let Some(host) = first_header_token(self, "x-forwarded-host")
    {
      return Some(host);
    }
    first_header_token(self, hyper::header::HOST.as_str())
      .or_else(|| self.uri().authority().map(|authority| authority.as_str()))
  }

  /// Returns the token from an `Authorization: Bearer <token>` header.
  ///
  /// The scheme is matched case-insensitively and the token is trimmed;
  /// `None` when the header is absent, uses another scheme, or the token is
  /// empty. Parsing only — validating the token is the handler's job.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Router, test::TestServer};
  /// # #[tokio::main]
  /// # async fn main() {
  /// # let mut app = Router::new();
  /// app.get("/me", |req: Request| async move {
  ///   match req.bearer_token() {
  ///     Some("secret") => "welcome".to_string(),
  ///     _ => "denied".to_string(),
  ///   }
  /// });
  /// # let server = TestServer::spawn(app).await;
  /// # assert_eq!(server.get("/me").await.text(), "denied");
  /// # let res = server
  /// #   .request_with("GET", "/me", &[("authorization", "Bearer secret")], None)
  /// #   .await;
  /// # assert_eq!(res.text(), "welcome");
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  pub fn bearer_token(&self) -> Option<&str> {
    let (scheme, token) = authorization_parts(self)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
      return None;
    }
    let token = token.trim();
    (!token.is_empty()).then_some(token)
  }

  /// Returns the `(username, password)` pair from an
  /// `Authorization: Basic <base64>` header.
  ///
  /// The scheme is matched case-insensitively; the credentials are decoded as
  /// standard base64 (padded or unpadded) UTF-8 and split at the first `:`,
  /// so an empty password is allowed (`user:` yields `("user", "")`). Returns
  /// `None` when the header is absent, uses another scheme, fails to decode,
  /// or has no `:`. Parsing only — policy stays in middleware.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Router, test::TestServer};
  /// # #[tokio::main]
  /// # async fn main() {
  /// # let mut app = Router::new();
  /// app.get("/whoami", |req: Request| async move {
  ///   let (user, _password) = req.basic_auth().unwrap_or_default();
  ///   format!("user={user}")
  /// });
  /// # let server = TestServer::spawn(app).await;
  /// # // base64("alice:secret")
  /// # let res = server
  /// #   .request_with(
  /// #     "GET",
  /// #     "/whoami",
  /// #     &[("authorization", "Basic YWxpY2U6c2VjcmV0")],
  /// #     None,
  /// #   )
  /// #   .await;
  /// # assert_eq!(res.text(), "user=alice");
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  pub fn basic_auth(&self) -> Option<(String, String)> {
    let (scheme, credentials) = authorization_parts(self)?;
    if !scheme.eq_ignore_ascii_case("basic") {
      return None;
    }
    let decoded = decode_base64(credentials.trim())?;
    let decoded = String::from_utf8(decoded).ok()?;
    let (user, password) = decoded.split_once(':')?;
    Some((user.to_string(), password.to_string()))
  }

  /// Returns the server's drain token, when the request is being served by a
  /// [`Server`](crate::Server).
  ///
  /// The token is cancelled once the server starts draining: the accept
  /// loop has stopped and in-flight connections are told to finish.
  /// Long-polling and SSE handlers can `tokio::select!` on it to return
  /// promptly instead of waiting for the client to disconnect or for the
  /// drain timeout to expire.
  ///
  /// With a [`Server::drain_notice`](crate::Server::drain_notice), draining
  /// starts only after the notice — see [`Request::is_ready`] for the signal
  /// that flips first.
  ///
  /// `None` only for requests constructed manually outside a running server.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Router};
  /// # #[tokio::main]
  /// # async fn main() {
  /// # let mut app = Router::new();
  /// # async fn wait_for_event() -> &'static str {
  /// #   "event"
  /// # }
  /// app.get("/api/events", |req: Request| async move {
  ///   let shutdown = req.shutdown().expect("served by Server");
  ///   tokio::select! {
  ///     _ = shutdown.cancelled() => Ok::<_, desirable::Error>(desirable::Response::body("")?),
  ///     _ = wait_for_event() => Ok::<_, desirable::Error>(desirable::Response::body("event")?),
  ///   }
  /// });
  /// # }
  /// ```
  pub fn shutdown(&self) -> Option<tokio_util::sync::CancellationToken> {
    self
      .server_context()
      .map(|context| context.lifecycle.shutdown.clone())
  }

  /// Returns `false` once the server should stop receiving traffic.
  ///
  /// Readiness flips when the shutdown sequence starts — before the
  /// listener closes. With a [`Server::drain_notice`](crate::Server::drain_notice)
  /// the server keeps serving in between, so load balancers observing
  /// `503` responses stop routing while in-flight work completes.
  ///
  /// `true` for requests constructed manually outside a running server.
  /// [`Health::ready`](crate::Health::ready) wraps this check as an endpoint.
  pub fn is_ready(&self) -> bool {
    self
      .server_context()
      .is_none_or(|context| !context.lifecycle.ready.is_cancelled())
  }

  /// Returns the shared application state of type `T`, set via
  /// [`Router::with_state`](crate::Router::with_state).
  ///
  /// State resolves by type: several `with_state` calls with different types
  /// coexist on one router, and each is looked up by the `T` requested here.
  /// Inside a [`Router::nest`](crate::Router::nest)ed router the child's
  /// value wins for the same type while the parent's other types stay
  /// visible. Use [`Request::require_state`] when missing state should become
  /// the standard internal 500 through `?`.
  ///
  /// # Type Parameters
  ///
  /// * `T` - The concrete state type (must match a type passed to
  ///   `with_state`)
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Result};
  /// # struct DbPool;
  /// # impl DbPool {
  /// #   async fn query(&self, sql: &str) -> std::result::Result<&'static str, desirable::Error> {
  /// #     let _ = sql;
  /// #     Ok("rows")
  /// #   }
  /// # }
  /// # async fn handler(req: Request) -> Result {
  /// let db = req.state::<DbPool>().ok_or_else(|| desirable::error_msg("missing DbPool"))?;
  /// db.query("select 1").await?;
  /// # Ok("".into())
  /// # }
  /// ```
  pub fn state<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
    self
      .inner
      .extensions()
      .get::<StateLayer>()
      .and_then(StateLayer::get::<T>)
  }

  /// Returns shared application state of type `T`, or an internal 500 error.
  ///
  /// This is the `?`-friendly form of [`Request::state`]. The error keeps the
  /// Rust type name in its diagnostic `Display` text for server logs, while
  /// [`Error::public_message`](crate::Error::public_message) and the default
  /// renderer still return the generic internal error body.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Result, Router, test::TestClient};
  /// # struct AppState(u32);
  /// # #[tokio::main]
  /// # async fn main() {
  /// # let mut app = Router::new();
  /// app.set_state(AppState(7)).get("/", |req: Request| async move {
  ///   let state = req.require_state::<AppState>()?;
  ///   Ok::<_, desirable::Error>(state.0.to_string())
  /// });
  /// # let client = TestClient::new(app);
  /// # assert_eq!(client.get("/").await.text(), "7");
  /// # }
  /// ```
  pub fn require_state<T: Send + Sync + 'static>(&self) -> Result<Arc<T>> {
    self.state::<T>().ok_or_else(|| crate::Error::Message {
      msg: format!("missing application state: {}", std::any::type_name::<T>()),
    })
  }

  /// Returns the request ID installed by an earlier
  /// [`RequestId`](crate::RequestId) middleware.
  ///
  /// The value is `None` when that middleware has not run or when a manually
  /// constructed request has no [`RequestIdValue`](crate::RequestIdValue).
  ///
  /// ```rust
  /// # use desirable::{Request, RequestId, Router, test::TestClient};
  /// # #[tokio::main]
  /// # async fn main() {
  /// # let mut app = Router::new();
  /// app.with(RequestId).get("/", |req: Request| async move {
  ///   req.request_id().unwrap_or("none").to_string()
  /// });
  /// # let client = TestClient::new(app);
  /// # let res = client
  /// #   .request_with("GET", "/", &[("x-request-id", "req-42")], None)
  /// #   .await;
  /// # assert_eq!(res.text(), "req-42");
  /// # }
  /// ```
  pub fn request_id(&self) -> Option<&str> {
    self
      .extensions()
      .get::<crate::middleware::RequestIdValue>()
      .map(|id| id.0.as_str())
  }

  /// Returns the request's session, loaded by the
  /// [`SessionLayer`](crate::SessionLayer) middleware.
  ///
  /// The returned [`SessionHandle`](crate::SessionHandle) exposes session
  /// methods directly; modifications are persisted via `Set-Cookie`
  /// automatically when the response returns — and only when the session was
  /// actually modified.
  ///
  /// When [`SessionLayer`](crate::SessionLayer) is not installed, returns a
  /// detached session whose changes are discarded (a debug-level log notes
  /// it).
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Result};
  /// # async fn handler(req: Request) -> Result {
  /// req.session().insert("user_id", 42)?;
  /// let uid: Option<i32> = req.session().get("user_id")?;
  /// # let _ = uid;
  /// # Ok("".into())
  /// # }
  /// ```
  pub fn session(&self) -> crate::middleware::session::SessionHandle {
    use crate::middleware::session::SessionHandle;
    use crate::session::{Session, SessionData};

    if let Some(handle) = self.inner.extensions().get::<SessionHandle>() {
      handle.clone()
    } else {
      debug!("SessionLayer is not installed; session changes will be discarded");
      SessionHandle::new(Session::new(SessionData::new()))
    }
  }
}

/// Effective body limit for a request: an explicit [`BodyLimit`](crate::BodyLimit)
/// middleware value wins over the server-level default.
fn effective_body_limit(req: &HyperRequest) -> Option<usize> {
  use crate::middleware::body_limit::{BodyLimitOverride, BodyLimitValue, ServerBodyLimitValue};
  req
    .extensions()
    .get::<BodyLimitValue>()
    .map(|l| l.0)
    .or_else(|| req.extensions().get::<BodyLimitOverride>().map(|l| l.0))
    .or_else(|| req.extensions().get::<ServerBodyLimitValue>().map(|l| l.0))
}

/// Splits an `Authorization` header value into its scheme and the rest.
fn authorization_parts(req: &Request) -> Option<(&str, &str)> {
  let value = req
    .header(hyper::header::AUTHORIZATION.as_str())?
    .to_str()
    .ok()?;
  value.split_once(' ')
}

/// The first comma-separated token of a request header, trimmed; `None` when
/// the header is absent, not visible ASCII, or the token is empty.
fn first_header_token<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
  req
    .header(name)?
    .to_str()
    .ok()?
    .split(',')
    .next()
    .map(str::trim)
    .filter(|value| !value.is_empty())
}

/// Decodes standard base64 credentials, accepting padded or unpadded input.
fn decode_base64(input: &str) -> Option<Vec<u8>> {
  use base64::Engine as _;
  base64::engine::general_purpose::STANDARD
    .decode(input)
    .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(input))
    .ok()
}

impl From<HyperRequest> for Request {
  fn from(request: HyperRequest) -> Self {
    Request::new(request, None)
  }
}

/// The request body as a stream of chunks.
///
/// Returned by [`Request::body_stream`](Request::body_stream); yields
/// `Bytes` chunks and enforces the configured body limit (yielding
/// [`crate::Error::BodyTooLarge`] when exceeded). The type borrows the
/// request, so it must not outlive it.
pub struct RequestBodyStream<'a> {
  body: &'a mut hyper::body::Incoming,
  limit: Option<usize>,
  read: u64,
  drain_bytes: usize,
  drain_deadline: Option<Pin<Box<tokio::time::Sleep>>>,
  finished: bool,
}

impl futures_core::Stream for RequestBodyStream<'_> {
  type Item = std::result::Result<Bytes, crate::Error>;

  fn poll_next(
    self: Pin<&mut Self>,
    cx: &mut std::task::Context<'_>,
  ) -> std::task::Poll<Option<Self::Item>> {
    let this = self.get_mut();
    loop {
      if this.finished {
        return std::task::Poll::Ready(None);
      }
      if let Some(deadline) = this.drain_deadline.as_mut() {
        let done = poll_oversized_drain(this.body, &mut this.drain_bytes, deadline, cx);
        if done.is_ready() {
          this.finished = true;
          this.drain_deadline = None;
          return std::task::Poll::Ready(Some(Err(crate::Error::BodyTooLarge)));
        }
        return std::task::Poll::Pending;
      }

      let frame = match std::task::ready!(Pin::new(&mut *this.body).poll_frame(cx)) {
        None => return std::task::Poll::Ready(None),
        Some(Err(err)) => {
          return std::task::Poll::Ready(Some(Err(crate::Error::Hyper(err))));
        }
        Some(Ok(frame)) => frame,
      };
      // Data frames carry chunks; skip any trailer frame and keep polling.
      let Some(chunk) = frame.data_ref().cloned() else {
        continue;
      };
      this.read += chunk.len() as u64;
      if let Some(limit) = this.limit
        && this.read > limit as u64
      {
        this.drain_bytes = 0;
        this.drain_deadline = Some(Box::pin(tokio::time::sleep(
          crate::server::OVERSIZED_DRAIN_TIMEOUT,
        )));
        continue;
      }
      return std::task::Poll::Ready(Some(Ok(chunk)));
    }
  }
}

fn poll_oversized_drain(
  body: &mut hyper::body::Incoming,
  discarded: &mut usize,
  deadline: &mut Pin<Box<tokio::time::Sleep>>,
  cx: &mut std::task::Context<'_>,
) -> std::task::Poll<()> {
  loop {
    if deadline.as_mut().poll(cx).is_ready() {
      return std::task::Poll::Ready(());
    }
    match Pin::new(&mut *body).poll_frame(cx) {
      std::task::Poll::Ready(Some(Ok(frame))) => {
        if let Some(data) = frame.data_ref() {
          *discarded = discarded.saturating_add(data.len());
          if *discarded >= crate::server::OVERSIZED_DRAIN_CAP {
            return std::task::Poll::Ready(());
          }
        }
      }
      std::task::Poll::Ready(Some(Err(_))) | std::task::Poll::Ready(None) => {
        return std::task::Poll::Ready(());
      }
      std::task::Poll::Pending => return std::task::Poll::Pending,
    }
  }
}

struct AtomicUpload {
  file: Option<tokio::fs::File>,
  temporary: PathBuf,
  destination: PathBuf,
  committed: bool,
}

impl AtomicUpload {
  async fn create(destination: &Path) -> Result<Self> {
    let parent = destination
      .parent()
      .filter(|parent| !parent.as_os_str().is_empty())
      .unwrap_or_else(|| Path::new("."));
    let name = destination.file_name().ok_or_else(|| {
      std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "upload destination must name a file",
      )
    })?;

    for _ in 0..16 {
      let mut nonce = [0u8; 8];
      rand::rng().fill_bytes(&mut nonce);
      let mut temporary_name = OsString::from(".");
      temporary_name.push(name);
      temporary_name.push(format!(
        ".desirable-{}-{:016x}.tmp",
        std::process::id(),
        u64::from_le_bytes(nonce)
      ));
      let temporary = parent.join(temporary_name);
      match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .await
      {
        Ok(file) => {
          return Ok(Self {
            file: Some(file),
            temporary,
            destination: destination.to_owned(),
            committed: false,
          });
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
        Err(err) => return Err(err.into()),
      }
    }

    Err(
      std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate an upload temporary file",
      )
      .into(),
    )
  }

  fn file_mut(&mut self) -> &mut tokio::fs::File {
    self
      .file
      .as_mut()
      .expect("atomic upload file is present before commit")
  }

  async fn commit(mut self) -> Result<()> {
    use tokio::io::AsyncWriteExt as _;

    let mut file = self
      .file
      .take()
      .expect("atomic upload file is present before commit");
    file.flush().await?;
    drop(file);
    tokio::fs::rename(&self.temporary, &self.destination).await?;
    self.committed = true;
    Ok(())
  }
}

impl Drop for AtomicUpload {
  fn drop(&mut self) {
    drop(self.file.take());
    if !self.committed {
      let _ = std::fs::remove_file(&self.temporary);
    }
  }
}

/// Finds `name` in a raw `Cookie` header value and parses only the matching
/// cookie. Name comparison is a zero-allocation scan, so cost does not grow
/// with the number of cookies the client sends.
fn cookie_from_header(
  header: &hyper::header::HeaderValue,
  name: &str,
) -> Option<cookie::Cookie<'static>> {
  let header = header.to_str().ok()?;
  header
    .split(';')
    .filter(|part| {
      let part = part.trim();
      match part.split_once('=') {
        Some((part_name, _)) => part_name.trim() == name,
        // A bare token (no `=`) is its own name.
        None => part == name,
      }
    })
    .find_map(|part| cookie::Cookie::parse(part.trim()).ok())
    .map(cookie::Cookie::into_owned)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn cookie_header(value: &'static str) -> hyper::header::HeaderValue {
    hyper::header::HeaderValue::from_static(value)
  }

  #[test]
  fn test_cookie_finds_match_among_many() {
    let header = cookie_header("theme=dark; session=abc123; consent=1");
    let found = cookie_from_header(&header, "session").unwrap();
    assert_eq!(found.name(), "session");
    assert_eq!(found.value(), "abc123");
  }

  #[test]
  fn test_cookie_value_may_contain_equals() {
    // Base64 padding in the value must not be truncated at the first `=`.
    let header = cookie_header("session=abc=; theme=dark");
    let found = cookie_from_header(&header, "session").unwrap();
    assert_eq!(found.value(), "abc=");
  }

  #[test]
  fn test_cookie_name_is_not_prefix_matched() {
    let header = cookie_header("sessionx=1; session=2");
    assert_eq!(cookie_from_header(&header, "session").unwrap().value(), "2");
    assert_eq!(
      cookie_from_header(&header, "sessionx").unwrap().value(),
      "1"
    );
  }

  #[test]
  fn test_cookie_missing_returns_none() {
    let header = cookie_header("theme=dark; consent=1");
    assert!(cookie_from_header(&header, "session").is_none());
    assert!(cookie_from_header(&cookie_header(""), "session").is_none());
  }

  #[test]
  fn test_cookie_whitespace_tolerant() {
    // Semicolon-separated parts are trimmed before the name scan. The
    // matched part is handed to the cookie crate unchanged, so its own
    // whitespace handling (spaces around `=` are tolerated) is preserved.
    let header = cookie_header("theme=dark;\t session=spaced ");
    let found = cookie_from_header(&header, "session").unwrap();
    assert_eq!(found.value(), "spaced");
    let spaced = cookie_header("session = spaced");
    assert_eq!(
      cookie_from_header(&spaced, "session").unwrap().value(),
      "spaced"
    );
  }

  #[test]
  fn test_cookie_unparseable_parts_are_skipped() {
    // Parts whose name does not match are never parsed; the scan continues
    // past them (here, a name with a space that some clients send).
    let header = cookie_header("a b=c; session=ok");
    assert_eq!(
      cookie_from_header(&header, "session").unwrap().value(),
      "ok"
    );
  }

  #[test]
  fn test_cookie_duplicate_names_first_wins() {
    let header = cookie_header("session=first; session=second");
    assert_eq!(
      cookie_from_header(&header, "session").unwrap().value(),
      "first"
    );
  }
}
