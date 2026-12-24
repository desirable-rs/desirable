//! Benchmark tests for the desirable web framework.
//!
//! Run benchmarks with: cargo bench
//!
//! These benchmarks measure core operations that don't require
//! Request creation (which has hyper body type constraints).

use criterion::{Criterion, criterion_group, criterion_main};
use desirable::{Params, Response, Router};
use std::collections::HashMap;

// ===== Router Creation Benchmarks =====

fn route_conflicts_benchmark(c: &mut Criterion) {
  for size in [10, 100, 1000] {
    let mut app = Router::new();
    for i in 0..size {
      app.get(&format!("/api/r{i}/:id"), |_| async { "ok" });
    }
    app.get("/api/r0/:key", |_| async { "replacement" });
    assert_eq!(app.route_conflicts().len(), 1);
    c.bench_function(&format!("route_conflicts/{size}"), |b| {
      b.iter(|| app.route_conflicts())
    });
  }
}

fn router_creation_benchmark(c: &mut Criterion) {
  c.bench_function("router_new", |b| b.iter(Router::new));

  c.bench_function("router_with_single_route", |b| {
    b.iter(|| {
      let mut router = Router::new();
      router.get("/", |_| async { "home" });
      router
    })
  });

  c.bench_function("router_with_ten_routes", |b| {
    b.iter(|| {
      let mut router = Router::new();
      for i in 0..10 {
        router.get(&format!("/{}", i), |_| async { "test" });
      }
      router
    })
  });

  c.bench_function("router_with_hundred_routes", |b| {
    b.iter(|| {
      let mut router = Router::new();
      for i in 0..100 {
        router.get(&format!("/{}", i), |_| async { "test" });
      }
      router
    })
  });
}

// ===== Response Creation Benchmarks =====

fn response_creation_benchmark(c: &mut Criterion) {
  c.bench_function("response_body_string", |b| {
    b.iter(|| Response::body("Hello, World!"))
  });

  c.bench_function("response_with_status_200", |b| {
    b.iter(|| Response::text(desirable::http::StatusCode::OK, "OK"))
  });

  c.bench_function("response_with_status_404", |b| {
    b.iter(|| Response::text(desirable::http::StatusCode::NOT_FOUND, "Not Found"))
  });

  c.bench_function("response_redirect_302", |b| {
    b.iter(|| Response::redirect(desirable::http::StatusCode::FOUND, "/new-location"))
  });

  c.bench_function("response_json_small", |b| {
    #[derive(serde::Serialize)]
    struct SmallJson {
      status: String,
    }
    b.iter(|| {
      Response::json_ok(SmallJson {
        status: "ok".to_string(),
      })
    })
  });

  c.bench_function("response_json_large", |b| {
    #[derive(serde::Serialize)]
    struct LargeJson {
      id: i32,
      name: String,
      email: String,
      items: Vec<Item>,
    }
    #[derive(serde::Serialize)]
    struct Item {
      name: String,
      price: f64,
    }
    b.iter(|| {
      Response::json_ok(LargeJson {
        id: 1,
        name: "Test User".to_string(),
        email: "test@example.com".to_string(),
        items: vec![
          Item {
            name: "Item 1".to_string(),
            price: 9.99,
          },
          Item {
            name: "Item 2".to_string(),
            price: 19.99,
          },
        ],
      })
    })
  });
}

// ===== IntoResponse Conversion Benchmarks =====

fn into_response_benchmark(c: &mut Criterion) {
  use desirable::IntoResponse;

  c.bench_function("into_response_static_str", |b| {
    b.iter(|| "Hello, World!".into_response())
  });

  c.bench_function("into_response_string", |b| {
    let s = String::from("Hello, World!");
    b.iter(|| s.clone().into_response())
  });

  c.bench_function("into_response_unit", |b| b.iter(|| ().into_response()));

  c.bench_function("into_response_tuple_status_str", |b| {
    b.iter(|| (desirable::http::StatusCode::OK, "OK").into_response())
  });

  c.bench_function("into_response_tuple_status_not_found", |b| {
    b.iter(|| (desirable::http::StatusCode::NOT_FOUND, "Not Found").into_response())
  });

  c.bench_function("into_response_result_ok", |b| {
    b.iter(|| Ok::<&str, &str>("ok").into_response())
  });

  c.bench_function("into_response_result_err", |b| {
    b.iter(|| Err::<(), &str>("error").into_response())
  });
}

// ===== Params Access Benchmarks =====

fn params_access_benchmark(c: &mut Criterion) {
  c.bench_function("params_new", |b| b.iter(Params::new));

  let mut params = Params::new();
  params.insert("id".into(), "42".into());
  c.bench_function("params_find_hit", |b| b.iter(|| params.find("id")));
  c.bench_function("params_find_empty", |b| {
    let params = Params::new();
    b.iter(|| params.find("id"))
  });

  c.bench_function("hashmap_insert", |b| {
    b.iter(|| {
      let mut map = HashMap::new();
      map.insert("id".to_string(), "42".to_string());
      map.insert("name".to_string(), "test".to_string());
      map.insert("action".to_string(), "delete".to_string());
      map
    })
  });

  c.bench_function("hashmap_find_hit", |b| {
    let mut map = HashMap::new();
    map.insert("id".to_string(), "42".to_string());
    map.insert("name".to_string(), "test".to_string());
    map.insert("action".to_string(), "delete".to_string());
    b.iter(|| {
      map.get("id");
      map.get("name");
      map.get("action");
    })
  });

  c.bench_function("hashmap_find_miss", |b| {
    let mut map = HashMap::new();
    map.insert("id".to_string(), "42".to_string());
    b.iter(|| {
      map.get("missing");
      map.get("another");
    })
  });
}

// ===== Header Value Creation Benchmarks =====

fn header_value_benchmark(c: &mut Criterion) {
  use hyper::header;

  c.bench_function("header_content_type_text", |b| {
    b.iter(|| header::HeaderValue::from_static("text/plain; charset=utf-8"))
  });

  c.bench_function("header_content_type_json", |b| {
    b.iter(|| header::HeaderValue::from_static("application/json"))
  });

  c.bench_function("header_clone", |b| {
    let value = header::HeaderValue::from_static("text/plain; charset=utf-8");
    b.iter(|| value.clone())
  });
}

criterion_group!(
  benches,
  service_metrics,
  router_creation_benchmark,
  route_conflicts_benchmark,
  response_creation_benchmark,
  into_response_benchmark,
  params_access_benchmark,
  header_value_benchmark
);
criterion_main!(benches);
fn service_metrics(c: &mut Criterion) {
  let rt = tokio::runtime::Runtime::new().unwrap();
  let mut app = Router::new();
  app.get("/items/:id", |_| async { "item" });
  let client = desirable::test::TestClient::new(app);
  for (name, path) in [("parameter", "/items/42"), ("miss", "/missing")] {
    c.bench_function(&format!("service/{name}"), |b| {
      b.to_async(&rt).iter(|| client.get(path))
    });
  }
  for (name, metrics) in [
    ("plain", None),
    ("aggregate", Some(desirable::Metrics::new())),
    (
      "routes",
      Some(desirable::Metrics::new().with_route_metrics()),
    ),
  ] {
    let mut app = Router::new();
    if let Some(m) = metrics {
      app.with(m);
    }
    app.get("/hello", |_| async { "hello" });
    let client = desirable::test::TestClient::new(app);
    c.bench_function(&format!("service/{name}"), |b| {
      b.to_async(&rt).iter(|| client.get("/hello"))
    });
  }
}
