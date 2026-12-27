use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use desirable::test::TestServer;
use desirable::websocket::{Message, WebSocketOptions};
use desirable::{Metrics, Request, Response, Result, Router, Sse, WebSocketConn, WebSocketMetrics};
use futures_util::{SinkExt as _, StreamExt as _};
use http_body_util::{BodyExt as _, Full};
use hyper::Request as HyperRequest;
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

const BODY_LIMIT: usize = 64 * 1024;
const OVERSIZED_BODY: usize = 128 * 1024;

struct Config {
  duration: Duration,
  warmup: Duration,
  connections: usize,
  websockets: usize,
  output: Option<PathBuf>,
}

impl Config {
  fn parse() -> std::result::Result<Self, String> {
    let mut config = Self {
      duration: Duration::from_secs(30),
      warmup: Duration::from_secs(2),
      connections: 16,
      websockets: 8,
      output: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
      let value = args
        .next()
        .ok_or_else(|| format!("missing value for {flag}"))?;
      match flag.as_str() {
        "--duration" => {
          config.duration = Duration::from_secs(value.parse().map_err(|_| "invalid --duration")?);
        }
        "--warmup" => {
          config.warmup = Duration::from_secs(value.parse().map_err(|_| "invalid --warmup")?);
        }
        "--connections" => {
          config.connections = value.parse().map_err(|_| "invalid --connections")?;
        }
        "--websockets" => {
          config.websockets = value.parse().map_err(|_| "invalid --websockets")?;
        }
        "--output" => config.output = Some(PathBuf::from(value)),
        _ => return Err(format!("unknown flag {flag}")),
      }
    }
    if config.duration.is_zero() {
      return Err("--duration must be greater than zero".to_string());
    }
    if config.warmup > config.duration / 3 {
      config.warmup = config.duration / 3;
    }
    Ok(config)
  }
}

#[derive(Default)]
struct Counters {
  http1_requests: AtomicU64,
  http2_requests: AtomicU64,
  oversized_requests: AtomicU64,
  sse_cycles: AtomicU64,
  websocket_cycles: AtomicU64,
  slow_websocket_cycles: AtomicU64,
  errors: AtomicU64,
}

impl Counters {
  fn inc(counter: &AtomicU64) {
    counter.fetch_add(1, Ordering::Relaxed);
  }

  fn report_error(&self, label: &str, err: impl std::fmt::Display) {
    let count = self.errors.fetch_add(1, Ordering::Relaxed);
    if count < 8 {
      eprintln!("{label}: {err}");
    }
  }

  fn snapshot(&self) -> serde_json::Value {
    json!({
      "http1_requests": self.http1_requests.load(Ordering::Relaxed),
      "http2_requests": self.http2_requests.load(Ordering::Relaxed),
      "oversized_requests": self.oversized_requests.load(Ordering::Relaxed),
      "sse_cycles": self.sse_cycles.load(Ordering::Relaxed),
      "websocket_cycles": self.websocket_cycles.load(Ordering::Relaxed),
      "slow_websocket_cycles": self.slow_websocket_cycles.load(Ordering::Relaxed),
      "errors": self.errors.load(Ordering::Relaxed),
    })
  }
}

#[derive(Clone, Copy, Debug)]
struct Sample {
  rss_kb: Option<u64>,
  fds: Option<u64>,
}

async fn health() -> &'static str {
  "ok"
}

async fn echo(mut req: Request) -> Result {
  let payload: serde_json::Value = req.json().await?;
  Ok(Response::json_ok(payload))
}

fn sample() -> Sample {
  Sample {
    rss_kb: rss_kb(),
    fds: fd_count(),
  }
}

fn sample_json(value: Sample) -> serde_json::Value {
  json!({
    "rss_kb": value.rss_kb,
    "fds": value.fds,
  })
}

fn rss_kb() -> Option<u64> {
  let output = std::process::Command::new("ps")
    .args(["-o", "rss=", "-p", &std::process::id().to_string()])
    .output()
    .ok()?;
  String::from_utf8(output.stdout).ok()?.trim().parse().ok()
}

fn fd_count() -> Option<u64> {
  let path = if cfg!(target_os = "linux") {
    "/proc/self/fd"
  } else {
    "/dev/fd"
  };
  std::fs::read_dir(path).ok()?.count().try_into().ok()
}

async fn http1_worker(addr: std::net::SocketAddr, counters: Arc<Counters>, deadline: Instant) {
  let host = addr.to_string();
  while Instant::now() < deadline {
    if let Err(err) = http1_session(addr, &host, &counters).await
      && Instant::now() < deadline
    {
      counters.report_error("http/1 worker error", err);
    }
  }
}

