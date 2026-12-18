//! SSE helper: standard headers, event framing, heartbeats, and shutdown
//! awareness of `Sse`.

use desirable::{Request, Response, Router, Sse, test::TestServer};
use std::time::Duration;

#[tokio::test]
async fn sse_sets_headers_and_streams_framed_events() {
  let mut app = Router::new();
  app.get("/events", |req: Request| async move {
    let (sse, response) = Sse::new(&req, 4);
    tokio::spawn(async move {
      assert!(sse.send_data("hello\nworld").await);
      assert!(sse.send_event("tick", "1").await);
      assert!(sse.heartbeat().await);
      // dropping `sse` ends the response body
    });
    Ok::<_, desirable::Error>(response)
  });

  let server = TestServer::spawn(app).await;
  let res = server.get("/events").await;
  assert_eq!(res.status(), hyper::StatusCode::OK);
  assert_eq!(res.header("content-type").unwrap(), "text/event-stream");
  assert_eq!(res.header("cache-control").unwrap(), "no-cache");
  assert_eq!(res.header("x-accel-buffering").unwrap(), "no");
  assert_eq!(
    res.text(),
    "data: hello\ndata: world\n\nevent: tick\ndata: 1\n\n: keep-alive\n\n"
  );

  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn sse_stream_ends_when_server_shuts_down() {
  let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
  let addr = probe.local_addr().unwrap();
  drop(probe);

  let mut app = Router::new();
  app.get("/events", |req: Request| async move {
    let (sse, response) = Sse::new(&req, 4);
    tokio::spawn(async move {
      // Hold the stream open until shutdown begins, then drop the sender.
      sse.cancelled().await;
      drop(sse);
    });
    Ok::<_, desirable::Error>(response)
  });

  let server = desirable::Server::try_bind(&addr.to_string()).unwrap();
  let token = server.shutdown_token();
  let task = tokio::spawn(async move {
    server
      .run_with_shutdown(app, std::future::pending::<()>())
      .await
  });

  for _ in 0..200 {
    if tokio::net::TcpStream::connect(addr).await.is_ok() {
      break;
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
  }

  let request = tokio::spawn(async move {
    desirable::test::raw_request(
      addr,
      "GET /events HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await
  });

  tokio::time::sleep(Duration::from_millis(100)).await;
  token.cancel();

  // The streaming body ends and the drain completes promptly instead of
  // waiting for the 10-second drain timeout.
  let res = tokio::time::timeout(Duration::from_secs(2), request)
    .await
    .expect("SSE handler must end on shutdown")
    .unwrap();
  assert!(res.starts_with("HTTP/1.1 200"), "got: {res}");
  assert!(
    res
      .to_ascii_lowercase()
      .contains("content-type: text/event-stream"),
    "got: {res}"
  );

  let outcome = tokio::time::timeout(Duration::from_secs(2), task)
    .await
    .expect("server must drain within timeout")
    .unwrap();
  assert!(outcome.is_ok());
}

#[tokio::test]
async fn event_stream_wrapper_sets_headers_for_manual_bodies() {
  let response = Response::event_stream(desirable::Body::full("data: hi\n\n"));
  assert_eq!(response.status(), hyper::StatusCode::OK);
  assert_eq!(
    response.inner.headers().get("content-type").unwrap(),
    "text/event-stream"
  );
  assert_eq!(
    response.inner.headers().get("cache-control").unwrap(),
    "no-cache"
  );
  assert_eq!(
    response.inner.headers().get("x-accel-buffering").unwrap(),
    "no"
  );
}
