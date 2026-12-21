//! Unix listener ownership and cleanup across normal and failed runs.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use desirable::{Router, Server};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{UnixListener, UnixStream};

fn socket_path(name: &str) -> PathBuf {
  let path = std::env::temp_dir().join(format!("desirable-{name}-{}.sock", std::process::id()));
  let _ = std::fs::remove_file(&path);
  path
}

fn cleanup(path: &Path) {
  let _ = std::fs::remove_file(path);
}

async fn wait_until_serving(path: &Path) {
  tokio::time::timeout(Duration::from_secs(3), async {
    loop {
      if UnixStream::connect(path).await.is_ok() {
        return;
      }
      tokio::time::sleep(Duration::from_millis(10)).await;
    }
  })
  .await
  .expect("unix socket must start serving");
}

async fn get(path: &Path) -> String {
  let mut stream = UnixStream::connect(path).await.unwrap();
  stream
    .write_all(b"GET /ok HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
    .await
    .unwrap();
  let mut response = String::new();
  stream.read_to_string(&mut response).await.unwrap();
  response
}

#[tokio::test]
async fn graceful_shutdown_removes_the_bound_socket() {
  let path = socket_path("uds-clean");
  let mut app = Router::new();
  app.get("/ok", |_| async { "ok" });

  let server = Server::bind_unix(&path);
  let shutdown = server.shutdown_token();
  let serving = tokio::spawn(async move {
    server
      .run_with_shutdown(app, std::future::pending::<()>())
      .await
  });
  wait_until_serving(&path).await;
  assert!(get(&path).await.ends_with("ok"));

  shutdown.cancel();
  tokio::time::timeout(Duration::from_secs(3), serving)
    .await
    .expect("server must shut down promptly")
    .unwrap()
    .unwrap();
  assert!(!path.exists(), "graceful shutdown must remove its socket");
}

#[tokio::test]
async fn bind_never_replaces_an_active_socket() {
  let path = socket_path("uds-active");
  let mut app = Router::new();
  app.get("/ok", |_| async { "active" });

  let server = Server::bind_unix(&path);
  let shutdown = server.shutdown_token();
  let serving = tokio::spawn(async move {
    server
      .run_with_shutdown(app, std::future::pending::<()>())
      .await
  });
  wait_until_serving(&path).await;

  let contender = Server::bind_unix(&path);
  let result = tokio::time::timeout(
    Duration::from_secs(1),
    contender.run_with_shutdown(Router::new(), std::future::pending::<()>()),
  )
  .await
  .expect("an active socket must fail immediately");
  assert!(result.is_err());
  assert!(get(&path).await.ends_with("active"));

  shutdown.cancel();
  serving.await.unwrap().unwrap();
  assert!(!path.exists());
}

#[tokio::test]
async fn bind_never_removes_a_regular_file() {
  let path = socket_path("uds-file");
  std::fs::write(&path, b"keep me").unwrap();

  let result = tokio::time::timeout(
    Duration::from_secs(1),
    Server::bind_unix(&path).run_with_shutdown(Router::new(), std::future::pending::<()>()),
  )
  .await
  .expect("a non-socket path must fail immediately");
  assert!(result.is_err());
  assert_eq!(std::fs::read(&path).unwrap(), b"keep me");
  cleanup(&path);
}

#[tokio::test]
async fn bind_never_removes_a_symlink() {
  let path = socket_path("uds-link");
  let target = std::env::temp_dir().join(format!(
    "desirable-uds-link-target-{}.txt",
    std::process::id()
  ));
  std::fs::write(&target, b"target").unwrap();
  std::os::unix::fs::symlink(&target, &path).unwrap();

  let result = tokio::time::timeout(
    Duration::from_secs(1),
    Server::bind_unix(&path).run_with_shutdown(Router::new(), std::future::pending::<()>()),
  )
  .await
  .expect("a symlink path must fail immediately");
  assert!(result.is_err());
  assert!(
    std::fs::symlink_metadata(&path)
      .unwrap()
      .file_type()
      .is_symlink()
  );
  assert_eq!(std::fs::read(&target).unwrap(), b"target");
  cleanup(&path);
  cleanup(&target);
}

#[tokio::test]
async fn stale_socket_is_replaced_and_owned_by_the_new_server() {
  let path = socket_path("uds-stale");
  let stale = UnixListener::bind(&path).unwrap();
  drop(stale);
  assert!(path.exists(), "the test needs a stale socket file");

  let mut app = Router::new();
  app.get("/ok", |_| async { "fresh" });
  let server = Server::bind_unix(&path);
  let shutdown = server.shutdown_token();
  let serving = tokio::spawn(async move {
    server
      .run_with_shutdown(app, std::future::pending::<()>())
      .await
  });
  wait_until_serving(&path).await;
  assert!(get(&path).await.ends_with("fresh"));

  shutdown.cancel();
  serving.await.unwrap().unwrap();
  assert!(!path.exists());
}

#[tokio::test]
async fn cleanup_does_not_delete_a_path_replaced_while_running() {
  let path = socket_path("uds-replaced");
  let server = Server::bind_unix(&path);
  let shutdown = server.shutdown_token();
  let serving = tokio::spawn(async move {
    server
      .run_with_shutdown(Router::new(), std::future::pending::<()>())
      .await
  });
  wait_until_serving(&path).await;

  std::fs::remove_file(&path).unwrap();
  std::fs::write(&path, b"replacement").unwrap();
  shutdown.cancel();
  serving.await.unwrap().unwrap();
  assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
  cleanup(&path);
}
