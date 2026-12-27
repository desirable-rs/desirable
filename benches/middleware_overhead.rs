//! Measures the per-layer cost of `#[async_trait]`'s boxed futures in the
//! exact middleware-chain shape used by `Next::run` (dyn `Middleware` +
//! dyn `Endpoint`, recursion through borrowed slices).
//!
//! This is the evidence base for the v3.0 decision on whether the public
//! `Middleware`/`Endpoint` traits are worth redesigning (generic, axum-style
//! layering) to eliminate the per-layer `Pin<Box<dyn Future>>` allocation.
//!
//! Run with: cargo bench --bench middleware_overhead

use criterion::{Criterion, criterion_group, criterion_main};
use std::hint::black_box;

#[allow(dead_code, unused_imports)]
#[path = "../src/middleware/path_rule.rs"]
mod policy;

/// The plain baseline: no trait object, no boxing.
async fn plain_handler(n: u64) -> u64 {
  n + 1
}

#[async_trait::async_trait]
trait Endpoint: Send + Sync + 'static {
  async fn call(&self, n: u64) -> u64;
}

struct PlainEndpoint;

#[async_trait::async_trait]
impl Endpoint for PlainEndpoint {
  async fn call(&self, n: u64) -> u64 {
    n + 1
  }
}

#[async_trait::async_trait]
trait Middleware: Send + Sync + 'static {
  async fn handle(&self, n: u64, next: Next<'_>) -> u64;
}

/// Mirrors `desirable::Next`: borrowed middleware slice + endpoint,
/// recursed in `run`.
struct Next<'a> {
  endpoint: &'a dyn Endpoint,
  middlewares: &'a [Box<dyn Middleware>],
}

impl Next<'_> {
  async fn run(mut self, n: u64) -> u64 {
    if let Some((cur, rest)) = self.middlewares.split_first() {
      self.middlewares = rest;
      cur.handle(n, self).await
    } else {
      self.endpoint.call(n).await
    }
  }
}

struct Noop;

/// The chain must have an observable side effect per layer, otherwise LLVM
/// elides the boxed futures entirely and the numbers are fiction.
static LAYER_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[async_trait::async_trait]
impl Middleware for Noop {
  async fn handle(&self, n: u64, next: Next<'_>) -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    LAYER_CALLS.fetch_add(1, Relaxed);
    next.run(n).await
  }
}

/// Owns the endpoint for the duration of the chain, exactly like a request
/// owns its route's endpoint through `Next::run`. `#[inline(never)]` keeps
/// the compiled chain opaque to the caller so the per-layer boxes are
/// actually materialized inside.
#[inline(never)]
async fn run_chain(middlewares: &[Box<dyn Middleware>], n: u64) -> u64 {
  let endpoint = PlainEndpoint;
  let out = Next {
    endpoint: &endpoint,
    middlewares,
  }
  .run(n)
  .await;
  std::hint::black_box(out)
}

fn middleware_boxing_benchmark(c: &mut Criterion) {
  let no_mw: Vec<Box<dyn Middleware>> = Vec::new();
  let one_mw: Vec<Box<dyn Middleware>> = vec![Box::new(Noop)];
  let three_mw: Vec<Box<dyn Middleware>> = vec![Box::new(Noop), Box::new(Noop), Box::new(Noop)];
  let eight_mw: Vec<Box<dyn Middleware>> = (0..8)
    .map(|_| Box::new(Noop) as Box<dyn Middleware>)
    .collect();

  let rt = tokio::runtime::Runtime::new().unwrap();
  let mut group = c.benchmark_group("middleware_chain");

  // NOTE: every future is awaited (`.to_async`), and the chain carries a
  // side effect per layer, so the boxed futures are really materialized.
  group.bench_function("plain_async_baseline", |b| {
    b.to_async(&rt)
      .iter(|| async { std::hint::black_box(plain_handler(black_box(41)).await) })
  });

  group.bench_function("dyn_endpoint_call_boxed", |b| {
    b.to_async(&rt).iter(|| async {
      let endpoint: Box<dyn Endpoint> = Box::new(PlainEndpoint);
      std::hint::black_box(endpoint.call(black_box(41)).await)
    })
  });

  group.bench_function("chain_0_middleware", |b| {
    b.to_async(&rt)
      .iter(|| async { run_chain(&no_mw, black_box(41)).await })
  });

  group.bench_function("chain_1_middleware", |b| {
    b.to_async(&rt)
      .iter(|| async { run_chain(&one_mw, black_box(41)).await })
  });

  group.bench_function("chain_3_middleware", |b| {
    b.to_async(&rt)
      .iter(|| async { run_chain(&three_mw, black_box(41)).await })
  });

  group.bench_function("chain_8_middleware", |b| {
    b.to_async(&rt)
      .iter(|| async { run_chain(&eight_mw, black_box(41)).await })
  });

  group.finish();
}

