//! The number of `rust,ignore` documentation examples under `src/` may only
//! go down: every ignored block is a snippet no test compiles, and stale
//! snippets are how documentation rots. Convert examples to runnable
//! doctests (or `no_run` for ones that bind a port) instead of adding new
//! ignored ones, and lower the budget when you remove one.

use std::fs;
use std::path::Path;

/// Current number of ` ```rust,ignore ` blocks under `src/`.
const IGNORED_EXAMPLES_BUDGET: usize = 62;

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

#[test]
fn ignored_doc_examples_do_not_grow() {
  let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
  let ignored = count_ignored(&src);
  assert!(
    ignored <= IGNORED_EXAMPLES_BUDGET,
    "`src/` has {ignored} `rust,ignore` doc examples, over the budget of \
     {IGNORED_EXAMPLES_BUDGET}: convert the new ones to compiled doctests \
     (`rust` or `rust,no_run`) instead"
  );
}
