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
//! toward graceful shutdown, and `WebSocketLimits` caps what one client can
//! make the server buffer: a message above the cap closes the connection
//! with `1009 Message Too Big`.

use desirable::websocket::Message;
use desirable::{Router, WebSocketConn, WebSocketLimits};

#[tokio::main]
async fn main() -> desirable::Result<()> {
  let mut app = Router::new();

  // Echo messages up to 64 KiB; anything larger is refused with a 1009 close.
  app.websocket_with(
    "/ws",
    WebSocketLimits::new().max_message_size(64 * 1024),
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

  desirable::new("127.0.0.1:3000").run(app).await
}
