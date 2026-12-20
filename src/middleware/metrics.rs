use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Instant;

use hyper::StatusCode;

use super::completion::Completion;
use crate::{Middleware, Next, Request, Result};

/// Aggregate request metrics for one [`Metrics`] instance.
///
/// Cheap to read (one `Arc`, atomics only); render Prometheus text with
/// [`Metrics::render_prometheus`] or feed [`Metrics::snapshot`] into your
/// own exposition format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetricsSnapshot {
  /// Requests seen (counted on arrival).
  pub requests: u64,
  /// Responses with a `2xx` status.
  pub ok: u64,
  /// Responses with a `3xx` status.
  pub redirects: u64,
  /// Responses with a `4xx` status.
  pub client_errors: u64,
  /// Responses with a `5xx` status.
  pub server_errors: u64,
  /// Requests currently in flight.
  pub in_flight: i64,
  /// Cumulative handler time in microseconds.
  pub total_duration_us: u64,
}

#[derive(Default)]
struct MetricsState {
  requests: AtomicU64,
  ok: AtomicU64,
  redirects: AtomicU64,
  client_errors: AtomicU64,
  server_errors: AtomicU64,
  in_flight: AtomicI64,
  duration_us: AtomicU64,
}

/// Inclusive duration bounds, in microseconds. The final bucket is unbounded.
pub const ROUTE_BOUNDS_US: [u64; 11] = [
  5000, 10000, 25000, 50000, 100000, 250000, 500000, 1000000, 2500000, 5000000, 10000000,
];

/// A consistent snapshot of a single registered route or fallback.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteSnapshot {
  /// Registered template or a reserved fallback label.
  pub route: String,
  /// Arrivals attributed at completion or cancellation.
  pub requests: u64,
  /// Response counts in order from 1xx through 5xx.
  pub responses: [u64; 5],
  /// Responses produced, excluding cancellations.
  pub completed: u64,
  /// Time to response creation, excluding body transfer.
  pub total_duration_us: u64,
  /// Cumulative counts for [`ROUTE_BOUNDS_US`] followed by +Inf.
  pub buckets: [u64; 12],
}

#[derive(Default)]
struct Registry(Mutex<BTreeMap<String, RouteSnapshot>>);

impl Registry {
  fn record(&self, route: &str, status: Option<StatusCode>, us: u64) {
    let mut rows = self.0.lock().unwrap();
    let route = if rows.len() >= 1024 && !rows.contains_key(route) {
      "<overflow>"
    } else {
      route
    };
    let row = match rows.get_mut(route) {
      Some(row) => row,
      None => rows.entry(route.to_owned()).or_default(),
    };
    row.requests += 1;
    if let Some(status) = status {
      let class = usize::from(status.as_u16() / 100);
      if (1..=5).contains(&class) {
        row.responses[class - 1] += 1;
      }
      row.total_duration_us += us;
      // Keep disjoint bins on write. Snapshots accumulate them on read.
      row.buckets[ROUTE_BOUNDS_US.partition_point(|bound| *bound < us)] += 1;
    }
  }

  fn snapshots(&self) -> Vec<RouteSnapshot> {
    let mut rows: Vec<_> = self
      .0
      .lock()
      .unwrap()
      .iter()
      .map(|(name, row)| RouteSnapshot {
        route: name.clone(),
        ..row.clone()
      })
      .collect();
    for row in &mut rows {
      for bin in &mut row.buckets {
        row.completed += *bin;
        *bin = row.completed;
      }
    }
    rows
  }
}

pub(crate) struct Observation {
  metrics: Metrics,
  start: Instant,
}

impl Observation {
  pub fn finish(self, status: Option<StatusCode>, route: &str, end: Instant) {
    let us = end.duration_since(self.start).as_micros() as u64;
    if let Some(status) = status {
      self
        .metrics
        .state
        .duration_us
        .fetch_add(us, Ordering::Relaxed);
      self.metrics.classify(status);
    }
    if let Some(routes) = &self.metrics.routes {
      routes.record(route, status, us);
    }
  }
}

impl Drop for Observation {
  fn drop(&mut self) {
    self.metrics.state.in_flight.fetch_sub(1, Ordering::Relaxed);
  }
}

