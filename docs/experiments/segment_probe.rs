//! Experimental matcher. Build outside the framework with the same pinned
//! dependencies as route_matchers.rs. No dependency on Tokio or HTTP.
mod segment_index;
use segment_index::Prototype;
use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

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
