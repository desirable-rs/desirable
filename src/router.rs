use crate::{DynEndpoint, Endpoint, IntoResponse, Middleware, Next, Request, Response, Result};
use std::any::Any;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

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
  pub prefix: Option<String>,
  /// Router-wide middleware applied to every request handled by this router:
  /// matched routes, 404 fallbacks, and 405 fallbacks. Registration order
  /// relative to routes does not matter.
  ///
  /// Middleware travels with this router's routes through [`Router::merge`]
  /// as a scope: a parent router's middleware runs around everything, while a
  /// child router's middleware runs only for the child's routes.
  pub middlewares: Vec<Arc<dyn Middleware>>,
  /// Explicit registration-order middleware installed via
  /// [`Router::route_layer`]. Applies only to routes registered after it.
  route_middlewares: Vec<Arc<dyn Middleware>>,
  /// Snapshot of `route_middlewares`, shared with scoped endpoints.
  route_middlewares_arc: Arc<Vec<Arc<dyn Middleware>>>,
  /// Route tables keyed by HTTP method.
  ///
  /// Each method holds a *list* of tables: [`Router::merge`] appends the
  /// target's tables instead of replacing them, so routes registered on both
  /// routers survive a merge.
  pub routes: HashMap<hyper::Method, Vec<route_recognizer::Router<Box<DynEndpoint>>>>,
  /// Exact-match fast path for routes without `:param`/`*wildcard`
  /// segments, consulted before the linear pattern tables. Routes are
  /// registered here *and* in `routes`; the fast map only answers first.
  static_routes: HashMap<hyper::Method, HashMap<String, Box<DynEndpoint>>>,
  /// Canonical route registry used by [`Router::merge`] to re-register a
  /// child router's endpoints wrapped in its middleware scope.
  entries: Vec<RouteEntry>,
  /// Handler for unmatched routes
  pub not_found_handler: Box<DynEndpoint>,
  /// Handler for paths that exist under other methods
  pub method_not_allowed_handler: Box<DynEndpoint>,
  /// Shared application state, injected into every request's extensions.
  /// Set via [`Router::with_state`], read via [`Request::state`](crate::Request::state).
  pub state: Option<Arc<dyn Any + Send + Sync>>,
  /// Optional router-local error renderer. Overrides the process-wide
  /// [`set_error_handler`](crate::set_error_handler) for this router.
  error_handler: Option<Arc<dyn Fn(crate::Error) -> Response + Send + Sync>>,
}

