#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
  let Ok(pattern) = std::str::from_utf8(data) else {
    return;
  };

  let mut router = desirable::Router::new();
  router.get(pattern, |_| async { "ok" });
  router.post(pattern, |_| async { "ok" });
  let _ = router.route_conflicts();
});
