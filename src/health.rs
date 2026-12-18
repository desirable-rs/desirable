//! Liveness and readiness endpoints for orchestrators and load balancers.

use crate::{Endpoint, Request, Response, Result};
use hyper::StatusCode;
use hyper::header::{CACHE_CONTROL, HeaderValue};

/// A health-check endpoint: liveness or readiness.
///
/// - [`Health::live`] always answers `200 ok` — the process is up. Restart
///   policies watch it.
/// - [`Health::ready`] answers `200 ok` while the server accepts traffic and
///   `503 shutting down` once it should stop. Readiness flips when the
///   shutdown sequence starts, including the
///   [`Server::drain_notice`](crate::Server::drain_notice) window during
///   which the server still serves. Load balancers watch it.
///
/// Both send `Cache-Control: no-store`, and router-wide middleware applies
/// to them like to any route. For checks that also consult dependencies,
/// read [`Request::is_ready`](crate::Request::is_ready) from a handler.
///
/// # Example
///
/// ```rust
/// # use desirable::{Health, Router, test::TestServer};
/// # #[tokio::main]
/// # async fn main() {
/// let mut app = Router::new();
/// app.get("/healthz", Health::live());
/// app.get("/readyz", Health::ready());
///
/// # let server = TestServer::spawn(app).await;
/// # assert_eq!(server.get("/readyz").await.status(), 200u16);
/// # server.shutdown().await.unwrap();
/// # }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Health {
  ready: bool,
}

impl Health {
  /// A liveness endpoint: `200 ok` for as long as the process runs.
  #[must_use]
  pub fn live() -> Self {
    Self { ready: false }
  }

  /// A readiness endpoint: `200 ok` until the server should stop receiving
  /// traffic, then `503 shutting down`.
  #[must_use]
  pub fn ready() -> Self {
    Self { ready: true }
  }
}

#[async_trait::async_trait]
impl Endpoint for Health {
  async fn call(&self, req: Request) -> Result {
    let unready = self.ready && !req.is_ready();
    let mut response = Response::builder()
      .status(if unready {
        StatusCode::SERVICE_UNAVAILABLE
      } else {
        StatusCode::OK
      })
      .text(if unready { "shutting down" } else { "ok" })?;
    response.set_header(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
  }
}
