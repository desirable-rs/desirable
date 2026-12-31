//! Machine-independent allocation budgets for the routing match path.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;

#[path = "../src/router/matcher/index.rs"]
mod index;
#[path = "../src/params.rs"]
mod params;
#[path = "../src/router/pattern.rs"]
mod pattern;
#[allow(dead_code, unused_imports)]
#[path = "../src/middleware/path_rule.rs"]
mod policy;

use index::Index;
pub use params::Params;

#[derive(Clone, Copy, Default)]
struct Counts {
  calls: u64,
  bytes: u64,
}

thread_local! {
  static COUNTS: Cell<Counts> = const { Cell::new(Counts { calls: 0, bytes: 0 }) };
}

fn record(size: usize) {
  let _ = COUNTS.try_with(|cell| {
    let mut counts = cell.get();
    counts.calls += 1;
    counts.bytes += size as u64;
    cell.set(counts);
  });
}

fn measure<T>(operation: impl FnOnce() -> T) -> (T, Counts) {
  COUNTS.with(|cell| cell.set(Counts::default()));
  let output = operation();
  let counts = COUNTS.with(|cell| cell.get());
  (output, counts)
}

struct Counting;

// SAFETY: every operation forwards the original pointer and layout to System.
// The counters use const-initialized thread-local Cells and allocate nothing.
unsafe impl GlobalAlloc for Counting {
  unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
    record(layout.size());
    unsafe { System.alloc(layout) }
  }

  unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
    record(layout.size());
    unsafe { System.alloc_zeroed(layout) }
  }

  unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    record(size);
    unsafe { System.realloc(ptr, layout, size) }
  }

  unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
    unsafe { System.dealloc(ptr, layout) }
  }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn index() -> Index<()> {
  let mut index = Index::default();
  index.add("/health", ());
  index.add("/items/:id", ());
  index.add("/teams/:team/items/:id", ());
  index.add("/files/*path", ());
  index
}

#[test]
fn probes_and_misses_do_not_allocate() {
  let index = index();
  let ((), counts) = measure(|| {
    for _ in 0..1_000 {
      assert!(black_box(index.contains(black_box("/health"))));
      assert!(black_box(index.contains(black_box("/items/42"))));
      assert!(!black_box(index.contains(black_box("/missing"))));
    }
  });
  assert_eq!(counts.calls, 0, "probes must remain allocation-free");
  assert_eq!(counts.bytes, 0);
}

#[test]
fn single_captures_allocate_only_the_value() {
  let index = index();
  let (one, one_counts) = measure(|| {
    for _ in 0..1_000 {
      let (_, params) = black_box(index.recognize(black_box("/items/42"))).unwrap();
      assert_eq!(params.find("id"), Some("42"));
    }
  });
  assert_eq!(one, ());
  assert_eq!(
    one_counts.calls, 1_000,
    "one capture must allocate only its owned value"
  );

  let (two, two_counts) = measure(|| {
    for _ in 0..1_000 {
      let (_, params) = black_box(index.recognize(black_box("/teams/acme/items/42"))).unwrap();
      assert_eq!(params.find("team"), Some("acme"));
      assert_eq!(params.find("id"), Some("42"));
    }
  });
  assert_eq!(two, ());
  assert_eq!(
    two_counts.calls, 3_000,
    "two captures must share one collection and allocate two owned values"
  );

  let (wildcard, wildcard_counts) = measure(|| {
    for _ in 0..1_000 {
      let (_, params) = black_box(index.recognize(black_box("/files/a/b/c"))).unwrap();
      assert_eq!(params.find("path"), Some("a/b/c"));
    }
  });
  assert_eq!(wildcard, ());
  assert_eq!(wildcard_counts.calls, 1_000);
}

#[test]
fn params_content_equality_does_not_depend_on_name_storage() {
  let mut public = Params::new();
  public.insert("team".to_string(), "acme".to_string());
  public.insert("id".to_string(), "42".to_string());

  let index = index();
  let (_, matched) = index.recognize("/teams/acme/items/42").unwrap();
  assert_eq!(matched.find("id"), Some("42"));
  assert_eq!(matched.find("team"), Some("acme"));
  assert_eq!(
    matched.iter().collect::<Vec<_>>(),
    [("id", "42"), ("team", "acme")]
  );

  let mut merged = Params::new();
  merged.insert("team".to_string(), "old".to_string());
  merged.merge(matched);
  assert_eq!(merged.find("team"), Some("acme"));
  assert_eq!(merged.find("id"), Some("42"));
  assert_eq!(
    merged.iter().collect::<Vec<_>>(),
    [("id", "42"), ("team", "acme")]
  );
  assert_eq!(public.find("team"), Some("acme"));
}

#[test]
fn path_policy_selection_uses_at_most_one_allocation_regardless_of_candidate_count() {
  let empty = policy::PathRules::<usize>::default();
  let (found, empty_counts) = measure(|| {
    for _ in 0..1_000 {
      assert!(black_box(empty.select(black_box("/api/0/42"))).is_none());
    }
  });
  assert_eq!(found, ());
  assert_eq!(
    empty_counts.calls, 0,
    "empty rule sets stay allocation-free"
  );
  assert_eq!(empty_counts.bytes, 0);

  for (label, path, pattern) in [
    ("early", "/api/0/42", "/api/0/:id"),
    ("miss", "/api/miss/42", "/api/0/:id"),
    ("late", "/late/x/y/end", "/late/*/end"),
    ("backtrack", "/a/x/z/b/y/w/c", "/a/*/b/*/c"),
    ("inline", "/a/1/2/3/4/5/6/end", "/a/*/end"),
    ("spill", "/a/1/2/3/4/5/6/7/end", "/a/*/end"),
  ] {
    let mut counts_by_rule_count = Vec::new();
    for n in [1usize, 16, 128] {
      let mut rules = policy::PathRules::default();
      if label == "early" {
        rules.insert(pattern, 1);
        for i in 1..n {
          rules.insert(&format!("/other/{i}/:id"), i + 1);
        }
      } else {
        for i in 0..n.saturating_sub(1) {
          rules.insert(&format!("/other/{i}/:id"), i);
        }
        rules.insert(pattern, n);
      }
      let (selected, counts) = measure(|| {
        for _ in 0..1_000 {
          let result = black_box(rules.select(black_box(path)));
          if label == "miss" {
            assert!(result.is_none());
          } else {
            assert!(result.is_some());
          }
        }
      });
      assert_eq!(selected, ());
      assert_eq!(
        counts.calls,
        if label == "spill" { 1_000 } else { 0 },
        "{label} with {n} rules exceeded its segmentation budget"
      );
      counts_by_rule_count.push((counts.calls, counts.bytes));
    }
    assert!(
      counts_by_rule_count
        .windows(2)
        .all(|pair| pair[0] == pair[1]),
      "{label} allocation counts changed as candidates grew: {counts_by_rule_count:?}"
    );
  }
}
