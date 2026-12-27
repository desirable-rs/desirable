use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use http_body::{Body as HttpBody, Frame, SizeHint};
use http_body_util::combinators::BoxBody;
use hyper::{
  StatusCode,
  header::{self, HeaderValue},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::body::{Body, BoxError};
use crate::error::{Error, RejectionRenderer};
use crate::middleware::path_rule::PathRules;
use crate::{Middleware, Next, Request, Response, Result};

/// Limits simultaneous downstream requests without queuing them.
///
/// At capacity, responds immediately with 503 and `Retry-After: 1`.
/// Clones share capacity. Use separate instances for independent route groups.
/// A slot is released when the downstream future returns or is dropped,
/// including on timeout or unwind. Streaming bodies and upgraded connections
/// do not hold slots after the response is returned by default; see
/// [`ConcurrencyLimit::hold_for_streaming_body`] to keep a slot for the
/// lifetime of a streaming response body.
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
  hold_for_streaming: bool,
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
      hold_for_streaming: false,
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

  /// Keeps the acquired slot until the response body finishes.
  ///
  /// By default a slot is released at response handoff, including for
  /// streaming bodies and upgrades. With this opt-in a streaming response
  /// (`Body::Streaming`) receives the existing permit and holds it until the
  /// stream ends, errors, resets or is dropped — including a body that is
  /// never polled. Full responses, `HEAD`, informational/`204`/`304` statuses
  /// and upgraded responses still release at handoff. Handler failure,
  /// cancellation, unwind and timeout release when the downstream future ends.
  ///
  /// The slot lifetime ends at the response body boundary. Network delivery,
  /// detached producer tasks and upgraded WebSocket connections have separate
  /// lifetimes. Existing HTTP latency metrics still end at handoff.
  ///
  /// Install this limiter with [`Router::scope`](crate::Router::scope) around
  /// long-lived routes such as SSE or file downloads. A separate pool can
  /// protect ordinary handlers. When combined with
  /// [`Compression`](crate::Compression), a limiter outside compression wraps
  /// the encoded stream; a limiter inside compression is held until encoding
  /// finishes or the encoded body is dropped.
  ///
  /// # Example
  ///
  /// ```rust
  /// use desirable::{ConcurrencyLimit, Request, Router, Sse};
  ///
  /// let mut app = Router::new();
  /// app.scope(
  ///   ConcurrencyLimit::new(32).hold_for_streaming_body(),
  ///   |streams| {
  ///     streams.get("/events", |req: Request| async move {
  ///       let (sse, response) = Sse::new(&req, 16);
  ///       tokio::spawn(async move {
  ///         while sse.send_data("tick").await {
  ///           tokio::time::sleep(std::time::Duration::from_secs(1)).await;
  ///         }
  ///       });
  ///       Ok::<_, desirable::Error>(response)
  ///     });
  ///   },
  /// );
  /// ```
  #[must_use]
  pub fn hold_for_streaming_body(mut self) -> Self {
    self.hold_for_streaming = true;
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

  fn reject(&self, req: &Request) -> Response {
    let renderer = RejectionRenderer::capture(req);
    let response = renderer.render(
      Error::with_status(StatusCode::SERVICE_UNAVAILABLE, "service unavailable"),
      || Response::status_text(StatusCode::SERVICE_UNAVAILABLE, "service unavailable"),
    );
    response
      .with_header(header::RETRY_AFTER, self.retry_after.clone())
      .with_header(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
  }
}

/// Whether hyper finishes a response without reading its body.
fn releases_at_handoff(method: &hyper::Method, response: &Response) -> bool {
  let status = response.status();
  method == hyper::Method::HEAD
    || status.is_informational()
    || matches!(status, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED)
    || (*method == hyper::Method::CONNECT && status.is_success())
    || response
      .as_inner()
      .extensions()
      .get::<hyper::upgrade::OnUpgrade>()
      .is_some()
}

/// Wraps a live streaming body with the permit; otherwise releases the permit.
fn attach_permit(response: &mut Response, permit: OwnedSemaphorePermit) {
  let wrap = match response.as_inner().body() {
    Body::Streaming(inner) => !inner.is_end_stream(),
    Body::Full(_) => false,
  };
  if !wrap {
    return;
  }
  let body = std::mem::take(response.as_inner_mut().body_mut());
  if let Body::Streaming(inner) = body {
    *response.as_inner_mut().body_mut() = Body::Streaming(BoxBody::new(PermitBody {
      inner,
      permit: Some(permit),
    }));
  }
}

/// Streams frames from the inner body and releases the slot at stream end,
/// error or drop.
struct PermitBody {
  inner: BoxBody<Bytes, BoxError>,
  permit: Option<OwnedSemaphorePermit>,
}

impl PermitBody {
  fn release(&mut self) {
    self.permit.take();
  }
}

impl HttpBody for PermitBody {
  type Data = Bytes;
  type Error = BoxError;

  fn poll_frame(
    self: Pin<&mut Self>,
    cx: &mut Context<'_>,
  ) -> Poll<Option<std::result::Result<Frame<Bytes>, BoxError>>> {
    // BoxBody and OwnedSemaphorePermit are Unpin, so get_mut is enough.
    let this = self.get_mut();
    match Pin::new(&mut this.inner).poll_frame(cx) {
      Poll::Ready(Some(Ok(frame))) => {
        if this.inner.is_end_stream() {
          this.release();
        }
        Poll::Ready(Some(Ok(frame)))
      }
      Poll::Ready(Some(Err(err))) => {
        this.release();
        Poll::Ready(Some(Err(err)))
      }
      Poll::Ready(None) => {
        this.release();
        Poll::Ready(None)
      }
      Poll::Pending => Poll::Pending,
    }
  }

  fn size_hint(&self) -> SizeHint {
    self.inner.size_hint()
  }

  fn is_end_stream(&self) -> bool {
    self.inner.is_end_stream()
  }
}

#[async_trait::async_trait]
impl Middleware for ConcurrencyLimit {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    if self.skip.select(req.path()).is_some() {
      return next.run(req).await;
    }
    if !self.hold_for_streaming {
      let Ok(_permit) = self.slots.try_acquire() else {
        return Ok(self.reject(&req));
      };
      return next.run(req).await;
    }
    let Ok(permit) = self.slots.clone().try_acquire_owned() else {
      return Ok(self.reject(&req));
    };
    let method = req.method().clone();
    let mut response = match next.run(req).await {
      Ok(response) => response,
      Err(err) => return Err(err),
    };
    if !releases_at_handoff(&method, &response) {
      attach_permit(&mut response, permit);
    }
    Ok(response)
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use http_body_util::BodyExt as _;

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

  struct Frames {
    chunks: Vec<&'static str>,
    index: usize,
    signal_end_on_last: bool,
    failed: bool,
    done: bool,
  }

  impl Frames {
    fn boxed(chunks: Vec<&'static str>, signal_end_on_last: bool) -> BoxBody<Bytes, BoxError> {
      BoxBody::new(Self {
        chunks,
        index: 0,
        signal_end_on_last,
        failed: false,
        done: false,
      })
    }
  }

  impl HttpBody for Frames {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
      self: Pin<&mut Self>,
      _cx: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Bytes>, BoxError>>> {
      let this = self.get_mut();
      if this.failed {
        return Poll::Ready(Some(Err(Box::new(std::io::Error::other("failed")))));
      }
      if let Some(chunk) = this.chunks.get(this.index) {
        this.index += 1;
        if this.signal_end_on_last && this.index == this.chunks.len() {
          this.done = true;
        }
        return Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(chunk.as_bytes())))));
      }
      this.done = true;
      Poll::Ready(None)
    }

    fn size_hint(&self) -> SizeHint {
      SizeHint::with_exact(11)
    }

    fn is_end_stream(&self) -> bool {
      self.done
    }
  }

  fn permit(sem: &Arc<Semaphore>) -> OwnedSemaphorePermit {
    sem.clone().try_acquire_owned().expect("pool has capacity")
  }

  #[tokio::test]
  async fn permit_released_when_last_frame_signals_end() {
    let sem = Arc::new(Semaphore::new(1));
    let mut body = PermitBody {
      inner: Frames::boxed(vec!["hello", "world"], true),
      permit: Some(permit(&sem)),
    };
    assert_eq!(sem.available_permits(), 0);
    assert_eq!(body.size_hint().exact(), Some(11));
    assert!(!body.is_end_stream());

    let frame = body.frame().await.unwrap().unwrap();
    assert_eq!(frame.into_data().unwrap(), "hello");
    assert_eq!(sem.available_permits(), 0, "still streaming");

    let frame = body.frame().await.unwrap().unwrap();
    assert_eq!(frame.into_data().unwrap(), "world");
    assert!(body.is_end_stream());
    assert_eq!(sem.available_permits(), 1, "released with the last frame");
    assert!(body.permit.is_none());

    drop(body);
    assert_eq!(
      sem.available_permits(),
      1,
      "dropping must not release twice"
    );
  }

  #[tokio::test]
  async fn permit_released_on_later_eof() {
    let sem = Arc::new(Semaphore::new(1));
    let mut body = PermitBody {
      inner: Frames::boxed(vec!["hello"], false),
      permit: Some(permit(&sem)),
    };
    let frame = body.frame().await.unwrap().unwrap();
    assert_eq!(frame.into_data().unwrap(), "hello");
    assert!(!body.is_end_stream());
    assert_eq!(sem.available_permits(), 0);

    assert!(body.frame().await.is_none());
    assert!(body.is_end_stream());
    assert_eq!(sem.available_permits(), 1);
    drop(body);
    assert_eq!(sem.available_permits(), 1);
  }

  #[tokio::test]
  async fn permit_released_on_error_and_drop_without_polling() {
    let sem = Arc::new(Semaphore::new(1));
    let mut failing = PermitBody {
      inner: BoxBody::new(Frames {
        chunks: Vec::new(),
        index: 0,
        signal_end_on_last: false,
        failed: true,
        done: false,
      }),
      permit: Some(permit(&sem)),
    };
    assert!(failing.frame().await.unwrap().is_err());
    assert_eq!(sem.available_permits(), 1);
    drop(failing);
    assert_eq!(sem.available_permits(), 1);

    let unpolled = PermitBody {
      inner: Frames::boxed(vec!["never polled"], false),
      permit: Some(permit(&sem)),
    };
    assert_eq!(sem.available_permits(), 0);
    drop(unpolled);
    assert_eq!(sem.available_permits(), 1);
  }

  #[tokio::test]
  async fn finished_streaming_body_releases_permit_at_handoff() {
    let sem = Arc::new(Semaphore::new(1));
    // A non-polled inner body whose is_end_stream is already true.
    let mut response = Response::from(Body::Streaming(BoxBody::new(Frames {
      chunks: Vec::new(),
      index: 0,
      signal_end_on_last: false,
      failed: false,
      done: true,
    })));
    attach_permit(&mut response, permit(&sem));
    assert_eq!(
      sem.available_permits(),
      1,
      "a body already at end needs no guard"
    );

    let mut live = Response::from(Body::Streaming(Frames::boxed(vec!["data"], false)));
    attach_permit(&mut live, permit(&sem));
    assert_eq!(sem.available_permits(), 0);
    drop(live);
    assert_eq!(sem.available_permits(), 1);
  }
}
