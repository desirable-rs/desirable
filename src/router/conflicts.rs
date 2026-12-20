//! Explicit registration diagnostics. No state is retained by the router.
use std::collections::HashMap;
use std::fmt;

use hyper::Method;

use super::{Router, is_static, pattern};

/// A registration shadowed by another handler in the same routing table.
///
/// Positions are zero-based indices into the current [`Router::routes`] listing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RouteConflict {
  method: Method,
  winner: String,
  shadowed: String,
  winner_index: usize,
  shadowed_index: usize,
}

impl RouteConflict {
  /// HTTP method shared by both registrations.
  pub fn method(&self) -> &Method {
    &self.method
  }

  /// Winning template including the mount path.
  pub fn winner(&self) -> &str {
    &self.winner
  }

  /// Shadowed template including the mount path.
  pub fn shadowed(&self) -> &str {
    &self.shadowed
  }

  /// Position of the winning registration.
  pub fn winner_index(&self) -> usize {
    self.winner_index
  }

  /// Position of the shadowed registration.
  pub fn shadowed_index(&self) -> usize {
    self.shadowed_index
  }
}

impl fmt::Display for RouteConflict {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(
      f,
      "{} #{} {} shadows #{} {}",
      self.method, self.winner_index, self.winner, self.shadowed_index, self.shadowed
    )
  }
}

#[derive(Hash, Eq, PartialEq)]
enum Shape<'a> {
  Static(&'a str),
  Dynamic(Vec<pattern::Part<'a>>),
}

impl Router {
  /// Reports duplicate registrations in shadowed listing order.
  ///
  /// The first exact static registration wins. Identical dynamic shapes keep
  /// the last handler. Merged routes share a table, mounted routers have their
  /// own tables. This check skips partial overlaps, mount collisions, fallbacks
  /// and implicit methods. It never runs handlers or changes dispatch.
  ///
  /// ```
  /// use desirable::Router;
  /// let mut app = Router::new();
  /// app.get("/users/:id", |_| async { "first" });
  /// app.get("/users/:key", |_| async { "last" });
  /// let conflicts = app.route_conflicts();
  /// assert_eq!(conflicts[0].winner(), "/users/:key");
  /// assert_eq!(conflicts[0].shadowed_index(), 0);
  /// ```
  #[must_use]
  pub fn route_conflicts(&self) -> Vec<RouteConflict> {
    let mut out = Vec::new();
    self.collect_conflicts("", 0, &mut out);
    out
  }

  fn collect_conflicts(&self, base: &str, offset: usize, out: &mut Vec<RouteConflict>) -> usize {
    // Store group indices so a third registration can replace the winner
    // without rewriting earlier findings or re-parsing their patterns.
    let mut groups = HashMap::new();
    let mut winners = Vec::new();
    let mut membership = Vec::with_capacity(self.entries.len());
    for (i, entry) in self.entries.iter().enumerate() {
      let exact = is_static(&entry.path);
      let shape = if exact {
        Shape::Static(&entry.path)
      } else {
        Shape::Dynamic(pattern::parts(&entry.path).map(|(part, _)| part).collect())
      };
      let group = *groups.entry((&entry.method, shape)).or_insert_with(|| {
        winners.push(i);
        winners.len() - 1
      });
      if !exact {
        winners[group] = i;
      }
      membership.push(group);
    }
    for (i, group) in membership.into_iter().enumerate() {
      let winner = winners[group];
      if i != winner {
        let entry = &self.entries[i];
        out.push(RouteConflict {
          method: entry.method.clone(),
          winner: format!("{base}{}", self.entries[winner].path),
          shadowed: format!("{base}{}", entry.path),
          winner_index: offset + winner,
          shadowed_index: offset + i,
        });
      }
    }
    let mut cursor = offset + self.entries.len();
    for mount in &self.nested {
      let prefix = format!("{base}{}", mount.template.trim_end_matches('/'));
      cursor = mount.router.collect_conflicts(&prefix, cursor, out);
    }
    cursor
  }
}
