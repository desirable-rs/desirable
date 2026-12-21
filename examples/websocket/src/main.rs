//! WebSocket echo server.
//!
//! Run: `cargo run -p example-websocket`, then connect any WebSocket client:
//!
//! ```sh
//! npx wscat -c ws://127.0.0.1:3000/ws   # or your favorite WS client
//! ```
//!
//! The handshake and HTTP upgrade are handled by the framework: a
//! non-WebSocket request to `/ws` gets 400, an upgrade request runs the
//! callback with the established connection. The connection task counts
//! toward graceful shutdown, and `WebSocketOptions` combines size limits with
//! heartbeat, idle expiry, bounded writes, metrics and automatic
//! `1001 Going Away` closure. Visit `/metrics` to see upgraded connection
//! counters.

use std::time::Duration;

use desirable::websocket::Message;
use desirable::{Router, WebSocketConn, WebSocketLimits, WebSocketMetrics, WebSocketOptions};

#[tokio::main]
async fn main() -> desirable::Result<()> {
  let metrics = WebSocketMetrics::new();
  let mut app = Router::new();

  // Echo messages up to 64 KiB; anything larger is refused with a 1009 close.
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new()
      .limits(WebSocketLimits::new().max_message_size(64 * 1024))
      .heartbeat_interval(Duration::from_secs(15))
      .idle_timeout(Duration::from_secs(45))
      .send_timeout(Duration::from_secs(10))
      .outbound_queue_capacity(64)
      .metrics(metrics.clone()),
    |mut conn: WebSocketConn| async move {
      while let Some(Ok(msg)) = conn.recv().await {
        match msg {
          Message::Text(text) => {
            if conn.send_text(text.to_string()).await.is_err() {
              break;
            }
          }
          Message::Close(_) => break,
          _ => {}
        }
      }
    },
  );
  app.get("/metrics", move |_| {
    let metrics = metrics.clone();
    async move { desirable::Response::builder().text(metrics.render_prometheus()) }
  });

  desirable::new("127.0.0.1:3000").run(app).await
}
