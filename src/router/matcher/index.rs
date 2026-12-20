//! Ordered segment trie. Node IDs follow creation order and never change.
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use route_recognizer::Params;

#[derive(Default)]
struct Node {
  literals: Literals,
  param: Option<usize>,
  tail: Option<usize>,
  accept: Option<usize>,
}

// Most nodes have at most one literal child (often a slash). Only
// allocate a hash table when another literal shares the same prefix.
#[derive(Default)]
enum Literals {
  #[default]
  Empty,
  One(Box<str>, usize),
  Many(HashMap<Box<str>, usize>),
}

impl Literals {
  fn get(&self, token: &str) -> Option<usize> {
    match self {
      Self::Empty => None,
      Self::One(key, id) => (key.as_ref() == token).then_some(*id),
      Self::Many(map) => map.get(token).copied(),
    }
  }

  fn child(&mut self, token: &str, next: usize) -> usize {
    if let Some(id) = self.get(token) {
      return id;
    }
    match self {
      Self::Empty => *self = Self::One(token.into(), next),
      Self::One(key, id) => {
        *self = Self::Many(HashMap::from([
          (std::mem::take(key), *id),
          (token.into(), next),
        ]));
      }
      Self::Many(map) => {
        map.insert(token.into(), next);
      }
    }
    next
  }
}

struct Route<T> {
  handler: T,
  names: Vec<String>,
  // Lexicographic specificity: literal segments, parameters, then tails.
  rank: [usize; 3],
}

pub(super) struct Index<T> {
  nodes: Vec<Node>,
  routes: Vec<Route<T>>,
}

impl<T> Default for Index<T> {
  fn default() -> Self {
    Self {
      nodes: vec![Node::default()],
      routes: Vec::new(),
    }
  }
}

// All literal transitions end at these boundaries. A capture can consume
// several tokens, including dots and (for a wildcard) slashes.
fn tokens(mut path: &str) -> impl Iterator<Item = &str> {
  std::iter::from_fn(move || {
    if path.is_empty() {
      return None;
    }
    let end = match path.find(['/', '.']) {
      Some(0) => 1,
      Some(n) => n,
      None => path.len(),
    };
    let (token, rest) = path.split_at(end);
    path = rest;
    Some(token)
  })
}

#[derive(Clone, Copy, PartialEq)]
enum Edge {
  Literal,
  Param,
  Tail,
}

// Unambiguous routes need one active state and frequently one capture.
// Keep the first item inline and reuse spill storage across input tokens.
#[derive(Clone, Default)]
struct InlineFirst<T> {
  first: Option<T>,
  rest: Vec<T>,
}

impl<T> InlineFirst<T> {
  fn push(&mut self, value: T) {
    if self.first.is_none() {
      self.first = Some(value);
    } else {
      self.rest.push(value);
    }
  }

  fn drain(&mut self) -> impl Iterator<Item = T> + '_ {
    self.first.take().into_iter().chain(self.rest.drain(..))
  }
}

type Spans = InlineFirst<Range<usize>>;

#[derive(Default)]
struct State {
  node: usize,
  spans: Spans,
}

