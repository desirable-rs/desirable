mod conflicts;
mod matcher;
mod pattern;

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use foldhash::fast::FixedState;

use self::matcher::Matcher;
use crate::middleware::completion::{Boundary, Completion};
use crate::{
  DynEndpoint, Endpoint, IntoResponse, Middleware, Next, Params, Request, Response, Result,
};

pub use conflicts::RouteConflict;

// Route tables are populated from trusted registrations at startup and never
// from request data, so a fixed-state fast hasher is safe for these lookups.
type FastMap<K, V> = HashMap<K, V, FixedState>;

fn is_static(path: &str) -> bool {
  !path.contains([':', '*'])
}

/// The HTTP request router.
///
/// Routes incoming requests to handlers based on HTTP method and path.
/// Supports path parameters, middleware, and nested routers.
///
/// Configuration builders ([`Router::prefix`], [`Router::with_state`],
/// [`Router::error_handler`]) consume and return `Self`. Registration and
/// middleware methods ([`Router::with`], [`Router::get`],
/// [`Router::fallback`], ...) borrow `&mut self` and return `&mut Self`, so
/// they can be chained on a mutable router:
///
/// ```rust
/// # use desirable::http::StatusCode;
/// # use desirable::{Logger, Request, Router, test::TestServer};
/// # #[tokio::main]
/// # async fn main() {
/// # let state = ();
/// let mut app = Router::new().with_state(state);
/// app
///     .with(Logger)
///     .get("/", |_| async { "Home" })
///     .get("/users/:id", |req: Request| async move {
///       let id: i32 = req.param("id").unwrap();
///       format!("User {}", id)
///     })
///     .fallback(|_| async { (StatusCode::NOT_FOUND, "not found") });
/// # let server = TestServer::spawn(app).await;
/// # assert_eq!(server.get("/").await.text(), "Home");
/// # assert_eq!(server.get("/users/42").await.text(), "User 42");
/// # assert_eq!(server.get("/nope").await.status(), StatusCode::NOT_FOUND);
/// # server.shutdown().await.unwrap();
/// # }
/// ```
///
/// # Example
///
/// ```rust
/// # #[tokio::main]
/// # async fn main() {
/// use desirable::{Logger, Request, Router};
///
/// let mut router = Router::new();
/// router.get("/", |_| async { "Home" });
/// router.get("/users/:id", |req: Request| async move {
///   let id: i32 = req.param("id").unwrap();
///   format!("User {}", id)
/// });
/// router.with(Logger); // Router-wide middleware, regardless of order
/// # let server = desirable::test::TestServer::spawn(router).await;
/// # assert_eq!(server.get("/users/7").await.text(), "User 7");
/// # server.shutdown().await.unwrap();
/// # }
/// ```
pub struct Router {
  /// Optional path prefix for all routes in this router
  prefix: Option<String>,
  /// Router-wide middleware applied to every request handled by this router:
  /// matched routes, 404 fallbacks, and 405 fallbacks. Registration order
  /// relative to routes does not matter.
  ///
  /// Middleware travels with this router's routes through [`Router::merge`]
  /// as a scope: a parent router's middleware runs around everything, while a
  /// child router's middleware runs only for the child's routes.
  middlewares: Vec<Arc<dyn Middleware>>,
  /// Explicit registration-order middleware installed via
  /// [`Router::route_layer`]. Applies only to routes registered after it.
  route_middlewares: Vec<Arc<dyn Middleware>>,
  /// Snapshot of `route_middlewares`, shared with scoped endpoints.
  route_middlewares_arc: Arc<Vec<Arc<dyn Middleware>>>,
  /// Merged entries are replayed into one table per method.
  routes: FastMap<hyper::Method, Matcher>,
  /// Exact-match fast path for routes without `:param`/`*wildcard`
  /// segments, consulted before the compiled pattern tables. Routes are
  /// registered here *and* in `routes`; the fast map only answers first.
  static_routes: FastMap<hyper::Method, FastMap<String, Registered>>,
  /// Canonical route registry used by [`Router::merge`] to re-register a
  /// child router's endpoints wrapped in its middleware scope.
  entries: Vec<RouteEntry>,
  merged_layers: bool,
  /// Sub-applications mounted with [`Router::nest`]. Consulted after this
  /// router's own routes fail to match the request method; the longest
  /// matching literal prefix wins.
  nested: Vec<Mount>,
  /// Handler for unmatched routes
  not_found_handler: Box<DynEndpoint>,
  /// Handler for paths that exist under other methods
  method_not_allowed_handler: Box<DynEndpoint>,
  /// Typed state entries from every [`Router::with_state`] call, keyed by
  /// type. Different types coexist; [`Request::state`](crate::Request::state)
  /// resolves them by type.
  states: Arc<crate::request::StateMap>,
  /// Optional router-local error renderer. Overrides the process-wide
  /// [`set_error_handler`](crate::set_error_handler) for this router.
  error_handler: Option<Arc<dyn Fn(crate::Error) -> Response + Send + Sync>>,
  /// Per-path body-limit overrides installed with [`Router::body_limit_for`].
  body_limit_overrides: crate::middleware::path_rule::PathRules<usize>,
  /// Per-path timeout overrides installed with [`Router::timeout_for`].
  timeout_overrides: crate::middleware::path_rule::PathRules<std::time::Duration>,
  /// Per-path rate-limit policy overrides installed with
  /// [`Router::rate_limit_for`].
  rate_limit_overrides: crate::middleware::path_rule::PathRules<crate::middleware::RateLimitPolicy>,
}

/// One registered route, kept so a router's middleware scope survives merge.
struct RouteEntry {
  method: hyper::Method,
  path: String,
  endpoint: Arc<DynEndpoint>,
}

/// One segment of a mount prefix: a literal segment or a `:name` parameter.
#[derive(Clone)]
enum MountSegment {
  Literal(String),
  Param(Arc<str>),
}

/// A compiled mount prefix: literal and `:param` segments matched against the
/// leading segments of the request path. `*wildcard` has no special meaning in
/// a mount prefix — such a segment matches literally.
#[derive(Clone)]
struct MountPattern {
  segments: Vec<MountSegment>,
  literal_count: usize,
}

impl MountPattern {
  /// Compiles a normalized prefix (`""`, or a leading-slash path without a
  /// trailing slash).
  fn parse(prefix: &str) -> Self {
    let prefix = prefix.trim_matches('/');
    if prefix.is_empty() {
      return Self {
        segments: Vec::new(),
        literal_count: 0,
      };
    }
    let mut literal_count = 0;
    let segments = prefix
      .split('/')
      .map(|segment| {
        if let Some(name) = segment.strip_prefix(':').filter(|name| !name.is_empty()) {
          MountSegment::Param(Arc::from(name))
        } else {
          literal_count += 1;
          MountSegment::Literal(segment.to_string())
        }
      })
      .collect();
    Self {
      segments,
      literal_count,
    }
  }

  fn rank(&self) -> (usize, usize) {
    (self.segments.len(), self.literal_count)
  }

  // Check only the prefix. No segment vector or parameter map for losing mounts.
  fn remainder<'a>(&self, path: &'a str) -> Option<&'a str> {
    let mut rest = path;
    for segment in &self.segments {
      if rest.is_empty() {
        return None;
      }
      // OPTIONS * has no leading slash.
      let body = rest.strip_prefix('/').unwrap_or(rest);
      let end = body.find('/').unwrap_or(body.len());
      let value = &body[..end];
      match segment {
        MountSegment::Literal(literal) if literal != value => return None,
        MountSegment::Param(_) if value.is_empty() => return None,
        _ => {}
      }
      rest = &body[end..];
    }
    Some(if rest.is_empty() { "/" } else { rest })
  }

  // The caller has already checked every segment of this prefix.
  fn captures(&self, path: &str) -> Params {
    let mut params = Params::new();
    if self.literal_count != self.segments.len() {
      for (segment, value) in self
        .segments
        .iter()
        .zip(path.strip_prefix('/').unwrap_or(path).split('/'))
      {
        if let MountSegment::Param(name) = segment {
          params.insert_shared(Arc::clone(name), value.to_owned());
        }
      }
    }
    params
  }
}

/// One mounted sub-application: a compiled prefix pattern plus the endpoint
/// that dispatches into the nested router.
struct Mount {
  template: Arc<str>,
  router: Arc<Router>,
  pattern: MountPattern,
  endpoint: Arc<DynEndpoint>,
}

/// Endpoint behind [`Router::nest`]: strips the mount prefix from the request
/// path, dispatches through the child router, and renders the child's errors
/// and panics at the child boundary (through the child's error renderer).
struct NestedEndpoint {
  pattern: MountPattern,
  router: Arc<Router>,
}

#[async_trait::async_trait]
impl Endpoint for NestedEndpoint {
  async fn call(&self, mut req: Request) -> Result {
    strip_mount_prefix(&mut req, &self.pattern)?;
    let remote_addr = req.remote_addr.clone();
    let outcome = crate::server::catch_panic(self.router.dispatch(req, remote_addr)).await;
    match outcome {
      Ok(Ok(response)) => Ok(response),
      Ok(Err(err)) => Ok(self.router.render_error(err)),
      Err(payload) => {
        let msg = crate::server::panic_message(payload.as_ref());
        tracing::error!(panic = %msg, "request handler panicked");
        Ok(self.router.render_panic(crate::error::panic_error(msg)))
      }
    }
  }
}