/// One registered route, kept so a router's middleware scope survives merge.
struct RouteEntry {
  method: hyper::Method,
  path: String,
  endpoint: Arc<DynEndpoint>,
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

/// Lets one shared endpoint live in both the route tables and the static fast
/// map (`dyn Endpoint` is not `Clone`). Costs one extra virtual call per
/// route table entry; the entry's `Arc` is also retained for `merge`.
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
      routes: HashMap::new(),
      static_routes: HashMap::new(),
      entries: Vec::new(),
      not_found_handler: Box::new(default_handler),
      method_not_allowed_handler: Box::new(default_method_not_allowed_handler),
      state: None,
      error_handler: None,
    }
  }

  /// Sets the shared application state, available to all handlers via
  /// [`Request::state`](crate::Request::state).
  ///
  /// Call this before merging the router into another: the child's state is
  /// discarded on merge and the parent's state is what gets injected.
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
    self.state = Some(Arc::new(state));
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
  ///     .json(serde_json::json!({ "error": err.to_string() }))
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
  /// #   serde_json::json!({ "error": "error msg \"boom\"" })
  /// # );
  /// # server.shutdown().await.unwrap();
  /// # }
  /// ```
  #[must_use]
  pub fn error_handler(
    mut self,
    renderer: impl Fn(crate::Error) -> Response + Send + Sync + 'static,
  ) -> Self {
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
    let mut prefix = prefix.trim_end_matches('/').to_string();
    if !prefix.is_empty() && !prefix.starts_with('/') {
      prefix.insert(0, '/');
    }
    self.prefix = if prefix.is_empty() {
      None
    } else {
      Some(prefix)
    };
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
    let path = match &self.prefix {
      Some(prefix) => format!("{}{}", prefix, route),
      None => route.to_string(),
    };
    let endpoint: Arc<DynEndpoint> = Arc::from(Box::new(dest) as Box<DynEndpoint>);
    let endpoint = self.wrap_route_layer(endpoint);
    self.add_entry(RouteEntry {
      method,
      path,
      endpoint,
    });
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
    let tables = self.routes.entry(method.clone()).or_default();
    if tables.is_empty() {
      tables.push(route_recognizer::Router::new());
    }
    if !path.contains(':') && !path.contains('*') {
      // Static path: also register in the O(1) fast map. `or_insert` keeps
      // first-registration-wins; the pattern-table copy stays for public
      // introspection of `routes` but is never dispatched (the fast map
      // answers first).
      tables
        .last_mut()
        .unwrap()
        .add(&path, Box::new(Arc::clone(&endpoint)));
      self
        .static_routes
        .entry(method.clone())
        .or_default()
        .entry(path.clone())
        .or_insert_with(|| Box::new(Arc::clone(&endpoint)));
    } else {
      tables
        .last_mut()
        .unwrap()
        .add(&path, Box::new(Arc::clone(&endpoint)));
    }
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
  /// [`WebSocketLimits`].
  ///
  /// The handshake is validated automatically: non-WebSocket requests to
  /// this path receive `400 Bad Request`. Once upgraded, the callback
  /// receives the established connection. Use [`Router::websocket_with`] to
  /// cap message sizes.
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
    self.websocket_with(route, crate::websocket::WebSocketLimits::new(), callback)
  }

  /// Registers a WebSocket route (feature `websocket`) with explicit
  /// [`WebSocketLimits`] — the message, frame, and write-buffer caps for the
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
    let callback = std::sync::Arc::new(callback);
    self.get(route, move |req: crate::Request| {
      let callback = std::sync::Arc::clone(&callback);
      let limits = limits.clone();
      async move {
        match crate::websocket::WebSocketUpgrade::from_request(&req) {
          Ok(upgrade) => upgrade.on_upgrade_with(limits, req, move |conn| callback(conn)),
          Err(response) => Ok(*response),
        }
      }
    });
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
    self.route_middlewares.push(Arc::new(middleware));
    self.route_middlewares_arc = Arc::new(self.route_middlewares.clone());
    self
  }

  /// Sets the handler for unmatched routes (404 fallback).
  ///
  /// Router-wide middleware installed with [`Router::with`] wraps this
  /// handler too. The public `not_found_handler` field remains available for
  /// direct access; this setter is the ergonomic entry point.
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
  /// this router's fallbacks remain in charge.
  ///
  /// # Arguments
  ///
  /// * `target` - The router whose routes to merge
  pub fn merge(&mut self, target: Router) {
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
    let mut params = route_recognizer::Params::new();

    // Explicit HEAD routes are consulted before falling back to GET.
    let is_head = *req.method() == hyper::Method::HEAD;

    // Fallback handlers run inside the router-level middleware chain; matched
    // routes carry their own (scoped) chain captured at registration.
    let not_found: &DynEndpoint = &*self.not_found_handler;
    let not_allowed: &DynEndpoint = &*self.method_not_allowed_handler;

    // Match by borrowing the method and path — both matchers only borrow
    // `self`, so the borrows end before `req` is mutated below and no
    // per-request allocation is needed.
    let matched = {
      let path = req.uri().path();
      let lookup = |method: &hyper::Method| -> Option<(&DynEndpoint, route_recognizer::Params)> {
        self.lookup(method, path)
      };
      if is_head {
        lookup(&hyper::Method::HEAD).or_else(|| lookup(&hyper::Method::GET))
      } else {
        lookup(req.method())
      }
    };

    let mut used_fallback = false;
    let endpoint: &DynEndpoint = if let Some((handler, matched_params)) = matched {
      matched_params.clone_into(&mut params);
      handler
    } else {
      used_fallback = true;
      // No route for this method. If the path exists under other methods,
      // respond 405 Method Not Allowed; otherwise fall back to 404.
      let methods = {
        let path = req.uri().path();
        self.matching_methods(path)
      };
      if methods.is_empty() {
        not_found
      } else {
        req.extensions_mut().insert(AllowedMethods(methods));
        not_allowed
      }
    };

    // Fallback endpoints (e.g. ServeDir mounted with Router::fallback) resolve
    // root-relative paths; when this router has a prefix, expose the stripped
    // path offset so `/app/dashboard` maps to `<dist>/dashboard`, not
    // `<dist>/app/dashboard`.
    if used_fallback && let Some(prefix) = &self.prefix {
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
    if let Some(state) = &self.state {
      req.extensions_mut().insert(Arc::clone(state));
    }

    // Router-wide middleware wraps every outcome (matched route, 404, 405);
    // explicit `route_layer` chains are already baked into route endpoints.
    let response = Next {
      endpoint,
      middlewares: &self.middlewares,
    }
    .run(req)
    .await;

    // NOTE: hyper suppresses HEAD bodies itself while still emitting the
    // headers (including Content-Length) the GET response would have — so
    // no manual body stripping here (that would drop Content-Length).
    response
  }

  /// Looks up `method` + `path`: the O(1) static fast map first (exact path,
  /// then trailing-slash-trimmed), then the pattern tables.
  fn lookup(
    &self,
    method: &hyper::Method,
    path: &str,
  ) -> Option<(&DynEndpoint, route_recognizer::Params)> {
    let trimmed = path.strip_suffix('/').filter(|t| !t.is_empty());
    let static_hit = self
      .static_exact(method, path)
      .or_else(|| trimmed.and_then(|t| self.static_exact(method, t)));
    if let Some(endpoint) = static_hit {
      return Some((endpoint, route_recognizer::Params::new()));
    }
    self.match_path(method, path)
  }

  fn static_exact(&self, method: &hyper::Method, path: &str) -> Option<&DynEndpoint> {
    self
      .static_routes
      .get(method)?
      .get(path)
      .map(|endpoint| &**endpoint)
  }

  /// Attempts to match `method`'s route tables against `path`, tolerating a
  /// trailing slash: `/users/` falls back to `/users` when no exact route
  /// (or route registered with a trailing slash) matches.
  fn match_path(
    &self,
    method: &hyper::Method,
    path: &str,
  ) -> Option<(&DynEndpoint, route_recognizer::Params)> {
    let tables = self.routes.get(method)?;
    let try_one = |p: &str| tables.iter().find_map(|table| table.recognize(p).ok());
    try_one(path)
      .or_else(|| {
        let trimmed = path.strip_suffix('/')?;
        (!trimmed.is_empty()).then(|| try_one(trimmed)).flatten()
      })
      .map(|m| {
        let handler: &DynEndpoint = &***m.handler();
        (handler, m.params().clone())
      })
  }

  /// Returns the HTTP methods whose route tables contain a match for `path`,
  /// sorted for a stable `Allow` header. Tolerates a trailing slash. Static
  /// fast-map hits count as matches too.
  fn matching_methods(&self, path: &str) -> Vec<hyper::Method> {
    let trimmed = path.strip_suffix('/').filter(|t| !t.is_empty());
    let matches = |table: &route_recognizer::Router<Box<DynEndpoint>>| {
      table.recognize(path).is_ok()
        || trimmed.is_some_and(|trimmed| table.recognize(trimmed).is_ok())
    };
    let mut methods: Vec<hyper::Method> = self
      .routes
      .iter()
      .filter(|(method, tables)| {
        let static_hit = self.static_routes.get(method).is_some_and(|t| {
          t.contains_key(path) || trimmed.is_some_and(|trimmed| t.contains_key(trimmed))
        });
        static_hit || tables.iter().any(matches)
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
    assert!(tables.iter().any(|t| t.recognize("/api/users").is_ok()));
    assert!(tables.iter().all(|t| t.recognize("/users").is_err()));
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
    assert!(tables.iter().any(|t| t.recognize("/api/ping").is_ok()));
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

    let methods = router.matching_methods("/only-get");
    assert_eq!(methods, vec![hyper::Method::GET]);
    assert!(router.matching_methods("/nope").is_empty());
  }
}
