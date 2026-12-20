//! Admission and release over HTTP/1.1 and multiplexed HTTP/2.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::sync::{Barrier, Notify};
use tokio::time::timeout;

use desirable::test::TestServer;
use desirable::{Body, ConcurrencyLimit, Request, Response, Router, Timeout, error_msg};

const DEADLINE: Duration = Duration::from_secs(10);

#[tokio::test]
async fn shared_pool_rejects_before_dispatch_and_keeps_other_scopes_live() {
  timeout(DEADLINE, async {
    let limit = ConcurrencyLimit::new(2);
    let entered = Arc::new(Barrier::new(3));
    let release = Arc::new(Notify::new());
    let mut slow = Router::new();
    slow.with(limit.clone());
    slow.get("/hold", {
      let entered = entered.clone();
      let release = release.clone();
      move |_| {
        let entered = entered.clone();
        let release = release.clone();
        async move {
          let wake = release.notified();
          entered.wait().await;
          wake.await;
          "done"
        }
      }
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let mut other = Router::new();
    other.with(limit.retry_after(Duration::from_millis(1500)));
    other.get("/check", {
      let calls = calls.clone();
      move |_| {
        calls.fetch_add(1, Ordering::Relaxed);
        async { "ok" }
      }
    });
    let mut health = Router::new();
    health.with(ConcurrencyLimit::new(1));
    health.get("/live", |_| async { "alive" });
    let mut app = Router::new();
    app.nest("/work", slow).nest("/more", other).merge(health);
    let server = TestServer::spawn(app).await;
    let probe = async {
      entered.wait().await;
      let rejected = server.get("/more/check").await;
      assert_eq!(rejected.status(), 503);
      assert_eq!(rejected.header_str("retry-after"), Some("2"));
      assert_eq!(rejected.header_str("cache-control"), Some("no-store"));
      assert_eq!(calls.load(Ordering::Relaxed), 0);
      assert_eq!(server.get("/live").await.text(), "alive");
      release.notify_waiters();
    };
    let (a, b, ()) = tokio::join!(server.get("/work/hold"), server.get("/work/hold"), probe);
    assert_eq!(a.text(), "done");
    assert_eq!(b.text(), "done");
    assert_eq!(server.get("/more/check").await.status(), 200);
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    server.shutdown().await.unwrap();
  })
  .await
  .unwrap();
}

async fn fail(_: Request) -> desirable::Result {
  Err(error_msg("failure"))
}
async fn panic_handler(_: Request) -> Response {
  panic!("handler panic")
}

#[tokio::test]
async fn errors_unwind_and_outer_timeout_release_the_slot() {
  let mut app = Router::new();
  app
    .with(Timeout::new(Duration::from_millis(50)))
    .with(ConcurrencyLimit::new(1));
  app
    .get("/error", fail)
    .get("/panic", panic_handler)
    .get("/timeout", |_| std::future::pending::<String>())
    .get("/ok", |_| async { "ok" });
  let server = TestServer::spawn(app).await;
  for (path, status) in [("/error", 500), ("/panic", 500), ("/timeout", 408)] {
    assert_eq!(server.get(path).await.status(), status);
    assert_eq!(server.get("/ok").await.status(), 200);
  }
  server.shutdown().await.unwrap();
}

struct OnDrop(Arc<Notify>);
impl Drop for OnDrop {
  fn drop(&mut self) {
    self.0.notify_one();
  }
}

#[tokio::test]
async fn h2_limits_streams_and_releases_on_reset_and_response_handoff() {
  timeout(DEADLINE, async {
    let entered = Arc::new(Notify::new());
    let dropped = Arc::new(Notify::new());
    let mut app = Router::new();
    app.with(ConcurrencyLimit::new(1));
    app.get("/hold", {
      let entered = entered.clone();
      let dropped = dropped.clone();
      move |_| {
        let guard = OnDrop(dropped.clone());
        let entered = entered.clone();
        async move {
          let _guard = guard;
          entered.notify_one();
          std::future::pending::<String>().await
        }
      }
    });
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    app.get("/stream", move |_| {
      let (sender, body) = Body::channel(1);
      tx.try_send(sender).unwrap();
      async move { Response::event_stream(body) }
    });
    app.get("/ok", |_| async { "ok" });
    let server = TestServer::spawn(app).await;
    let io = TokioIo::new(tokio::net::TcpStream::connect(server.addr()).await.unwrap());
    let (mut client, connection) =
      hyper::client::conn::http2::handshake::<_, _, Body>(TokioExecutor::new(), io)
        .await
        .unwrap();
    let driver = tokio::spawn(connection);
    let get = |path| {
      hyper::Request::get(server.url(path))
        .version(hyper::Version::HTTP_2)
        .body(Body::empty())
        .unwrap()
    };
    let pending = client.send_request(get("/hold"));
    entered.notified().await;
    let rejected = client.send_request(get("/ok")).await.unwrap();
    assert_eq!(rejected.status(), 503);
    assert_eq!(rejected.headers()["retry-after"], "1");
    drop(pending);
    dropped.notified().await;
    let stream = client.send_request(get("/stream")).await.unwrap();
    assert_eq!(stream.status(), 200);
    let sender = rx.recv().await.unwrap();
    assert_eq!(client.send_request(get("/ok")).await.unwrap().status(), 200);
    drop(sender);
    drop(stream);
    drop(client);
    driver.abort();
    server.shutdown().await.unwrap();
  })
  .await
  .unwrap();
}
