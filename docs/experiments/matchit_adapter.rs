//! Benchmark-only adapter for the common grammar in benches/routing.rs.
use super::Registered;
use route_recognizer::Params;

#[derive(Default)]
pub(super) struct Matcher(matchit::Router<Registered>);

impl Matcher {
  pub(super) fn add(&mut self, path: &str, endpoint: Registered) {
    let translated = path.replace("/:id", "/{id}").replace("/:group", "/{group}");
    self
      .0
      .insert(translated, endpoint)
      .expect("unsupported benchmark pattern");
  }
  pub(super) fn recognize(&self, path: &str) -> Option<(&Registered, Params)> {
    let found = self.0.at(path).ok()?;
    let mut params = Params::new();
    for (k, v) in found.params.iter() {
      params.insert(k.into(), v.into());
    }
    Some((found.value, params))
  }
  pub(super) fn contains(&self, path: &str) -> bool {
    self.0.at(path).is_ok()
  }
}
