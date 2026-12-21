//! Server-sent events helper.
//!
//! [`Sse`] wraps [`Body::channel`](crate::Body::channel) with the standard
//! event-stream response headers, newline-safe data framing, heartbeat
//! comments, and shutdown/client-disconnect awareness. For raw framing use
//! [`Response::event_stream`](crate::Response::event_stream) with a body you
//! construct yourself.
//!
//! # Example
//!
//! ```rust
//! use desirable::{Request, Response, Router, Sse};
//!
//! let mut app = Router::new();
//! app.get("/events", |req: Request| async move {
//!   let (sse, response) = Sse::new(&req, 16);
//!   tokio::spawn(async move {
//!     let mut tick = 0;
//!     loop {
//!       if !sse.send_data(format!("tick {tick}")).await {
//!         break; // client disconnected or server is shutting down
//!       }
//!       tick += 1;
//!       tokio::select! {
//!         _ = tokio::time::sleep(std::time::Duration::from_secs(15)) => {
//!           if !sse.heartbeat().await {
//!             break;
//!           }
//!         }
//!         _ = sse.cancelled() => break,
//!       }
//!     }
//!   });
//!   Ok::<_, desirable::Error>(response)
//! });
//! ```
//!
//! When the client disconnects, the response body is dropped and
//! [`Sse::send_data`] / [`Sse::heartbeat`] return `false` — a `true` result
//! only means the frame was queued to the connection. When installed through
//! [`Sse::new`], the same methods also return `false` once the server's
//! shutdown token fires, so draining does not wait for long-lived streams.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use crate::{Body, BodySender, Request, Response};

/// Server-sent events endpoint helper.
///
/// Created with [`Sse::new`], which returns the sender plus the ready-to-use
/// streaming [`Response`].
pub struct Sse {
  sender: BodySender,
  shutdown: Option<CancellationToken>,
}

impl Sse {
  /// Create a shared topic retaining the last `capacity` frames. Keep one
  /// topic per audience outside the handler. Panics if capacity is zero.
  #[must_use]
  pub fn with_replay(capacity: usize) -> SseReplay {
    let (live, _) = broadcast::channel(capacity);
    SseReplay {
      topic: Arc::new(Mutex::new(Topic {
        live,
        history: VecDeque::new(),
        capacity,
        last: 0,
      })),
      heartbeat: None,
    }
  }

  /// Send an event with an application-assigned ID. Removes CR, LF and NUL
  /// from the ID. An empty ID resets the browser's resume cursor.
  pub async fn send_event_with_id(&self, id: &str, event: &str, data: impl AsRef<str>) -> bool {
    let id = id.replace(['\r', '\n', '\0'], "");
    self
      .enqueue(format!("id: {id}\n{}", format_event(event, data.as_ref())).into())
      .await
  }

  /// Creates an SSE response and its sender.
  ///
  /// Sets `Content-Type: text/event-stream`, `Cache-Control: no-cache`, and
  /// `X-Accel-Buffering: no`. Captures [`Request::shutdown`] so long-lived
  /// streams notice graceful shutdown and stop promptly.
  pub fn new(req: &Request, capacity: usize) -> (Self, Response) {
    let (sender, body) = Body::channel(capacity);
    (
      Self {
        sender,
        shutdown: req.shutdown(),
      },
      Response::event_stream(body),
    )
  }

  /// Create a stream with automatic idle comments. Heartbeats are polled
  /// by the response body and never occupy producer queue slots. Panics
  /// outside Tokio or when capacity or interval is zero.
  pub fn new_with_heartbeat(
    req: &Request,
    capacity: usize,
    interval: Duration,
  ) -> (Self, Response) {
    assert!(!interval.is_zero(), "heartbeat interval must be positive");
    let (sender, body) = Body::channel(capacity);
    let shutdown = req.shutdown();
    let stream = Heartbeat {
      body,
      interval,
      timer: Box::pin(tokio::time::sleep(interval)),
      shutdown: shutdown
        .clone()
        .map(|token| Box::pin(token.cancelled_owned())),
    };
    (
      Self { sender, shutdown },
      Response::event_stream(Body::Streaming(http_body_util::combinators::BoxBody::new(
        stream,
      ))),
    )
  }

  /// Returns the server's shutdown token, when available.
  pub fn shutdown_token(&self) -> Option<CancellationToken> {
    self.shutdown.clone()
  }

