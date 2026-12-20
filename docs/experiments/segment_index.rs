//! Experimental owned routing table shared by the standalone probes.
use std::collections::{BTreeMap, HashMap};

#[derive(Debug)]
enum Part {
  Text(String),
  Capture(String, bool),
}

type Captures<'a> = BTreeMap<&'a str, &'a str>;

struct Pattern {
  parts: Vec<Part>,
  rank: [usize; 4],
}

impl Pattern {
  fn compile(pattern: &str, id: usize) -> Self {
    let mut parts = Vec::new();
    let mut rank = [0, 0, 0, id];
    for section in pattern.split_inclusive(['/', '.']) {
      let word = section.trim_end_matches(['/', '.']);
      if let Some(name) = word.strip_prefix([':', '*']) {
        let tail = word.starts_with('*');
        rank[if tail { 2 } else { 1 }] += 1;
        parts.push(Part::Capture(name.into(), tail));
      } else if !word.is_empty() {
        rank[0] += 1;
        parts.push(Part::Text(word.into()));
      }
      if section.len() != word.len() {
        parts.push(Part::Text(section[word.len()..].into()));
      }
    }
    Self { parts, rank }
  }

  // Walk literals and ordinary segments directly. For ambiguous splits,
  // use a bounded suffix table instead of recursive wildcard backtracking.
  fn matches<'a>(&'a self, mut path: &'a str, mut captures: Option<&mut Captures<'a>>) -> bool {
    for (i, part) in self.parts.iter().enumerate() {
      match part {
        Part::Text(text) => match path.strip_prefix(text) {
          Some(rest) => path = rest,
          None => return false,
        },
        Part::Capture(name, tail) => {
          let limit = if *tail {
            path.len()
          } else {
            path.find('/').unwrap_or(path.len())
          };
          let suffix = &self.parts[i + 1..];
          let len = if suffix.is_empty()
            || (!*tail && matches!(suffix.first(), Some(Part::Text(t)) if t == "/"))
          {
            limit
          } else {
            let valid = valid_offsets(suffix, path);
            let Some(end) = (1..=limit).rev().find(|&j| valid[j]) else {
              return false;
            };
            end
          };
          if len == 0 {
            return false;
          }
          if !name.is_empty()
            && let Some(map) = captures.as_deref_mut()
          {
            map.insert(name, &path[..len]);
          }
          path = &path[len..];
        }
      }
    }
    path.is_empty()
  }
}

// Each row records which character boundaries can start a matching suffix.
fn valid_offsets(parts: &[Part], path: &str) -> Vec<bool> {
  let mut next = vec![false; path.len() + 1];
  next[path.len()] = true;
  for part in parts.iter().rev() {
    let mut row = vec![false; next.len()];
    for (i, c) in path.char_indices().rev() {
      row[i] = match part {
        Part::Text(text) => path[i..].starts_with(text) && next[i + text.len()],
        Part::Capture(_, tail) => {
          let j = i + c.len_utf8();
          (*tail || c != '/') && (next[j] || row[j])
        }
      };
    }
    next = row;
  }
  next
}

// Share every literal prefix. A whole-segment parameter has one edge
// regardless of name. Mixed segments and tails are checked at their parent.
#[derive(Default)]
pub(super) struct Prototype {
  literals: HashMap<String, Prototype>,
  parameter: Option<Box<Prototype>>,
  candidates: Vec<Pattern>,
}

impl Prototype {
  pub(super) fn add(&mut self, pattern: &str, id: usize) {
    let mut node = self;
    for part in pattern.strip_prefix('/').unwrap_or(pattern).split('/') {
      if part.starts_with(':') && !part.contains('.') {
        node = node.parameter.get_or_insert_with(Default::default);
      } else if part.contains([':', '*']) {
        break;
      } else {
        node = node.literals.entry(part.into()).or_default();
      }
    }
    node.candidates.push(Pattern::compile(pattern, id));
  }

  pub(super) fn lookup<'a>(&'a self, path: &'a str) -> Option<(usize, Captures<'a>)> {
    let mut best: Option<&Pattern> = None;
    let mut node = self;
    let mut parts = path.strip_prefix('/').unwrap_or(path).split('/');
    let mut pending = Vec::new();
    loop {
      for p in &node.candidates {
        if best.is_none_or(|prev| p.rank > prev.rank) && p.matches(path, None) {
          best = Some(p);
        }
      }
      if let Some(segment) = parts.next() {
        let param = node.parameter.as_deref().filter(|_| !segment.is_empty());
        if let Some(child) = node.literals.get(segment) {
          if let Some(other) = param {
            pending.push((other, parts.clone()));
          }
          node = child;
          continue;
        }
        if let Some(child) = param {
          node = child;
          continue;
        }
      }
      let Some(branch) = pending.pop() else { break };
      (node, parts) = branch;
    }
    let winner = best?;
    let mut captures = BTreeMap::new();
    assert!(winner.matches(path, Some(&mut captures)));
    Some((winner.rank[3], captures))
  }
}
