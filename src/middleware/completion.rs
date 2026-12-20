//! One completion boundary shared by all routers in a request.
use std::sync::{Arc, Mutex};

use hyper::{StatusCode, header::HeaderValue};

use super::metrics::Observation;
use crate::{Request, Response};

#[derive(Default)]
struct Pending {
  route: Option<Arc<str>>,
  observations: Vec<Observation>,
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
      (Some(label), _, _) => Arc::from(label),
      (_, None, _) => Arc::from("<unknown>"),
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

  pub fn echo(&self, value: HeaderValue) {
    self.pending.lock().unwrap().echo = Some(value);
  }

  fn drain(&self, status: Option<StatusCode>) -> Option<HeaderValue> {
    let pending = std::mem::take(&mut *self.pending.lock().unwrap());
    for observation in pending.observations {
      observation.finish(status, pending.route.as_deref().unwrap_or("<unknown>"));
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
      response
        .inner
        .headers_mut()
        .entry("traceparent")
        .or_insert(value);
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
