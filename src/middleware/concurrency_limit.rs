use std::sync::Arc;
use std::time::Duration;

use hyper::{
  StatusCode,
  header::{self, HeaderValue},
};
use tokio::sync::Semaphore;

use crate::error::{Error, RejectionRenderer};
use crate::middleware::path_rule::PathRules;
use crate::{Middleware, Next, Request, Response, Result};

/// Limits simultaneous downstream requests without queuing them.
///
/// At capacity, responds immediately with 503 and `Retry-After: 1`.
/// Clones share capacity. Use separate instances for independent route groups.
/// A slot is released when the downstream future returns or is dropped,
/// including on timeout or unwind. Streaming bodies and upgraded connections
/// do not hold slots after the response is returned.
///
/// Use [`ConcurrencyLimit::except`] / [`ConcurrencyLimit::skip_paths`] to keep
/// health checks, metrics or static paths outside the limiter when the pool is
/// installed router-wide.
///
/// # Example
///
/// ```rust
/// use desirable::{ConcurrencyLimit, Router};
///
/// let mut jobs = Router::new();
/// jobs.with(ConcurrencyLimit::new(8));
/// jobs.post("/run", |_| async { "accepted" });
///
/// let mut app = Router::new();
/// app.get("/health", |_| async { "ok" });
/// app.nest("/jobs", jobs);
/// ```
#[derive(Clone, Debug)]
pub struct ConcurrencyLimit {
  slots: Arc<Semaphore>,
  retry_after: HeaderValue,
  skip: PathRules<()>,
}

impl ConcurrencyLimit {
  /// Allows up to `max` downstream futures to run at once.
  ///
  /// # Panics
  ///
  /// Panics if `max` is zero or exceeds Tokio's semaphore capacity.
  #[must_use]
  pub fn new(max: usize) -> Self {
    assert!(max > 0, "concurrency limit must be positive");
    Self {
      slots: Arc::new(Semaphore::new(max)),
      retry_after: HeaderValue::from_static("1"),
      skip: PathRules::default(),
    }
  }

  /// Sets the retry hint on 503 responses. Fractional seconds round up.
  /// This does not delay requests or reserve a future slot.
  #[must_use]
  pub fn retry_after(mut self, delay: Duration) -> Self {
    let seconds = delay
      .as_secs()
      .saturating_add(u64::from(delay.subsec_nanos() != 0));
    self.retry_after = HeaderValue::from(seconds);
    self
  }

  /// Skips the concurrency limit for paths matching `pattern`.
  ///
  /// Patterns use route syntax (`:name`, and `*`/`*name` for zero or more
  /// segments anywhere in the pattern) and match the request path. Skipped
  /// requests pass straight to the next handler without taking a slot or
  /// being rejected.
  ///
  /// # Panics
  ///
  /// Panics if `pattern` is empty or a `:name` segment has no name.
  #[must_use]
  pub fn except(mut self, pattern: &str) -> Self {
    self.skip.insert(pattern, ());
    self
  }

  /// Skips the concurrency limit for each path pattern in `patterns`;
  /// equivalent to chained [`ConcurrencyLimit::except`] calls.
  #[must_use]
  pub fn skip_paths<I, S>(mut self, patterns: I) -> Self
  where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
  {
    for pattern in patterns {
      self.skip.insert(pattern.as_ref(), ());
    }
    self
  }
}

#[async_trait::async_trait]
impl Middleware for ConcurrencyLimit {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    if self.skip.select(req.path()).is_some() {
      return next.run(req).await;
    }
    let Ok(_permit) = self.slots.try_acquire() else {
      let renderer = RejectionRenderer::capture(&req);
      let response = renderer.render(
        Error::with_status(StatusCode::SERVICE_UNAVAILABLE, "service unavailable"),
        || Response::status_text(StatusCode::SERVICE_UNAVAILABLE, "service unavailable"),
      );
      return Ok(
        response
          .with_header(header::RETRY_AFTER, self.retry_after.clone())
          .with_header(header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
      );
    };
    next.run(req).await
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  #[should_panic(expected = "concurrency limit must be positive")]
  fn rejects_empty_pool() {
    let _ = ConcurrencyLimit::new(0);
  }

  #[test]
  fn retry_hint_rounds_up_without_overflow() {
    for (delay, expected) in [
      (Duration::ZERO, "0"),
      (Duration::from_nanos(1), "1"),
      (Duration::from_secs(2), "2"),
      (Duration::MAX, "18446744073709551615"),
    ] {
      assert_eq!(
        ConcurrencyLimit::new(1).retry_after(delay).retry_after,
        expected
      );
    }
  }
}
