//! Request-started work tied to the lifetime of a listener.
use std::future::Future;
use std::sync::Arc;

use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::Request;

/// Why a background task could not be admitted. The future was never polled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SpawnError {
  /// No listener owns this request, for example in an in-memory test.
  #[error("tracked tasks require a running server")]
  NoServer,
  /// The listener has started draining.
  #[error("server is draining")]
  Draining,
}

pub(crate) struct TaskScope {
  pub tracker: Arc<TaskTracker>,
  runtime: Handle,
  stop: CancellationToken,
}

impl TaskScope {
  pub fn new(tracker: Arc<TaskTracker>, stop: CancellationToken) -> Self {
    Self {
      tracker,
      runtime: Handle::current(),
      stop,
    }
  }

  fn spawn<F>(&self, future: F) -> Result<JoinHandle<F::Output>, SpawnError>
  where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
  {
    // Reserve before checking the cutoff. Otherwise shutdown could see an
    // empty tracker between our check and spawn. A rejected reservation
    // drops synchronously, without scheduling the user's future.
    let tracked = self.tracker.track_future(future);
    if self.stop.is_cancelled() {
      return Err(SpawnError::Draining);
    }
    Ok(self.runtime.spawn(tracked))
  }
}

impl Request {
  /// Starts work on this listener's runtime and includes it in graceful shutdown.
  ///
  /// Dropping the join handle leaves the task tracked. Keep it to await the
  /// result or call [`JoinHandle::abort`]. Request cancellation does not stop
  /// accepted work. Use [`Request::shutdown`] for cooperative cancellation.
  /// [`Server::drain_timeout`](crate::Server::drain_timeout) bounds the wait,
  /// not the lifetime of the task. Bound concurrency separately.
  ///
  /// # Errors
  ///
  /// Returns [`SpawnError::NoServer`] outside a server, including
  /// [`TestClient`](crate::test::TestClient), or [`SpawnError::Draining`]
  /// once draining starts. The notice period still accepts tasks.
  /// Use [`TestServer`](crate::test::TestServer) to exercise shutdown.
  ///
  /// ```rust
  /// use desirable::{Request, Response, Result};
  ///
  /// async fn cleanup(req: Request) -> Result {
  ///     let stop = req.shutdown().ok_or(desirable::SpawnError::NoServer)?;
  ///     let job = req.spawn_tracked(async move {
  ///         tokio::select! {
  ///             _ = stop.cancelled() => {}
  ///             _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
  ///         }
  ///     })?;
  ///     drop(job); // The listener still waits for the task.
  ///     Ok(Response::status_text(
  ///         desirable::http::StatusCode::ACCEPTED,
  ///         "accepted",
  ///     ))
  /// }
  /// ```
  pub fn spawn_tracked<F>(&self, future: F) -> Result<JoinHandle<F::Output>, SpawnError>
  where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
  {
    self
      .server_context()
      .and_then(|context| context.tasks.as_ref())
      .ok_or(SpawnError::NoServer)?
      .spawn(future)
  }
}