  /// True once graceful shutdown has begun.
  pub fn is_shutting_down(&self) -> bool {
    self
      .shutdown
      .as_ref()
      .is_some_and(CancellationToken::is_cancelled)
  }

  /// Resolves when graceful shutdown begins (or pends forever when no
  /// server shutdown token is associated).
  pub async fn cancelled(&self) {
    match &self.shutdown {
      Some(token) => token.cancelled().await,
      None => std::future::pending().await,
    }
  }

  /// Enqueues a raw frame (already SSE-formatted). Returns `false` when the
  /// client disconnected or shutdown has started.
  pub async fn send_raw(&self, frame: impl Into<Bytes>) -> bool {
    self.enqueue(frame.into()).await
  }

  /// Sends an unnamed `data:` event, safe for multi-line payloads.
  ///
  /// Returns `false` when the client disconnected or shutdown has started.
  pub async fn send_data(&self, data: impl AsRef<str>) -> bool {
    self.enqueue(format_data(data.as_ref()).into()).await
  }

  /// Sends a named event (`event: <name>` + `data:` lines).
  ///
  /// Returns `false` when the client disconnected or shutdown has started.
  pub async fn send_event(&self, event: &str, data: impl AsRef<str>) -> bool {
    self
      .enqueue(format_event(event, data.as_ref()).into())
      .await
  }

  /// Sends a comment-only heartbeat frame (`: keep-alive`), keeping proxies
  /// and clients from timing out idle streams.
  pub async fn heartbeat(&self) -> bool {
    self.enqueue(Bytes::from_static(b": keep-alive\n\n")).await
  }

  async fn enqueue(&self, frame: Bytes) -> bool {
    if self.is_shutting_down() {
      return false;
    }
    match &self.shutdown {
      Some(token) => {
        tokio::select! {
          result = self.sender.send(frame) => result.is_ok(),
          _ = token.cancelled() => false,
        }
      }
      None => self.sender.send(frame).await.is_ok(),
    }
  }
}

struct Heartbeat {
  body: Body,
  interval: Duration,
  timer: Pin<Box<tokio::time::Sleep>>,
  shutdown: Option<Pin<Box<tokio_util::sync::WaitForCancellationFutureOwned>>>,
}

impl http_body::Body for Heartbeat {
  type Data = Bytes;
  type Error = crate::body::BoxError;

  fn poll_frame(
    self: Pin<&mut Self>,
    cx: &mut Context<'_>,
  ) -> Poll<Option<Result<http_body::Frame<Bytes>, Self::Error>>> {
    let this = self.get_mut();
    if this
      .shutdown
      .as_mut()
      .is_some_and(|token| token.as_mut().poll(cx).is_ready())
    {
      return Poll::Ready(None);
    }
    let result = match Pin::new(&mut this.body).poll_frame(cx) {
      Poll::Pending if this.timer.as_mut().poll(cx).is_ready() => Poll::Ready(Some(Ok(
        http_body::Frame::data(Bytes::from_static(b": keep-alive\n\n")),
      ))),
      Poll::Pending => return Poll::Pending,
      frame => frame,
    };
    this
      .timer
      .as_mut()
      .reset(tokio::time::Instant::now() + this.interval);
    result
  }
}

struct Topic {
  live: broadcast::Sender<Bytes>,
  history: VecDeque<(u64, Bytes)>,
  capacity: usize,
  last: u64,
}

/// Cloneable in-process SSE publisher. IDs start at one per topic. Each
/// subscriber receives only the frames retained for this topic.
#[derive(Clone)]
pub struct SseReplay {
  topic: Arc<Mutex<Topic>>,
  heartbeat: Option<Duration>,
}

impl SseReplay {
  /// Send a comment when no event arrives for this long. Panics on zero.
  #[must_use]
  pub fn heartbeat_interval(mut self, interval: Duration) -> Self {
    assert!(!interval.is_zero(), "heartbeat interval must be positive");
    self.heartbeat = Some(interval);
    self
  }

  /// Publish an unnamed event and return its assigned ID.
  pub fn publish(&self, data: impl AsRef<str>) -> u64 {
    self.publish_event("", data)
  }

  /// Publish a named event, including when no clients are connected.
  pub fn publish_event(&self, event: &str, data: impl AsRef<str>) -> u64 {
    let payload = format_event(event, data.as_ref());
    let mut topic = self.topic.lock().unwrap();
    topic.last += 1;
    let id = topic.last;
    let frame = Bytes::from(format!("id: {id}\n{payload}"));
    if topic.history.len() == topic.capacity {
      topic.history.pop_front();
    }
    topic.history.push_back((id, frame.clone()));
    let _ = topic.live.send(frame);
    id
  }

