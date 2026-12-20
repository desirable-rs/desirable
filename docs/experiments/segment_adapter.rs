//! Benchmark-only adapter. Use the same public Params type as production.
use super::Registered;
use route_recognizer::Params;

#[path = "segment_index.rs"]
mod segment_index;

#[derive(Default)]
pub(super) struct Matcher {
  index: segment_index::Prototype,
  endpoints: Vec<Registered>,
}

impl Matcher {
  pub(super) fn add(&mut self, path: &str, endpoint: Registered) {
    self.index.add(path, self.endpoints.len());
    self.endpoints.push(endpoint);
  }
  pub(super) fn recognize(&self, path: &str) -> Option<(&Registered, Params)> {
    let (id, values) = self.index.lookup(path)?;
    let mut params = Params::new();
    for (k, v) in values {
      params.insert(k.into(), v.into());
    }
    Some((&self.endpoints[id], params))
  }
  pub(super) fn contains(&self, path: &str) -> bool {
    self.index.lookup(path).is_some()
  }
}
