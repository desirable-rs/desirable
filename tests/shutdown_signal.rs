//! Graceful-shutdown visibility: `Server::shutdown_token()` and
//! `Request::shutdown()` let long-lived handlers exit promptly, and
//! `Server::on_connection_error` receives connection failures.

use desirable::{Request, Response, Router, Server};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

async fn wait_for_port(addr: SocketAddr) {
  for _ in 0..200 {
    if tokio::net::TcpStream::connect(addr).await.is_ok() {
      return;
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
  }
  panic!("server did not start listening");
}

fn reserve_addr() -> SocketAddr {
  let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
  probe.local_addr().unwrap()
}

#[tokio::test]
async fn shutdown_token_is_injected_and_unblocks_long_poll_handlers() {
  let addr = reserve_addr();

  let mut app = Router::new();
  app.get("/wait", |req: Request| async move {
    let shutdown = req.shutdown().expect("Server injects the shutdown token");
    tokio::select! {
      _ = shutdown.cancelled() => Ok::<_, desirable::Error>(Response::builder().text("shutdown")?),
      _ = tokio::time::sleep(Duration::from_secs(10)) => {
        Ok(Response::builder().text("timeout")?)
      }
    }
  });

  let server = Server::try_bind(&addr.to_string()).unwrap();
  let token = server.shutdown_token();
  let task = tokio::spawn(async move {
    server
      .run_with_shutdown(app, std::future::pending::<()>())
      .await
  });
  wait_for_port(addr).await;

  let request = tokio::spawn(async move {
    desirable::test::raw_request(
      addr,
      "GET /wait HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    )
    .await
  });

  // Give the handler time to enter the select, then trigger shutdown by
  // cancelling the exposed Server token.
  tokio::time::sleep(Duration::from_millis(100)).await;
  token.cancel();

  let res = tokio::time::timeout(Duration::from_secs(2), request)
    .await
    .expect("handler must return promptly on shutdown")
    .unwrap();
  assert!(res.starts_with("HTTP/1.1 200"), "got: {res}");
  assert!(res.ends_with("shutdown"), "got: {res}");

  let outcome = tokio::time::timeout(Duration::from_secs(2), task)
    .await
    .expect("server must drain within timeout")
    .unwrap();
  assert!(outcome.is_ok(), "server run must exit cleanly: {outcome:?}");
}

#[tokio::test]
async fn connection_error_observer_is_called_for_bad_requests() {
  use tokio::io::AsyncWriteExt as _;

  let addr = reserve_addr();
  let observed = Arc::new(AtomicUsize::new(0));
  let counter = Arc::clone(&observed);

  let mut app = Router::new();
  app.get("/", |_| async { "ok" });

  let server = Server::try_bind(&addr.to_string())
    .unwrap()
    .on_connection_error(move |_err, phase| {
      assert_eq!(phase, desirable::server::ConnectionPhase::Serving);
      counter.fetch_add(1, Ordering::SeqCst);
    });
  let token = server.shutdown_token();
  let task = tokio::spawn(async move {
    server
      .run_with_shutdown(app, std::future::pending::<()>())
      .await
  });
  wait_for_port(addr).await;

  // Malformed request line: hyper reports a parse error on the connection.
  let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
  stream.write_all(b"NOT HTTP\r\n\r\n").await.unwrap();
  drop(stream);

  for _ in 0..200 {
    if observed.load(Ordering::SeqCst) > 0 {
      break;
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
  }
  assert!(
    observed.load(Ordering::SeqCst) > 0,
    "on_connection_error must observe the connection error"
  );

  token.cancel();
  let outcome = tokio::time::timeout(Duration::from_secs(2), task)
    .await
    .expect("server must stop after token cancel")
    .unwrap();
  assert!(outcome.is_ok());
}

#[cfg(feature = "tls")]
#[tokio::test]
#[allow(deprecated)] // rustls 0.23.48 deprecated the ring default provider
async fn shutdown_cancels_an_incomplete_tls_handshake() {
  let cert_pem = std::fs::read("tests/certs/server-cert.pem").unwrap();
  let key_pem = std::fs::read("tests/certs/server-key.pem").unwrap();
  let config = Arc::new(desirable::tls::server_config_from_pem(&cert_pem, &key_pem).unwrap());
  let addr = reserve_addr();

  let server = Server::try_bind(&addr.to_string())
    .unwrap()
    .tls_config(config)
    .drain_timeout(Duration::from_secs(5));
  let token = server.shutdown_token();
  let task = tokio::spawn(async move {
    server
      .run_with_shutdown(Router::new(), std::future::pending::<()>())
      .await
  });
  wait_for_port(addr).await;

  let silent = tokio::net::TcpStream::connect(addr).await.unwrap();
  tokio::time::sleep(Duration::from_millis(50)).await;
  token.cancel();
  let outcome = tokio::time::timeout(Duration::from_secs(1), task)
    .await
    .expect("shutdown must not wait for the TLS handshake timeout")
    .unwrap();
  assert!(outcome.is_ok(), "server run must exit cleanly: {outcome:?}");
  drop(silent);
}