async fn http1_session(
  addr: std::net::SocketAddr,
  host: &str,
  counters: &Counters,
) -> std::result::Result<(), Box<dyn Error + Send + Sync>> {
  let stream = TcpStream::connect(addr).await?;
  stream.set_nodelay(true)?;
  let (mut sender, connection) =
    hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
  let connection = tokio::spawn(async move {
    let _ = connection.await;
  });

  for index in 0..128 {
    if index == 127 {
      let body = Full::new(Bytes::from(vec![b'x'; OVERSIZED_BODY]));
      let request = HyperRequest::builder()
        .method("POST")
        .uri("/echo")
        .header("host", host)
        .header("content-type", "application/json")
        .body(body)?;
      let response = sender.send_request(request).await?;
      let status = response.status();
      let _ = response.into_body().collect().await?;
      if status != hyper::StatusCode::PAYLOAD_TOO_LARGE {
        return Err(format!("oversized request returned {status}").into());
      }
      Counters::inc(&counters.oversized_requests);
    } else if index % 2 == 0 {
      let request = HyperRequest::builder()
        .method("GET")
        .uri("/health")
        .header("host", host)
        .body(Full::new(Bytes::new()))?;
      let response = sender.send_request(request).await?;
      if response.status() != hyper::StatusCode::OK {
        return Err(format!("health returned {}", response.status()).into());
      }
      let body = response.into_body().collect().await?.to_bytes();
      if body.as_ref() != b"ok" {
        return Err("health body mismatch".into());
      }
      Counters::inc(&counters.http1_requests);
    } else {
      let request = HyperRequest::builder()
        .method("POST")
        .uri("/echo")
        .header("host", host)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from_static(br#"{"message":"soak"}"#)))?;
      let response = sender.send_request(request).await?;
      if response.status() != hyper::StatusCode::OK {
        return Err(format!("echo returned {}", response.status()).into());
      }
      let body = response.into_body().collect().await?.to_bytes();
      if body.as_ref() != br#"{"message":"soak"}"# {
        return Err("echo body mismatch".into());
      }
      Counters::inc(&counters.http1_requests);
    }
  }

  drop(sender);
  let _ = connection.await;
  tokio::time::sleep(Duration::from_millis(100)).await;
  Ok(())
}

async fn http2_worker(addr: std::net::SocketAddr, counters: Arc<Counters>, deadline: Instant) {
  while Instant::now() < deadline {
    if let Err(err) = http2_session(addr, &counters).await
      && Instant::now() < deadline
    {
      counters.report_error("http/2 worker error", err);
    }
  }
}

async fn http2_session(
  addr: std::net::SocketAddr,
  counters: &Counters,
) -> std::result::Result<(), Box<dyn Error + Send + Sync>> {
  let stream = TcpStream::connect(addr).await?;
  stream.set_nodelay(true)?;
  let (mut sender, connection) =
    hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream)).await?;
  let connection = tokio::spawn(async move {
    let _ = connection.await;
  });

  for index in 0..128 {
    let uri = if index % 2 == 0 {
      format!("http://{addr}/health")
    } else {
      format!("http://{addr}/echo")
    };
    let request = if index % 2 == 0 {
      HyperRequest::builder()
        .method("GET")
        .uri(uri)
        .body(Full::new(Bytes::new()))?
    } else {
      HyperRequest::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from_static(br#"{"message":"soak"}"#)))?
    };
    let response = sender.send_request(request).await?;
    if response.status() != hyper::StatusCode::OK {
      return Err(format!("http/2 request returned {}", response.status()).into());
    }
    let _ = response.into_body().collect().await?;
    Counters::inc(&counters.http2_requests);
  }

  drop(sender);
  let _ = connection.await;
  tokio::time::sleep(Duration::from_millis(100)).await;
  Ok(())
}

async fn sse_worker(addr: std::net::SocketAddr, counters: Arc<Counters>, deadline: Instant) {
  while Instant::now() < deadline {
    let result: std::result::Result<(), Box<dyn Error + Send + Sync>> = async {
      let mut stream = TcpStream::connect(addr).await?;
      let request = format!("GET /sse HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
      stream.write_all(request.as_bytes()).await?;
      let mut buffer = [0u8; 512];
      let _ = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buffer)).await?;
      drop(stream);
      Counters::inc(&counters.sse_cycles);
      tokio::time::sleep(Duration::from_millis(25)).await;
      Ok(())
    }
    .await;
    if let Err(err) = result
      && Instant::now() < deadline
    {
      counters.report_error("SSE worker error", err);
    }
  }
}

