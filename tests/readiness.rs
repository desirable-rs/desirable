//! Readiness: `Health::ready()` flips to `503` when the shutdown sequence
//! starts, and a drain notice keeps the server serving while load balancers
//! drain their routes.

use desirable::http::StatusCode;
use desirable::{Health, Request, Router, Server};
use std::net::SocketAddr;
use std::time::Duration;

fn reserve_addr() -> SocketAddr {
  let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
  probe.local_addr().unwrap()
}

async fn wait_for_port(addr: SocketAddr) {
  for _ in 0..200 {
    if tokio::net::TcpStream::connect(addr).await.is_ok() {
      return;
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
  }
  panic!("server did not start listening");
}

/// One GET over a fresh connection: the status plus the raw response text
/// (for body and header assertions).
async fn get(addr: SocketAddr, path: &str) -> (StatusCode, String) {
  let raw = desirable::test::raw_request(
    addr,
    &format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"),
  )
  .await;
  let status = raw
    .lines()
    .next()
    .and_then(|line| line.split_whitespace().nth(1))
    .and_then(|code| StatusCode::from_u16(code.parse().unwrap()).ok())
    .expect("a status line");
  (status, raw)
}

fn app() -> Router {
  let mut app = Router::new();
  app.get("/healthz", Health::live());
  app.get("/readyz", Health::ready());
  app.get("/", |_| async { "ok" });
  // What handlers can observe, spelled out.
  app.get("/probe", |req: Request| async move {
    let ready = req.is_ready();
    let draining = req.shutdown().is_some_and(|token| token.is_cancelled());
    format!("ready={ready} draining={draining}")
  });
  app
}

/// Asserts the whole sequence once the trigger has fired on a server with a
/// `drain_notice`: unready but serving, then closed.
async fn assert_notice_sequence(addr: SocketAddr) {
  // Ready: both probes answer 200 and are not cacheable.
  let (status, raw) = get(addr, "/readyz").await;
  assert_eq!(status, StatusCode::OK);
  assert!(raw.ends_with("ok"), "got: {raw}");
  assert!(
    raw.to_ascii_lowercase().contains("cache-control: no-store"),
    "got: {raw}"
  );
  assert_eq!(get(addr, "/healthz").await.0, StatusCode::OK);
  assert!(
    get(addr, "/probe")
      .await
      .1
      .ends_with("ready=true draining=false")
  );
}

#[tokio::test]
async fn signal_path_runs_the_notice_sequence() {
  let addr = reserve_addr();
  let server = Server::try_bind(&addr.to_string())
    .unwrap()
    .drain_notice(Duration::from_millis(500));
  let (fire, fired) = tokio::sync::oneshot::channel::<()>();
  let task = tokio::spawn(async move {
    server
      .run_with_shutdown(app(), async move {
        let _ = fired.await;
      })
      .await
  });
  wait_for_port(addr).await;
  assert_notice_sequence(addr).await;

  fire.send(()).unwrap();
  tokio::time::sleep(Duration::from_millis(150)).await;

  // Inside the notice: unready, but still serving — and long-poll handlers
  // are not told to wrap up yet.
  let (status, raw) = get(addr, "/readyz").await;
  assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
  assert!(raw.ends_with("shutting down"), "got: {raw}");
  assert_eq!(get(addr, "/healthz").await.0, StatusCode::OK);
  assert_eq!(get(addr, "/").await.0, StatusCode::OK);
  assert!(
    get(addr, "/probe")
      .await
      .1
      .ends_with("ready=false draining=false")
  );

  // After the notice the listener closes and the server task completes.
  let outcome = tokio::time::timeout(Duration::from_secs(5), task)
    .await
    .expect("the server must shut down after the notice")
    .unwrap();
  assert!(outcome.is_ok());
  assert!(
    tokio::net::TcpStream::connect(addr).await.is_err(),
    "the listener must be closed"
  );
}

#[tokio::test]
async fn programmatic_trigger_runs_the_same_sequence() {
  let addr = reserve_addr();
  let server = Server::try_bind(&addr.to_string())
    .unwrap()
    .drain_notice(Duration::from_millis(500));
  let trigger = server.shutdown_token();
  let task = tokio::spawn(async move {
    server
      .run_with_shutdown(app(), std::future::pending::<()>())
      .await
  });
  wait_for_port(addr).await;
  assert_notice_sequence(addr).await;

  trigger.cancel();
  tokio::time::sleep(Duration::from_millis(150)).await;

  let (status, _) = get(addr, "/readyz").await;
  assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
  assert_eq!(get(addr, "/").await.0, StatusCode::OK);
  assert!(
    get(addr, "/probe")
      .await
      .1
      .ends_with("ready=false draining=false")
  );

  let outcome = tokio::time::timeout(Duration::from_secs(5), task)
    .await
    .expect("the server must shut down after the notice")
    .unwrap();
  assert!(outcome.is_ok());
}

#[tokio::test]
async fn without_a_notice_readiness_flips_with_the_drain() {
  let addr = reserve_addr();
  let server = Server::try_bind(&addr.to_string()).unwrap();
  let trigger = server.shutdown_token();
  let task = tokio::spawn(async move {
    server
      .run_with_shutdown(app(), std::future::pending::<()>())
      .await
  });
  wait_for_port(addr).await;
  assert_eq!(get(addr, "/readyz").await.0, StatusCode::OK);

  // No notice: cancelling the trigger drains right away — the listener
  // closes without a serving window in between.
  trigger.cancel();
  let outcome = tokio::time::timeout(Duration::from_secs(2), task)
    .await
    .expect("no notice means an immediate drain")
    .unwrap();
  assert!(outcome.is_ok());
  assert!(
    tokio::net::TcpStream::connect(addr).await.is_err(),
    "the listener must be closed"
  );
}