/// Zero-dependency request-counting middleware.
///
/// Global counters (atomic reads): total requests, responses per
/// status class (`2xx`/`3xx`/`4xx`/`5xx`), in-flight gauge, and cumulative
/// handler duration. Read them from any clone of the handle:
///
/// ```rust
/// # use desirable::{Metrics, Router};
/// # #[tokio::main]
/// # async fn main() {
/// # let mut app = Router::new();
/// let metrics = Metrics::new();
/// app.with(metrics.clone());
///
/// // Expose the counters:
/// app.get("/metrics", move |_| {
///     let metrics = metrics.clone();
///     async move { desirable::Response::builder().text(metrics.render_prometheus()) }
/// });
/// # }
/// ```
///
/// Enable bounded route histograms with [`Metrics::with_route_metrics`].
/// Status and duration include outer middleware and server error rendering.
#[derive(Clone, Default)]
pub struct Metrics {
  state: Arc<MetricsState>,
  routes: Option<Arc<Registry>>,
}

impl std::fmt::Debug for Metrics {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("Metrics")
      .field("snapshot", &self.snapshot())
      .finish()
  }
}

impl Metrics {
  /// Creates a fresh counter set.
  #[must_use]
  pub fn new() -> Self {
    Self::default()
  }

  /// Enable up to 1,024 route labels and an overflow row. Configure before cloning.
  #[must_use]
  pub fn with_route_metrics(mut self) -> Self {
    self.routes.get_or_insert_with(Default::default);
    self
  }

  /// Owned rows sorted by template. Empty when route metrics are disabled.
  #[must_use]
  pub fn route_snapshots(&self) -> Vec<RouteSnapshot> {
    self
      .routes
      .as_ref()
      .map(|r| r.snapshots())
      .unwrap_or_default()
  }

  /// Point-in-time copy of all counters.
  #[must_use]
  pub fn snapshot(&self) -> MetricsSnapshot {
    let s = &self.state;
    MetricsSnapshot {
      requests: s.requests.load(Ordering::Relaxed),
      ok: s.ok.load(Ordering::Relaxed),
      redirects: s.redirects.load(Ordering::Relaxed),
      client_errors: s.client_errors.load(Ordering::Relaxed),
      server_errors: s.server_errors.load(Ordering::Relaxed),
      in_flight: s.in_flight.load(Ordering::Relaxed),
      total_duration_us: s.duration_us.load(Ordering::Relaxed),
    }
  }

  /// Renders the counters in Prometheus text exposition format
  /// (`desirable_*` metric family).
  #[must_use]
  pub fn render_prometheus(&self) -> String {
    let s = self.snapshot();
    let mut text = format!(
      "# HELP desirable_requests_total Total requests received.\n\
       # TYPE desirable_requests_total counter\n\
       desirable_requests_total {}\n\
       # HELP desirable_responses_total Responses by status class.\n\
       # TYPE desirable_responses_total counter\n\
       desirable_responses_total{{class=\"2xx\"}} {}\n\
       desirable_responses_total{{class=\"3xx\"}} {}\n\
       desirable_responses_total{{class=\"4xx\"}} {}\n\
       desirable_responses_total{{class=\"5xx\"}} {}\n\
       # HELP desirable_in_flight Requests currently in flight.\n\
       # TYPE desirable_in_flight gauge\n\
       desirable_in_flight {}\n\
       # HELP desirable_request_duration_microseconds_total Cumulative handler time.\n\
       # TYPE desirable_request_duration_microseconds_total counter\n\
       desirable_request_duration_microseconds_total {}\n",
      s.requests,
      s.ok,
      s.redirects,
      s.client_errors,
      s.server_errors,
      s.in_flight,
      s.total_duration_us
    );
    if self.routes.is_some() {
      render_routes(&mut text, self.route_snapshots());
    }
    text
  }

  fn classify(&self, status: hyper::StatusCode) {
    let s = &self.state;
    match status.as_u16() {
      200..=299 => s.ok.fetch_add(1, Ordering::Relaxed),
      300..=399 => s.redirects.fetch_add(1, Ordering::Relaxed),
      400..=499 => s.client_errors.fetch_add(1, Ordering::Relaxed),
      500..=599 => s.server_errors.fetch_add(1, Ordering::Relaxed),
      _ => return,
    };
  }
}

#[async_trait::async_trait]
impl Middleware for Metrics {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    let state = &self.state;
    state.requests.fetch_add(1, Ordering::Relaxed);
    state.in_flight.fetch_add(1, Ordering::Relaxed);
    let observation = Observation {
      metrics: self.clone(),
      start: Instant::now(),
    };
    if let Some(scope) = req.extensions().get::<Completion>() {
      scope.register(observation);
      return next.run(req).await;
    }
    let result = next.run(req).await;
    let status = match &result {
      Ok(res) => res.status(),
      Err(err) => err.status(),
    };
    observation.finish(Some(status), "<unknown>", Instant::now());
    result
  }
}

