//! Admission, ownership and the drain deadline over real listeners.
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use desirable::test::{TestClient, TestServer, raw_request};
use desirable::{Error, Request, Router, Server, SpawnError};

const LIMIT: Duration = Duration::from_secs(5);

// Retain the request after its connection closes. Admission must still be
// synchronized with the listener even when no connection keeps it alive.
fn capture() -> (Router, mpsc::Receiver<Request>) {
  let (tx, rx) = mpsc::channel(1);
  let mut app = Router::new();
  app.get("/", move |req: Request| {
    tx.try_send(req).unwrap();
    async { "saved" }
  });
  (app, rx)
}

#[tokio::test]
async fn no_listener_never_polls_the_task() {
  let (app, mut rx) = capture();
  assert_eq!(TestClient::new(app).get("/").await.status(), 200);
  let req = rx.recv().await.unwrap();
  let err = req.spawn_tracked(async { 42 }).unwrap_err();
  assert_eq!(err, SpawnError::NoServer);
  assert_eq!(Error::from(err).status(), 500);
}

#[tokio::test]
async fn job_results_panic_and_abort_are_observable() {
  let (app, mut rx) = capture();
  let server = TestServer::spawn(app).await;
  server.get("/").await;
  let req = rx.recv().await.unwrap();
  assert_eq!(req.spawn_tracked(async { 42 }).unwrap().await.unwrap(), 42);
  async fn broken() {
    panic!("task failure");
  }
  assert!(
    req
      .spawn_tracked(broken())
      .unwrap()
      .await
      .unwrap_err()
      .is_panic()
  );
  let job = req.spawn_tracked(std::future::pending::<()>()).unwrap();
  job.abort();
  assert!(job.await.unwrap_err().is_cancelled());
  timeout(LIMIT, server.shutdown()).await.unwrap().unwrap();
}

#[tokio::test]
async fn notice_accepts_cleanup_and_drain_waits_even_without_a_handle() {
  timeout(LIMIT, async {
    let (app, mut rx) = capture();
    let server = TestServer::spawn_with(app, |s| s.drain_notice(Duration::from_millis(300))).await;
    server.get("/").await;
    let req = rx.recv().await.unwrap();
    let stop = req.shutdown().unwrap();
    let drain = tokio::spawn(server.shutdown());
    while req.is_ready() {
      tokio::task::yield_now().await;
    }
    let (started, seen) = oneshot::channel();
    let (release, done) = oneshot::channel();
    drop(
      req
        .spawn_tracked(async move {
          stop.cancelled().await;
          started.send(()).unwrap();
          done.await.unwrap();
        })
        .unwrap(),
    );
    seen.await.unwrap();
    let (tx, rx) = oneshot::channel();
    let err = req
      .spawn_tracked(async move {
        tx.send(()).unwrap();
      })
      .unwrap_err();
    assert_eq!(err, SpawnError::Draining);
    assert_eq!(Error::from(err).status(), 503);
    assert!(rx.await.is_err());
    assert!(!drain.is_finished());
    release.send(()).unwrap();
    drain.await.unwrap().unwrap();
    assert_eq!(
      req.spawn_tracked(async {}).unwrap_err(),
      SpawnError::Draining
    );
  })
  .await
  .unwrap();
}

#[tokio::test]
async fn deadline_stops_waiting_without_aborting_work() {
  let (app, mut rx) = capture();
  let server = TestServer::spawn_with(app, |s| s.drain_timeout(Duration::from_millis(25))).await;
  server.get("/").await;
  let req = rx.recv().await.unwrap();
  let (release, done) = oneshot::channel();
  let job = req.spawn_tracked(done).unwrap();
  timeout(LIMIT, server.shutdown()).await.unwrap().unwrap();
  assert!(!job.is_finished());
  release.send(17).unwrap();
  assert_eq!(job.await.unwrap().unwrap(), 17);
}

#[tokio::test]
async fn shared_trigger_drains_each_listener_own_jobs() {
  timeout(LIMIT, async {
    let server = Arc::new(Server::try_bind("127.0.0.1:0").unwrap());
    let mut listeners = Vec::new();
    for _ in 0..2 {
      let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
      let addr = listener.local_addr().unwrap();
      let (app, mut rx) = capture();
      let svc = server.clone();
      let serving = tokio::spawn(async move { svc.run_tcp_listener(app, listener).await });
      let result = raw_request(
        addr,
        "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
      )
      .await;
      assert!(result.ends_with("saved"));
      let req = rx.recv().await.unwrap();
      let (tx, rx) = oneshot::channel::<()>();
      drop(req.spawn_tracked(rx).unwrap());
      listeners.push((serving, tx, req.shutdown().unwrap()));
    }
    server.shutdown_token().cancel();
    for (_, _, token) in &listeners {
      token.cancelled().await;
    }
    while let Some((serving, release, _)) = listeners.pop() {
      assert!(!serving.is_finished());
      release.send(()).unwrap();
      serving.await.unwrap().unwrap();
    }
  })
  .await
  .unwrap();
}

#[tokio::test]
async fn dropping_the_listener_future_closes_admission_and_signals_running_jobs() {
  timeout(LIMIT, async {
    let server = Server::try_bind("127.0.0.1:0").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (app, mut rx) = capture();
    let serving = tokio::spawn(async move { server.run_tcp_listener(app, listener).await });
    raw_request(
      addr,
      "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await;
    let req = rx.recv().await.unwrap();
    let stop = req.shutdown().unwrap();
    let job = req
      .spawn_tracked(async move { stop.cancelled().await })
      .unwrap();
    serving.abort();
    assert!(serving.await.unwrap_err().is_cancelled());
    job.await.unwrap();
    assert_eq!(
      req.spawn_tracked(async {}).unwrap_err(),
      SpawnError::Draining
    );
  })
  .await
  .unwrap();
}

#[tokio::test]
async fn handler_can_return_before_its_job_finishes() {
  timeout(LIMIT, async {
    let (tx, mut rx) = mpsc::channel(1);
    let mut app = Router::new();
    app.post("/start", move |req: Request| {
      let tx = tx.clone();
      async move {
        let stop = req.shutdown().ok_or(SpawnError::NoServer)?;
        drop(req.spawn_tracked(async move {
          stop.cancelled().await;
          tx.send("cleaned").await.unwrap();
        })?);
        Ok::<_, desirable::Error>(desirable::Response::status_text(
          desirable::http::StatusCode::ACCEPTED,
          "accepted",
        ))
      }
    });
    let server = TestServer::spawn(app).await;
    assert_eq!(server.post("/start", "").await.status(), 202);
    assert!(rx.is_empty());
    server.shutdown().await.unwrap();
    assert_eq!(rx.try_recv().unwrap(), "cleaned");
  })
  .await
  .unwrap();
}
