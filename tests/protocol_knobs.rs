//! Protocol knobs: HTTP/1 keep-alive and the HTTP/2 settings the server
//! advertises.
//!
//! The HTTP/2 checks speak raw frames on a TCP socket — no client library is
//! needed to read a SETTINGS payload or spot a PING.

use desirable::test::TestServer;
use desirable::{Request, Result, Router};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

const SETTINGS: u8 = 0x4;
const SETTINGS_ACK: u8 = 0x1;
const PING: u8 = 0x6;
const PING_ACK: u8 = 0x1;

/// `SETTINGS_MAX_CONCURRENT_STREAMS`.
const MAX_CONCURRENT_STREAMS: u16 = 0x3;

struct Frame {
  kind: u8,
  flags: u8,
  payload: Vec<u8>,
}

async fn read_frame(stream: &mut TcpStream) -> Frame {
  let mut head = [0u8; 9];
  stream.read_exact(&mut head).await.unwrap();
  let length = u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize;
  let mut payload = vec![0u8; length];
  stream.read_exact(&mut payload).await.unwrap();
  Frame {
    kind: head[3],
    flags: head[4],
    payload,
  }
}

async fn write_frame(stream: &mut TcpStream, kind: u8, flags: u8, stream_id: u32, payload: &[u8]) {
  let mut head = [0u8; 9];
  // Frame length is 24 bits: drop the top byte of the `u32`.
  head[..3].copy_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
  head[3] = kind;
  head[4] = flags;
  head[5..].copy_from_slice(&stream_id.to_be_bytes());
  stream.write_all(&head).await.unwrap();
  stream.write_all(payload).await.unwrap();
}

/// Opens a raw HTTP/2 connection: the preface, then an empty SETTINGS frame.
async fn h2_connect(server: &TestServer) -> TcpStream {
  let mut stream = TcpStream::connect(server.addr()).await.unwrap();
  stream.write_all(PREFACE).await.unwrap();
  write_frame(&mut stream, SETTINGS, 0, 0, &[]).await;
  stream
}

async fn first_settings(stream: &mut TcpStream) -> Frame {
  tokio::time::timeout(Duration::from_secs(2), async {
    loop {
      let frame = read_frame(stream).await;
      if frame.kind == SETTINGS && frame.flags & SETTINGS_ACK == 0 {
        break frame;
      }
    }
  })
  .await
  .expect("the server's SETTINGS frame must arrive")
}

fn settings_values(settings: &Frame) -> Vec<(u16, u32)> {
  let (entries, _rest) = settings.payload.as_chunks::<6>();
  entries
    .iter()
    .map(|entry| {
      (
        u16::from_be_bytes([entry[0], entry[1]]),
        u32::from_be_bytes([entry[2], entry[3], entry[4], entry[5]]),
      )
    })
    .collect()
}

/// One header as an HPACK literal (length-prefixed, not Huffman-coded) — a
/// representation that needs no dynamic table on either side.
fn hpack_literal(name: &str, value: &str) -> Vec<u8> {
  let mut out = vec![0x00, name.len() as u8];
  out.extend_from_slice(name.as_bytes());
  out.push(value.len() as u8);
  out.extend_from_slice(value.as_bytes());
  out
}

/// Sends a GET on stream 1, closing the stream immediately.
async fn h2_get(stream: &mut TcpStream, authority: &str, path: &str) {
  let mut headers = Vec::new();
  headers.extend(hpack_literal(":method", "GET"));
  headers.extend(hpack_literal(":scheme", "http"));
  headers.extend(hpack_literal(":path", path));
  headers.extend(hpack_literal(":authority", authority));
  // HEADERS with END_STREAM | END_HEADERS.
  write_frame(stream, 0x1, 0x1 | 0x4, 1, &headers).await;
}