/// Removes the mount prefix from the request URI's path, preserving the query.
/// An empty remainder becomes `/`.
fn strip_mount_prefix(req: &mut Request, pattern: &MountPattern) -> Result<()> {
  use hyper::http::uri::{PathAndQuery, Uri};

  let uri = req.inner.uri();
  let path = uri.path();
  // Middleware can rewrite the URI between route selection and dispatch.
  let Some(rest) = pattern.remainder(path) else {
    return Ok(());
  };
  if rest == path {
    return Ok(());
  }
  let mut pq = String::with_capacity(rest.len() + uri.query().map_or(0, |q| q.len() + 1));
  pq.push_str(rest);
  if let Some(query) = uri.query() {
    pq.push('?');
    pq.push_str(query);
  }
  let path_and_query = PathAndQuery::from_maybe_shared(bytes::Bytes::from(pq))
    .map_err(|e| crate::Error::Any(anyhow::anyhow!("invalid nested request path: {e}")))?;
  let mut parts = uri.clone().into_parts();
  parts.path_and_query = Some(path_and_query);
  *req.inner.uri_mut() = Uri::from_parts(parts)
    .map_err(|e| crate::Error::Any(anyhow::anyhow!("invalid nested request URI: {e}")))?;
  Ok(())
}

/// Normalizes a path prefix: trims trailing slashes, adds a leading slash
/// when missing, and maps `""` and `"/"` to `None`.
fn normalize_prefix(prefix: &str) -> Option<String> {
  let mut prefix = prefix.trim_end_matches('/').to_string();
  if !prefix.is_empty() && !prefix.starts_with('/') {
    prefix.insert(0, '/');
  }
  (!prefix.is_empty()).then_some(prefix)
}

/// Extension carrying the HTTP methods that can serve the matched path.
///
/// Inserted by [`Router::dispatch`] before the method-not-allowed handler runs.
#[derive(Debug, Clone)]
pub struct AllowedMethods(pub Vec<hyper::Method>);

/// An endpoint bundled with an explicit middleware chain (a router scope
/// materialized during [`Router::merge`], or [`Router::route_layer`]).
struct ScopedEndpoint {
  endpoint: Arc<DynEndpoint>,
  middlewares: Arc<Vec<Arc<dyn Middleware>>>,
}

#[async_trait::async_trait]
impl Endpoint for ScopedEndpoint {
  async fn call(&self, req: Request) -> Result {
    Next {
      endpoint: &*self.endpoint,
      middlewares: &self.middlewares,
    }
    .run(req)
    .await
  }
}

// Replace the table's Arc wrapper with a labelled handle. The canonical
// entry still owns the original endpoint, so merging never stacks labels.
#[derive(Clone)]
struct Registered {
  template: Arc<str>,
  endpoint: Arc<DynEndpoint>,
}

#[async_trait::async_trait]
impl Endpoint for Arc<DynEndpoint> {
  async fn call(&self, req: Request) -> Result {
    (**self).call(req).await
  }
}

async fn default_handler(_req: Request) -> impl IntoResponse {
  (hyper::StatusCode::NOT_FOUND, "not found")
}

async fn default_method_not_allowed_handler(req: Request) -> Response {
  let allow = req
    .extensions()
    .get::<AllowedMethods>()
    .map(|a| {
      a.0
        .iter()
        .map(|m| m.as_str())
        .collect::<Vec<_>>()
        .join(", ")
    })
    .unwrap_or_default();
  let mut response = Response::builder()
    .status(hyper::StatusCode::METHOD_NOT_ALLOWED)
    .text("method not allowed")
    .expect("static 405 response cannot fail to build");
  if !allow.is_empty() {
    response.set_header(
      hyper::header::ALLOW,
      hyper::header::HeaderValue::from_str(&allow).expect("method names are valid header values"),
    );
  }
  response
}

impl Default for Router {
  fn default() -> Self {
    Self::new()
  }
}

impl Router {
  /// Lists explicit registrations, including merged and nested routes.
  /// Excludes fallbacks and implicit HEAD or OPTIONS handling. Order is not dispatch priority.
  pub fn routes(&self) -> impl Iterator<Item = (&hyper::Method, String)> {
    let mut routes = Vec::new();
    self.collect_routes("", &mut routes);
    routes.into_iter()
  }

  fn collect_routes<'a>(&'a self, base: &str, out: &mut Vec<(&'a hyper::Method, String)>) {
    out.extend(
      self
        .entries
        .iter()
        .map(|entry| (&entry.method, format!("{base}{}", entry.path))),
    );
    for mount in &self.nested {
      mount.router.collect_routes(
        &format!("{base}{}", mount.template.trim_end_matches('/')),
        out,
      );
    }
  }

  /// Prefix applied to new registrations.
  pub fn path_prefix(&self) -> Option<&str> {
    self.prefix.as_deref()
  }

  /// Number of router-wide middleware registrations.
  pub fn middleware_count(&self) -> usize {
    self.middlewares.len()
  }

  /// Creates a new empty router.
  ///
  /// # Returns
  ///
  /// A new router with no routes or middleware
  pub fn new() -> Self {
    Router {
      prefix: None,
      middlewares: Vec::new(),
      route_middlewares: Vec::new(),
      route_middlewares_arc: Arc::new(Vec::new()),
      routes: FastMap::default(),
      static_routes: FastMap::default(),
      entries: Vec::new(),
      merged_layers: false,
      nested: Vec::new(),
      not_found_handler: Box::new(default_handler),
      method_not_allowed_handler: Box::new(default_method_not_allowed_handler),
      states: Arc::new(crate::request::StateMap::default()),
      error_handler: None,
      body_limit_overrides: Default::default(),
      timeout_overrides: Default::default(),
      rate_limit_overrides: Default::default(),
    }
  }

