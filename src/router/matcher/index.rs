//! Ordered segment trie. Node IDs follow creation order and never change.
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use foldhash::fast::FixedState;

use super::pattern::{Part, parts, tokens};
use crate::Params;

type FastMap<K, V> = HashMap<K, V, FixedState>;
type FastSet<T> = HashSet<T, FixedState>;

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
  Many(FastMap<Box<str>, usize>),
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
        let mut map = FastMap::default();
        map.insert(std::mem::take(key), *id);
        map.insert(token.into(), next);
        *self = Self::Many(map);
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
  names: Vec<Arc<str>>,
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

#[derive(Clone, Copy, PartialEq)]
enum Edge {
  Literal,
  Param,
  Tail,
}

impl Node {
  fn edges(&self, token: &str) -> [(Option<usize>, Edge); 3] {
    [
      (self.literals.get(token), Edge::Literal),
      (self.param.filter(|_| token != "/"), Edge::Param),
      (self.tail, Edge::Tail),
    ]
  }
}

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

#[derive(Clone, Default)]
struct InlineTwo<T> {
  first: Option<T>,
  second: Option<T>,
  rest: Vec<T>,
}

impl<T> InlineTwo<T> {
  fn push(&mut self, value: T) {
    if self.first.is_none() {
      self.first = Some(value);
    } else if self.second.is_none() {
      self.second = Some(value);
    } else {
      self.rest.push(value);
    }
  }

  fn drain(&mut self) -> impl Iterator<Item = T> + '_ {
    self
      .first
      .take()
      .into_iter()
      .chain(self.second.take())
      .chain(self.rest.drain(..))
  }

  fn last_mut(&mut self) -> Option<&mut T> {
    self
      .rest
      .last_mut()
      .or(self.second.as_mut())
      .or(self.first.as_mut())
  }
}

type CaptureSpans = InlineTwo<Range<usize>>;

#[derive(Default)]
struct State {
  node: usize,
  spans: CaptureSpans,
}

impl State {
  fn advance<const CAPTURE: bool>(&mut self, id: usize, kind: Edge, span: Range<usize>) {
    if CAPTURE && kind != Edge::Literal {
      if self.node == id {
        let last = self.spans.last_mut();
        last.expect("capture continuation has an open span").end = span.end;
      } else {
        self.spans.push(span);
      }
    }
    self.node = id;
  }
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
    for (part, value) in parts(path) {
      let next = self.nodes.len();
      let node = &mut self.nodes[at];
      let boundary = matches!(part, Part::Literal("/" | "."));
      if separator && boundary {
        route.rank[0] += 1;
      }
      separator = boundary;
      at = if part == Part::Param {
        route.names.push(Arc::from(value));
        route.rank[1] += 1;
        *node.param.get_or_insert(next)
      } else if part == Part::Tail {
        route.names.push(Arc::from(value));
        route.rank[2] += 1;
        *node.tail.get_or_insert(next)
      } else {
        route.rank[0] += usize::from(!boundary);
        node.literals.child(value, next)
      };
      if at == next {
        // A capture consumes at least one token. Its self edge is
        // older than any suffix, so it wins greedy split ties.
        let mut child = Node::default();
        if part == Part::Param {
          child.param = Some(next);
        } else if part == Part::Tail {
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
        params.insert_shared(Arc::clone(name), path[span].to_owned());
      }
    }
    Some((&route.handler, params))
  }

  pub(super) fn contains(&self, path: &str) -> bool {
    self.walk::<false>(path).is_some()
  }

  fn walk<const CAPTURE: bool>(&self, path: &str) -> Option<(&Route<T>, CaptureSpans)> {
    let body = path.strip_prefix('/').unwrap_or(path);
    let mut start = path.len() - body.len();
    let mut state = State::default();
    for token in tokens(body) {
      let end = start + token.len();
      let (id, kind) = match self.nodes[state.node].edges(token) {
        [(None, _), (None, _), (None, _)] => return None,
        [(Some(id), kind), (None, _), (None, _)]
        | [(None, _), (Some(id), kind), (None, _)]
        | [(None, _), (None, _), (Some(id), kind)] => (id, kind),
        // Repeat this token with the ordered search so every possible
        // suffix competes, retaining captures from the common prefix.
        _ => return self.walk_branched::<CAPTURE>(path, start, state),
      };
      state.advance::<CAPTURE>(id, kind, start..end);
      start = end;
    }
    let id = self.nodes[state.node].accept?;
    Some((&self.routes[id], state.spans))
  }

  fn walk_branched<const CAPTURE: bool>(
    &self,
    path: &str,
    mut start: usize,
    initial: State,
  ) -> Option<(&Route<T>, CaptureSpans)> {
    let body = &path[start..];
    let mut active = InlineFirst::default();
    active.push(initial);
    let mut next = InlineFirst::<State>::default();
    let mut seen = FastSet::default();
    for token in tokens(body) {
      let end = start + token.len();
      let width = 1 + active.rest.len();
      seen.clear();
      for state in active.drain() {
        let mut edges = self.nodes[state.node].edges(token);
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
          let mut child = State {
            node: state.node,
            spans: if edges.peek().is_some() {
              spans.clone()
            } else {
              std::mem::take(&mut spans)
            },
          };
          child.advance::<CAPTURE>(id, kind, start..end);
          next.push(child);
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
  fn utf8_literals_and_capture_boundaries() {
    let mut index = Index::default();
    index.add("/商品/:name.:ext", ());
    let (_, params) = index.recognize("/商品/東京.🙂.写真").unwrap();
    assert_eq!(params.find("name"), Some("東京.🙂"));
    assert_eq!(params.find("ext"), Some("写真"));
    assert!(!index.contains("/商品/東京."));
  }

  #[test]
  fn branching_preserves_captures_before_the_split() {
    let mut index = Index::default();
    index.add("/:org/docs/:stem.:ext", "file");
    index.add("/:org/docs/*tail", "fallback");
    let path = "/東京/docs/新.版.pdf";
    let (handler, params) = index.recognize(path).unwrap();
    assert_eq!(*handler, "file");
    assert_eq!(params.find("org"), Some("東京"));
    assert_eq!(params.find("stem"), Some("新.版"));
    assert_eq!(params.find("ext"), Some("pdf"));
    assert!(index.contains(path));
    let (_, params) = index.recognize("/東京/docs/新/版").unwrap();
    assert_eq!(params.find("tail"), Some("新/版"));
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

  #[test]
  fn deep_capture_chains_and_long_separator_runs_are_iterative() {
    let mut index = Index::default();
    let mut pattern = String::new();
    for i in 0..64 {
      pattern.push_str(&format!("/:p{i}"));
    }
    index.add(&pattern, ());

    let path = "/value".repeat(64);
    let (_, params) = index.recognize(&path).unwrap();
    assert_eq!(params.find("p0"), Some("value"));
    assert_eq!(params.find("p63"), Some("value"));
    assert!(!index.contains(&"/".repeat(4096)));
  }
}