async fn websocket_worker(
  addr: std::net::SocketAddr,
  counters: Arc<Counters>,
  deadline: Instant,
  slow: bool,
) {
  while Instant::now() < deadline {
    let result = if slow {
      slow_websocket_session(addr, &counters).await
    } else {
      websocket_session(addr, &counters).await
    };
    if let Err(err) = result
      && Instant::now() < deadline
    {
      counters.report_error("WebSocket worker error", err);
    }
  }
}

async fn websocket_session(
  addr: std::net::SocketAddr,
  counters: &Counters,
) -> std::result::Result<(), Box<dyn Error + Send + Sync>> {
  let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await?;
  let (mut sink, mut stream) = socket.split();
  for _ in 0..32 {
    sink.send(Message::text("ping".to_string())).await?;
    let message = tokio::time::timeout(Duration::from_secs(2), stream.next())
      .await?
      .ok_or("WebSocket ended before echo")??;
    if message != Message::text("ping".to_string()) {
      return Err("WebSocket echo mismatch".into());
    }
  }
  let _ = sink.send(Message::Close(None)).await;
  let _ = tokio::time::timeout(Duration::from_secs(2), stream.next()).await;
  Counters::inc(&counters.websocket_cycles);
  tokio::time::sleep(Duration::from_millis(25)).await;
  Ok(())
}

async fn slow_websocket_session(
  addr: std::net::SocketAddr,
  counters: &Counters,
) -> std::result::Result<(), Box<dyn Error + Send + Sync>> {
  let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await?;
  let (mut sink, stream) = socket.split();
  let payload = "x".repeat(2048);
  for _ in 0..128 {
    if sink.send(Message::text(payload.clone())).await.is_err() {
      break;
    }
  }
  tokio::time::sleep(Duration::from_millis(100)).await;
  drop(stream);
  drop(sink);
  Counters::inc(&counters.slow_websocket_cycles);
  Ok(())
}