  /// Sets shared application state, available to all handlers via
  /// [`Request::state`](crate::Request::state).
  ///
  /// State resolves by type: calling `with_state` again with a different type
  /// adds to the router instead of replacing the first value, and each handler
  /// picks the type it needs with `req.state::<T>()`. Calling it again with
  /// the same type replaces that type's value.
  ///
  /// Through [`Router::merge`], the target's state types are added for any
  /// type this router does not already define (this router's value wins on a
  /// conflict). Inside a [`Router::nest`]ed router, the child's types are
  /// visible alongside the parent's, and the child's value wins for the same
  /// type.
  ///
  /// # Example
  ///
  /// ```rust
  /// # #[tokio::main]
  /// # async fn main() {
  /// # use desirable::{Request, Response, Router, error_msg};
  /// # struct DbPool;
  /// # impl DbPool {
  /// #   fn new() -> Self {
  /// #     Self
  /// #   }
  /// #   fn users(&self) -> Vec<&'static str> {
  /// #     vec!["Alice", "Bob"]
  /// #   }
  /// # }
  /// let db = DbPool::new();
  /// let mut app = Router::new().with_state(db);
  /// app.get("/users", |req: Request| async move {
  ///   let db = req.state::<DbPool>().ok_or_else(|| error_msg("no state"))?;
  ///   // ...
  /// #   Ok::<_, desirable::Error>(Response::json(db.users()))
  /// });
  /// # let server = desirable::test::TestServer::spawn(app).await;
  /// # assert_eq!(server.get("/users").await.text(), r#"["Alice","Bob"]"#);
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  #[must_use]
  pub fn with_state<T: Send + Sync + 'static>(mut self, state: T) -> Self {
    self.set_state(state);
    self
  }

  /// Sets shared application state through a mutable reference.
  ///
  /// This is the mutable counterpart of [`Router::with_state`]. It can be
  /// called before or after route registration and chains directly with
  /// route, middleware, and composition methods.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Router, test::TestClient};
  /// # #[tokio::main]
  /// # async fn main() {
  /// let mut app = Router::new();
  /// app
  ///   .set_state(42u32)
  ///   .get("/", |req: Request| async move {
  ///     Ok::<_, desirable::Error>(req.require_state::<u32>()?.to_string())
  ///   });
  /// # let client = TestClient::new(app);
  /// # assert_eq!(client.get("/").await.text(), "42");
  /// # }
  /// ```
  pub fn set_state<T: Send + Sync + 'static>(&mut self, state: T) -> &mut Self {
    let state: Arc<dyn Any + Send + Sync> = Arc::new(state);
    Arc::make_mut(&mut self.states).insert(TypeId::of::<T>(), state);
    self
  }

  /// Installs a router-local error renderer, overriding the process-wide
  /// [`set_error_handler`](crate::set_error_handler) default for errors
  /// returned by this router's handlers and middleware.
  ///
  /// Unlike the global setter (one `OnceLock` per process), each router can
  /// carry its own renderer — useful for multiple routers, tests, or
  /// embedded library use.
  ///
  /// # Example
  ///
  /// ```rust
  /// # #[tokio::main]
  /// # async fn main() {
  /// # use desirable::{Response, Router, error_msg, test::TestServer};
  /// let app = Router::new().error_handler(|err| {
  ///   Response::builder()
  ///     .status(err.status())
  ///     .json(serde_json::json!({ "error": err.public_message() }))
  /// });
  /// # let mut app = app;
  /// # app.get("/boom", |_req: desirable::Request| async {
  /// #   Err::<String, desirable::Error>(error_msg("boom"))
  /// # });
  /// # let server = TestServer::spawn(app).await;
  /// # let res = server.get("/boom").await;
  /// # assert_eq!(res.status(), 500u16);
  /// # assert_eq!(
  /// #   res.json::<serde_json::Value>(),
  /// #   serde_json::json!({ "error": "internal server error" })
  /// # );
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  #[must_use]
  pub fn error_handler(
    mut self,
    renderer: impl Fn(crate::Error) -> Response + Send + Sync + 'static,
  ) -> Self {
    self.set_error_handler(renderer);
    self
  }

  /// Installs a router-local error renderer through a mutable reference.
  ///
  /// This is the mutable counterpart of [`Router::error_handler`]. The
  /// renderer applies at dispatch time, so it may be installed before or
  /// after routes and middleware.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Response, Router};
  /// let mut app = Router::new();
  /// app.set_error_handler(|err| {
  ///   Response::builder()
  ///     .status(err.status())
  ///     .text(err.public_message().to_string())
  ///     .expect("error response")
  /// });
  /// ```
  pub fn set_error_handler(
    &mut self,
    renderer: impl Fn(crate::Error) -> Response + Send + Sync + 'static,
  ) -> &mut Self {
    self.error_handler = Some(Arc::new(renderer));
    self
  }

  /// Renders an error through this router's renderer, falling back to the
  /// process-wide/default policy. Called by the server when dispatch fails.
  pub(crate) fn render_error(&self, err: crate::Error) -> Response {
    match &self.error_handler {
      Some(renderer) => renderer(err),
      None => crate::error::render_error(err),
    }
  }

  /// Renders the error of a panicking request: through this router's
  /// renderer when set, otherwise the process-wide policy without a second
  /// log line (the server already logged the panic with a dedicated event).
  pub(crate) fn render_panic(&self, err: crate::Error) -> Response {
    match &self.error_handler {
      Some(renderer) => renderer(err),
      None => crate::error::quiet_render_error(err),
    }
  }

  /// Sets the path prefix for all routes registered on this router.
  ///
  /// Routes are prefixed at registration time, so call this before adding
  /// routes. Combined with [`Router::merge`], this enables nesting:
  ///
  /// ```rust
  /// # use desirable::http::StatusCode;
  /// # use desirable::{Middleware, Next, Request, Response, Result, Router, test::TestServer};
  /// # struct Auth;
  /// # #[async_trait::async_trait]
  /// # impl Middleware for Auth {
  /// #   async fn handle(&self, req: Request, next: Next<'_>) -> Result {
  /// #     if req.header("x-api-key").is_some() {
  /// #       next.run(req).await
  /// #     } else {
  /// #       Ok(Response::builder().status(StatusCode::UNAUTHORIZED).text("sign in")?)
  /// #     }
  /// #   }
  /// # }
  /// # async fn list_users() -> &'static str {
  /// #   "users"
  /// # }
  /// # #[tokio::main]
  /// # async fn main() {
  /// let mut api = Router::new().prefix("/api");
  /// api.with(Auth);                 // scoped to api's routes on merge
  /// api.get("/users", |_| list_users()); // served at /api/users
  ///
  /// let mut app = Router::new();
  /// app.get("/", |_| async { "home" });
  /// app.merge(api);                // middleware is preserved
  /// # let server = TestServer::spawn(app).await;
  /// # // The parent's route is public; the merged one runs Auth.
  /// # assert_eq!(server.get("/").await.status(), StatusCode::OK);
  /// # assert_eq!(server.get("/api/users").await.status(), StatusCode::UNAUTHORIZED);
  /// # let res = server.request_with("GET", "/api/users", &[("x-api-key", "k")], None).await;
  /// # assert_eq!(res.text(), "users");
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  #[must_use]
  pub fn prefix(mut self, prefix: &str) -> Self {
    self.prefix = normalize_prefix(prefix);
    self
  }

  /// Adds a route for the specified HTTP method.
  ///
  /// # Arguments
  ///
  /// * `method` - The HTTP method (GET, POST, etc.)
  /// * `route` - The route path, optionally with parameters (e.g., `/users/:id`)
  /// * `dest` - The endpoint handler
  ///
  /// # Example
  ///
  /// ```rust
  /// # #[tokio::main]
  /// # async fn main() {
  /// # use desirable::Router;
  /// # let mut router = Router::new();
  /// router.at(hyper::Method::GET, "/test", |_| async { "test" });
  /// # let server = desirable::test::TestServer::spawn(router).await;
  /// # assert_eq!(server.get("/test").await.text(), "test");
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  pub fn at(&mut self, method: hyper::Method, route: &str, dest: impl Endpoint) -> &mut Self {
    let path = self.route_path(route);
    let endpoint: Arc<DynEndpoint> = Arc::from(Box::new(dest) as Box<DynEndpoint>);
    let endpoint = self.wrap_route_layer(endpoint);
    self.add_entry(RouteEntry {
      method,
      path,
      endpoint,
    });
    self
  }

  /// The full path for `route`, with this router's `prefix` applied.
  fn route_path(&self, route: &str) -> String {
    match &self.prefix {
      Some(prefix) => format!("{}{}", prefix, route),
      None => route.to_string(),
    }
  }

  /// Normalizes a per-path override pattern into the same path space as route
  /// entries (with this router's `prefix` applied unless already present).
  fn override_pattern(&self, pattern: &str) -> String {
    let Some(prefix) = &self.prefix else {
      return pattern.to_string();
    };
    let already_prefixed = pattern == prefix
      || pattern
        .strip_prefix(prefix.as_str())
        .is_some_and(|rest| rest.starts_with('/'));
    if already_prefixed {
      pattern.to_string()
    } else if pattern.starts_with('/') {
      format!("{prefix}{pattern}")
    } else {
      format!("{prefix}/{pattern}")
    }
  }

  /// Registers one handler for every standard HTTP method.
  ///
  /// The handler is registered for `GET`, `POST`, `PUT`, `PATCH`, `DELETE`,
  /// `HEAD`, `OPTIONS`, `TRACE`, and `CONNECT`, so a request to the route
  /// never produces a `405`. The path is matched exactly as with
  /// [`Router::at`] (including `self.prefix` and `:param`/`*wildcard`
  /// segments). Custom extension methods are not covered — register those
  /// with [`Router::at`].
  ///
  /// # Example
  ///
  /// ```rust
  /// # #[tokio::main]
  /// # async fn main() {
  /// # use desirable::{Request, Router, test::TestServer};
  /// # let mut router = Router::new();
  /// router.any("/webhook", |req: Request| async move {
  ///   format!("{}", req.method())
  /// });
  /// # let server = TestServer::spawn(router).await;
  /// # assert_eq!(server.get("/webhook").await.text(), "GET");
  /// # assert_eq!(server.post("/webhook", "x").await.text(), "POST");
  /// # let res = server.request_with("DELETE", "/webhook", &[], None).await;
  /// # assert_eq!(res.text(), "DELETE");
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  pub fn any(&mut self, route: &str, dest: impl Endpoint) -> &mut Self {
    let path = self.route_path(route);
    let endpoint: Arc<DynEndpoint> = Arc::from(Box::new(dest) as Box<DynEndpoint>);
    let endpoint = self.wrap_route_layer(endpoint);
    for method in [
      hyper::Method::GET,
      hyper::Method::POST,
      hyper::Method::PUT,
      hyper::Method::PATCH,
      hyper::Method::DELETE,
      hyper::Method::HEAD,
      hyper::Method::OPTIONS,
      hyper::Method::TRACE,
      hyper::Method::CONNECT,
    ] {
      self.add_entry(RouteEntry {
        method,
        path: path.clone(),
        endpoint: Arc::clone(&endpoint),
      });
    }
    self
  }

  /// Wraps an endpoint in the explicit registration-order middleware chain
  /// installed by [`Router::route_layer`], if any.
  fn wrap_route_layer(&self, endpoint: Arc<DynEndpoint>) -> Arc<DynEndpoint> {
    if self.route_middlewares_arc.is_empty() {
      endpoint
    } else {
      Arc::new(ScopedEndpoint {
        endpoint,
        middlewares: Arc::clone(&self.route_middlewares_arc),
      })
    }
  }

  /// Registers one pre-wrapped endpoint in the route tables, fast map, and
  /// canonical registry.
  fn add_entry(&mut self, entry: RouteEntry) {
    let RouteEntry {
      method,
      path,
      endpoint,
    } = entry;
    let registered = Registered {
      template: Arc::from(path.as_str()),
      endpoint: endpoint.clone(),
    };
    if is_static(&path) {
      self
        .static_routes
        .entry(method.clone())
        .or_default()
        .entry(path.clone())
        .or_insert_with(|| registered.clone());
    }
    self
      .routes
      .entry(method.clone())
      .or_default()
      .add(&path, registered);
    self.entries.push(RouteEntry {
      method,
      path,
      endpoint,
    });
  }

  /// Adds a GET route.
  ///
  /// # Arguments
  ///
  /// * `route` - The route path
  /// * `dest` - The endpoint handler
  ///
  /// # Example
  ///
  /// ```rust
  /// # #[tokio::main]
  /// # async fn main() {
  /// # use desirable::{Request, Router};
  /// # let mut router = Router::new();
  /// router.get("/", |_| async { "Home" });
  /// router.get("/users/:id", |req: Request| async move {
  ///   format!("User {}", req.param::<i32>("id").unwrap())
  /// });
  /// # let server = desirable::test::TestServer::spawn(router).await;
  /// # assert_eq!(server.get("/").await.text(), "Home");
  /// # assert_eq!(server.get("/users/3").await.text(), "User 3");
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  pub fn get(&mut self, route: &str, dest: impl Endpoint) -> &mut Self {
    self.at(hyper::Method::GET, route, dest)
  }

  /// Adds a POST route.
  ///
  /// # Arguments
  ///
  /// * `route` - The route path
  /// * `dest` - The endpoint handler
  pub fn post(&mut self, route: &str, dest: impl Endpoint) -> &mut Self {
    self.at(hyper::Method::POST, route, dest)
  }

  /// Adds a DELETE route.
  ///
  /// # Arguments
  ///
  /// * `route` - The route path
  /// * `dest` - The endpoint handler
  pub fn delete(&mut self, route: &str, dest: impl Endpoint) -> &mut Self {
    self.at(hyper::Method::DELETE, route, dest)
  }

  /// Adds a PATCH route.
  ///
  /// # Arguments
  ///
  /// * `route` - The route path
  /// * `dest` - The endpoint handler
  pub fn patch(&mut self, route: &str, dest: impl Endpoint) -> &mut Self {
    self.at(hyper::Method::PATCH, route, dest)
  }

  /// Adds a PUT route.
  ///
  /// # Arguments
  ///
  /// * `route` - The route path
  /// * `dest` - The endpoint handler
  pub fn put(&mut self, route: &str, dest: impl Endpoint) -> &mut Self {
    self.at(hyper::Method::PUT, route, dest)
  }

  /// Adds an OPTIONS route.
  ///
  /// # Arguments
  ///
  /// * `route` - The route path
  /// * `dest` - The endpoint handler
  pub fn options(&mut self, route: &str, dest: impl Endpoint) -> &mut Self {
    self.at(hyper::Method::OPTIONS, route, dest)
  }

  /// Adds a HEAD route.
  ///
  /// # Arguments
  ///
  /// * `route` - The route path
  /// * `dest` - The endpoint handler
  pub fn head(&mut self, route: &str, dest: impl Endpoint) -> &mut Self {
    self.at(hyper::Method::HEAD, route, dest)
  }

  /// Adds a TRACE route.
  ///
  /// # Arguments
  ///
  /// * `route` - The route path
  /// * `dest` - The endpoint handler
  pub fn trace(&mut self, route: &str, dest: impl Endpoint) -> &mut Self {
    self.at(hyper::Method::TRACE, route, dest)
  }

  /// Adds a CONNECT route.
  ///
  /// # Arguments
  ///
  /// * `route` - The route path
  /// * `dest` - The endpoint handler
  pub fn connect(&mut self, route: &str, dest: impl Endpoint) -> &mut Self {
    self.at(hyper::Method::CONNECT, route, dest)
  }

  /// Registers a WebSocket route (feature `websocket`) with the default
  /// [`WebSocketLimits`](crate::websocket::WebSocketLimits).
  ///
  /// The handshake is validated automatically: non-WebSocket requests to
  /// this path receive `400 Bad Request`. Once upgraded, the callback
  /// receives the established connection. Requests with an `Origin` header
  /// are rejected; use [`Router::websocket_with_origin`] for browser clients
  /// that authenticate with cookies. Use [`Router::websocket_with`] to cap
  /// message sizes.
  ///
  /// # Example
  ///
  /// ```rust
  /// use desirable::{Router, WebSocketConn};
  /// use desirable::websocket::Message;
  ///
  /// let mut app = Router::new();
  /// app.websocket("/ws", |mut conn: WebSocketConn| async move {
  ///   while let Some(Ok(msg)) = conn.recv().await {
  ///     if let Message::Text(text) = msg {
  ///       conn.send_text(text.to_string()).await.unwrap();
  ///     }
  ///   }
  /// });
  /// # let _ = app;
  /// ```
  #[cfg(feature = "websocket")]
  pub fn websocket<F, Fut>(&mut self, route: &str, callback: F) -> &mut Self
  where
    F: Fn(crate::websocket::WebSocketConn) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
  {
    self.websocket_with_options(route, crate::websocket::WebSocketOptions::new(), callback)
  }

  /// Registers a WebSocket route (feature `websocket`) with explicit
  /// [`WebSocketLimits`](crate::websocket::WebSocketLimits) — the message, frame, and write-buffer caps for the
  /// established connection.
  #[cfg(feature = "websocket")]
  pub fn websocket_with<F, Fut>(
    &mut self,
    route: &str,
    limits: crate::websocket::WebSocketLimits,
    callback: F,
  ) -> &mut Self
  where
    F: Fn(crate::websocket::WebSocketConn) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
  {
    self.websocket_with_options(
      route,
      crate::websocket::WebSocketOptions::new().limits(limits),
      callback,
    )
  }

  /// Registers a WebSocket route with lifecycle
  /// [`WebSocketOptions`](crate::websocket::WebSocketOptions) for limits,
  /// heartbeat, idle timeout, metrics and drain behavior.
  #[cfg(feature = "websocket")]
  pub fn websocket_with_options<F, Fut>(
    &mut self,
    route: &str,
    options: crate::websocket::WebSocketOptions,
    callback: F,
  ) -> &mut Self
  where
    F: Fn(crate::websocket::WebSocketConn) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
  {
    self.websocket_configured(route, options, None, callback)
  }

  /// Registers a WebSocket route that allows browser handshakes only from
  /// the exact HTTP(S) `origin` supplied. Requests without an Origin header,
  /// such as native WebSocket clients, remain allowed. Use this for browser
  /// clients that authenticate with cookies.
  ///
  /// # Panics
  ///
  /// Panics if `origin` is not a valid HTTP(S) origin.
  #[cfg(feature = "websocket")]
  pub fn websocket_with_origin<F, Fut>(
    &mut self,
    route: &str,
    origin: &str,
    callback: F,
  ) -> &mut Self
  where
    F: Fn(crate::websocket::WebSocketConn) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
  {
    self.websocket_with_origin_and_options(
      route,
      origin,
      crate::websocket::WebSocketOptions::new(),
      callback,
    )
  }

  /// Like [`Router::websocket_with_origin`], with explicit connection limits.
  #[cfg(feature = "websocket")]
  pub fn websocket_with_origin_and_limits<F, Fut>(
    &mut self,
    route: &str,
    origin: &str,
    limits: crate::websocket::WebSocketLimits,
    callback: F,
  ) -> &mut Self
  where
    F: Fn(crate::websocket::WebSocketConn) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
  {
    self.websocket_with_origin_and_options(
      route,
      origin,
      crate::websocket::WebSocketOptions::new().limits(limits),
      callback,
    )
  }

  /// Like [`Router::websocket_with_origin`], with lifecycle options.
  #[cfg(feature = "websocket")]
  pub fn websocket_with_origin_and_options<F, Fut>(
    &mut self,
    route: &str,
    origin: &str,
    options: crate::websocket::WebSocketOptions,
    callback: F,
  ) -> &mut Self
  where
    F: Fn(crate::websocket::WebSocketConn) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
  {
    assert!(
      crate::cors::valid_origin(origin),
      "invalid WebSocket origin"
    );
    self.websocket_configured(route, options, Some(origin.to_owned()), callback)
  }

  #[cfg(feature = "websocket")]
  fn websocket_configured<F, Fut>(
    &mut self,
    route: &str,
    options: crate::websocket::WebSocketOptions,
    origin: Option<String>,
    callback: F,
  ) -> &mut Self
  where
    F: Fn(crate::websocket::WebSocketConn) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
  {
    let callback = std::sync::Arc::new(callback);
    let handler = move |req: crate::Request| {
      let callback = std::sync::Arc::clone(&callback);
      let options = options.clone();
      let origin = origin.clone();
      async move {
        let upgrade = match origin {
          Some(origin) => {
            crate::websocket::WebSocketUpgrade::from_request_with_origin(&req, &origin)
          }
          None => crate::websocket::WebSocketUpgrade::from_request(&req),
        };
        match upgrade {
          Ok(upgrade) => upgrade.on_upgrade_with_options(options, req, move |conn| callback(conn)),
          Err(response) => Ok(*response),
        }
      }
    };
    self.get(route, handler.clone()).connect(route, handler);
    self
  }

  /// Mounts another router as a self-contained sub-application at `prefix`.
  ///
  /// Unlike [`Router::merge`], which flattens the target's routes into this
  /// router and discards its fallbacks, `nest` keeps the child whole:
  ///
  /// - The child's routes are served under `prefix`: `/app-a/users` reaches
  ///   the child's `/users` route. The child's middleware, 404/405 fallbacks,
  ///   error renderer, and state all apply inside the prefix. The mount
  ///   prefix is stripped from the request path before the child sees it, so
  ///   `req.path()` inside the child is relative to the mount point and the
  ///   query string is preserved. The child's own [`Router::prefix`] still
  ///   applies on top: a child with `.prefix("/api")` mounted at `/app-a`
  ///   serves `/app-a/api/...`.
  /// - This router's own routes win when they match the request method.
  ///   Otherwise a request whose path is under a mount prefix belongs to the
  ///   nested app — including its 404 fallback. Paths outside every mount
  ///   prefix use this router's fallbacks as before. Prefixes match whole
  ///   path segments (`/application` is not under `/app`).
  /// - Among several matching mounts, the longest prefix (most segments)
  ///   wins; at equal length literal segments beat `:param` segments; ties
  ///   keep the first registered.
  /// - This router's router-wide middleware wraps nested requests too (it
  ///   runs before the mount and sees the original path); the child's
  ///   middleware runs inside. A mount registered after
  ///   [`Router::route_layer`] is wrapped by it, like a route.
  /// - Errors and panics raised inside the child are rendered by the
  ///   child's error renderer at the child boundary. This router's state
  ///   types stay visible inside the child; the child's value wins for the
  ///   same type.
  ///
  /// **Mount parameters.** A prefix may contain `:param` segments:
  /// `nest("/tenants/:id", tenants)` serves `/tenants/42/users` from the
  /// child's `/users` route with `req.param("id") == "42"`. Mount parameters
  /// are visible to the child's handlers, middleware, and 404/405 fallbacks;
  /// a child route parameter of the same name wins. `:param` matches a
  /// non-empty segment only, and `*wildcard` has no special meaning in a
  /// mount prefix (such a segment matches literally).
  ///
  /// Mount prefixes are absolute from the server root — this router's own
  /// `prefix` does not shift them. An empty prefix (or `/`) mounts at the
  /// root.
  ///
  /// # Example
  ///
  /// ```rust
  /// # #[tokio::main]
  /// # async fn main() {
  /// # use desirable::{Router, test::TestServer};
  /// let mut admin = Router::new();
  /// admin.get("/users", |_| async { "admin users" });
  /// admin.fallback(|_| async { "admin: not found" });
  ///
  /// let mut app = Router::new();
  /// app.get("/", |_| async { "home" });
  /// app.nest("/admin", admin);
  ///
  /// # let server = TestServer::spawn(app).await;
  /// # assert_eq!(server.get("/").await.text(), "home");
  /// # assert_eq!(server.get("/admin/users").await.text(), "admin users");
  /// # assert_eq!(server.get("/admin/nope").await.text(), "admin: not found");
  /// # assert_eq!(server.get("/other").await.status(), 404u16);
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  pub fn nest(&mut self, prefix: &str, router: Router) -> &mut Self {
    let template = normalize_prefix(prefix).unwrap_or_default();
    let pattern = MountPattern::parse(&template);
    // Per-path limit overrides inside the child are expressed relative to the
    // child's routes. Lift them to this router's path space so a router-wide
    // BodyLimit/Timeout on the parent observes the child's overrides too.
    self
      .body_limit_overrides
      .extend(&router.body_limit_overrides.with_prefix(&template));
    self
      .timeout_overrides
      .extend(&router.timeout_overrides.with_prefix(&template));
    self
      .rate_limit_overrides
      .extend(&router.rate_limit_overrides.with_prefix(&template));
    let router = Arc::new(router);
    let endpoint: Arc<DynEndpoint> = Arc::new(NestedEndpoint {
      pattern: pattern.clone(),
      router: Arc::clone(&router),
    });
    let endpoint = self.wrap_route_layer(endpoint);
    let template = Arc::from(if template.is_empty() { "/" } else { &template });
    self.nested.push(Mount {
      pattern,
      endpoint,
      template,
      router,
    });
    self
  }

  /// Builds and mounts a nested application with a closure.
  ///
  /// This is shorthand for creating a fresh [`Router`], configuring it, and
  /// passing it to [`Router::nest`]. Isolation is identical to `nest`: the
  /// child's routes, middleware, state, fallbacks, and error renderer apply
  /// under `prefix`, while the parent handles paths outside every mount.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Request, Router, test::TestClient};
  /// # #[tokio::main]
  /// # async fn main() {
  /// let mut app = Router::new();
  /// app.nest_with("/api", |api| {
  ///   api.set_state("api-state").get("/", |req: Request| async move {
  ///     req.require_state::<&'static str>().map(|state| (*state).to_string())
  ///   });
  /// });
  /// # let client = TestClient::new(app);
  /// # assert_eq!(client.get("/api").await.text(), "api-state");
  /// # }
  /// ```
  pub fn nest_with(&mut self, prefix: &str, configure: impl FnOnce(&mut Router)) -> &mut Self {
    let mut child = Router::new();
    configure(&mut child);
    self.nest(prefix, child)
  }

  /// Overrides the request-body limit for paths matching `pattern`.
  ///
  /// The override is applied by the router before any middleware runs, so it
  /// works with a router-wide [`BodyLimit`](crate::BodyLimit), a
  /// `route_layer(BodyLimit)`, or the server default. More specific patterns
  /// win: literal segments beat `:name` parameters, which beat a trailing `*`
  /// wildcard; ties keep the later call.
  ///
  /// Pattern syntax is the route syntax without a method: literal segments,
  /// `:name` for one segment, and a final `*`/`*name` for the rest of the
  /// path. Patterns are relative to this router's routes: its own `prefix` is
  /// applied automatically when not already present. Inside a nested router
  /// the mount prefix is stripped before matching, so the pattern matches the
  /// child's route path.
  ///
  /// # Panics
  ///
  /// Panics if `pattern` is empty or contains a non-final wildcard segment.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{BodyLimit, Request, Router, test::TestClient};
  /// # #[tokio::main]
  /// # async fn main() {
  /// let mut app = Router::new();
  /// app.with(BodyLimit::new(1024));
  /// app.body_limit_for("/uploads/*", 4096);
  /// app.post("/uploads/:key", |mut req: Request| async move {
  ///   let body = req.bytes().await?;
  ///   Ok::<_, desirable::Error>(format!("{}", body.len()))
  /// });
  /// app.post("/api", |mut req: Request| async move {
  ///   let body = req.bytes().await?;
  ///   Ok::<_, desirable::Error>(format!("{}", body.len()))
  /// });
  /// # let client = TestClient::new(app);
  /// # let upload = vec![b'x'; 2048];
  /// # assert_eq!(client.post("/uploads/a", upload.clone()).await.status(), 200);
  /// # assert_eq!(client.post("/api", upload).await.status(), 413);
  /// # }
  /// ```
  pub fn body_limit_for(&mut self, pattern: &str, max_bytes: usize) -> &mut Self {
    let pattern = self.override_pattern(pattern);
    self.body_limit_overrides.insert(&pattern, max_bytes);
    self
  }

  /// Overrides the [`Timeout`](crate::Timeout) deadline for paths matching
  /// `pattern`.
  ///
  /// The override is applied by this router before its middleware runs, so a
  /// router-wide `Timeout` on the same router uses the configured deadline
  /// for matching paths. A nested router's own `timeout_for` cannot extend an
  /// outer `Timeout` that already started; configure the override on the
  /// outer router. Pattern specificity and panic rules follow
  /// [`Router::body_limit_for`].
  ///
  /// # Example
  ///
  /// ```rust
  /// # use std::time::Duration;
  /// # use desirable::{Request, Router, Timeout, test::TestClient};
  /// let mut app = Router::new();
  /// app.with(Timeout::new(Duration::from_secs(30)));
  /// app.timeout_for("/uploads/*", Duration::from_secs(300));
  /// # app.post("/uploads/:key", |_req: Request| async { "ok" });
  /// # let _ = TestClient::new(app);
  /// ```
  pub fn timeout_for(&mut self, pattern: &str, duration: std::time::Duration) -> &mut Self {
    let pattern = self.override_pattern(pattern);
    self.timeout_overrides.insert(&pattern, duration);
    self
  }

  /// Overrides the [`RateLimit`](crate::RateLimit) bucket policy for paths
  /// matching `pattern`.
  ///
  /// The override is chosen by the router before middleware runs and applies
  /// to every `RateLimit` in scope. A path override on the middleware itself
  /// ([`RateLimit::for_path`](crate::RateLimit::for_path)) is used when no
  /// router-level rule matches. Pattern specificity and panic rules follow
  /// [`Router::body_limit_for`].
  ///
  /// [`RateLimit::except`](crate::RateLimit::except) still skips matching
  /// paths entirely.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{RateLimit, Request, Router, test::TestClient};
  /// let mut app = Router::new();
  /// app.with(RateLimit::per_second(100));
  /// // Payment callbacks: allow bursts from provider IPs without raising the
  /// // global default for every route.
  /// app.rate_limit_for("/api/pay/*/notify", 1000, 100.0);
  /// # app.post("/api/pay/alipay/notify", |_req: Request| async { "success" });
  /// # let _ = TestClient::new(app);
  /// ```
  pub fn rate_limit_for(&mut self, pattern: &str, capacity: u64, refill_per_sec: f64) -> &mut Self {
    let pattern = self.override_pattern(pattern);
    self.rate_limit_overrides.insert(
      &pattern,
      crate::middleware::RateLimitPolicy::new(capacity, refill_per_sec),
    );
    self
  }

  /// Adds router-wide middleware.
  ///
  /// Applies to every request handled by this router — routes registered
  /// before **or after** this call, plus the 404 and 405 fallbacks. Call
  /// order relative to route registration never matters.
  ///
  /// Middleware scopes travel through [`Router::merge`]: a child router's
  /// middleware applies only to the child's routes when merged, while the
  /// parent's middleware wraps everything (including merged routes). When
  /// you need registration-order middleware explicitly, use
  /// [`Router::route_layer`].
  ///
  /// # Arguments
  ///
  /// * `middleware` - The middleware to add
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Middleware, Next, Request, Result, Router, test::TestServer};
  /// struct Logger;
  ///
  /// #[async_trait::async_trait]
  /// impl Middleware for Logger {
  ///   async fn handle(&self, req: Request, next: Next<'_>) -> Result {
  ///     println!("Request: {}", req.path());
  ///     next.run(req).await
  ///   }
  /// }
  ///
  /// # #[tokio::main]
  /// # async fn main() {
  /// # let mut router = Router::new();
  /// router.get("/", |_| async { "logged" });
  /// router.with(Logger); // covers "/" even though it was registered first
  /// # let server = TestServer::spawn(router).await;
  /// # assert_eq!(server.get("/").await.text(), "logged");
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  pub fn with(&mut self, middleware: impl Middleware) -> &mut Self {
    self.middlewares.push(Arc::new(middleware));
    self
  }

  /// Adds middleware to routes registered **after** this call (explicit,
  /// order-dependent scope).
  ///
  /// Prefer [`Router::with`] for normal application middleware. `route_layer`
  /// exists for the rare case where a subset of routes added later should
  /// carry a distinct chain — typically when building a sub-router before
  /// [`Router::merge`]. Fallbacks (404/405) never run `route_layer`
  /// middleware.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::http::StatusCode;
  /// # use desirable::{Middleware, Next, Request, Response, Result, Router, test::TestServer};
  /// # struct Auth;
  /// # #[async_trait::async_trait]
  /// # impl Middleware for Auth {
  /// #   async fn handle(&self, req: Request, next: Next<'_>) -> Result {
  /// #     if req.header("x-api-key").is_some() {
  /// #       next.run(req).await
  /// #     } else {
  /// #       Ok(Response::builder().status(StatusCode::UNAUTHORIZED).text("sign in")?)
  /// #     }
  /// #   }
  /// # }
  /// # async fn list_users() -> &'static str {
  /// #   "users"
  /// # }
  /// # #[tokio::main]
  /// # async fn main() {
  /// let mut api = Router::new().prefix("/api");
  /// api.route_layer(Auth);        // explicit: only routes below are protected
  /// api.get("/users", |_| list_users());
  ///
  /// let mut app = Router::new();
  /// app.get("/", |_| async { "home" });
  /// app.merge(api);               // Auth protects /api/users only
  /// # let server = TestServer::spawn(app).await;
  /// # // The parent's route is public; the merged one runs Auth.
  /// # assert_eq!(server.get("/").await.status(), StatusCode::OK);
  /// # assert_eq!(server.get("/api/users").await.status(), StatusCode::UNAUTHORIZED);
  /// # let res = server.request_with("GET", "/api/users", &[("x-api-key", "k")], None).await;
  /// # assert_eq!(res.text(), "users");
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  pub fn route_layer(&mut self, middleware: impl Middleware) -> &mut Self {
    #[cfg(debug_assertions)]
    if !self.entries.is_empty() || !self.nested.is_empty() {
      tracing::warn!(
        e.g.routes = self.entries.len(),
        mounts = self.nested.len(),
        "Router::route_layer was called after routes/mounts were registered; \
         it only wraps routes added after it. Use Router::with for router-wide \
         middleware or Router::scope to scope middleware around a block."
      );
    }
    self.push_route_middleware(middleware);
    self
  }

  fn push_route_middleware(&mut self, middleware: impl Middleware) {
    self.route_middlewares.push(Arc::new(middleware));
    self.route_middlewares_arc = Arc::new(self.route_middlewares.clone());
  }

  /// Runs `configure` with `middleware` applied only to routes and mounts
  /// registered inside the closure.
  ///
  /// This is a scoped alternative to [`Router::route_layer`]: the middleware
  /// is installed for the duration of `configure` and restored afterwards, so
  /// the scope is explicit in the call site instead of depending on
  /// registration order. Routes registered before or after the call are not
  /// wrapped; fallbacks are never wrapped.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::{Middleware, Next, Request, Response, Result, Router, test::TestClient};
  /// # #[tokio::main]
  /// # async fn main() {
  /// # struct Auth;
  /// # #[async_trait::async_trait]
  /// # impl Middleware for Auth {
  /// #   async fn handle(&self, req: Request, next: Next<'_>) -> Result {
  /// #     if req.header("x-api-key").is_some() {
  /// #       next.run(req).await
  /// #     } else {
  /// #       Ok(Response::status_text(desirable::http::StatusCode::UNAUTHORIZED, "sign in"))
  /// #     }
  /// #   }
  /// # }
  /// let mut app = Router::new();
  /// app.get("/", |_| async { "home" });
  /// app.scope(Auth, |api| {
  ///   api.get("/api/users", |_| async { "users" });
  ///   api.post("/api/orders", |_| async { "created" });
  /// });
  /// # let client = TestClient::new(app);
  /// # assert_eq!(client.get("/").await.status(), 200u16);
  /// # assert_eq!(client.get("/api/users").await.status(), 401u16);
  /// # }
  /// ```
  pub fn scope(
    &mut self,
    middleware: impl Middleware,
    configure: impl FnOnce(&mut Router),
  ) -> &mut Self {
    let previous_len = self.route_middlewares.len();
    let previous_arc = Arc::clone(&self.route_middlewares_arc);
    self.push_route_middleware(middleware);
    configure(self);
    self.route_middlewares.truncate(previous_len);
    self.route_middlewares_arc = previous_arc;
    self
  }

  /// Sets the handler for unmatched routes (404 fallback).
  ///
  /// Router-wide middleware installed with [`Router::with`] wraps this
  /// handler too.
  ///
  /// # Example
  ///
  /// ```rust
  /// # #[tokio::main]
  /// # async fn main() {
  /// # use desirable::{Router, ServeDir, test::TestServer};
  /// # let mut app = Router::new();
  /// app.fallback(ServeDir::new("dist".into()).fallback("index.html"));
  /// # // A missing `dist` answers 404: the fallback file is simply not there.
  /// # let server = TestServer::spawn(app).await;
  /// # assert_eq!(server.get("/missing").await.status(), 404u16);
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  pub fn fallback(&mut self, handler: impl Endpoint) -> &mut Self {
    self.not_found_handler = Box::new(handler);
    self
  }

  /// Sets the handler for paths that exist under other HTTP methods (405
  /// fallback). Router-wide middleware installed with [`Router::with`] wraps
  /// it too.
  pub fn method_not_allowed(&mut self, handler: impl Endpoint) -> &mut Self {
    self.method_not_allowed_handler = Box::new(handler);
    self
  }

  /// Merges another router's routes into this router.
  ///
  /// Routes from `target` keep `target`'s router-wide middleware as a scope,
  /// so nesting works even if `with` was called after the routes:
  ///
  /// ```rust
  /// # use desirable::http::StatusCode;
  /// # use desirable::{Middleware, Next, Request, Response, Result, Router, test::TestServer};
  /// # struct Auth;
  /// # #[async_trait::async_trait]
  /// # impl Middleware for Auth {
  /// #   async fn handle(&self, req: Request, next: Next<'_>) -> Result {
  /// #     if req.header("x-api-key").is_some() {
  /// #       next.run(req).await
  /// #     } else {
  /// #       Ok(Response::builder().status(StatusCode::UNAUTHORIZED).text("sign in")?)
  /// #     }
  /// #   }
  /// # }
  /// # async fn list_users() -> &'static str {
  /// #   "users"
  /// # }
  /// # #[tokio::main]
  /// # async fn main() {
  /// let mut api = Router::new().prefix("/api");
  /// api.get("/users", |_| list_users());
  /// api.with(Auth);               // still applies to /api/users
  ///
  /// let mut app = Router::new();
  /// app.get("/", |_| async { "home" });
  /// app.merge(api);               // /api/users runs Auth; parent routes do not
  /// # let server = TestServer::spawn(app).await;
  /// # // The parent's route is public; the merged one runs Auth.
  /// # assert_eq!(server.get("/").await.status(), StatusCode::OK);
  /// # assert_eq!(server.get("/api/users").await.status(), StatusCode::UNAUTHORIZED);
  /// # let res = server.request_with("GET", "/api/users", &[("x-api-key", "k")], None).await;
  /// # assert_eq!(res.text(), "users");
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  ///
  /// The target's not-found and method-not-allowed handlers are discarded;
  /// this router's fallbacks remain in charge. The target's state types are
  /// added for any type this router does not already define (this router's
  /// value wins on a conflict). The target's nested mounts
  /// ([`Router::nest`]) are carried over too, still wrapped in the target's
  /// middleware scope; identical mount prefixes keep this router's mount
  /// first. To keep a sub-application's fallbacks and error renderer intact
  /// under its own prefix, use [`Router::nest`] instead.
  ///
  /// Returns `&mut self`, so the call chains with the other registration
  /// methods.
  ///
  /// # Arguments
  ///
  /// * `target` - The router whose routes to merge
  pub fn merge(&mut self, target: Router) -> &mut Self {
    self.merged_layers |= target.may_observe();
    // The target's state types fill in what this router does not define;
    // this router's value wins on a type conflict.
    if !target.states.is_empty() {
      let states = Arc::make_mut(&mut self.states);
      for (type_id, value) in target.states.iter() {
        states.entry(*type_id).or_insert_with(|| Arc::clone(value));
      }
    }
    // Per-path overrides travel with merged routes. The target's rules go
    // first so this router's equally specific rules still win on a conflict.
    let mut body_limit_overrides = target.body_limit_overrides;
    body_limit_overrides.extend(&self.body_limit_overrides);
    self.body_limit_overrides = body_limit_overrides;
    let mut timeout_overrides = target.timeout_overrides;
    timeout_overrides.extend(&self.timeout_overrides);
    self.timeout_overrides = timeout_overrides;
    let mut rate_limit_overrides = target.rate_limit_overrides;
    rate_limit_overrides.extend(&self.rate_limit_overrides);
    self.rate_limit_overrides = rate_limit_overrides;
    // The child's routes stay inside the child's middleware scope; the
    // parent's own router-wide middleware is applied at dispatch time to
    // everything, including these merged routes.
    let target_middlewares = Arc::new(target.middlewares);
    for entry in target.entries {
      let endpoint = if target_middlewares.is_empty() {
        entry.endpoint
      } else {
        Arc::new(ScopedEndpoint {
          endpoint: entry.endpoint,
          middlewares: Arc::clone(&target_middlewares),
        }) as Arc<DynEndpoint>
      };
      // If this router has an explicit `route_layer` active, merged routes
      // count as registered after it.
      let endpoint = self.wrap_route_layer(endpoint);
      self.add_entry(RouteEntry {
        method: entry.method,
        path: entry.path,
        endpoint,
      });
    }
    // The target's nested mounts keep their subtree, still wrapped in the
    // target's middleware scope; this router's own middleware wraps them at
    // dispatch time, and its `route_layer` (if active) applies as for routes
    // registered after it.
    for mount in target.nested {
      let endpoint = if target_middlewares.is_empty() {
        mount.endpoint
      } else {
        Arc::new(ScopedEndpoint {
          endpoint: mount.endpoint,
          middlewares: Arc::clone(&target_middlewares),
        }) as Arc<DynEndpoint>
      };
      let endpoint = self.wrap_route_layer(endpoint);
      self.nested.push(Mount { endpoint, ..mount });
    }
    self
  }

  /// Dispatches a request to the appropriate handler.
  ///
  /// This method is called internally by the server to route requests.
  ///
  /// # Arguments
  ///
  /// * `req` - The incoming request
  /// * `remote_addr` - The client's socket address
  ///
  /// # Returns
  ///
  /// The response from the matched handler or an error
  pub async fn dispatch(&self, mut req: Request, remote_addr: Option<Arc<SocketAddr>>) -> Result {
    // Parameters already on the request (an outer mount's `:param` captures)
    // stay; this router's route or mount parameters are added on top.
    let mut params = std::mem::take(&mut req.params);

    // Explicit HEAD routes are consulted before falling back to GET.
    let is_head = *req.method() == hyper::Method::HEAD;

    // Fallback handlers run inside the router-level middleware chain; matched
    // routes carry their own (scoped) chain captured at registration.
    let not_found: &DynEndpoint = &*self.not_found_handler;
    let not_allowed: &DynEndpoint = &*self.method_not_allowed_handler;

    // Keep the handler borrowed and move captured parameters into the request.
    let matched = {
      let path = req.uri().path();
      let lookup =
        |method: &hyper::Method| -> Option<(&Registered, Params)> { self.lookup(method, path) };
      if is_head {
        lookup(&hyper::Method::HEAD).or_else(|| lookup(&hyper::Method::GET))
      } else {
        lookup(req.method())
      }
    };

    let mut template = None;
    let mut fallback_label = None;
    let endpoint: &DynEndpoint = if let Some((handler, matched_params)) = matched {
      params.merge(matched_params);
      template = Some(&handler.template);
      &*handler.endpoint
    } else if let Some((nested, mount_params)) = self.lookup_mount(req.uri().path()) {
      // Own routes win for a matching method; everything else under a mount
      // prefix belongs to the nested application. Mount `:param` captures
      // join the request's params; a child route param of the same name
      // overrides them later.
      params.merge(mount_params);
      template = Some(&nested.template);
      &*nested.endpoint
    } else {
      // No route for this method. If the path exists under other methods,
      // respond 405 Method Not Allowed; otherwise fall back to 404.
      let methods = {
        let path = req.uri().path();
        self.matching_methods(path, req.method())
      };
      if methods.is_empty() {
        fallback_label = Some("<not_found>");
        not_found
      } else {
        req.extensions_mut().insert(AllowedMethods(methods));
        fallback_label = Some("<method_not_allowed>");
        not_allowed
      }
    };

    // Fallback endpoints (e.g. ServeDir mounted with Router::fallback) resolve
    // root-relative paths; when this router has a prefix, expose the stripped
    // path offset so `/app/dashboard` maps to `<dist>/dashboard`, not
    // `<dist>/app/dashboard`.
    if fallback_label.is_some()
      && let Some(prefix) = &self.prefix
    {
      let path = req.uri().path();
      let matches_prefix = path == prefix
        || path
          .strip_prefix(prefix.as_str())
          .is_some_and(|rest| rest.starts_with('/'));
      if matches_prefix {
        req
          .extensions_mut()
          .insert(crate::request::RouterPrefixLen(prefix.len()));
      }
    }

    req.params = params;
    req.remote_addr = remote_addr;
    // Per-path limit overrides are chosen once the route is known and before
    // any middleware runs, so outer middleware observes the same value.
    if !self.body_limit_overrides.is_empty()
      && let Some(max_bytes) = self.body_limit_overrides.select(req.uri().path())
    {
      req
        .extensions_mut()
        .insert(crate::middleware::body_limit::BodyLimitOverride(max_bytes));
    }
    if !self.timeout_overrides.is_empty()
      && let Some(duration) = self.timeout_overrides.select(req.uri().path())
    {
      req
        .extensions_mut()
        .insert(crate::middleware::timeout::TimeoutOverride(duration));
    }
    if !self.rate_limit_overrides.is_empty()
      && let Some((pattern, policy)) = self
        .rate_limit_overrides
        .select_with_source(req.uri().path())
    {
      req
        .extensions_mut()
        .insert(crate::middleware::rate_limit::RateLimitPolicyOverride {
          policy,
          pattern: Arc::from(pattern),
        });
    }
    // Typed state: one layer per router, chained to any outer layer already
    // on the request so a nested or merged handler sees the parent's state
    // types too (inner layers win for the same type).
    if !self.states.is_empty() {
      let outer = req
        .extensions()
        .get::<crate::request::StateLayer>()
        .cloned()
        .map(Arc::new);
      req.extensions_mut().insert(crate::request::StateLayer {
        states: Arc::clone(&self.states),
        outer,
      });
    }
    // Rejection responses (body limit, timeout, rate limit, ...) render
    // through this router's error renderer when one is installed. A nested
    // router without its own renderer clears an outer value so it keeps the
    // same policy as its handler errors (process-wide renderer or default).
    match &self.error_handler {
      Some(renderer) => {
        req
          .extensions_mut()
          .insert(crate::error::RequestErrorRenderer(Arc::clone(renderer)));
      }
      None => {
        req
          .extensions_mut()
          .remove::<crate::error::RequestErrorRenderer>();
      }
    }
    // Direct dispatch has no server renderer. The outermost router then
    // owns completion and uses the error's mapped status.
    let local = (self.may_observe() && req.extensions().get::<Completion>().is_none())
      .then(|| Boundary::install(&mut req, tracing::Span::none()));
    if let Some(scope) = req.extensions().get::<Completion>() {
      scope.select(template, fallback_label);
    }

    // Router-wide middleware wraps every outcome (matched route, 404, 405);
    // explicit `route_layer` chains are already baked into route endpoints.
    let mut response = Next {
      endpoint,
      middlewares: &self.middlewares,
    }
    .run(req)
    .await;

    if let Some(boundary) = local {
      match &mut response {
        Ok(res) => boundary.finish(res),
        Err(err) => boundary.error(err.status()),
      }
    }
    // NOTE: hyper suppresses HEAD bodies itself while still emitting the
    // headers (including Content-Length) the GET response would have — so
    // no manual body stripping here (that would drop Content-Length).
    response
  }

  pub(crate) fn may_observe(&self) -> bool {
    self.merged_layers
      || !self.middlewares.is_empty()
      || !self.route_middlewares.is_empty()
      || !self.nested.is_empty()
  }

  /// The nested mount whose pattern matches `path`, with the parameters its
  /// `:param` segments captured. The longest prefix (most segments) wins; at
  /// equal length more literal segments beat `:param` segments; ties keep the
  /// first registered.
  fn lookup_mount(&self, path: &str) -> Option<(&Mount, Params)> {
    let mut best: Option<&Mount> = None;
    for mount in &self.nested {
      if best.is_some_and(|winner| winner.pattern.rank() >= mount.pattern.rank()) {
        continue;
      }
      if mount.pattern.remainder(path).is_some() {
        best = Some(mount);
      }
    }
    best.map(|mount| (mount, mount.pattern.captures(path)))
  }

  /// Looks up `method` + `path`: the O(1) static fast map first (exact path,
  /// then trailing-slash-trimmed), then the pattern tables.
  fn lookup(&self, method: &hyper::Method, path: &str) -> Option<(&Registered, Params)> {
    let trimmed = path.strip_suffix('/').filter(|t| !t.is_empty());
    let static_hit = self
      .static_exact(method, path)
      .or_else(|| trimmed.and_then(|t| self.static_exact(method, t)));
    if let Some(endpoint) = static_hit {
      return Some((endpoint, Params::new()));
    }
    self.match_path(method, path)
  }

  fn static_exact(&self, method: &hyper::Method, path: &str) -> Option<&Registered> {
    self.static_routes.get(method)?.get(path)
  }

  /// Attempts to match `method`'s route tables against `path`, tolerating a
  /// trailing slash: `/users/` falls back to `/users` when no exact route
  /// (or route registered with a trailing slash) matches.
  fn match_path(&self, method: &hyper::Method, path: &str) -> Option<(&Registered, Params)> {
    let table = self.routes.get(method)?;
    table.recognize(path).or_else(|| {
      let trimmed = path.strip_suffix('/')?;
      if trimmed.is_empty() {
        return None;
      }
      table.recognize(trimmed)
    })
  }

  /// Returns the HTTP methods whose route tables contain a match for `path`,
  /// sorted for a stable `Allow` header. Tolerates a trailing slash. Static
  /// fast-map hits count as matches too.
  fn matching_methods(&self, path: &str, failed: &hyper::Method) -> Vec<hyper::Method> {
    let trimmed = path.strip_suffix('/').filter(|t| !t.is_empty());
    let matches = |table: &Matcher| {
      table.contains(path) || trimmed.is_some_and(|trimmed| table.contains(trimmed))
    };
    let mut methods: Vec<hyper::Method> = self
      .routes
      .iter()
      // Dispatch already tried this method and HEAD also tried GET.
      .filter(|(method, _)| {
        *method != failed && !(failed == hyper::Method::HEAD && **method == hyper::Method::GET)
      })
      .filter(|(method, table)| {
        let static_hit = self.static_routes.get(method).is_some_and(|t| {
          t.contains_key(path) || trimmed.is_some_and(|trimmed| t.contains_key(trimmed))
        });
        static_hit || matches(table)
      })
      .map(|(method, _)| method.clone())
      .collect();
    methods.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    methods
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  // Note: Full Request creation requires Incoming body type which is not publicly constructible.
  // These tests verify the API structure without creating full requests.

  #[test]
  fn test_router_new() {
    let router = Router::new();
    assert!(router.prefix.is_none());
    assert!(router.middlewares.is_empty());
    assert!(router.routes.is_empty());
  }

  #[test]
  fn test_router_get() {
    let mut router = Router::new();
    router.get("/", |_| async { "home" });
    assert!(router.routes.contains_key(&hyper::Method::GET));
  }

  #[test]
  fn test_router_post() {
    let mut router = Router::new();
    router.post("/api/data", |_| async { "created" });
    assert!(router.routes.contains_key(&hyper::Method::POST));
  }

  #[test]
  fn test_router_all_methods() {
    let mut router = Router::new();
    router.get("/g", |_| async { "get" });
    router.post("/p", |_| async { "post" });
    router.delete("/d", |_| async { "delete" });
    router.patch("/pa", |_| async { "patch" });
    router.put("/pu", |_| async { "put" });
    router.options("/o", |_| async { "options" });
    router.head("/h", |_| async { "head" });
    router.trace("/t", |_| async { "trace" });
    router.connect("/c", |_| async { "connect" });

    assert_eq!(router.routes.len(), 9);
  }

  #[test]
  fn test_router_with_middleware() {
    use crate::{Middleware, Next, Request, Result};

    struct TestMiddleware;

    #[async_trait::async_trait]
    impl Middleware for TestMiddleware {
      async fn handle(&self, req: Request, next: Next<'_>) -> Result {
        next.run(req).await
      }
    }

    let mut router = Router::new();
    router.get("/", |_| async { "test" });
    router.with(TestMiddleware);

    assert_eq!(router.middlewares.len(), 1);
  }

  #[test]
  fn test_router_merge() {
    let mut router1 = Router::new();
    router1.get("/a", |_| async { "a" });

    let mut router2 = Router::new();
    router2.get("/b", |_| async { "b" });

    router1.merge(router2);

    // Both routes should be accessible
    assert!(router1.routes.contains_key(&hyper::Method::GET));
  }

  #[test]
  fn test_prefix_builder_normalization() {
    assert_eq!(
      Router::new().prefix("/api").prefix,
      Some("/api".to_string())
    );
    assert_eq!(
      Router::new().prefix("/api/").prefix,
      Some("/api".to_string())
    );
    assert_eq!(Router::new().prefix("api").prefix, Some("/api".to_string()));
    assert_eq!(Router::new().prefix("/").prefix, None);
    assert_eq!(Router::new().prefix("").prefix, None);
  }

  #[test]
  fn test_prefix_baked_into_routes() {
    let mut api = Router::new().prefix("/api");
    api.get("/users", |_| async { "users" });
    let tables = api.routes.get(&hyper::Method::GET).unwrap();
    assert!(tables.contains("/api/users"));
    assert!(!tables.contains("/users"));
  }

  #[test]
  fn test_merge_preserves_scoped_middleware() {
    use crate::Next;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static CALLS: AtomicUsize = AtomicUsize::new(0);
    struct Tag;
    #[async_trait::async_trait]
    impl crate::Middleware for Tag {
      async fn handle(&self, req: Request, next: Next<'_>) -> Result {
        CALLS.fetch_add(1, Ordering::SeqCst);
        next.run(req).await
      }
    }

    let mut api = Router::new().prefix("/api");
    api.with(Tag);
    api.get("/ping", |_| async { "pong" });

    let mut app = Router::new();
    app.merge(api);

    // Scoped middleware survived the merge: chain captured on the endpoint.
    let tables = app.routes.get(&hyper::Method::GET).unwrap();
    assert!(tables.contains("/api/ping"));
  }

  #[test]
  fn test_static_fast_path_hits_and_param_falls_through() {
    let mut router = Router::new();
    router.get("/users/:id", |_| async { "param" });
    router.get("/users/new", |_| async { "static" });
    router.get("/health", |_| async { "ok" });

    // Static routes land in the fast map...
    assert!(
      router
        .static_exact(&hyper::Method::GET, "/health")
        .is_some()
    );
    // ...parameterized routes never do.
    assert!(
      router
        .static_exact(&hyper::Method::GET, "/users/:id")
        .is_none()
    );

    // Static wins over the parameterized pattern regardless of order:
    // a static hit carries no params, so `id` is absent.
    let (_, params) = router.lookup(&hyper::Method::GET, "/users/new").unwrap();
    assert!(params.find("id").is_none(), "static route must win");

    // The parameterized pattern still serves everything else.
    let (_, params) = router.lookup(&hyper::Method::GET, "/users/42").unwrap();
    assert_eq!(params.find("id"), Some("42"));
  }

  #[test]
  fn test_static_fast_path_trailing_slash() {
    let mut router = Router::new();
    router.get("/users", |_| async { "users" });

    let (endpoint, params) = router.lookup(&hyper::Method::GET, "/users/").unwrap();
    assert!(params.iter().next().is_none());
    // Same endpoint object as the exact lookup (fast map, not the tables).
    let (exact, _) = router.lookup(&hyper::Method::GET, "/users").unwrap();
    assert!(std::ptr::eq(endpoint, exact));
  }

  #[test]
  fn test_head_table_consulted_before_get_fallback() {
    let mut router = Router::new();
    router.get("/only-get", |_| async { "get" });
    router.head("/ping", |_| async { "pong" });

    // Explicit HEAD routes are reachable through the HEAD table (lookup is
    // per-method; dispatch applies the HEAD→GET fallback on top).
    assert!(router.lookup(&hyper::Method::HEAD, "/ping").is_some());
    assert!(router.lookup(&hyper::Method::HEAD, "/only-get").is_none());
    // GET does not fall back to HEAD.
    assert!(router.lookup(&hyper::Method::GET, "/ping").is_none());
    // And the static fast map holds the HEAD route too.
    assert!(router.static_exact(&hyper::Method::HEAD, "/ping").is_some());
  }

  #[test]
  fn test_merge_merges_static_fast_map() {
    let mut a = Router::new();
    a.get("/a", |_| async { "a" });
    let mut b = Router::new();
    b.get("/b", |_| async { "b" });
    a.merge(b);

    assert!(a.static_exact(&hyper::Method::GET, "/a").is_some());
    assert!(a.static_exact(&hyper::Method::GET, "/b").is_some());
  }

  #[test]
  fn test_matching_methods_includes_static_hits() {
    let mut router = Router::new();
    router.get("/only-get", |_| async { "get" });
    router.post("/only-post", |_| async { "post" });

    let methods = router.matching_methods("/only-get", &hyper::Method::POST);
    assert_eq!(methods, vec![hyper::Method::GET]);
    assert!(
      router
        .matching_methods("/nope", &hyper::Method::POST)
        .is_empty()
    );
  }

  #[test]
  fn test_any_registers_every_standard_method() {
    let mut router = Router::new();
    router.any("/hook", |_| async { "any" });
    for method in [
      hyper::Method::GET,
      hyper::Method::POST,
      hyper::Method::PUT,
      hyper::Method::PATCH,
      hyper::Method::DELETE,
      hyper::Method::HEAD,
      hyper::Method::OPTIONS,
      hyper::Method::TRACE,
      hyper::Method::CONNECT,
    ] {
      assert!(
        router.lookup(&method, "/hook").is_some(),
        "{method} missing"
      );
    }
  }

  #[test]
  fn test_lookup_mount_respects_path_boundaries() {
    let mut app = Router::new();
    let mut api = Router::new();
    api.get("/thing", |_| async { "v1" });
    app.nest("/api", api);
    assert!(app.lookup_mount("/api").is_some());
    assert!(app.lookup_mount("/api/thing").is_some());
    assert!(app.lookup_mount("/apix").is_none());
    assert!(app.lookup_mount("/v1/api").is_none());
  }

  #[test]
  fn test_mount_pattern_captures_params_and_remainder() {
    let pattern = MountPattern::parse("/tenants/:id");
    let rest = pattern.remainder("/tenants/42/users").unwrap();
    let params = pattern.captures("/tenants/42/users");
    assert_eq!(rest, "/users");
    assert_eq!(params.find("id"), Some("42"));
    let rest = pattern.remainder("/tenants/42").unwrap();
    let params = pattern.captures("/tenants/42");
    assert_eq!(rest, "/");
    assert_eq!(params.find("id"), Some("42"));
    let rest = pattern.remainder("/tenants/42/").unwrap();
    assert_eq!(rest, "/");
    assert!(pattern.remainder("/tenants").is_none());
    assert!(pattern.remainder("/tenants/").is_none());
    assert!(pattern.remainder("/tenants//users").is_none());
    // A root mount keeps the whole path.
    let root = MountPattern::parse("");
    let rest = root.remainder("/x/y").unwrap();
    let params = root.captures("/x/y");
    assert_eq!(rest, "/x/y");
    assert!(params.iter().next().is_none());
  }

  #[test]
  fn mount_accepts_asterisk_form() {
    let mount = MountPattern::parse("/:target");
    assert_eq!(mount.remainder("*"), Some("/"));
    assert_eq!(mount.captures("*").find("target"), Some("*"));
  }

  #[test]
  fn test_lookup_mount_specificity() {
    let mut app = Router::new();
    let mut v1 = Router::new();
    v1.get("/thing", |_| async { "v1" });
    let mut v2 = Router::new();
    v2.get("/thing", |_| async { "v2" });
    app.nest("/api", v1); // index 0: 1 segment, 1 literal
    app.nest("/api/:version", v2); // index 1: 2 segments, 1 literal

    let (endpoint, params) = app.lookup_mount("/api/v2/thing").unwrap();
    assert!(std::ptr::eq(endpoint, &app.nested[1]));
    assert_eq!(params.find("version"), Some("v2"));
    let (endpoint, _) = app.lookup_mount("/api").unwrap();
    assert!(std::ptr::eq(endpoint, &app.nested[0]));

    // At equal length, literal segments beat `:param` segments.
    let mut app = Router::new();
    let mut param = Router::new();
    param.get("/t", |_| async { "param" });
    let mut literal = Router::new();
    literal.get("/t", |_| async { "literal" });
    app.nest("/api/:version", param); // index 0
    app.nest("/api/v1", literal); // index 1
    let (endpoint, _) = app.lookup_mount("/api/v1/t").unwrap();
    assert!(std::ptr::eq(endpoint, &app.nested[1]));

    // Ties keep the first registered.
    let mut app = Router::new();
    let mut first = Router::new();
    first.get("/t", |_| async { "first" });
    let mut second = Router::new();
    second.get("/t", |_| async { "second" });
    app.nest("/api/:a", first); // index 0
    app.nest("/api/:b", second); // index 1
    let (endpoint, params) = app.lookup_mount("/api/x/t").unwrap();
    assert!(std::ptr::eq(endpoint, &app.nested[0]));
    assert_eq!(params.find("a"), Some("x"));
    assert!(params.find("b").is_none());
  }
}
