use std::time::Instant;

use tracing::info;

use super::completion::Completion;
use crate::{Middleware, Next, Request, RequestIdValue, Result};

/// Formatted access logs. See [`Logger::structured`] for final response events.
///
/// Logs every request with method, path, status code, and duration.
/// Uses the `tracing` crate at INFO level.
///
/// # Example
///
/// ```rust
/// # use desirable::Router;
/// use desirable::middleware::Logger;
///
/// let mut router = Router::new();
/// router.with(Logger);
/// ```
///
/// # Output Format
///
/// ```text
/// GET /users/42 -> 200 3ms
/// POST /users -> 201 12ms
/// ```
pub struct Logger;

#[async_trait::async_trait]
impl Middleware for Logger {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    let method = req.method().clone();
    let path = req.path().to_string();
    let start = Instant::now();

    let response = next.run(req).await;

    let duration = start.elapsed();
    match &response {
      Ok(res) => {
        info!(
          "{} {} -> {} {}ms",
          method,
          path,
          res.status().as_u16(),
          duration.as_millis()
        );
      }
      Err(e) => {
        info!(
          "{} {} -> ERR {}ms ({})",
          method,
          path,
          duration.as_millis(),
          e
        );
      }
    }

    response
  }
}

/// Access events emitted at response handoff or cancellation.
///
/// Construct with [`Logger::structured`]. Install before middleware that may
/// reject requests to include their responses. Each registration emits once.
#[derive(Clone, Copy, Debug)]
pub struct StructuredLogger {
  request_id: bool,
}

impl Logger {
  /// Emits an INFO event on `desirable::access` with `method`, `route`,
  /// `duration_us`, `outcome` and the final HTTP `status` when available.
  /// The outcome is `response` or `cancelled`. Duration excludes body transfer.
  ///
  /// The event uses the registered template and has no parent span. A preceding
  /// [`TraceContext`](crate::TraceContext) supplies a validated `trace_id`.
  /// Raw paths, query strings, error messages and request IDs are omitted by default.
  /// The existing request span and plain [`Logger`] still contain raw paths.
  ///
  /// ```rust
  /// use desirable::{Logger, Router, TraceContext};
  ///
  /// let mut app = Router::new();
  /// app.with(TraceContext).with(Logger::structured());
  /// app.get("/users/:id", |_| async { "ok" });
  /// ```
  #[must_use]
  pub fn structured() -> StructuredLogger {
    StructuredLogger { request_id: false }
  }
}

impl StructuredLogger {
  /// Includes `request_id` from a preceding [`RequestId`](crate::RequestId).
  /// Enable only when client-supplied identifiers are safe to log.
  #[must_use]
  pub fn with_request_id(mut self) -> Self {
    self.request_id = true;
    self
  }
}

const ACCESS_TARGET: &str = "desirable::access";

pub(crate) struct AccessLog {
  start: Instant,
  method: hyper::Method,
  request_id: Option<String>,
  trace_id: Option<String>,
}

impl AccessLog {
  pub fn finish(self, status: Option<hyper::StatusCode>, route: &str, end: Instant) {
    info!(
      target: ACCESS_TARGET,
      parent: None,
      method = self.method.as_str(),
      route = route,
      status = status.map(|code| code.as_u16()),
      duration_us = end.duration_since(self.start).as_micros() as u64,
      outcome = if status.is_some() { "response" } else { "cancelled" },
      trace_id = self.trace_id.as_deref(),
      request_id = self.request_id.as_deref(),
      "access"
    );
  }
}

#[async_trait::async_trait]
impl Middleware for StructuredLogger {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    if tracing::event_enabled!(target: ACCESS_TARGET, tracing::Level::INFO)
      && let Some(scope) = req.extensions().get::<Completion>()
    {
      scope.log(AccessLog {
        start: Instant::now(),
        method: req.method().clone(),
        request_id: if self.request_id {
          req
            .extensions()
            .get::<RequestIdValue>()
            .map(|id| id.0.clone())
        } else {
          None
        },
        trace_id: req
          .trace_context()
          .and_then(|ctx| ctx.trace_id())
          .map(str::to_owned),
      });
    }
    next.run(req).await
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::Router;

  #[tokio::test]
  async fn test_logger_middleware_exists() {
    let mut router = Router::new();
    router.get("/", |_| async { "ok" });
    router.with(Logger);
    assert_eq!(router.middleware_count(), 1);
  }
}
