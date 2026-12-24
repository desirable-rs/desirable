# Composing applications

Desirable keeps composition explicit. Choose the smallest tool that matches
the ownership boundary.

| Need | API |
| --- | --- |
| Middleware for every request in this router, including 404 and 405 | `Router::with` |
| Middleware around an explicit block of registrations | `Router::scope` |
| Middleware only for routes registered after the call (legacy order-dependent form) | `Router::route_layer` |
| A child application with its own fallbacks, middleware, state, and error renderer | `Router::nest` or `Router::nest_with` |
| Flatten another router's routes and state into this router | `Router::merge` |
| Shared value available to handlers by type | `Router::with_state` or `Router::set_state` |
| Router-local error envelope | `Router::error_handler` or `Router::set_error_handler` |

`Router::with_state` and `Router::error_handler` consume the router for builder
style setup. `Router::set_state` and `Router::set_error_handler` mutate it in
place and chain with route registration. Both forms configure the same router
and apply at dispatch time.

`Router::scope(middleware, |r| { ... })` applies `middleware` to routes and
mounts registered inside the closure and restores the previous chain
afterwards. Prefer it over `Router::route_layer` for new code: `scope` makes
the boundary explicit, while `route_layer` depends on registration order and
logs a warning in debug builds when called after routes were added.

## Nested application

`nest_with` creates a fresh child router and mounts it with the same semantics
as `nest`. Parent middleware still wraps the request and sees the original
path. The child sees the mount-relative path, its own state and error renderer,
and any mount parameters.

```rust
use desirable::{Error, Request, Response, Router, http::StatusCode, test::TestClient};

struct AppState {
  version: &'static str,
}

struct ApiState {
  name: &'static str,
}

fn app() -> Router {
  let mut app = Router::new();
  app.set_state(AppState { version: "1" });
  app.nest_with("/api/:tenant", |api| {
    api.set_state(ApiState { name: "catalog" });
    api.set_error_handler(|err| {
      Response::builder()
        .status(err.status())
        .header_str("x-api", "1")
        .json(serde_json::json!({ "error": err.public_message() }))
    });
    api.get("/items/:id", |req: Request| async move {
      let tenant = req.param::<String>("tenant")?;
      let id = req.param::<String>("id")?;
      let api = req.require_state::<ApiState>()?;
      let root = req.require_state::<AppState>()?;
      Ok::<_, Error>(Response::json(serde_json::json!({
        "tenant": tenant,
        "id": id,
        "api": api.name,
        "version": root.version,
      })))
    });
    api.post("/items", |_| async {
      Err::<&str, Error>(Error::with_status(
        StatusCode::CONFLICT,
        "items are read only",
      ))
    });
    api.fallback(|_| async { "api not found" });
  });
  app.fallback(|_| async { "app not found" });
  assert!(app.route_conflicts().is_empty());
  app
}

#[tokio::main]
async fn main() {
  let client = TestClient::new(app());

  let item = client.get("/api/acme/items/42").await;
  assert_eq!(item.status(), 200);
  assert_eq!(item.json::<serde_json::Value>()["api"], "catalog");
  assert_eq!(item.json::<serde_json::Value>()["version"], "1");

  assert_eq!(client.get("/api/acme/missing").await.text(), "api not found");
  assert_eq!(client.get("/outside").await.text(), "app not found");

  let conflict = client.post("/api/acme/items", "{}").await;
  assert_eq!(conflict.status(), 409);
  assert_eq!(conflict.header_str("x-api"), Some("1"));
  assert_eq!(
    conflict.json::<serde_json::Value>(),
    serde_json::json!({ "error": "items are read only" })
  );
}
```

The child can read parent state types. If both routers define the same type,
the child's value wins inside the child while the parent's value remains
available outside it.

## Merge versus nest

`Router::merge` flattens routes and carries state types and nested mounts into
the target router. The target's 404/405 handlers remain responsible, and the
merged router's fallback and error renderer are intentionally discarded.

Use `merge` when two route tables form one application surface. Use `nest`
when the child owns its fallback policy, error format, middleware scope, or
public prefix.

## Testing composition

`TestClient` exercises the complete dispatch path in memory. Use it to check:

- route and mount parameter precedence;
- child versus parent fallbacks;
- state shadowing;
- router-local error envelopes;
- `route_conflicts()` during startup or in a test.

Use `TestServer` when the behavior depends on a real listener, connection
limits, graceful shutdown, or socket-level protocol details.
