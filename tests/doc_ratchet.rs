//! The number of `rust,ignore` documentation examples under `src/` may only
//! go down: every ignored block is a snippet no test compiles, and stale
//! snippets are how documentation rots. Convert examples to runnable
//! doctests (or `no_run` for ones that bind a port) instead of adding new
//! ignored ones, and lower the budget when you remove one.
//!
//! As of 3.11.0 there are none left — every `src/` example compiles (`rust`
//! or `rust,no_run`), so the budget is zero. (The nine feature-gated README
//! snippets live outside `src/` and this scan.)

use std::fs;
use std::path::Path;

/// Current number of ` ```rust,ignore ` blocks under `src/`.
const IGNORED_EXAMPLES_BUDGET: usize = 0;

fn count_ignored(dir: &Path) -> usize {
  let mut total = 0;
  for entry in fs::read_dir(dir).expect("readable source directory") {
    let path = entry.expect("readable entry").path();
    if path.is_dir() {
      total += count_ignored(&path);
    } else if path.extension().is_some_and(|ext| ext == "rs") {
      let source = fs::read_to_string(&path).expect("readable source file");
      total += source.matches("```rust,ignore").count();
    }
  }
  total
}

/// Asserts the `src/` tree stays within `budget` ignored blocks.
fn assert_within_budget(src: &Path, budget: usize) {
  let ignored = count_ignored(src);
  assert!(
    ignored <= budget,
    "`src/` has {ignored} `rust,ignore` doc examples, over the budget of \
     {budget}: convert the new ones to compiled doctests (`rust` or \
     `rust,no_run`) instead"
  );
}

#[test]
fn ignored_doc_examples_do_not_grow() {
  let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
  assert_within_budget(&src, IGNORED_EXAMPLES_BUDGET);
}
