//! Named path captures from routes and enclosing mounts.

use std::cmp::Ordering;
use std::ops::Index;
use std::slice;
use std::sync::Arc;

#[derive(Clone, Debug, Eq, PartialEq)]
struct Entry {
  name: Arc<str>,
  value: String,
}

// Avoid a separate collection allocation for the common single capture.
// Every representation exposes one sorted slice to readers.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum Entries {
  #[default]
  Empty,
  One(Entry),
  Many(Vec<Entry>),
}

impl Entries {
  fn as_slice(&self) -> &[Entry] {
    match self {
      Self::Empty => &[],
      Self::One(entry) => slice::from_ref(entry),
      Self::Many(entries) => entries,
    }
  }
}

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
  entries: Entries,
}

impl Params {
  /// Creates an empty parameter collection.
  #[must_use]
  pub fn new() -> Self {
    Self::default()
  }

  /// Adds a named capture, replacing any previous value for the name.
  pub fn insert(&mut self, name: String, value: String) {
    self.insert_entry(Entry {
      name: Arc::from(name),
      value,
    });
  }

  /// Adds a capture whose name is shared with a compiled route or mount.
  pub(crate) fn insert_shared(&mut self, name: Arc<str>, value: String) {
    self.insert_entry(Entry { name, value });
  }

  fn insert_entry(&mut self, entry: Entry) {
    self.entries = match std::mem::take(&mut self.entries) {
      Entries::Empty => Entries::One(entry),
      Entries::One(first) => match first.name.cmp(&entry.name) {
        Ordering::Equal => Entries::One(entry),
        Ordering::Less => Entries::Many(vec![first, entry]),
        Ordering::Greater => Entries::Many(vec![entry, first]),
      },
      Entries::Many(mut entries) => {
        match entries.binary_search_by(|probe| probe.name.cmp(&entry.name)) {
          Ok(index) => entries[index] = entry,
          Err(index) => entries.insert(index, entry),
        }
        Entries::Many(entries)
      }
    };
  }

  fn get_entry(&self, name: &str) -> Option<&Entry> {
    let entries = self.entries.as_slice();
    entries
      .binary_search_by(|probe| probe.name.as_ref().cmp(name))
      .ok()
      .map(|index| &entries[index])
  }

  /// Returns the raw capture, or `None` if the name is absent.
  #[must_use]
  pub fn find(&self, name: &str) -> Option<&str> {
    self.get_entry(name).map(|entry| entry.value.as_str())
  }

  /// Returns the number of distinct names.
  #[must_use]
  pub fn len(&self) -> usize {
    self.entries.as_slice().len()
  }

  /// Returns whether there are no named captures.
  #[must_use]
  pub fn is_empty(&self) -> bool {
    self.entries.as_slice().is_empty()
  }

  /// Borrows names and values in ascending name order.
  pub fn iter(&self) -> Iter<'_> {
    Iter(self.entries.as_slice().iter())
  }

  pub(crate) fn merge(&mut self, inner: Self) {
    if self.is_empty() {
      *self = inner;
      return;
    }
    match inner.entries {
      Entries::Empty => {}
      Entries::One(entry) => self.insert_entry(entry),
      Entries::Many(entries) => {
        for entry in entries {
          self.insert_entry(entry);
        }
      }
    }
  }
}

/// Index by name. Panics for a missing key. Use [`Params::find`] for optional captures.
impl Index<&str> for Params {
  type Output = String;

  fn index(&self, name: &str) -> &String {
    &self.get_entry(name).expect("no entry found for key").value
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
pub struct Iter<'a>(slice::Iter<'a, Entry>);

impl<'a> Iterator for Iter<'a> {
  type Item = (&'a str, &'a str);

  fn next(&mut self) -> Option<Self::Item> {
    self
      .0
      .next()
      .map(|entry| (entry.name.as_ref(), entry.value.as_str()))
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
  use std::collections::BTreeMap;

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
  fn shared_names_compare_by_content_and_keep_sorted_order() {
    let mut params = Params::new();
    params.insert_shared(Arc::from("z"), "last".into());
    params.insert_shared(Arc::from("a"), "first".into());
    params.insert_shared(Arc::from("m"), "middle".into());

    let mut owned = Params::new();
    owned.insert("a".into(), "first".into());
    owned.insert("m".into(), "middle".into());
    owned.insert("z".into(), "last".into());
    assert_eq!(params, owned);
    assert_eq!(
      params.iter().collect::<Vec<_>>(),
      [("a", "first"), ("m", "middle"), ("z", "last")]
    );

    params.insert_shared(Arc::from("m"), "updated".into());
    assert_eq!(params.find("m"), Some("updated"));
    assert_eq!(params.len(), 3);
  }

  #[test]
  fn compact_storage_matches_btreemap_across_updates_and_merges() {
    let mut params = Params::new();
    let mut expected = BTreeMap::new();
    for i in 0..256 {
      let name = format!("k{:02}", (i * 37) % 19);
      let value = format!("v{i}");
      params.insert(name.clone(), value.clone());
      expected.insert(name, value);
      assert_eq!(params.len(), expected.len());
    }
    assert_eq!(
      params.iter().collect::<Vec<_>>(),
      expected
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect::<Vec<_>>()
    );

    let mut inner = Params::new();
    inner.insert("k05".into(), "inner-05".into());
    inner.insert("k99".into(), "inner-99".into());
    inner.insert("k00".into(), "inner-00".into());
    params.merge(inner);
    expected.insert("k05".into(), "inner-05".into());
    expected.insert("k99".into(), "inner-99".into());
    expected.insert("k00".into(), "inner-00".into());
    assert_eq!(
      params.iter().collect::<Vec<_>>(),
      expected
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect::<Vec<_>>()
    );
    assert_eq!(params.find("k99"), Some("inner-99"));
    assert_eq!(params.find("absent"), None);
  }

  #[test]
  #[should_panic]
  fn missing_index_panics() {
    let _ = &Params::new()["absent"];
  }
}
