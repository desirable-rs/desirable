//! Adapter for the per-method recognition table. Dispatch policy stays in Router.
use super::Registered;
use crate::Params;
use route_recognizer::Router as Table;

#[derive(Default)]
pub(super) struct Matcher(Table<Registered>);

impl Matcher {
  pub(super) fn add(&mut self, path: &str, endpoint: Registered) {
    self.0.add(path, endpoint);
  }

  pub(super) fn recognize(&self, path: &str) -> Option<(&Registered, Params)> {
    let m = self.0.recognize(path).ok()?;
    let mut params = Params::new();
    for (key, value) in m.params().iter() {
      params.insert(key.to_owned(), value.to_owned());
    }
    Some((*m.handler(), params))
  }

  pub(super) fn contains(&self, path: &str) -> bool {
    self.0.recognize(path).is_ok()
  }
}
