//! The number of `rust,ignore` documentation examples in `src/` and
//! `README.md` may only go down: every ignored block is a snippet no test
//! compiles, and stale snippets are how documentation rots. Convert examples
//! to runnable doctests (or `no_run` for ones that bind a port) instead of
//! adding new ignored ones, and lower the budget when you remove one.
//!
//! As of 3.11.0 there are none left anywhere — every example in `src/` and
//! the README compiles (`rust` or `rust,no_run`; feature-gated README blocks
//! sit behind a hidden `#[cfg(feature = "…")]` module), so the budget is
//! zero.

use std::fs;
use std::path::Path;

/// Current number of ` ```rust,ignore ` blocks in `src/` and `README.md`.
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

/// Counts `rust,ignore` fences in a single file.
fn count_in_file(path: &Path) -> usize {
  let source = fs::read_to_string(path).expect("readable source file");
  source.matches("```rust,ignore").count()
}

/// Asserts `src/` plus `README.md` stay within `budget` ignored blocks.
fn assert_within_budget(root: &Path, budget: usize) {
  let ignored = count_ignored(&root.join("src")) + count_in_file(&root.join("README.md"));
  assert!(
    ignored <= budget,
    "src/ + README.md have {ignored} `rust,ignore` doc examples, over the \
     budget of {budget}: convert the new ones to compiled doctests (`rust` \
     or `rust,no_run`) instead"
  );
}

#[test]
fn ignored_doc_examples_do_not_grow() {
  let root = Path::new(env!("CARGO_MANIFEST_DIR"));
  assert_within_budget(root, IGNORED_EXAMPLES_BUDGET);
}
