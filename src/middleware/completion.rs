//! One completion boundary shared by all routers in a request.
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use hyper::{StatusCode, header::HeaderValue};

use super::logger::AccessLog;
use super::metrics::Observation;
use crate::{Request, Response};

static UNKNOWN_ROUTE: LazyLock<Arc<str>> = LazyLock::new(|| Arc::from("<unknown>"));
static NOT_FOUND_ROUTE: LazyLock<Arc<str>> = LazyLock::new(|| Arc::from("<not_found>"));
static METHOD_NOT_ALLOWED_ROUTE: LazyLock<Arc<str>> =
  LazyLock::new(|| Arc::from("<method_not_allowed>"));

struct InlineList<T> {
  first: Option<T>,
  rest: Vec<T>,
}

impl<T> Default for InlineList<T> {
  fn default() -> Self {
    Self {
      first: None,
      rest: Vec::new(),
    }
  }
}

impl<T> InlineList<T> {
  fn push(&mut self, value: T) {
    if self.first.is_none() {
      self.first = Some(value);
    } else {
      self.rest.push(value);
    }
  }

  fn is_empty(&self) -> bool {
    self.first.is_none()
  }
}

impl<T> IntoIterator for InlineList<T> {
  type Item = T;
  type IntoIter = std::iter::Chain<std::option::IntoIter<T>, std::vec::IntoIter<T>>;

  fn into_iter(self) -> Self::IntoIter {
    self.first.into_iter().chain(self.rest)
  }
}

#[derive(Default)]
struct Pending {
  route: Option<Arc<str>>,
  observations: InlineList<Observation>,
  logs: InlineList<AccessLog>,
  echo: Option<HeaderValue>,
}

#[derive(Clone)]
pub(crate) struct Completion {
  pending: Arc<Mutex<Pending>>,
  pub span: tracing::Span,
}

impl Completion {
  pub fn select(&self, template: Option<&Arc<str>>, fallback: Option<&'static str>) {
    let mut pending = self.pending.lock().unwrap();
    pending.route = Some(match (fallback, template, &pending.route) {
      (Some("<not_found>"), _, _) => Arc::clone(&NOT_FOUND_ROUTE),
      (Some("<method_not_allowed>"), _, _) => Arc::clone(&METHOD_NOT_ALLOWED_ROUTE),
      (Some(label), _, _) => Arc::from(label),
      (_, None, _) => Arc::clone(&UNKNOWN_ROUTE),
      (_, Some(route), None) => route.clone(),
      (_, Some(route), Some(prefix)) => Arc::from(format!(
        "{}/{}",
        prefix.trim_end_matches('/'),
        route.trim_start_matches('/')
      )),
    });
  }

  pub fn register(&self, observation: Observation) {
    self.pending.lock().unwrap().observations.push(observation);
  }

  pub fn log(&self, log: AccessLog) {
    self.pending.lock().unwrap().logs.push(log);
  }

  pub fn echo(&self, value: HeaderValue) {
    self.pending.lock().unwrap().echo = Some(value);
  }

  fn drain(&self, status: Option<StatusCode>) -> Option<HeaderValue> {
    let pending = std::mem::take(&mut *self.pending.lock().unwrap());
    if pending.observations.is_empty() && pending.logs.is_empty() {
      return pending.echo;
    }
    let route = pending.route.as_deref().unwrap_or("<unknown>");
    let end = Instant::now();
    for observation in pending.observations {
      observation.finish(status, route, end);
    }
    for log in pending.logs {
      log.finish(status, route, end);
    }
    pending.echo
  }
}

// The owner stays outside the dispatch future, even if a handler retains Request.
pub(crate) struct Boundary(Option<Completion>);

impl Boundary {
  pub fn install(req: &mut Request, span: tracing::Span) -> Self {
    let scope = Completion {
      span,
      pending: Default::default(),
    };
    req.extensions_mut().insert(scope.clone());
    Self(Some(scope))
  }

  pub fn finish(mut self, response: &mut Response) {
    if let Some(value) = self.0.take().unwrap().drain(Some(response.status())) {
      response.headers_mut().entry("traceparent").or_insert(value);
    }
  }

  pub fn error(mut self, status: StatusCode) {
    self.0.take().unwrap().drain(Some(status));
  }
}

impl Drop for Boundary {
  fn drop(&mut self) {
    if let Some(scope) = self.0.take() {
      scope.drain(None);
    }
  }
}