// Compare actual HTTP dispatch under identical in-memory transport costs.
fn admission_benchmark(c: &mut Criterion) {
  use desirable::{ConcurrencyLimit, Router, test::TestClient};

  let rt = tokio::runtime::Builder::new_current_thread()
    .enable_all()
    .build()
    .unwrap();
  let mut group = c.benchmark_group("request_admission");
  group.throughput(criterion::Throughput::Elements(1));
  for limited in [false, true] {
    let mut app = Router::new();
    if limited {
      app.with(ConcurrencyLimit::new(16));
    }
    app.get("/", |_| async { "ok" });
    let client = TestClient::new(app);
    group.bench_function(if limited { "limited" } else { "baseline" }, |b| {
      b.to_async(&rt).iter(|| client.get("/"))
    });
  }
  group.finish();
}

fn build_policy_rules(n: usize, label: &str, pattern: &str) -> policy::PathRules<usize> {
  let mut rules = policy::PathRules::default();
  if label == "early" {
    rules.insert(pattern, 1);
    for i in 1..n {
      rules.insert(&format!("/other/{i}/:id"), i + 1);
    }
  } else {
    for i in 0..n.saturating_sub(1) {
      rules.insert(&format!("/other/{i}/:id"), i);
    }
    rules.insert(pattern, n);
  }
  rules
}

fn path_policy_benchmark(c: &mut Criterion) {
  let mut group = c.benchmark_group("path_policy_selection");
  for n in [1usize, 16, 128] {
    for (label, path, pattern) in [
      ("early", "/api/0/42", "/api/0/:id"),
      ("miss", "/api/miss/42", "/api/0/:id"),
      ("late", "/late/x/y/end", "/late/*/end"),
      ("backtrack", "/a/x/z/b/y/w/c", "/a/*/b/*/c"),
    ] {
      let rules = build_policy_rules(n, label, pattern);
      group.bench_function(criterion::BenchmarkId::new(label, n), |b| {
        b.iter(|| black_box(rules.select(black_box(path))));
      });
    }
  }
  group.finish();
}

fn path_limit_dispatch_benchmark(c: &mut Criterion) {
  use desirable::{BodyLimit, Router, test::TestClient};

  let rt = tokio::runtime::Builder::new_current_thread()
    .enable_all()
    .build()
    .unwrap();
  let mut group = c.benchmark_group("path_limit_dispatch");
  group.throughput(criterion::Throughput::Elements(1));
  for n in [1usize, 16, 128] {
    let mut limit = BodyLimit::new(1024 * 1024);
    for i in 0..n.saturating_sub(1) {
      limit = limit.for_path(&format!("/other/{i}/*"), 2048);
    }
    limit = limit.for_path("/api/*/thing", 4096);
    let mut app = Router::new();
    app.with(limit);
    app.get("/api/:id/thing", |_| async { "ok" });
    let client = TestClient::new(app);
    group.bench_function(criterion::BenchmarkId::new("matched", n), |b| {
      b.to_async(&rt).iter(|| client.get("/api/42/thing"))
    });
  }
  group.finish();
}

criterion_group!(
  benches,
  middleware_boxing_benchmark,
  admission_benchmark,
  path_policy_benchmark,
  path_limit_dispatch_benchmark
);
criterion_main!(benches);
