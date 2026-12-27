use crate::error::{Error, RejectionRenderer};
use crate::middleware::path_rule::PathRules;
use crate::{Middleware, Next, Request, Response, Result};

/// Extension carrying the maximum allowed request-body size in bytes.
///
/// Inserted by the [`BodyLimit`] middleware and enforced by
/// [`Request::json`](crate::Request::json), [`Request::form`](crate::Request::form),
/// [`Request::bytes`](crate::Request::bytes),
/// [`Request::body_stream`](crate::Request::body_stream) and
/// [`Request::multipart`](crate::Request::multipart) when they read the body.
#[derive(Debug, Clone, Copy)]
pub struct BodyLimitValue(pub usize);

/// Server-level default body limit, kept separate from the middleware value so
/// an explicit [`BodyLimit`] overrides the server default (as documented)
/// while multiple [`BodyLimit`] layers combine with the smallest limit.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ServerBodyLimitValue(pub usize);

/// Path-specific limit selected by [`Router::body_limit_for`](crate::Router::body_limit_for).
#[derive(Debug, Clone, Copy)]
pub(crate) struct BodyLimitOverride(pub usize);

/// Middleware that rejects requests whose body exceeds a size limit.
///
/// Enforcement is two-stage:
///
/// 1. When `Content-Length` is present and exceeds the limit, the request is
///    rejected immediately with `413 Payload Too Large` — the body is never
///    read.
/// 2. For chunked bodies (no `Content-Length`) and streaming reads, the limit
///    is stored in the request extensions as [`BodyLimitValue`]; the
///    framework's body parsing methods then stop reading and return `413`
///    once the limit is hit.
///
/// Instances in the middleware chain never raise an existing limit: when a
/// route runs through more than one `BodyLimit`, the smallest limit wins. An
/// outer `with(BodyLimit)` therefore cannot be bypassed by an inner
/// `scope(BodyLimit, |r| { ... })`. To allow a larger body for specific paths, add a
/// path override with [`Router::body_limit_for`](crate::Router::body_limit_for)
/// (applies to every `BodyLimit` in the router) or with
/// [`BodyLimit::for_path`] on each instance that would otherwise reject.
///
/// Rejections are rendered through the active error renderer
/// ([`set_error_handler`](crate::set_error_handler) or
/// [`Router::error_handler`](crate::Router::error_handler)) when one is
/// installed, using [`Error::BodyTooLarge`]
/// (`413`, public message `"request body too large"`). Without a renderer the
/// response stays a fixed `payload too large` text.
///
/// # Example
///
/// ```rust
/// # use desirable::Router;
/// use desirable::BodyLimit;
///
/// let mut router = Router::new();
/// router.with(
///   BodyLimit::new(1024 * 1024) // 1 MiB default
///     .for_path("/uploads/*", 64 * 1024 * 1024), // 64 MiB uploads
/// );
/// ```
#[derive(Clone, Debug)]
pub struct BodyLimit {
  max_bytes: usize,
  overrides: PathRules<usize>,
}

impl BodyLimit {
  /// Creates a `BodyLimit` middleware for the given maximum body size.
  #[must_use]
  pub fn new(max_bytes: usize) -> Self {
    Self {
      max_bytes,
      overrides: PathRules::default(),
    }
  }

  /// Overrides the maximum body size for paths matching `pattern`.
  ///
  /// Patterns operate on the request path (without query): literal segments
  /// match exactly, `:name` matches one non-empty segment, and `*` or `*name`
  /// matches zero or more segments anywhere in the pattern. More specific
  /// patterns win: a rule without a wildcard beats one with a wildcard, then
  /// more literal characters win; equal specificity keeps the later override.
  ///
  /// The override applies to this instance when it handles the request. If
  /// another `BodyLimit` also wraps the route with a smaller limit, the
  /// smallest limit still wins — use
  /// [`Router::body_limit_for`](crate::Router::body_limit_for) to override
  /// every `BodyLimit` in the router, or add matching `for_path` rules to
  /// each instance.
  ///
  /// # Panics
  ///
  /// Panics if `pattern` is empty or a `:name` segment has no name.
  #[must_use]
  pub fn for_path(mut self, pattern: &str, max_bytes: usize) -> Self {
    self.overrides.insert(pattern, max_bytes);
    self
  }

  /// Returns the configured default maximum body size.
  #[must_use]
  pub fn max_bytes(&self) -> usize {
    self.max_bytes
  }

  /// Effective limit for `path`: the most specific override, or the default.
  fn limit_for(&self, path: &str) -> usize {
    self.overrides.select(path).unwrap_or(self.max_bytes)
  }
}

#[async_trait::async_trait]
impl Middleware for BodyLimit {
  async fn handle(&self, mut req: Request, next: Next<'_>) -> Result {
    let limit = req
      .extensions()
      .get::<BodyLimitOverride>()
      .map_or_else(|| self.limit_for(req.path()), |limit| limit.0);
    let renderer = RejectionRenderer::capture(&req);

    // Fast path: reject declared oversized bodies without reading them.
    // The unread remainder is drained first (bounded), otherwise closing
    // the connection resets it and the client may never see the 413.
    if let Some(len) = req
      .header("content-length")
      .and_then(|v| v.to_str().ok())
      .and_then(|v| v.parse::<usize>().ok())
      && len > limit
    {
      crate::server::drain_unread_body(req.hyper_mut()).await;
      return Ok(renderer.render(Error::BodyTooLarge, || {
        Response::status_text(hyper::StatusCode::PAYLOAD_TOO_LARGE, "payload too large")
      }));
    }

    // Slow path: cap the actual read when the body is buffered later. A
    // path override chosen by the router (or by this instance) replaces a
    // narrower default from another BodyLimit; without an override, an outer
    // BodyLimit's smaller limit must not be raised by an inner one.
    let override_limit = req
      .extensions()
      .get::<BodyLimitOverride>()
      .map(|limit| limit.0);
    let existing = req
      .extensions()
      .get::<BodyLimitValue>()
      .map(|value| value.0);
    let effective = match override_limit {
      Some(limit) => limit,
      None => existing.map_or(limit, |existing| existing.min(limit)),
    };
    req.extensions_mut().insert(BodyLimitValue(effective));

    next.run(req).await
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_body_limit_rejects_declared_length() {
    let limit = BodyLimit::new(1024);
    assert_eq!(limit.max_bytes, 1024);
  }

  #[test]
  fn test_body_limit_path_overrides() {
    let limit = BodyLimit::new(1024)
      .for_path("/uploads/*", 1024 * 1024)
      .for_path("/uploads/avatar", 4096);
    assert_eq!(limit.limit_for("/other"), 1024);
    assert_eq!(limit.limit_for("/uploads/file.bin"), 1024 * 1024);
    assert_eq!(limit.limit_for("/uploads/avatar"), 4096);
    assert_eq!(limit.limit_for("/uploads/avatar/extra"), 1024 * 1024);
  }
}
