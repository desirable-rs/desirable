//! Request checks that run before the downstream handler.
use crate::error::RejectionRenderer;
use crate::{Error, Middleware, Next, Request, Result};

/// Turn a synchronous check into middleware without consuming the body.
///
/// A successful check forwards the request once. Errors are rendered by
/// the active router or global error handler and returned to outer layers.
/// For checks requiring I/O implement [`Middleware`] directly.
///
/// ```rust
/// use desirable::{Error, Router, guard};
///
/// let mut app = Router::new();
/// app.scope(guard(|req| {
///   if req.param::<u64>("id")? == 0 {
///     return Err(Error::validation("id", "id must be positive"));
///   }
///   Ok(())
/// }), |routes| {
///   routes.get("/users/:id", |_| async { "ok" });
/// });
/// ```
pub fn guard(check: impl Fn(&Request) -> Result<()> + Send + Sync + 'static) -> impl Middleware {
  Guard(check)
}

struct Guard<F>(F);

#[async_trait::async_trait]
impl<F> Middleware for Guard<F>
where
  F: Fn(&Request) -> Result<()> + Send + Sync + 'static,
{
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    if let Err(err) = (self.0)(&req) {
      return Ok(RejectionRenderer::reject(&req, err));
    }
    next.run(req).await
  }
}

/// Require a single matching Content-Type before dispatching a request.
///
/// Missing, repeated, malformed or unsupported media types return
/// [`Error::UnsupportedMediaType`] (415). Parameters such as charset
/// do not change the selected parser. No charset conversion is performed.
/// Use [`Router::scope`](crate::Router::scope) on routes expecting bodies.
/// A router-wide installation also checks GET, OPTIONS and fallback requests.
#[derive(Debug, Clone, Copy)]
pub struct RequireContentType(Format);

#[derive(Debug, Clone, Copy)]
enum Format {
  Json,
  Form,
}

impl RequireContentType {
  /// Accept `application/json` and application subtypes ending in `+json`.
  #[must_use]
  pub fn json() -> Self {
    Self(Format::Json)
  }

  /// Accept `application/x-www-form-urlencoded`.
  #[must_use]
  pub fn form() -> Self {
    Self(Format::Form)
  }

  fn accepts(&self, kind: &str, subtype: &str) -> bool {
    if !kind.eq_ignore_ascii_case("application") {
      return false;
    }
    match self.0 {
      Format::Json => {
        subtype.eq_ignore_ascii_case("json")
          || subtype.rsplit_once('+').is_some_and(|(prefix, suffix)| {
            !prefix.is_empty() && suffix.eq_ignore_ascii_case("json")
          })
      }
      Format::Form => subtype.eq_ignore_ascii_case("x-www-form-urlencoded"),
    }
  }
}

#[async_trait::async_trait]
impl Middleware for RequireContentType {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    if crate::media::content_type(req.hyper().headers())
      .is_some_and(|(kind, subtype)| self.accepts(kind, subtype))
    {
      next.run(req).await
    } else {
      Ok(RejectionRenderer::reject(&req, Error::UnsupportedMediaType))
    }
  }
}
