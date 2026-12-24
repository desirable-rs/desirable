//! Downstream code using only public imports.
use desirable::{Params, Request, Router, params::Iter, test::TestServer};

fn captures(req: &Request) -> Iter<'_> {
  let params: &Params = req.params();
  params.iter()
}

#[tokio::test]
async fn public_params_preserve_nested_captures_and_typed_access() {
  let mut child = Router::new();
  child.get("/items/:id/:id/*", |req: Request| async move {
    let id = req.param::<u64>("id").unwrap();
    let tenant = req.param_str("tenant").unwrap();
    let entries: Vec<_> = captures(&req).collect();
    assert_eq!(entries, [("id", "42"), ("tenant", "a%2Fb")]);
    assert_eq!(req.params().len(), 2);
    assert_eq!(req.params().find("missing"), None);
    assert_eq!(req.params().find("id"), Some("42"));
    let owned: Params = req.params().clone();
    assert_eq!((&owned).into_iter().len(), 2);
    format!("{tenant}/{id}")
  });
  let mut app = Router::new();
  app.nest("/org/:tenant/:id", child);
  let server = TestServer::spawn(app).await;
  let res = server.get("/org/a%2Fb/outer/items/1/42/skip/me").await;
  assert_eq!(res.status(), 200);
  assert_eq!(res.text(), "a%2Fb/42");
  server.shutdown().await.unwrap();
}
