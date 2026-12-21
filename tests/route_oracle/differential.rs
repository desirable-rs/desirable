//! Compile the production sources in isolation alongside the 4.x reference.
#[path = "../../src/params.rs"]
mod params;
pub use params::Params;
#[path = "../../src/router/matcher/index.rs"]
mod index;
#[path = "../../src/router/pattern.rs"]
mod pattern;
use index::Index;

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
    let expected = old.recognize(path).ok().map(|m| {
      (
        **m.handler(),
        m.params()
          .iter()
          .map(|(k, v)| (k.to_owned(), v.to_owned()))
          .collect::<Vec<_>>(),
      )
    });
    let actual = index.recognize(path).map(|(&id, params)| {
      (
        id,
        params
          .iter()
          .map(|(k, v)| (k.to_owned(), v.to_owned()))
          .collect::<Vec<_>>(),
      )
    });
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
fn seeded_adversarial_paths_match_legacy_dispatch() {
  use rand::{RngExt, SeedableRng, rngs::SmallRng};

  let patterns = [
    "/",
    "/a/*tail",
    "/a/:id/end",
    "/a/:stem.:ext",
    "/a/*x/*y/z",
    "/:group/x/:id",
    "/a/:id/:id",
    "/a/*left/*right/end",
    "/a//:id",
    "/file/:stem.json",
  ];
  let choices = [
    "", "x", ".", "..", ":", "*", "a%2Fb", "x.json", "東", "🙂", "x//y", "x/y",
  ];

  for seed in 0..128 {
    let mut rng = SmallRng::seed_from_u64(seed);
    let mut paths = Vec::new();
    for _ in 0..8 {
      let mut path = String::new();
      for _ in 0..rng.random_range(1..=8) {
        let separator = if rng.random_ratio(1, 4) { '.' } else { '/' };
        path.push(separator);
        path.push_str(choices[rng.random_range(0..choices.len())]);
      }
      paths.push(path);
    }
    compare_seeded(&patterns, &paths, Some(seed));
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
