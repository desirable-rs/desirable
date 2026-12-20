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

#[tokio::test]
async fn replay_is_bounded_and_hands_off_to_live_without_duplicates() {
  for (headers, expected) in [
    (vec![("Last-Event-ID", "0")], vec![3, 4, 5]),
    (vec![("Last-Event-ID", "3")], vec![4, 5]),
    (vec![("Last-Event-ID", "4")], vec![5]),
    (vec![("Last-Event-ID", "bad")], vec![5]),
    (
      vec![("Last-Event-ID", "1"), ("Last-Event-ID", "2")],
      vec![5],
    ),
    (vec![], vec![5]),
  ] {
    let mut app = Router::new();
    app.get("/", |req: Request| async move {
      let topic = Sse::with_replay(2);
      for i in 1..=4 {
        assert_eq!(topic.publish(i.to_string()), i);
      }
      let response = topic.subscribe(&req);
      assert_eq!(topic.clone().publish("5"), 5);
      response
    });
    let client = desirable::test::TestClient::new(app);
    let r = client.request_with("GET", "/", &headers, None).await;
    let frames: String = expected
      .iter()
      .map(|id| format!("id: {id}\ndata: {id}\n\n"))
      .collect();
    assert_eq!(r.text(), frames);
  }
}

#[tokio::test]
async fn explicit_ids_and_lone_cr_cannot_inject_sse_fields() {
  let mut app = Router::new();
  app.get("/", |req: Request| async move {
    let (sender, response) = Sse::new(&req, 1);
    assert!(
      sender
        .send_event_with_id("abc\n\0\r1", "a\r\nb", "x\rid: rogue\r\ny")
        .await
    );
    response
  });
  let r = desirable::test::TestClient::new(app).get("/").await;
  assert_eq!(
    r.text(),
    "id: abc1\nevent: ab\ndata: x\ndata: id: rogue\ndata: y\n\n"
  );
}

#[tokio::test]
async fn shared_topic_heartbeats_live_frames_and_shutdown() {
  use http_body_util::BodyExt;
  use hyper_util::rt::TokioIo;
  tokio::time::timeout(Duration::from_secs(5), async {
    let publisher = Sse::with_replay(4).heartbeat_interval(Duration::from_millis(30));
    let topic = publisher.clone();
    publisher.publish("past");
    let mut app = Router::new();
    app.get("/", move |req: Request| {
      let response = topic.subscribe(&req);
      async move { response }
    });
    let server = TestServer::spawn(app).await;
    let io = TokioIo::new(tokio::net::TcpStream::connect(server.addr()).await.unwrap());
    let (mut client, connection) = hyper::client::conn::http1::handshake(io).await.unwrap();
    let task = tokio::spawn(connection);
    let req = hyper::Request::get("/")
      .header("host", "localhost")
      .header("last-event-id", "0")
      .body(desirable::Body::empty())
      .unwrap();
    let mut body = client.send_request(req).await.unwrap().into_body();
    let mut text = String::new();
    while !text.contains(": keep-alive\n\n") {
      let bytes = body.frame().await.unwrap().unwrap().into_data().unwrap();
      text.push_str(std::str::from_utf8(&bytes).unwrap());
    }
    assert!(text.starts_with("id: 1\ndata: past\n\n"));
    assert_eq!(publisher.publish_event("update", "fresh"), 2);
    while !text.contains("id: 2\nevent: update\ndata: fresh\n\n") {
      let bytes = body.frame().await.unwrap().unwrap().into_data().unwrap();
      text.push_str(std::str::from_utf8(&bytes).unwrap());
    }
    server.shutdown().await.unwrap();
    while let Some(frame) = body.frame().await {
      frame.unwrap();
    }
    drop(client);
    task.await.unwrap().unwrap();
  })
  .await
  .expect("SSE stream failed to advance or shut down");
}

#[tokio::test]
async fn heartbeat_does_not_hold_the_response_open_after_sender_drop() {
  use http_body_util::BodyExt;
  let mut app = Router::new();
  app.get("/", |req: Request| async move {
    let (sender, response) = Sse::new_with_heartbeat(&req, 1, Duration::from_millis(5));
    let mut body = response.inner.into_body();
    let beat = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(beat, ": keep-alive\n\n");
    assert!(sender.send_data("final").await);
    drop(sender);
    assert_eq!(body.collect().await.unwrap().to_bytes(), "data: final\n\n");
    "finished"
  });
  let c = desirable::test::TestClient::new(app);
  let r = tokio::time::timeout(Duration::from_secs(3), c.get("/"))
    .await
    .unwrap();
  assert_eq!(r.text(), "finished");
}

#[tokio::test]
async fn lagged_subscriber_disconnects_instead_of_skipping_frames() {
  let mut app = Router::new();
  app.get("/", |req: Request| async move {
    let topic = Sse::with_replay(1);
    let response = topic.subscribe(&req);
    // The current-thread driver cannot poll the subscriber until we yield.
    topic.publish("one");
    topic.publish("two");
    response
  });
  let c = desirable::test::TestClient::new(app);
  assert!(c.get("/").await.bytes().is_empty());
}