impl<T> Index<T> {
  pub(super) fn add(&mut self, path: &str, handler: T) {
    let mut route = Route {
      handler,
      names: Vec::new(),
      rank: [0; 3],
    };
    let mut at = 0;
    // Repeated or trailing separators contribute an empty literal.
    let mut separator = false;
    for token in tokens(path.strip_prefix('/').unwrap_or(path)) {
      let next = self.nodes.len();
      let node = &mut self.nodes[at];
      let boundary = matches!(token, "/" | ".");
      if separator && boundary {
        route.rank[0] += 1;
      }
      separator = boundary;
      at = if let Some(name) = token.strip_prefix(':') {
        route.names.push(name.into());
        route.rank[1] += 1;
        *node.param.get_or_insert(next)
      } else if let Some(name) = token.strip_prefix('*') {
        route.names.push(name.into());
        route.rank[2] += 1;
        *node.tail.get_or_insert(next)
      } else {
        route.rank[0] += usize::from(!boundary);
        node.literals.child(token, next)
      };
      if at == next {
        // A capture consumes at least one token. Its self edge is
        // older than any suffix, so it wins greedy split ties.
        let mut child = Node::default();
        if token.starts_with(':') {
          child.param = Some(next);
        } else if token.starts_with('*') {
          child.tail = Some(next);
        }
        self.nodes.push(child);
      }
    }
    route.rank[0] += usize::from(separator);
    let slot = &mut self.nodes[at].accept;
    if let Some(id) = *slot {
      self.routes[id] = route;
    } else {
      *slot = Some(self.routes.len());
      self.routes.push(route);
    }
  }

  pub(super) fn recognize(&self, path: &str) -> Option<(&T, Params)> {
    let (route, mut spans) = self.walk::<true>(path)?;
    let mut params = Params::new();
    for (name, span) in route.names.iter().zip(spans.drain()) {
      if !name.is_empty() {
        params.insert(name.clone(), path[span].to_owned());
      }
    }
    Some((&route.handler, params))
  }

  pub(super) fn contains(&self, path: &str) -> bool {
    self.walk::<false>(path).is_some()
  }

  fn walk<const CAPTURE: bool>(&self, path: &str) -> Option<(&Route<T>, Spans)> {
    let body = path.strip_prefix('/').unwrap_or(path);
    let mut start = path.len() - body.len();
    let mut active = InlineFirst::default();
    active.push(State::default());
    let mut next = InlineFirst::<State>::default();
    let mut seen = HashSet::new();
    for token in tokens(body) {
      let end = start + token.len();
      let width = 1 + active.rest.len();
      seen.clear();
      for state in active.drain() {
        let node = &self.nodes[state.node];
        let mut edges = [
          (node.literals.get(token), Edge::Literal),
          (node.param.filter(|_| token != "/"), Edge::Param),
          (node.tail, Edge::Tail),
        ];
        edges.sort_unstable_by_key(|e| e.0.unwrap_or(usize::MAX));
        let mut edges = edges
          .into_iter()
          .filter_map(|(id, kind)| id.map(|id| (id, kind)))
          .peekable();
        let mut spans = state.spans;
        while let Some((id, kind)) = edges.next() {
          // Only capture nodes have two incoming edges (parent and self).
          // Keep the earliest arrival. Small frontiers can reuse their
          // output buffer for membership checks without allocating a set.
          if width > 1 && kind != Edge::Literal {
            let duplicate = if width <= 4 {
              next.first.iter().chain(&next.rest).any(|s| s.node == id)
            } else {
              !seen.insert(id)
            };
            if duplicate {
              continue;
            }
          }
          let mut ranges = if edges.peek().is_some() {
            spans.clone()
          } else {
            std::mem::take(&mut spans)
          };
          if CAPTURE && kind != Edge::Literal {
            if state.node == id {
              let last = ranges.rest.last_mut().or(ranges.first.as_mut());
              last.expect("capture continuation has an open span").end = end;
            } else {
              ranges.push(start..end);
            }
          }
          next.push(State {
            node: id,
            spans: ranges,
          });
        }
      }
      next.first.as_ref()?;
      std::mem::swap(&mut active, &mut next);
      start = end;
    }
    let mut winner = None;
    for state in active.drain() {
      if let Some(id) = self.nodes[state.node].accept {
        let route = &self.routes[id];
        if winner
          .as_ref()
          .is_none_or(|(prev, _): &(&Route<T>, _)| route.rank > prev.rank)
        {
          winner = Some((route, state.spans));
        }
      }
    }
    winner
  }
}

#[cfg(test)]
mod tests {
  use super::Index;

  // Compare both handler identity and the complete public parameter map.
  fn compare(patterns: &[&str], paths: &[String]) {
    compare_seeded(patterns, paths, None);
  }