fn render_routes(text: &mut String, rows: Vec<RouteSnapshot>) {
  const HIST: &str = "desirable_route_request_duration_seconds";
  let rows: Vec<_> = rows
    .into_iter()
    .map(|row| {
      let label = row
        .route
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n");
      (label, row)
    })
    .collect();
  text.push_str("# TYPE desirable_route_requests_total counter\n");
  for (route, row) in &rows {
    writeln!(
      text,
      "desirable_route_requests_total{{route=\"{route}\"}} {}",
      row.requests
    )
    .unwrap();
  }
  text.push_str("# TYPE desirable_route_responses_total counter\n");
  for (route, row) in &rows {
    for (i, count) in row.responses.iter().enumerate() {
      writeln!(
        text,
        "desirable_route_responses_total{{route=\"{route}\",class=\"{}xx\"}} {count}",
        i + 1
      )
      .unwrap();
    }
  }
  writeln!(text, "# TYPE {HIST} histogram").unwrap();
  for (route, row) in rows {
    for (bound, count) in ROUTE_BOUNDS_US.iter().zip(row.buckets) {
      writeln!(
        text,
        "{HIST}_bucket{{route=\"{route}\",le=\"{}\"}} {count}",
        *bound as f64 / 1e6
      )
      .unwrap();
    }
    writeln!(
      text,
      "{HIST}_bucket{{route=\"{route}\",le=\"+Inf\"}} {}",
      row.completed
    )
    .unwrap();
    writeln!(text, "{HIST}_count{{route=\"{route}\"}} {}", row.completed).unwrap();
    writeln!(
      text,
      "{HIST}_sum{{route=\"{route}\"}} {}",
      row.total_duration_us as f64 / 1e6
    )
    .unwrap();
  }
}
#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_fresh_metrics_are_zeroed() {
    let m = Metrics::new();
    let s = m.snapshot();
    assert_eq!(s.requests, 0);
    assert_eq!(s.in_flight, 0);
    assert_eq!(s.ok, 0);
  }

  #[test]
  fn test_prometheus_format_shape() {
    let m = Metrics::new();
    let text = m.render_prometheus();
    assert!(text.contains("# TYPE desirable_requests_total counter"));
    assert!(text.contains("desirable_requests_total 0"));
    assert!(text.contains("desirable_in_flight 0"));
    assert!(text.contains("desirable_responses_total{class=\"2xx\"} 0"));
  }

  #[test]
  fn inclusive_histogram_and_bounded_escaped_labels() {
    let m = Metrics::new().with_route_metrics();
    let routes = m.routes.as_ref().unwrap();
    for bound in ROUTE_BOUNDS_US {
      for us in [bound - 1, bound, bound + 1] {
        routes.record("/hist", Some(StatusCode::OK), us);
      }
    }
    let row = &m.route_snapshots()[0];
    assert_eq!(row.buckets, [2, 5, 8, 11, 14, 17, 20, 23, 26, 29, 32, 33]);
    routes.record("/a\"\\\n", None, 0);
    assert!(m.render_prometheus().contains(r#"route="/a\"\\\n""#));
    for i in 0..1024 {
      routes.record(&format!("/{i}"), None, 0);
    }
    routes.record("/hist", Some(StatusCode::SWITCHING_PROTOCOLS), 0);
    let rows = m.route_snapshots();
    assert_eq!(rows.len(), 1025);
    assert_eq!(
      rows
        .iter()
        .find(|r| r.route == "<overflow>")
        .unwrap()
        .requests,
      2
    );
    assert_eq!(
      rows.iter().find(|r| r.route == "/hist").unwrap().responses[0],
      1
    );
    assert!(
      !Metrics::new()
        .render_prometheus()
        .contains("desirable_route_")
    );
  }

  #[test]
  fn cancellation_releases_gauge_without_fabricating_response() {
    let m = Metrics::new().with_route_metrics();
    let mut app = crate::Router::new();
    let started = Arc::new(tokio::sync::Notify::new());
    let notify = started.clone();
    app.with(m.clone()).get("/", move |_| {
      notify.notify_one();
      std::future::pending::<()>()
    });
    let rt = tokio::runtime::Builder::new_current_thread()
      .enable_all()
      .build()
      .unwrap();
    rt.block_on(async {
      let client = crate::test::TestClient::new(app);
      tokio::select! {
        _ = client.get("/") => panic!("pending handler returned"),
        _ = started.notified() => assert_eq!(m.snapshot().in_flight,1),
        _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => panic!("handler never started"),
      }
    });
    drop(rt);
    assert_eq!(m.snapshot().in_flight, 0);
    let row = &m.route_snapshots()[0];
    assert_eq!(
      (row.requests, row.completed, row.total_duration_us),
      (1, 0, 0)
    );
  }
}
