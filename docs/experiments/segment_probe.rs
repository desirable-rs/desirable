//! Experimental matcher. Build outside the framework with the same pinned
//! dependencies as route_matchers.rs. No dependency on Tokio or HTTP.
use std::collections::{BTreeMap, HashMap};
use std::hint::black_box;
use std::time::Instant;

#[derive(Debug)]
enum Part<'a> {
  Text(&'a str),
  Capture(&'a str, bool),
}

type Captures<'a> = BTreeMap<&'a str, &'a str>;

struct Pattern<'a> {
  parts: Vec<Part<'a>>,
  rank: [usize; 4],
}

impl<'a> Pattern<'a> {
  fn compile(pattern: &'a str, id: usize) -> Self {
    let mut parts = Vec::new();
    let mut rank = [0, 0, 0, id];
    for section in pattern.split_inclusive(['/', '.']) {
      let word = section.trim_end_matches(['/', '.']);
      if let Some(name) = word.strip_prefix([':', '*']) {
        let tail = word.starts_with('*');
        rank[if tail { 2 } else { 1 }] += 1;
        parts.push(Part::Capture(name, tail));
      } else if !word.is_empty() {
        rank[0] += 1;
        parts.push(Part::Text(word));
      }
      if section.len() != word.len() {
        parts.push(Part::Text(&section[word.len()..]));
      }
    }
    Self { parts, rank }
  }

  // Walk literals and ordinary segments directly. For ambiguous splits,
  // use a bounded suffix table instead of recursive wildcard backtracking.
  fn matches(&self, mut path: &'a str, mut captures: Option<&mut Captures<'a>>) -> bool {
    for (i, part) in self.parts.iter().enumerate() {
      match *part {
        Part::Text(text) => match path.strip_prefix(text) {
          Some(rest) => path = rest,
          None => return false,
        },
        Part::Capture(name, tail) => {
          let limit = if tail {
            path.len()
          } else {
            path.find('/').unwrap_or(path.len())
          };
          let suffix = &self.parts[i + 1..];
          let len =
            if suffix.is_empty() || (!tail && matches!(suffix.first(), Some(Part::Text("/")))) {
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
fn valid_offsets(parts: &[Part<'_>], path: &str) -> Vec<bool> {
  let mut next = vec![false; path.len() + 1];
  next[path.len()] = true;
  for part in parts.iter().rev() {
    let mut row = vec![false; next.len()];
    for (i, c) in path.char_indices().rev() {
      row[i] = match *part {
        Part::Text(text) => path[i..].starts_with(text) && next[i + text.len()],
        Part::Capture(_, tail) => {
          let j = i + c.len_utf8();
          (tail || c != '/') && (next[j] || row[j])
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
struct Prototype<'a> {
  literals: HashMap<&'a str, Prototype<'a>>,
  parameter: Option<Box<Prototype<'a>>>,
  candidates: Vec<Pattern<'a>>,
}

impl<'a> Prototype<'a> {
  fn add(&mut self, pattern: &'a str, id: usize) {
    let mut node = self;
    for part in pattern.strip_prefix('/').unwrap_or(pattern).split('/') {
      if part.starts_with(':') && !part.contains('.') {
        node = node.parameter.get_or_insert_with(Default::default);
      } else if part.contains([':', '*']) {
        break;
      } else {
        node = node.literals.entry(part).or_default();
      }
    }
    node.candidates.push(Pattern::compile(pattern, id));
  }

  fn lookup(&self, path: &'a str) -> Option<(usize, Captures<'a>)> {
    let mut best: Option<&Pattern<'a>> = None;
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

fn compare() {
  let patterns = [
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
  ];
  let mut old = route_recognizer::Router::new();
  let mut prototype = Prototype::default();
  for (id, pattern) in patterns.iter().enumerate() {
    old.add(pattern, id);
    prototype.add(pattern, id);
  }
  let mut total = 0;
  let mut diff = 0;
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
        let path = format!("/{prefix}/{x}{suffix}");
        let expected = old.recognize(&path).ok();
        let expected = expected
          .as_ref()
          .map(|m| (**m.handler(), m.params().iter().collect::<BTreeMap<_, _>>()));
        let actual = prototype.lookup(&path);
        total += 1;
        if actual != expected {
          if diff < 5 {
            println!("{path}: {expected:?} vs {actual:?}");
          }
          diff += 1;
        }
      }
    }
  }
  println!("cases={total} differences={diff}");
}

fn measure(
  label: &str,
  build: std::time::Duration,
  paths: &[String],
  mut lookup: impl FnMut(&str) -> Option<usize>,
) {
  let mut samples = Vec::with_capacity(4000);
  for path in paths.iter().cycle().take(500) {
    black_box(lookup(path));
  }
  let start = Instant::now();
  for path in paths.iter().cycle().take(samples.capacity()) {
    let t = Instant::now();
    black_box(lookup(black_box(path)));
    samples.push(t.elapsed().as_nanos());
  }
  let rate = samples.len() as f64 / start.elapsed().as_secs_f64();
  samples.sort_unstable();
  println!(
    "{label} build_us={} ops/s={rate:.0} p99_ns={}",
    build.as_micros(),
    samples[samples.len() * 99 / 100]
  );
}

fn main() {
  compare();
  for n in [10, 100, 1000] {
    for shared in ["distinct", "literal", "parameter"] {
      let patterns = (0..n)
        .map(|i| {
          if shared == "parameter" {
            format!("/api/:tenant/r{i}/:id")
          } else if shared == "literal" {
            format!("/api/r{i}/:id")
          } else {
            format!("/r{i}/:id")
          }
        })
        .collect::<Vec<_>>();
      let paths = (0..100)
        .map(|i| {
          let id = if i % 5 == 0 { n } else { i * 7919 % n };
          if shared == "parameter" {
            format!("/api/acme/r{id}/42")
          } else if shared == "literal" {
            format!("/api/r{id}/42")
          } else {
            format!("/r{id}/42")
          }
        })
        .collect::<Vec<_>>();
      println!("routes={n} shared={shared}");
      let t = Instant::now();
      let mut old = route_recognizer::Router::new();
      for (i, p) in patterns.iter().enumerate() {
        old.add(p, i);
      }
      measure("current", t.elapsed(), &paths, |p| {
        old.recognize(p).ok().map(|m| {
          black_box(m.params().find("id"));
          **m.handler()
        })
      });
      let t = Instant::now();
      let mut alt = matchit::Router::new();
      for (i, p) in patterns.iter().enumerate() {
        alt
          .insert(p.replace(":id", "{id}").replace(":tenant", "{tenant}"), i)
          .unwrap();
      }
      measure("matchit", t.elapsed(), &paths, |p| {
        alt.at(p).ok().map(|m| {
          black_box(m.params.get("id"));
          *m.value
        })
      });
      let t = Instant::now();
      let mut prototype = Prototype::default();
      for (i, p) in patterns.iter().enumerate() {
        prototype.add(p, i);
      }
      measure("prototype", t.elapsed(), &paths, |p| {
        prototype.lookup(p).map(|m| {
          black_box(m.1.get("id"));
          m.0
        })
      });
    }
  }
}