  fn compare_seeded(patterns: &[&str], paths: &[String], seed: Option<u64>) {
    let mut old = route_recognizer::Router::new();
    let mut index = Index::default();
    for (id, pattern) in patterns.iter().enumerate() {
      old.add(pattern, id);
      index.add(pattern, id);
    }
    for path in paths {
      let expected = old
        .recognize(path)
        .ok()
        .map(|mut m| (**m.handler(), std::mem::take(m.params_mut())));
      let actual = index.recognize(path).map(|(&id, params)| (id, params));
      assert_eq!(
        index.contains(path),
        expected.is_some(),
        "seed={seed:?} {patterns:?} {path}"
      );
      assert_eq!(actual, expected, "seed={seed:?} {patterns:?} {path}");
    }
  }

  #[test]
  fn generated_routes_match_legacy_dispatch() {
    use rand::{RngExt, SeedableRng, rngs::SmallRng};

    // Replay one seed with DESIRABLE_ROUTE_SEED=N. Keep the oracle inputs
    // short since the legacy matcher enumerates wildcard splits.
    let seeds = match std::env::var("DESIRABLE_ROUTE_SEED") {
      Ok(value) => {
        let seed = value.parse::<u64>().expect("expected a u64 seed");
        seed..=seed
      }
      Err(_) => {
        let last = std::env::var("DESIRABLE_ROUTE_LAST_SEED")
          .map(|value| value.parse::<u64>().expect("expected a u64 upper bound"))
          .unwrap_or(255);
        0..=last
      }
    };
    for seed in seeds {
      let mut rng = SmallRng::seed_from_u64(seed);
      let mut patterns = Vec::new();
      let mut paths = Vec::new();
      for _ in 0..12 {
        let mut pattern = String::from("/api");
        let mut path = pattern.clone();
        for _ in 0..rng.random_range(1..=5) {
          let separator = if rng.random_ratio(1, 4) { '.' } else { '/' };
          let choices = [
            ("x", "x"),
            ("end", "end"),
            ("", ""),
            (":id", "x"),
            (":id", "a%2Fb"),
            (":name", "東.🙂"),
            (":", "x"),
            ("*tail", "x/y"),
            ("*", "x"),
            ("*other", "x//end"),
          ];
          let (part, value) = choices[rng.random_range(0..choices.len())];
          pattern.push(separator);
          pattern.push_str(part);
          path.push(separator);
          path.push_str(value);
        }
        patterns.push(pattern);
        paths.push(format!("{path}/missing"));
        paths.push(path);
      }
      let refs: Vec<_> = patterns.iter().map(String::as_str).collect();
      compare_seeded(&refs, &paths, Some(seed));
    }
  }

  #[test]
  fn ordered_pairs_and_triples() {
    let patterns = [
      "/a/:id",
      "/a/:key",
      "/a/*tail",
      "/a/*",
      "/a/*tail/end",
      "/a/:stem.:ext",
      "/a/:stem.json",
      "/a/:id/:id",
      "/a/:id/end",
      "/a/x/:id",
      "/:group/x/:id",
      "/a/:id/*tail",
      "/a/*left/*right",
    ];
    let mut paths = Vec::new();
    for value in [
      "", "x", "x.y.z", "x.json", ".json", "x%2Fy", "東", "x/y", "x//y", "x/end",
    ] {
      for suffix in ["", "/", "/x", "/end", "/x/end", ".json"] {
        paths.push(format!("/a/{value}{suffix}"));
      }
    }
    for a in patterns {
      for b in patterns {
        compare(&[a, b], &paths);
        for c in patterns {
          compare(&[a, b, c], &paths);
        }
      }
    }
  }