async fn run() -> std::result::Result<(), Box<dyn Error + Send + Sync>> {
  let config = Config::parse().map_err(|err| -> Box<dyn Error + Send + Sync> { err.into() })?;
  let metrics = Metrics::new();
  let websocket_metrics = WebSocketMetrics::new();
  let mut app = Router::new();
  app.with(metrics.clone());
  app.get("/health", |_| async { health().await });
  app.post("/echo", |req: Request| async move { echo(req).await });
  app.get("/sse", |req: Request| async move {
    let (sse, response) = Sse::new(&req, 4);
    tokio::spawn(async move {
      for index in 0..8 {
        if !sse.send_data(format!("tick {index}")).await {
          break;
        }
        tokio::task::yield_now().await;
      }
    });
    Ok::<_, desirable::Error>(response)
  });
  app.websocket_with_options(
    "/ws",
    WebSocketOptions::new()
      .send_timeout(Duration::from_millis(50))
      .outbound_queue_capacity(4)
      .metrics(websocket_metrics.clone()),
    |mut conn: WebSocketConn| async move {
      let shutdown = conn.context().shutdown();
      loop {
        tokio::select! {
          biased;
          _ = async {
            if let Some(token) = &shutdown {
              token.cancelled().await;
            } else {
              std::future::pending::<()>().await;
            }
          } => {
            tokio::time::sleep(Duration::from_millis(40)).await;
            break;
          }
          message = conn.recv() => {
            match message {
              Some(Ok(Message::Text(text))) => {
                if conn.send_text(text.to_string()).await.is_err() {
                  break;
                }
              }
              _ => break,
            }
          }
        }
      }
    },
  );

  let server = TestServer::spawn_with(app, |server| {
    server
      .body_limit(BODY_LIMIT)
      .max_connections(512)
      .drain_timeout(Duration::from_secs(3))
  })
  .await;
  let addr = server.addr();
  let baseline = sample();
  let counters = Arc::new(Counters::default());
  let start = Instant::now();
  let deadline = start + config.duration;

  let mut workers = Vec::new();
  let http1_count = config.connections.div_ceil(2);
  let http2_count = config.connections / 2;
  for _ in 0..http1_count {
    workers.push(tokio::spawn(http1_worker(
      addr,
      Arc::clone(&counters),
      deadline,
    )));
  }
  for _ in 0..http2_count {
    workers.push(tokio::spawn(http2_worker(
      addr,
      Arc::clone(&counters),
      deadline,
    )));
  }
  workers.push(tokio::spawn(sse_worker(
    addr,
    Arc::clone(&counters),
    deadline,
  )));
  for index in 0..config.websockets {
    workers.push(tokio::spawn(websocket_worker(
      addr,
      Arc::clone(&counters),
      deadline,
      index % 2 == 1,
    )));
  }

  tokio::time::sleep(config.warmup).await;
  let warm = sample();
  tokio::time::sleep(config.duration.saturating_sub(config.warmup)).await;
  let active = sample();
  for worker in workers {
    worker.await?;
  }
  tokio::time::sleep(Duration::from_secs(1)).await;
  let settled = sample();
  let http = metrics.snapshot();
  let counts = counters.snapshot();

  // Keep one WebSocket open while shutdown begins. The server must send
  // 1001 Going Away and still complete the drain within the configured bound.
  let mut drain_client = server.websocket("/ws").await;
  let shutdown_start = Instant::now();
  let shutdown_task = tokio::spawn(async move { server.shutdown().await });
  let close = tokio::time::timeout(Duration::from_secs(5), drain_client.recv())
    .await
    .map_err(|_| "drain close timed out")?
    .ok_or("drain connection ended without a close frame")??;
  match close {
    Message::Close(Some(frame)) if frame.code == CloseCode::Away => {}
    other => return Err(format!("unexpected drain close: {other:?}").into()),
  }
  shutdown_task.await??;
  let shutdown_ms = shutdown_start.elapsed().as_millis() as u64;
  let websocket = websocket_metrics.snapshot();

  let mut failures = Vec::new();
  if counts["errors"].as_u64().unwrap_or_default() != 0 {
    failures.push("load workers reported errors".to_string());
  }
  if http.requests == 0 {
    failures.push("no HTTP requests completed".to_string());
  }
  if http.server_errors != 0 {
    failures.push(format!("{} server errors", http.server_errors));
  }
  if http.in_flight != 0 {
    failures.push(format!("{} requests still in flight", http.in_flight));
  }
  if websocket.active_connections != 0 {
    failures.push(format!(
      "{} WebSocket connections still active",
      websocket.active_connections
    ));
  }
  if config.websockets > 0 && websocket.connections_total == 0 {
    failures.push("no WebSocket connections established".to_string());
  }
  if let (Some(base), Some(final_fds)) = (baseline.fds, settled.fds)
    && final_fds > base.saturating_add(8)
  {
    failures.push(format!("file descriptors grew from {base} to {final_fds}"));
  }
  let max_growth_kb = if config.duration >= Duration::from_secs(300) {
    64 * 1024
  } else {
    16 * 1024
  };
  if let (Some(warm_rss), Some(final_rss)) = (warm.rss_kb, settled.rss_kb)
    && final_rss > warm_rss.saturating_add(max_growth_kb)
  {
    failures.push(format!("RSS grew from {warm_rss} KiB to {final_rss} KiB"));
  }
  if shutdown_ms > 5_000 {
    failures.push(format!("graceful shutdown took {shutdown_ms} ms"));
  }

  let summary = json!({
    "duration_seconds": config.duration.as_secs(),
    "warmup_seconds": config.warmup.as_secs(),
    "connections": config.connections,
    "websockets": config.websockets,
    "counters": counts,
    "http_metrics": {
      "requests": http.requests,
      "ok": http.ok,
      "client_errors": http.client_errors,
      "server_errors": http.server_errors,
      "in_flight": http.in_flight,
    },
    "websocket_metrics": {
      "active_connections": websocket.active_connections,
      "connections_total": websocket.connections_total,
      "closed": websocket.closed,
      "going_away_closes": websocket.going_away_closes,
      "abnormal_closes": websocket.abnormal_closes,
      "send_timeouts": websocket_metrics.send_timeouts(),
      "outbound_queue_full": websocket_metrics.outbound_queue_full(),
    },
    "samples": {
      "baseline": sample_json(baseline),
      "warm": sample_json(warm),
      "active": sample_json(active),
      "settled": sample_json(settled),
    },
    "shutdown_ms": shutdown_ms,
    "failures": failures,
    "passed": failures.is_empty(),
  });
  let summary_text = serde_json::to_string_pretty(&summary)?;
  if let Some(output) = &config.output {
    if let Some(parent) = output.parent()
      && !parent.as_os_str().is_empty()
    {
      std::fs::create_dir_all(parent)?;
    }
    std::fs::write(output, format!("{summary_text}\n"))?;
  }
  println!("{summary_text}");

  if failures.is_empty() {
    Ok(())
  } else {
    Err(format!("soak failed: {}", failures.join("; ")).into())
  }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
  if let Err(err) = run().await {
    eprintln!("{err}");
    std::process::exit(1);
  }
}
