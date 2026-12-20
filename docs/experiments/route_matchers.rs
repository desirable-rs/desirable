//! Standalone comparison. See docs/dependency-review-4.2.md for the pinned manifest.
//! The pattern pairs are hand-translated. This bypasses framework-level policy.
fn main() {
  for (a, b, p) in [
    ("/users/:id", "/users/{id}", "/users/123"),
    ("/files/*path", "/files/{*path}", "/files/a/b"),
    ("/files/*path", "/files/{*path}", "/files/"),
    ("/a/*b/c", "/a/{*b}/c", "/a/x/y/c"),
    ("/file/:stem.:ext", "/file/{stem}.{ext}", "/file/index.html"),
    ("/file/:stem.json", "/file/{stem}.json", "/file/pre.json"),
    ("/a/*", "/a/{*tail}", "/a/b/c"),
    ("/teams/:id/:id", "/teams/{id}/{id}", "/teams/a/b"),
    ("/user/:id", "/user/{id}", "/user/a%2Fb"),
    ("/user/:id", "/user/{id}", "/user/123/"),
    ("/u/:id", "/u/{id}", "/u/"),
    ("/a/:x", "/a/{x}", "/a/x.y"),
  ] {
    let mut old = route_recognizer::Router::new();
    old.add(a, 1);
    let mut new = matchit::Router::new();
    let r = old
      .recognize(p)
      .ok()
      .map(|m| format!("{:?}", m.params().iter().collect::<Vec<_>>()));
    let n = new.insert(b, 1).map(|_| {
      new
        .at(p)
        .ok()
        .map(|m| format!("{:?}", m.params.iter().collect::<Vec<_>>()))
    });
    println!("{a} {p}: {r:?} vs {n:?}");
  }
  let mut old = route_recognizer::Router::new();
  old.add("/u/:id", 1);
  old.add("/u/:key", 2);
  let mut new = matchit::Router::new();
  new.insert("/u/{id}", 1).unwrap();
  println!(
    "duplicate: {:?} vs {:?}",
    old.recognize("/u/x").unwrap().handler(),
    new.insert("/u/{key}", 2)
  );
}
