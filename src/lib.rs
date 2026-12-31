//! desirable - A minimal and pragmatic Rust web application framework.
//!
//! This crate provides a lightweight HTTP server framework built on top of [hyper](https://github.com/hyperium/hyper).
//! It is inspired by [axum](https://github.com/tokio-rs/axum), [tide](https://github.com/http-rs/tide), and [tinyweb](https://github.com/zzzdong/tinyweb).
//!
//! # Quick Start
//!
//! ```rust,no_run
//! use desirable::{Router, Result};
//! use std::env;
//!
//! #[tokio::main]
//! async fn main() -> Result<()> {
//!   let mut router = Router::new();
//!   router.get("/", |_| async { "Hello, World!" });
//!
//!   let addr = env::args()
//!     .nth(1)
//!     .unwrap_or_else(|| "127.0.0.1:3000".to_string());
//!
//!   desirable::new(&addr).run(router).await
//! }
//! ```
//!
//! # Features
//!
//! - **Router** - HTTP method routing with path parameter support, fallbacks, and router-wide middleware
//! - **Middleware** - composable middleware stack
//! - **Request/Response** - ergonomic HTTP types, including SSE helpers
//! - **Static Files** - file and directory serving with SPA fallback
//! - **Async/Await** - fully asynchronous throughout

pub mod body;
pub mod cors;
mod encoding;
pub mod error;
pub mod fs;
pub mod health;
pub mod into_response;
pub mod kernel;
mod media;
pub mod middleware;
#[cfg(feature = "multipart")]
pub mod multipart;
pub mod params;
pub mod request;
pub mod response;
pub mod router;
pub mod server;
pub mod session;
pub mod sse;
pub mod task;
/// Testing helpers: [`TestServer`](test::TestServer) runs a router on an
/// ephemeral port and [`TestClient`](test::TestClient) talks to one in memory
/// without a socket — a shared request API, an opt-in cookie jar, and
/// streamed request bodies, with zero extra dependencies.
pub mod test;
#[cfg(feature = "tls")]
pub mod tls;
pub mod types;
pub mod validation;
#[cfg(feature = "websocket")]
pub mod websocket;

pub use body::{Body, BodySender, BoxError};
pub use cors::Cors;
pub use error::{
  Error, clear_error_handler, error_msg, invalid_param, missing_param, set_error_handler,
};
pub use fs::{ServeDir, ServeFile, ServeOptions, resolve_within};
pub use health::Health;
pub use into_response::IntoResponse;
pub use kernel::{DynEndpoint, Endpoint, Middleware, Next};
pub use middleware::{
  AccessResponse, BodyLimit, ConcurrencyLimit, Csrf, Logger, MemoryRateLimitStore, Metrics,
  MetricsSnapshot, ROUTE_BOUNDS_US, RateLimit, RateLimitDecision, RateLimitKey, RateLimitPolicy,
  RateLimitStore, RequestId, RequestIdValue, RequireContentType, RouteSnapshot, SecurityHeaders,
  SessionHandle, SessionLayer, StoreErrorPolicy, StructuredLogger, Timeout, TraceContext,
  TraceMetadata, guard,
};
#[cfg(feature = "compression")]
pub use middleware::{Compression, CompressionBuilder, ConfiguredCompression};
#[cfg(feature = "redis")]
pub use middleware::{DEFAULT_REDIS_RATE_LIMIT_PREFIX, RedisRateLimitStore};
pub use params::Params;
pub use request::{Request, RequestBodyStream};
pub use response::Response;
pub use router::{AllowedMethods, RouteConflict, Router};
pub use server::Server;
pub use session::{
  MemorySessionStore, Session, SessionConfig, SessionConfigError, SessionError, SessionManager,
  SessionStore,
};
pub use sse::{Sse, SseReplay};
pub use task::SpawnError;
#[cfg(feature = "tls")]
pub use tls::server_config_from_pem;
#[cfg(feature = "websocket")]
pub use websocket::{
  WebSocketCloseReason, WebSocketConn, WebSocketContext, WebSocketError, WebSocketLimits,
  WebSocketMetrics, WebSocketMetricsSnapshot, WebSocketOptions, WebSocketReceiver, WebSocketSender,
  WebSocketTrySendError, WebSocketUpgrade,
};

pub use types::{AnyResult, HyperRequest, HyperResponse, Result};
pub use validation::{FieldError, Validate, Validation};

#[cfg(feature = "multipart")]
pub use multipart::{MultipartError, MultipartField};

pub use bytes::Bytes;
pub use cookie::{Cookie, SameSite};
pub use middleware::body_limit::BodyLimitValue;
pub use request::ClientIp;

/// Creates a new [`Server`] bound to the given address.
///
/// This is a convenience function for quickly setting up a server.
/// For more control over server configuration, use [`Server::bind`] directly.
///
/// # Examples
///
/// ```rust,no_run
/// use desirable::{Router, Result};
///
/// #[tokio::main]
/// async fn main() -> Result<()> {
///   let router = Router::new();
///   desirable::new("127.0.0.1:8080").run(router).await
/// }
/// ```
#[must_use]
pub fn new(addr: &str) -> Server {
  Server::bind(addr)
}

// re-export
pub use hyper::header;
pub use hyper::http;

/// Compiles the README's code blocks as doctests, so their examples cannot
/// drift from the API. The module exists only while `cargo test --doc` runs
/// and never appears in the rendered documentation.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme {}

#[cfg(doctest)]
#[doc = include_str!("../docs/migration-5.md")]
mod migration_5 {}

#[cfg(doctest)]
#[doc = include_str!("../docs/migration-6.md")]
mod migration_6 {}

#[cfg(doctest)]
#[doc = include_str!("../docs/migration-7.md")]
mod migration_7 {}

#[cfg(doctest)]
#[doc = include_str!("../docs/composition.md")]
mod composition_guide {}

#[cfg(doctest)]
#[doc = include_str!("../docs/deployment.md")]
mod deployment_guide {}

#[cfg(doctest)]
#[doc = include_str!("../docs/upgrading.md")]
mod upgrading_guide {}
