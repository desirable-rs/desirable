//! Server-sent events with `Sse`.
//!
//! Run: `cargo run -p example-sse`, then
//! `curl -N http://127.0.0.1:3000/events` (the -N disables curl buffering).
//!
//! `Sse` sets the event-stream headers, frames each payload as `data:` lines,
//! and stops the producer on client disconnect or graceful shutdown.

use desirable::{Request, Router, Sse};
use std::time::Duration;

#[tokio::main]
async fn main() -> desirable::Result<()> {
  let mut app = Router::new();

  app.get("/events", |req: Request| async move {
    let (sse, response) = Sse::new(&req, 16);
    tokio::spawn(async move {
      for i in 0.. {
        if !sse.send_data(format!("tick {i}")).await {
          break; // client went away — dropping the sender ends the body
        }
        tokio::select! {
          _ = tokio::time::sleep(Duration::from_secs(1)) => {}
          _ = sse.cancelled() => break, // graceful shutdown
        }
      }
    });
    Ok::<_, desirable::Error>(response)
  });

  desirable::new("127.0.0.1:3000").run(app).await
}