  #[test]
  fn legacy_corpus() {
    let mut paths = Vec::new();
    for prefix in ["a", "file", "teams", "u", "user", "files", "other"] {
      for x in [
        "",
        "x",
        "a%2Fb",
        "me",
        "index.html",
        "a.b.c",
        "abc.json",
        "x/y",
      ] {
        for suffix in ["", "/", "/b", "/c", "/ping", "/b/c", ".txt", ".json"] {
          paths.push(format!("/{prefix}/{x}{suffix}"));
        }
      }
    }
    compare(
      &[
        "/a/*b/c",
        "/file/:stem.:ext",
        "/a/*",
        "/teams/:id/:id",
        "/u/:id",
        "/u/:key",
        "/u/me",
        "/u/*rest",
        "/file/:name",
        "/user/:id",
        "/files/*path",
        "/file/:stem.json",
        "/:tenant/ping",
      ],
      &paths,
    );
  }

  #[test]
  fn separators_and_overlapping_suffixes() {
    let patterns = [
      "/",
      "/a//:id",
      "/a/:id/",
      "/a/:id..:ext",
      "/a/*x.:ext",
      "/a/*x/*y/z",
      "/a/:id.:ext/:other",
      "/a/*x/*y/*z",
      "/a/:/z",
      "/a/:x/*y/z",
    ];
    let mut paths = vec![String::new(), "/".into()];
    for x in ["", ".", "..", "z", "a.z", "🙂", "%2F"] {
      for y in ["", "/", "//", "/z", "/x/z", ".z", ".z/z", "/a.b/c/z"] {
        paths.push(format!("/a/{x}{y}"));
      }
    }
    for pattern in patterns {
      compare(&[pattern], &paths);
    }
    compare(&patterns, &paths);
  }

  #[test]
  fn inline_capture_and_method_probe() {
    let mut index = Index::default();
    index.add("/items/:id", ());
    let path = "/items/東京.42";
    let (_, spans) = index.walk::<true>(path).unwrap();
    assert_eq!(&path[spans.first.unwrap()], "東京.42");
    assert_eq!(spans.rest.capacity(), 0);
    let (_, probe) = index.walk::<false>(path).unwrap();
    assert!(probe.first.is_none());
    assert_eq!(probe.rest.capacity(), 0);
  }

  #[test]
  fn dense_shared_prefixes_preserve_capture_order() {
    let mut patterns = Vec::new();
    let mut paths = Vec::new();
    for first in ["fixed", ":first", "*first"] {
      for second in ["fixed", ":second", "*second"] {
        for last in [":name.:ext", ":name", "*rest", "fixed"] {
          patterns.push(format!("/a/{first}/{second}/{last}"));
        }
      }
    }
    for a in ["fixed", "v", "a/b", ""] {
      for b in ["fixed", "v", "a/b", ""] {
        for c in ["fixed", "x", "x.y.z", "🙂.x", "x/y", ""] {
          paths.push(format!("/a/{a}/{b}/{c}"));
        }
      }
    }
    let mut order: Vec<_> = patterns.iter().map(String::as_str).collect();
    for _ in 0..order.len() {
      compare(&order, &paths);
      order.rotate_left(1);
    }
  }

  #[test]
  fn utf8_literals_and_capture_boundaries() {
    let mut index = Index::default();
    index.add("/商品/:name.:ext", ());
    let (_, params) = index.recognize("/商品/東京.🙂.写真").unwrap();
    assert_eq!(params.find("name"), Some("東京.🙂"));
    assert_eq!(params.find("ext"), Some("写真"));
    assert!(!index.contains("/商品/東京."));
  }

  #[test]
  fn many_ambiguous_splits_remain_bounded() {
    let mut index = Index::default();
    index.add("/a/*x/*y/*z/*w/end", ());
    let prefix = "/a".repeat(2048);
    assert!(!index.contains(&prefix));
    let (_, params) = index.recognize(&format!("{prefix}/end")).unwrap();
    assert_eq!(params.find("w"), Some("a"));
    assert_eq!(params.find("x").unwrap().matches('/').count(), 2043);
  }
}