  /// Subscribe from Last-Event-ID. Missing or malformed cursors start live.
  /// Old cursors receive the retained suffix. A lagging live client is
  /// disconnected so it can reconnect. Requires a Tokio runtime.
  pub fn subscribe(&self, req: &Request) -> Response {
    let mut ids = req.inner.headers().get_all("last-event-id").iter();
    let cursor = ids
      .next()
      .filter(|_| ids.next().is_none())
      .and_then(|v| v.to_str().ok())
      .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
      .and_then(|s| s.parse::<u64>().ok());
    // Registration and cursor snapshot must be indivisible with publish.
    let (mut live, backlog) = {
      let topic = self.topic.lock().unwrap();
      let frames = topic
        .history
        .iter()
        .filter(|(id, _)| cursor.is_some_and(|last| *id > last))
        .map(|(_, frame)| frame.clone())
        .collect::<Vec<_>>();
      (topic.live.subscribe(), frames)
    };
    let (sse, response) = match self.heartbeat {
      Some(interval) => Sse::new_with_heartbeat(req, 1, interval),
      None => Sse::new(req, 1),
    };
    let pump = async move {
      for frame in backlog {
        if !sse.send_raw(frame).await {
          return;
        }
      }
      loop {
        let next = tokio::select! {
          _ = sse.cancelled() => break,
          _ = sse.sender.closed() => break,
          frame = live.recv() => frame,
        };
        let Ok(bytes) = next else { break };
        if !sse.send_raw(bytes).await {
          break;
        }
      }
    };
    if req
      .extensions()
      .get::<std::sync::Arc<crate::task::TaskScope>>()
      .is_some()
    {
      // A listener owns this request. Its tracker must wait for the pump,
      // and draining admission closes the response instead of detaching work.
      if let Ok(handle) = req.spawn_tracked(pump) {
        drop(handle);
      }
    } else {
      tokio::spawn(pump);
    }
    response
  }
}

fn format_event(event: &str, data: &str) -> String {
  let mut frame = String::new();
  if !event.is_empty() {
    frame.push_str("event: ");
    frame.extend(event.chars().filter(|c| !matches!(c, '\r' | '\n')));
    frame.push('\n');
  }
  frame.push_str(&format_data(data));
  frame
}

fn format_data(data: &str) -> String {
  let mut frame = String::with_capacity(data.len() + 16);
  // SSE recognizes lone CR as well as CRLF and LF as field boundaries.
  let normalized;
  let data = if data.contains('\r') {
    normalized = data.replace("\r\n", "\n").replace('\r', "\n");
    &normalized
  } else {
    data
  };
  for line in data.split('\n') {
    frame.push_str("data: ");
    frame.push_str(line);
    frame.push('\n');
  }
  frame.push('\n');
  frame
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn data_framing_handles_multiline_and_crlf() {
    assert_eq!(format_data("hello"), "data: hello\n\n");
    assert_eq!(format_data("a\nb"), "data: a\ndata: b\n\n");
    assert_eq!(format_data("a\r\nb"), "data: a\ndata: b\n\n");
    assert_eq!(format_data(""), "data: \n\n");
  }

  #[tokio::test]
  async fn sender_formats_events_and_ends_on_drop() {
    use http_body_util::BodyExt as _;

    let (sender, body) = Body::channel(4);
    let sse = Sse {
      sender,
      shutdown: None,
    };
    assert!(sse.send_data("hello").await);
    assert!(sse.send_event("tick", "1").await);
    assert!(sse.heartbeat().await);
    drop(sse);

    let collected = body.collect().await.unwrap().to_bytes();
    let text = String::from_utf8(collected.to_vec()).unwrap();
    assert_eq!(
      text,
      "data: hello\n\nevent: tick\ndata: 1\n\n: keep-alive\n\n"
    );
  }

  #[tokio::test]
  async fn send_returns_false_after_shutdown() {
    let (sender, _body) = Body::channel(4);
    let token = CancellationToken::new();
    token.cancel();
    let sse = Sse {
      sender,
      shutdown: Some(token),
    };
    assert!(!sse.send_data("ignored").await);
    assert!(!sse.heartbeat().await);
  }
}
