//! Opt-in correlation with an upstream W3C version-00 trace parent.
use hyper::header::{HeaderMap, HeaderValue};

use super::completion::Completion;
use crate::{Middleware, Next, Request, Result};

/// Record validated upstream identifiers on the request span and echo the
/// incoming traceparent unless the response already supplies one.
/// This does not create a child span ID or propagate outbound headers.
#[derive(Debug, Clone, Copy, Default)]
pub struct TraceContext;

/// Borrow via [`Request::trace_context`]. Treat all fields as untrusted.
/// Opaque metadata is deliberately omitted from logs.
#[derive(Clone)]
pub struct TraceMetadata {
  parent: Option<HeaderValue>,
  state: Vec<HeaderValue>,
  baggage: Vec<HeaderValue>,
}

impl TraceMetadata {
  /// Validated version-00 traceparent, if present.
  pub fn traceparent(&self) -> Option<&str> {
    self.parent.as_ref()?.to_str().ok()
  }

  /// Upstream trace identifier.
  pub fn trace_id(&self) -> Option<&str> {
    Some(&self.traceparent()?[3..35])
  }

  /// Upstream span identifier.
  pub fn parent_span_id(&self) -> Option<&str> {
    Some(&self.traceparent()?[36..52])
  }

  /// Raw tracestate values, available only with a valid parent.
  pub fn tracestate(&self) -> &[HeaderValue] {
    &self.state
  }

  /// Raw baggage values, independent of parent validity.
  pub fn baggage(&self) -> &[HeaderValue] {
    &self.baggage
  }

  fn parse(headers: &HeaderMap) -> Self {
    let mut parents = headers.get_all("traceparent").iter();
    let parent = parents
      .next()
      .filter(|value| {
        let b = value.as_bytes();
        parents.next().is_none()
          && b.len() == 55
          && b.starts_with(b"00-")
          && b[35] == b'-'
          && b[52] == b'-'
          && [&b[3..35], &b[36..52], &b[53..]]
            .iter()
            .all(|part| part.iter().all(|v| matches!(v, b'0'..=b'9' | b'a'..=b'f')))
          && b[3..35].iter().any(|v| *v != b'0')
          && b[36..52].iter().any(|v| *v != b'0')
      })
      .cloned();
    let state = if parent.is_some() {
      bounded(headers, "tracestate")
    } else {
      Vec::new()
    };
    Self {
      parent,
      state,
      baggage: bounded(headers, "baggage"),
    }
  }
}

fn bounded(headers: &HeaderMap, name: &str) -> Vec<HeaderValue> {
  let mut values = Vec::new();
  let mut size = 0;
  for value in headers.get_all(name) {
    size += value.len() + usize::from(!values.is_empty());
    if size > 8192 {
      return Vec::new();
    }
    values.push(value.clone());
  }
  values
}

impl Request {
  /// Metadata parsed by [`TraceContext`], absent when the middleware has not run.
  pub fn trace_context(&self) -> Option<&TraceMetadata> {
    self.extensions().get()
  }
}

#[async_trait::async_trait]
impl Middleware for TraceContext {
  async fn handle(&self, mut req: Request, next: Next<'_>) -> Result {
    let metadata = TraceMetadata::parse(req.hyper().headers());
    if let Some(scope) = req.extensions().get::<Completion>()
      && let Some(parent) = &metadata.parent
    {
      scope.span.record("trace_id", metadata.trace_id().unwrap());
      scope
        .span
        .record("parent_span_id", metadata.parent_span_id().unwrap());
      scope.echo(parent.clone());
    }
    req.extensions_mut().insert(metadata);
    next.run(req).await
  }
}
