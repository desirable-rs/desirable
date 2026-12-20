//! Run with cargo bench --bench routing. The executable owns both endpoints.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use http_body_util::BodyExt;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

use desirable::{Body, Request, Router, test::TestServer};

struct Counting;
static CALLS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);

static LIVE: AtomicU64 = AtomicU64::new(0);

fn record(size: usize) {
  LIVE.fetch_add(size as u64, Relaxed);
  CALLS.fetch_add(1, Relaxed);
  BYTES.fetch_add(size as u64, Relaxed);
}

// SAFETY: all pointer operations are forwarded unchanged to System.
// The counters perform no allocations. This allocator is benchmark-only.
unsafe impl GlobalAlloc for Counting {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    record(layout.size());
    unsafe { System.alloc(layout) }
  }
  unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
    record(layout.size());
    unsafe { System.alloc_zeroed(layout) }
  }
  unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    LIVE.fetch_sub(layout.size() as u64, Relaxed);
    record(size);
    unsafe { System.realloc(ptr, layout, size) }
  }
  unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
    LIVE.fetch_sub(layout.size() as u64, Relaxed);
    unsafe { System.dealloc(ptr, layout) }
  }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

async fn item(req: Request) -> &'static str {
  assert_eq!(req.params().find("id"), Some("42"));
  "ok"
}

fn routes(count: usize) -> Router {
  let mut app = Router::new();
  for i in 0..count {
    app.get(&format!("/api/r{i}/:id"), item);
  }
  app.get("/over/:group/:id", |req: Request| async move {
    assert_eq!(req.params().find("group"), Some("other"));
    item(req).await
  });
  app.get("/over/fixed/:id", item);
  app.get("/health", |_| async { "ok" });
  for i in 0..16 {
    let mut child = Router::new();
    child.get("/items/:id", item);
    app.nest(&format!("/teams/:team/v{i}"), child);
  }
  app
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
  const SAMPLES: usize = 2000;
  println!(
    "routes,case,allocations,requested_bytes,p50_ns,p99_ns,requests_per_second,build_ns,retained_bytes"
  );
  for count in [10, 100, 1000] {
    let before = LIVE.load(Relaxed);
    let start = Instant::now();
    let app = routes(count);
    let build = start.elapsed().as_nanos();
    let retained = LIVE.load(Relaxed) - before;
    let server = TestServer::spawn(app).await;
    let tcp = TcpStream::connect(server.addr()).await.unwrap();
    tcp.set_nodelay(true).unwrap();
    let (mut client, conn) = http1::handshake::<_, Body>(TokioIo::new(tcp))
      .await
      .unwrap();
    let driver = tokio::spawn(conn);
    for (case, method, path, status) in [
      ("static", "GET", "/health", 200),
      ("hit", "GET", "/api/r7/42", 200),
      ("miss", "GET", "/api/absent/42", 404),
      ("method", "POST", "/api/r7/42", 405),
      ("overlap", "GET", "/over/fixed/42", 200),
      ("fallback", "GET", "/over/other/42", 200),
      ("nested", "GET", "/teams/acme/v15/items/42?x=y", 200),
    ] {
      let mut times = Vec::with_capacity(SAMPLES);
      for warmup in [true, false] {
        let n = if warmup { 100 } else { SAMPLES };
        CALLS.store(0, Relaxed);
        BYTES.store(0, Relaxed);
        let start = Instant::now();
        for _ in 0..n {
          let t = Instant::now();
          let request = hyper::Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost")
            .body(Body::empty())
            .unwrap();
          let res = client.send_request(request).await.unwrap();
          assert_eq!(res.status(), status);
          let data = res.into_body().collect().await.unwrap().to_bytes();
          if status == 200 {
            assert_eq!(data.as_ref(), b"ok");
          }
          if !warmup {
            times.push(t.elapsed().as_nanos());
          }
        }
        if !warmup {
          let rate = n as f64 / start.elapsed().as_secs_f64();
          let calls = CALLS.load(Relaxed) as f64 / n as f64;
          let bytes = BYTES.load(Relaxed) as f64 / n as f64;
          times.sort_unstable();
          println!(
            "{count},{case},{calls:.2},{bytes:.1},{},{},{rate:.0},{build},{retained}",
            times[n / 2],
            times[n * 99 / 100]
          );
        }
      }
    }
    drop(client);
    driver.await.unwrap().unwrap();
    server.shutdown().await.unwrap();
  }
}
