//! Adapter for the per-method recognition table. Dispatch policy stays in Router.
use super::Registered;
use route_recognizer::{Params, Router as Table};

#[derive(Default)]
pub(super) struct Matcher(Table<Registered>);

impl Matcher {
  pub(super) fn add(&mut self, path: &str, endpoint: Registered) {
    self.0.add(path, endpoint);
  }

  pub(super) fn recognize(&self, path: &str) -> Option<(&Registered, Params)> {
    let mut m = self.0.recognize(path).ok()?;
    Some((*m.handler(), std::mem::take(m.params_mut())))
  }

  pub(super) fn contains(&self, path: &str) -> bool {
    self.0.recognize(path).is_ok()
  }
}
