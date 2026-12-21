//! Multi-threaded connection churn, aborted peers, and oversized streams.

use std::sync::Arc;
use std::time::Duration;

use desirable::test::TestServer;
use desirable::{Request, Router};
use tokio::io::AsyncWriteExt as _;

async fn upload(mut req: Request) -> desirable::Result {
  use futures_core::Stream as _;

  let mut stream = std::pin::pin!(req.body_stream());
  let mut total = 0usize;
  loop {
    let next = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await;
    match next {
      Some(Ok(chunk)) => total += chunk.len(),
      Some(Err(err)) => return Err(err),
      None => break,
    }
  }
  Ok(total.to_string().into())
}

#[tokio::test(worker_threads = 4, flavor = "multi_thread")]
async fn connection_churn_and_oversized_streams_leave_the_server_healthy() {
  tokio::time::timeout(Duration::from_secs(15), async {
    let mut app = Router::new();
    app.get("/ok", |_| async { "ok" });
    app.post("/upload", upload);
    let server = Arc::new(
      TestServer::spawn_with(app, |server| server.body_limit(256).max_connections(64)).await,
    );

    let mut workers = Vec::new();
    for worker in 0..24 {
      let server = Arc::clone(&server);
      workers.push(tokio::spawn(async move {
        if worker % 3 == 0 {
          for _ in 0..4 {
            let mut stream = tokio::net::TcpStream::connect(server.addr()).await.unwrap();
            stream
              .write_all(b"POST /upload HTTP/1.1\r\nHost: localhost\r\nContent-Length: 64\r\n\r\nx")
              .await
              .unwrap();
            drop(stream);
          }
          return;
        }

        for round in 0..8 {
          if (worker + round) % 2 == 0 {
            let response = server.post("/upload", vec![b'x'; 1024]).await;
            assert_eq!(response.status(), 413);
          } else {
            let response = server.post("/upload", vec![b'x'; 64]).await;
            assert_eq!(response.status(), 200);
            assert_eq!(response.text(), "64");
          }
        }
      }));
    }
    for worker in workers {
      worker.await.unwrap();
    }

    let health = server.get("/ok").await;
    assert_eq!(health.status(), 200);
    assert_eq!(health.text(), "ok");

    let server = match Arc::try_unwrap(server) {
      Ok(server) => server,
      Err(_) => panic!("workers released the server"),
    };
    server.shutdown().await.unwrap();
  })
  .await
  .expect("reliability load must finish without a stall");
}
