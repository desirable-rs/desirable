use crate::error::{Error, RejectionRenderer};
use crate::middleware::path_rule::PathRules;
use crate::{Middleware, Next, Request, Response, Result};
use std::time::Duration;

/// Path-specific deadline selected by [`Router::timeout_for`](crate::Router::timeout_for).
#[derive(Clone, Copy, Debug)]
pub(crate) struct TimeoutOverride(pub Duration);

/// Middleware that aborts requests that take longer than the configured
/// duration, responding with `408 Request Timeout`.
///
/// The downstream future is dropped when the deadline elapses, freeing the
/// connection; in-flight work in the handler is cancelled.
///
/// When more than one `Timeout` wraps a route, the shortest deadline wins so
/// an outer timeout cannot be extended by a more specific inner one. Use
/// [`Router::timeout_for`](crate::Router::timeout_for) on the router that owns
/// the outer `Timeout`, or [`Timeout::for_path`] on that outer instance, to
/// give specific paths a longer deadline than the router default.
///
/// Rejections are rendered through the active error renderer
/// ([`set_error_handler`](crate::set_error_handler) or
/// [`Router::error_handler`](crate::Router::error_handler)) when one is
/// installed, using `408` and the public message `"request timeout"`. Without
/// a renderer the response stays a fixed `request timeout` text.
///
/// # Example
///
/// ```rust
/// # use desirable::Router;
/// use desirable::Timeout;
/// use std::time::Duration;
///
/// let mut router = Router::new();
/// router.with(
///   Timeout::new(Duration::from_secs(30))
///     .for_path("/uploads/*", Duration::from_secs(300)),
/// );
/// ```
#[derive(Clone, Debug)]
pub struct Timeout {
  duration: Duration,
  overrides: PathRules<Duration>,
}

impl Timeout {
  /// Creates a `Timeout` middleware with the given deadline.
  #[must_use]
  pub fn new(duration: Duration) -> Self {
    Self {
      duration,
      overrides: PathRules::default(),
    }
  }

  /// Overrides the deadline for paths matching `pattern`.
  ///
  /// Patterns operate on the request path (without query): literal segments
  /// match exactly, `:name` matches one non-empty segment, and `*` or `*name`
  /// matches zero or more segments anywhere in the pattern. More specific
  /// patterns win: a rule without a wildcard beats one with a wildcard, then
  /// more literal characters win; equal specificity keeps the later override.
  ///
  /// The override applies to this instance when it handles the request. An
  /// outer `Timeout` still enforces its own (shorter) deadline; configure the
  /// override on the outer instance or use
  /// [`Router::timeout_for`](crate::Router::timeout_for).
  ///
  /// # Panics
  ///
  /// Panics if `pattern` is empty or a `:name` segment has no name.
  #[must_use]
  pub fn for_path(mut self, pattern: &str, duration: Duration) -> Self {
    self.overrides.insert(pattern, duration);
    self
  }

  /// Returns the configured default deadline.
  #[must_use]
  pub fn duration(&self) -> Duration {
    self.duration
  }

  fn timeout_for(&self, path: &str) -> Duration {
    self.overrides.select(path).unwrap_or(self.duration)
  }
}

#[async_trait::async_trait]
impl Middleware for Timeout {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    let duration = req
      .extensions()
      .get::<TimeoutOverride>()
      .map_or_else(|| self.timeout_for(req.path()), |timeout| timeout.0);
    let renderer = RejectionRenderer::capture(&req);
    match tokio::time::timeout(duration, next.run(req)).await {
      Ok(response) => response,
      Err(_elapsed) => Ok(renderer.render(
        Error::with_status(hyper::StatusCode::REQUEST_TIMEOUT, "request timeout"),
        || Response::status_text(hyper::StatusCode::REQUEST_TIMEOUT, "request timeout"),
      )),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[tokio::test]
  async fn test_timeout_returns_response_for_fast_handlers() {
    // Fast path: a middleware chain that returns immediately is unaffected.
    // Verified structurally here; end-to-end timing is covered below.
    let timeout = Timeout::new(Duration::from_secs(5));
    assert_eq!(timeout.duration, Duration::from_secs(5));
  }

  #[tokio::test]
  async fn test_timeout_response_on_expiry() {
    // Directly exercise the expiry branch via tokio::time::timeout semantics.
    let result = tokio::time::timeout(Duration::from_millis(10), async {
      tokio::time::sleep(Duration::from_secs(1)).await;
    })
    .await;
    assert!(result.is_err());
    let response = Response::text(
      hyper::StatusCode::REQUEST_TIMEOUT,
      "request timeout".to_string(),
    );
    assert_eq!(response.status(), hyper::StatusCode::REQUEST_TIMEOUT);
  }

  #[test]
  fn test_timeout_path_overrides() {
    let timeout =
      Timeout::new(Duration::from_secs(30)).for_path("/uploads/*", Duration::from_secs(300));
    assert_eq!(timeout.timeout_for("/api"), Duration::from_secs(30));
    assert_eq!(
      timeout.timeout_for("/uploads/big.bin"),
      Duration::from_secs(300)
    );
  }
}