/// Reads server frames for up to `within`, acknowledging settings and pings
/// like a well-behaved client, and reports whether a keep-alive PING arrived.
async fn sees_ping(stream: &mut TcpStream, within: Duration) -> bool {
  let deadline = tokio::time::Instant::now() + within;
  loop {
    let frame = match tokio::time::timeout_at(deadline, read_frame(stream)).await {
      Ok(frame) => frame,
      Err(_) => return false,
    };
    match (frame.kind, frame.flags & 0x1) {
      (SETTINGS, 0) => write_frame(stream, SETTINGS, SETTINGS_ACK, 0, &[]).await,
      (PING, 0) => {
        write_frame(stream, PING, PING_ACK, 0, &frame.payload).await;
        return true;
      }
      _ => {}
    }
  }
}

/// A stream that stays open for a while with no traffic on it.
async fn slow(_req: Request) -> Result {
  let (sender, body) = desirable::Body::channel(1);
  tokio::spawn(async move {
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let _ = sender.send("done").await;
  });
  desirable::Response::builder().body(body)
}

#[tokio::test]
async fn http2_max_concurrent_streams_is_advertised_in_settings() {
  let tuned = TestServer::spawn_with(Router::new(), |server| {
    server.http2_max_concurrent_streams(7)
  })
  .await;
  let mut stream = h2_connect(&tuned).await;
  let values = settings_values(&first_settings(&mut stream).await);
  assert!(
    values.contains(&(MAX_CONCURRENT_STREAMS, 7)),
    "SETTINGS must carry MAX_CONCURRENT_STREAMS = 7, got: {values:?}"
  );
  drop(stream);
  tuned.shutdown().await.unwrap();

  // Without the knob the server advertises hyper's own default, not ours.
  let default = TestServer::spawn(Router::new()).await;
  let mut stream = h2_connect(&default).await;
  let values = settings_values(&first_settings(&mut stream).await);
  assert!(
    !values.contains(&(MAX_CONCURRENT_STREAMS, 7)),
    "default server must not advertise 7, got: {values:?}"
  );
  drop(stream);
  default.shutdown().await.unwrap();
}

#[tokio::test]
async fn http2_keep_alive_pings_an_open_quiet_stream_only_when_enabled() {
  let mut app = Router::new();
  app.get("/slow", slow);

  let tuned = TestServer::spawn_with(app, |server| {
    server.http2_keep_alive(Duration::from_millis(100), Duration::from_secs(5))
  })
  .await;
  let mut stream = h2_connect(&tuned).await;
  let authority = format!("127.0.0.1:{}", tuned.addr().port());
  h2_get(&mut stream, &authority, "/slow").await;
  assert!(
    sees_ping(&mut stream, Duration::from_secs(2)).await,
    "a PING must arrive while the stream is open and the connection is quiet"
  );
  drop(stream);
  tokio::time::timeout(Duration::from_secs(5), tuned.shutdown())
    .await
    .unwrap()
    .unwrap();

  let mut app = Router::new();
  app.get("/slow", slow);
  let default = TestServer::spawn(app).await;
  let mut stream = h2_connect(&default).await;
  let authority = format!("127.0.0.1:{}", default.addr().port());
  h2_get(&mut stream, &authority, "/slow").await;
  assert!(
    !sees_ping(&mut stream, Duration::from_millis(400)).await,
    "keep-alive is off by default"
  );
  drop(stream);
  tokio::time::timeout(Duration::from_secs(5), default.shutdown())
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test]
async fn http1_keep_alive_off_closes_after_one_response() {
  let mut app = Router::new();
  app.get("/", |_| async { "ok" });
  let server = TestServer::spawn_with(app, |server| server.http1_keep_alive(false)).await;

  let mut stream = TcpStream::connect(server.addr()).await.unwrap();
  // HTTP/1.1 defaults to keep-alive; the server must now opt out.
  stream
    .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
    .await
    .unwrap();
  let mut raw = Vec::new();
  tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut raw))
    .await
    .expect("the connection must close after the response")
    .unwrap();
  let raw = String::from_utf8(raw).unwrap().to_ascii_lowercase();
  assert!(raw.contains("connection: close"), "got: {raw}");
  assert!(raw.ends_with("ok"), "got: {raw}");
  server.shutdown().await.unwrap();
}
