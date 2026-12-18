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
//! ```rust,ignore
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

use crate::{Body, BodySender, Request, Response};
use bytes::Bytes;
use tokio_util::sync::CancellationToken;

/// Server-sent events endpoint helper.
///
/// Created with [`Sse::new`], which returns the sender plus the ready-to-use
/// streaming [`Response`].
pub struct Sse {
  sender: BodySender,
  shutdown: Option<CancellationToken>,
}

impl Sse {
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
    let mut frame = String::new();
    if !event.is_empty() {
      frame.push_str("event: ");
      for line in event.split(['\r', '\n']) {
        frame.push_str(line);
      }
      frame.push('\n');
    }
    frame.push_str(&format_data(data.as_ref()));
    self.enqueue(frame.into()).await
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

/// Frames `data` as SSE `data:` lines; each line of the payload gets its own
/// `data:` prefix and the frame ends with a blank line.
fn format_data(data: &str) -> String {
  let mut frame = String::with_capacity(data.len() + 16);
  for line in data.split('\n') {
    let line = line.strip_suffix('\r').unwrap_or(line);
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
