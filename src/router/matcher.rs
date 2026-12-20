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

#[cfg(test)]
mod tests {
  use crate::Router;
  use hyper::Method;

  #[test]
  fn captures_preserve_utf8_byte_boundaries() {
    let mut app = Router::new();
    app.get("/a/:name/end", |_| async { "ok" });
    app.get("/b/*tail", |_| async { "ok" });
    // Sample every UTF-8 width, including combining characters and non-BMP scalars.
    // A literal NUL is rejected before dispatch. The wire form %00 is tested over TCP.
    assert!("/a/\0/end".parse::<hyper::Uri>().is_err());
    for c in (1..=0x10ffff)
      .step_by(997)
      .filter_map(char::from_u32)
      .chain(['é', '東', '😄', '\u{301}', '\u{10ffff}'])
    {
      if c == '/' {
        continue;
      }
      let value = format!("x{c}東{c}");
      let (_, params) = app
        .lookup(&Method::GET, &format!("/a/{value}/end"))
        .unwrap();
      assert_eq!(params.find("name"), Some(value.as_str()));
      let tail = format!("😄/{value}");
      let (_, params) = app.lookup(&Method::GET, &format!("/b/{tail}")).unwrap();
      assert_eq!(params.find("tail"), Some(tail.as_str()));
    }
  }
}
