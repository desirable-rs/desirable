//! Allocation and elapsed-time report for matcher and in-memory service paths.
//!
//! Run with: cargo bench --bench allocations

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;
use std::time::{Duration, Instant};

#[allow(dead_code, unused_imports)]
#[path = "../src/router/matcher/index.rs"]
mod index;
#[allow(dead_code, unused_imports)]
#[path = "../src/params.rs"]
mod params;
#[allow(dead_code, unused_imports)]
#[path = "../src/router/pattern.rs"]
mod pattern;

#[allow(dead_code, unused_imports)]
#[path = "../src/middleware/path_rule.rs"]
mod policy;

use index::Index;
pub use params::Params;

#[derive(Clone, Copy, Default)]
struct Counts {
  calls: u64,
  bytes: u64,
}

thread_local! {
  static COUNTS: Cell<Counts> = const { Cell::new(Counts { calls: 0, bytes: 0 }) };
}

fn record(size: usize) {
  let _ = COUNTS.try_with(|cell| {
    let mut counts = cell.get();
    counts.calls += 1;
    counts.bytes += size as u64;
    cell.set(counts);
  });
}

fn reset_counts() {
  COUNTS.with(|cell| cell.set(Counts::default()));
}

fn take_counts() -> Counts {
  COUNTS.with(|cell| {
    let counts = cell.get();
    cell.set(Counts::default());
    counts
  })
}

struct Counting;

// SAFETY: every operation forwards the original pointer and layout to System.
// The counters use const-initialized thread-local Cells and allocate nothing.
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
    record(size);
    unsafe { System.realloc(ptr, layout, size) }
  }

  unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
    unsafe { System.dealloc(ptr, layout) }
  }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn report(label: &str, iterations: usize, counts: Counts, elapsed: Duration) {
  println!(
    "{label},{iterations},{:.2},{:.1},{:.1}",
    counts.calls as f64 / iterations as f64,
    counts.bytes as f64 / iterations as f64,
    elapsed.as_nanos() as f64 / iterations as f64
  );
}

fn measure_sync(label: &str, iterations: usize, mut operation: impl FnMut()) {
  reset_counts();
  let start = Instant::now();
  for _ in 0..iterations {
    operation();
  }
  let elapsed = start.elapsed();
  report(label, iterations, take_counts(), elapsed);
}

async fn measure_service(
  client: &desirable::test::TestClient,
  label: &str,
  path: &str,
  iterations: usize,
) {
  for _ in 0..16 {
    black_box(client.get(black_box(path)).await);
    tokio::task::yield_now().await;
  }
  reset_counts();
  let start = Instant::now();
  for _ in 0..iterations {
    black_box(client.get(black_box(path)).await);
    tokio::task::yield_now().await;
  }
  let elapsed = start.elapsed();
  report(label, iterations, take_counts(), elapsed);
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
  println!("case,iterations,allocations,requested_bytes,ns");

  let mut index = Index::default();
  index.add("/health", ());
  index.add("/items/:id", ());
  index.add("/teams/:team/items/:id", ());
  index.add("/files/*path", ());

  measure_sync("matcher/static_probe", 20_000, || {
    black_box(index.contains(black_box("/health")));
  });
  measure_sync("matcher/dynamic_probe", 20_000, || {
    black_box(index.contains(black_box("/items/42")));
  });
  measure_sync("matcher/miss", 20_000, || {
    black_box(index.contains(black_box("/missing")));
  });
  measure_sync("matcher/one_capture", 10_000, || {
    black_box(index.recognize(black_box("/items/42")));
  });
  measure_sync("matcher/two_captures", 10_000, || {
    black_box(index.recognize(black_box("/teams/acme/items/42")));
  });
  measure_sync("matcher/wildcard", 10_000, || {
    black_box(index.recognize(black_box("/files/a/b/c")));
  });

  let mut rules = policy::PathRules::default();
  rules.insert("/teams/:team/*/items/:id", 1);
  for (name, path) in [
    ("policy/short", "/teams/acme/items/42"),
    ("policy/deep", "/teams/acme/a/b/c/d/e/f/g/h/items/42"),
  ] {
    measure_sync(name, 20_000, || {
      black_box(rules.select(black_box(path)));
    });
  }

  let mut plain = desirable::Router::new();
  plain.get("/hello", |_| async { "hello" });
  plain.get("/items/:id", |_| async { "item" });
  let plain = desirable::test::TestClient::new(plain);
  measure_service(&plain, "service/plain", "/hello", 200).await;
  measure_service(&plain, "service/parameter", "/items/42", 200).await;

  let mut policies = desirable::Router::new();
  policies
    .body_limit_for("/items/:id", 1024)
    .timeout_for("/items/:id", Duration::from_secs(2))
    .rate_limit_for("/items/:id", 500, 1.0)
    .get("/items/:id", |_| async { "item" });
  let policies = desirable::test::TestClient::new(policies);
  measure_service(&policies, "service/overrides", "/items/42", 200).await;

  let mut aggregate = desirable::Router::new();
  aggregate.with(desirable::Metrics::new());
  aggregate.get("/hello", |_| async { "hello" });
  let aggregate = desirable::test::TestClient::new(aggregate);
  measure_service(&aggregate, "service/metrics", "/hello", 200).await;
  measure_service(&aggregate, "service/metrics_404", "/missing", 200).await;

  let mut routes = desirable::Router::new();
  routes.with(desirable::Metrics::new().with_route_metrics());
  routes.get("/hello", |_| async { "hello" });
  let routes = desirable::test::TestClient::new(routes);
  measure_service(&routes, "service/route_metrics", "/hello", 200).await;
}
