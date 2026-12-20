//! Reader backpressure, error propagation and attachment encoding.
use std::cell::Cell;
use std::pin::Pin;
use std::task::{Context, Poll};

use desirable::{Body, Response, Router, test::TestClient};
use http_body_util::BodyExt as _;
use tokio::io::{AsyncRead, ReadBuf};

struct Failing(Cell<bool>);
impl AsyncRead for Failing {
  fn poll_read(
    self: Pin<&mut Self>,
    _: &mut Context<'_>,
    buf: &mut ReadBuf<'_>,
  ) -> Poll<std::io::Result<()>> {
    if self.0.replace(true) {
      return Poll::Ready(Err(std::io::Error::other("read failed")));
    }
    buf.put_slice(b"first");
    Poll::Ready(Ok(()))
  }
}

#[tokio::test]
async fn send_only_reader_propagates_late_io_errors() {
  let mut body = Body::from_reader(Failing(Cell::new(false)));
  assert_eq!(
    body.frame().await.unwrap().unwrap().into_data().unwrap(),
    "first"
  );
  assert_eq!(
    body.frame().await.unwrap().unwrap_err().to_string(),
    "read failed"
  );
}

#[tokio::test]
async fn download_uses_single_safe_leaf_and_streams_multiple_chunks() {
  let mut app = Router::new();
  app.get("/export", |_| async {
    Response::download(
      std::io::Cursor::new(vec![7u8; 150000]),
      "private/dir\\报告 1%.csv",
    )
  });
  app.get("/invalid", |_| async {
    Response::download(tokio::io::empty(), "a\"\r\nX-Evil: 1")
  });
  app.get("/reader", |_| async {
    Response::from_reader(&b"reader"[..])
  });
  let c = TestClient::new(app);
  let r = c.get("/export").await;
  assert_eq!(
    r.header_str("content-type"),
    Some("application/octet-stream")
  );
  assert_eq!(
    r.header_str("content-disposition"),
    Some("attachment; filename=\"__ 1_.csv\"; filename*=UTF-8''%E6%8A%A5%E5%91%8A%201%25.csv")
  );
  assert_eq!(r.bytes(), vec![7u8; 150000]);
  let r = c.get("/invalid").await;
  assert!(r.header("x-evil").is_none());
  assert!(
    r.header_str("content-disposition")
      .unwrap()
      .contains("%22%0D%0A")
  );
  assert_eq!(c.get("/reader").await.text(), "reader");
}
