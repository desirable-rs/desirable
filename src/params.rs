//! Named path captures from routes and enclosing mounts.

use std::collections::{BTreeMap, btree_map};
use std::ops::Index;

/// Owned path parameters in ascending name order.
///
/// [`Request::params`](crate::Request::params) exposes the captured text
/// without percent decoding. Repeated names keep their last value and a
/// child route overrides an enclosing mount with the same name.
///
/// ```
/// use desirable::Params;
///
/// let mut params = Params::new();
/// params.insert("id".into(), "42".into());
/// assert_eq!(params.find("id"), Some("42"));
/// assert_eq!(params.find("missing"), None);
/// assert_eq!(params["id"], "42");
/// ```
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Params {
  entries: BTreeMap<String, String>,
}

impl Params {
  /// Creates an empty parameter collection.
  #[must_use]
  pub fn new() -> Self {
    Self::default()
  }

  /// Adds a named capture, replacing any previous value for the name.
  pub fn insert(&mut self, name: String, value: String) {
    self.entries.insert(name, value);
  }

  /// Returns the raw capture, or `None` if the name is absent.
  #[must_use]
  pub fn find(&self, name: &str) -> Option<&str> {
    self.entries.get(name).map(String::as_str)
  }

  /// Returns the number of distinct names.
  #[must_use]
  pub fn len(&self) -> usize {
    self.entries.len()
  }

  /// Returns whether there are no named captures.
  #[must_use]
  pub fn is_empty(&self) -> bool {
    self.entries.is_empty()
  }

  /// Borrows names and values in ascending name order.
  pub fn iter(&self) -> Iter<'_> {
    Iter(self.entries.iter())
  }

  pub(crate) fn merge(&mut self, inner: Self) {
    if self.is_empty() {
      *self = inner;
    } else {
      self.entries.extend(inner.entries);
    }
  }
}

/// Index by name. Panics for a missing key. Use [`Params::find`] for optional captures.
impl Index<&str> for Params {
  type Output = String;

  fn index(&self, name: &str) -> &String {
    &self.entries[name]
  }
}

impl<'a> IntoIterator for &'a Params {
  type Item = (&'a str, &'a str);
  type IntoIter = Iter<'a>;

  fn into_iter(self) -> Self::IntoIter {
    self.iter()
  }
}

/// Borrowed entries from [`Params::iter`], sorted by name.
#[derive(Clone, Debug)]
pub struct Iter<'a>(btree_map::Iter<'a, String, String>);

impl<'a> Iterator for Iter<'a> {
  type Item = (&'a str, &'a str);

  fn next(&mut self) -> Option<Self::Item> {
    self.0.next().map(|(k, v)| (k.as_str(), v.as_str()))
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    self.0.size_hint()
  }
}

impl ExactSizeIterator for Iter<'_> {}
impl std::iter::FusedIterator for Iter<'_> {}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn merge_moves_values_and_preserves_order() {
    let mut outer = Params::new();
    let mut inner = Params::new();
    outer.insert("z".into(), "last".into());
    outer.insert("id".into(), "outer".into());
    inner.insert("id".into(), "first".into());
    inner.insert("id".into(), "inner".into());
    let ptr = inner["id"].as_ptr();
    outer.merge(inner);
    assert_eq!(outer["id"].as_ptr(), ptr);
    assert_eq!(outer.len(), 2);
    assert_eq!(outer.find("absent"), None);
    let mut entries: Iter<'_> = (&outer).into_iter();
    assert_eq!(entries.next(), Some(("id", "inner")));
    assert_eq!(entries.len(), 1);
    assert_eq!(entries.next(), Some(("z", "last")));
    assert_eq!(entries.next(), None);
  }

  #[test]
  #[should_panic]
  fn missing_index_panics() {
    let _ = &Params::new()["absent"];
  }
}
