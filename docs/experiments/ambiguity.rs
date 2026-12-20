//! Standalone ordered-pair differential probe. See the 4.5 design for setup.
mod segment_index;
use std::collections::BTreeMap;

fn main() {
  let patterns = [
    ("/a/:id", "/a/{id}"),
    ("/a/:key", "/a/{key}"),
    ("/a/*tail", "/a/{*tail}"),
    ("/a/*", "/a/{*anonymous}"),
    ("/a/*tail/end", "/a/{*tail}/end"),
    ("/a/:stem.:ext", "/a/{stem}.{ext}"),
    ("/a/:stem.json", "/a/{stem}.json"),
    ("/a/:id/:id", "/a/{id}/{id}"),
    ("/a/:id/end", "/a/{id}/end"),
    ("/a/x/:id", "/a/x/{id}"),
    ("/:group/x/:id", "/{group}/x/{id}"),
    ("/a/:id/*tail", "/a/{id}/{*tail}"),
    ("/a/*left/*right", "/a/{*left}/{*right}"),
  ];
  let mut rejected = 0;
  let mut cases = [0; 2];
  let mut differences = [0; 2];
  for first in patterns {
    for second in patterns {
      let mut current = route_recognizer::Router::new();
      let mut segment = segment_index::Prototype::default();
      let mut radix = matchit::Router::new();
      let mut supported = true;
      for (id, (pattern, translated)) in [first, second].into_iter().enumerate() {
        current.add(pattern, id);
        segment.add(pattern, id);
        supported &= radix.insert(translated, id).is_ok();
      }
      rejected += usize::from(!supported);
      for value in [
        "", "x", "x.y.z", "x.json", ".json", "x%2Fy", "東", "x/y", "x//y", "x/end",
      ] {
        for suffix in ["", "/", "/x", "/end", "/x/end", ".json"] {
          let path = format!("/a/{value}{suffix}");
          let found = current.recognize(&path).ok();
          let expected = found
            .as_ref()
            .map(|m| (**m.handler(), m.params().iter().collect::<BTreeMap<_, _>>()));
          let alt = supported.then(|| radix.at(&path).ok()).flatten();
          let translated = alt.as_ref().map(|m| {
            (
              *m.value,
              m.params.iter().filter(|(k, _)| *k != "anonymous").collect(),
            )
          });
          for (i, actual) in [segment.lookup(&path), translated].into_iter().enumerate() {
            if i == 1 && !supported {
              continue;
            }
            cases[i] += 1;
            if actual != expected {
              if differences[i] < 4 {
                println!(
                  "{} {} {} {path}: {expected:?} vs {actual:?}",
                  ["segment", "matchit"][i],
                  first.0,
                  second.0
                );
              }
              differences[i] += 1;
            }
          }
        }
      }
    }
  }
  println!(
    "pairs={} matchit_rejected={rejected} cases={cases:?} differences={differences:?}",
    patterns.len().pow(2)
  );
}
