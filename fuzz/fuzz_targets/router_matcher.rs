#![no_main]
#![allow(dead_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../src/params.rs"]
mod params;
pub use params::Params;
#[path = "../../src/router/matcher/index.rs"]
mod index;
#[path = "../../src/router/pattern.rs"]
mod pattern;

use index::Index;

fuzz_target!(|data: &[u8]| {
  let Ok(input) = std::str::from_utf8(data) else {
    return;
  };

  let mut fixed = Index::default();
  fixed.add("/", 0);
  fixed.add("/users/:id", 1);
  fixed.add("/files/*tail", 2);
  fixed.add("/a/:x.:y", 3);
  let _ = fixed.recognize(input);
  let _ = fixed.contains(input);

  let mut dynamic = Index::default();
  dynamic.add(input, 0);
  let _ = dynamic.recognize(input);
  let _ = dynamic.contains(input);
});
