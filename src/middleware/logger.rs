use std::time::Instant;

use tracing::info;

use super::completion::Completion;
use crate::{Middleware, Next, Request, Result};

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

/// Response metadata supplied to a [`StructuredLogger`] hook.
#[derive(Clone, Copy, Debug)]
pub struct AccessResponse<'a> {
  status: Option<hyper::StatusCode>,
  route: &'a str,
  duration: std::time::Duration,
}

impl<'a> AccessResponse<'a> {
  /// Final HTTP status, or `None` when the request was cancelled.
  #[must_use]
  pub fn status(&self) -> Option<hyper::StatusCode> {
    self.status
  }

  /// Registered route template, or a reserved fallback label.
  #[must_use]
  pub fn route(&self) -> &'a str {
    self.route
  }

  /// Time from middleware entry to response handoff, excluding body transfer.
  #[must_use]
  pub fn duration(&self) -> std::time::Duration {
    self.duration
  }

  /// Whether a response was produced (`true`) or the request was cancelled.
  #[must_use]
  pub fn completed(&self) -> bool {
    self.status.is_some()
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

type ResponseHook = std::sync::Arc<dyn Fn(AccessResponse<'_>) + Send + Sync>;

/// [`StructuredLogger`] with a response hook installed through
/// [`StructuredLogger::on_response`].
#[derive(Clone)]
pub struct HookedStructuredLogger {
  request_id: bool,
  hook: ResponseHook,
}

impl std::fmt::Debug for HookedStructuredLogger {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("HookedStructuredLogger")
      .field("request_id", &self.request_id)
      .finish_non_exhaustive()
  }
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

  /// Emits structured access events and calls `hook` once per event with the
  /// final status, route template and response time. Equivalent to
  /// `Logger::structured().on_response(hook)`.
  #[must_use]
  pub fn structured_on_response(
    hook: impl Fn(AccessResponse<'_>) + Send + Sync + 'static,
  ) -> HookedStructuredLogger {
    HookedStructuredLogger {
      request_id: false,
      hook: std::sync::Arc::new(hook),
    }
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

  /// Calls `hook` once per access event with the final status, route and
  /// response time.
  ///
  /// The hook is shared by every clone of the returned middleware and runs at
  /// response handoff or cancellation. It receives no request headers, query
  /// or body. Keep it fast and non-blocking: it runs inside the request
  /// boundary.
  ///
  /// # Example
  ///
  /// ```rust
  /// use desirable::{Logger, Router};
  ///
  /// let mut app = Router::new();
  /// app.with(Logger::structured().on_response(|response| {
  ///   let status = response.status().map(|s| s.as_u16()).unwrap_or(0);
  ///   println!("route={} status={} us={}", response.route(), status, response.duration().as_micros());
  /// }));
  /// # let _ = app;
  /// ```
  #[must_use]
  pub fn on_response(
    self,
    hook: impl Fn(AccessResponse<'_>) + Send + Sync + 'static,
  ) -> HookedStructuredLogger {
    HookedStructuredLogger {
      request_id: self.request_id,
      hook: std::sync::Arc::new(hook),
    }
  }
}

impl HookedStructuredLogger {
  /// Includes `request_id` from a preceding [`RequestId`](crate::RequestId).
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
  hook: Option<ResponseHook>,
}

impl AccessLog {
  pub fn finish(self, status: Option<hyper::StatusCode>, route: &str, end: Instant) {
    let duration = end.duration_since(self.start);
    if let Some(hook) = &self.hook {
      hook(AccessResponse {
        status,
        route,
        duration,
      });
    }
    info!(
      target: ACCESS_TARGET,
      parent: None,
      method = self.method.as_str(),
      route = route,
      status = status.map(|code| code.as_u16()),
      duration_us = duration.as_micros() as u64,
      outcome = if status.is_some() { "response" } else { "cancelled" },
      trace_id = self.trace_id.as_deref(),
      request_id = self.request_id.as_deref(),
      "access"
    );
  }
}

fn register_access_log(req: &Request, request_id: bool, hook: Option<ResponseHook>) {
  let event_enabled = tracing::event_enabled!(target: ACCESS_TARGET, tracing::Level::INFO);
  if !event_enabled && hook.is_none() {
    return;
  }
  let Some(scope) = req.extensions().get::<Completion>() else {
    return;
  };
  scope.log(AccessLog {
    start: Instant::now(),
    method: req.method().clone(),
    request_id: if request_id {
      req.request_id().map(str::to_owned)
    } else {
      None
    },
    trace_id: req
      .trace_context()
      .and_then(|ctx| ctx.trace_id())
      .map(str::to_owned),
    hook,
  });
}

#[async_trait::async_trait]
impl Middleware for StructuredLogger {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    register_access_log(&req, self.request_id, None);
    next.run(req).await
  }
}

#[async_trait::async_trait]
impl Middleware for HookedStructuredLogger {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    register_access_log(&req, self.request_id, Some(self.hook.clone()));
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
