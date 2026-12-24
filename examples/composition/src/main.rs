//! App composition: nested SPAs, a nested API sub-router, merged state, mount
//! parameters, and status-carrying errors.
//!
//! Run: `cargo run -p example-composition`, then
//!
//! ```sh
//! curl -i http://127.0.0.1:3000/                    # root: app info (typed state)
//! curl -i http://127.0.0.1:3000/app-a/deep/link     # SPA A's index.html
//! curl -i http://127.0.0.1:3000/app-b/anything      # SPA B's index.html
//! curl -i http://127.0.0.1:3000/api/items/1         # ApiState + JSON
//! curl -i -H 'Accept: text/html' http://127.0.0.1:3000/api/items/1
//! curl -i -H 'Accept: text/plain' http://127.0.0.1:3000/ping
//! curl -i http://127.0.0.1:3000/api/items/99        # 404 via Error::with_status
//! curl -i -X POST http://127.0.0.1:3000/api/items   # 409 via Error::with_status
//! curl -i http://127.0.0.1:3000/tenants/acme        # :id mount capture
//! curl -i http://127.0.0.1:3000/ping               # merged router + MergedState
//! ```
//!
//! What it shows:
//! - `Router::nest` mounts two independent SPAs at `/app-a` and `/app-b`
//!   (`ServeDir` + `fallback("index.html")`); the child sees mount-relative
//!   paths, and unknown paths under a prefix answer with that SPA's
//!   `index.html`.
//! - `Router::nest` mounts the API router at `/api` whole: its own state
//!   (`ApiState`) and its own `error_handler` (JSON error envelopes) apply
//!   inside the prefix, while the app's state (`AppInfo`) stays visible.
//! - `Router::nest("/tenants/:id", ..)` captures `:id`; the nested handler
//!   reads it with `req.param("id")`.
//! - `Router::merge` flattens a plain sub-router into the app (its routes
//!   live at the root: `/ping`), carrying its `MergedState` type.
//! - `Error::with_status` raises domain errors with the status they deserve
//!   through `?`; `error_handler` reads `err.status()` and `err.public_message()`.

use desirable::{Error, Request, Response, Router, ServeDir};
use desirable::{header, http::StatusCode};
use std::path::Path;

const JSON: &str = "application/json";
const HTML: &str = "text/html; charset=utf-8";
const TEXT: &str = "text/plain; charset=utf-8";

/// App-wide state: every handler can resolve it via `req.state::<AppInfo>()`.
struct AppInfo {
  name: &'static str,
  version: &'static str,
}

/// API-local state: only the `/api` sub-router's handlers see it (the parent
/// does not define this type).
struct ApiState {
  items: [&'static str; 3],
}

/// State carried by a router merged with `Router::merge`.
struct MergedState {
  pings: u32,
}

/// One SPA: immutable assets plus an `index.html` fallback for every unknown
/// path, mounted by the caller with `Router::nest`.
fn spa(name: &str, root: &Path) -> Router {
  let dir = root.join(name);
  std::fs::create_dir_all(dir.join("assets")).expect("demo directory is writable");
  std::fs::write(
    dir.join("index.html"),
    format!("<!doctype html><h1>{name}</h1><p>unknown paths land here</p>"),
  )
  .expect("demo file is writable");
  std::fs::write(dir.join("assets/app.js"), format!("console.log('{name}');"))
    .expect("demo file is writable");

  let mut router = Router::new();
  router.get(
    "/assets/*file",
    ServeDir::new(dir.join("assets")).cache_control("public, max-age=31536000, immutable"),
  );
  router.fallback(ServeDir::new(dir).fallback("index.html"));
  router
}

/// Builds the composed application. Shared by `main` and the test so the demo
/// that runs is the demo that is tested.
fn build_app(root: &Path, pings: u32) -> Router {
  // A plain sub-router merged into the app; its MergedState type rides along.
  let mut merged = Router::new();
  merged.set_state(MergedState { pings });
  merged.get("/ping", |req: Request| async move {
    let pings = req
      .state::<MergedState>()
      .map(|state| state.pings)
      .unwrap_or(0);
    let response = match req.preferred_media_type(&[JSON, TEXT]) {
      Some(JSON) => Response::json_ok(serde_json::json!({ "pings": pings })),
      Some(TEXT) => Response::from(format!("pings={pings}")),
      _ => Response::status_text(StatusCode::NOT_ACCEPTABLE, "Expected JSON or text"),
    };
    Ok::<Response, Error>(response.vary(header::ACCEPT))
  });

  let mut app = Router::new();
  app.set_state(AppInfo {
    name: "examples/composition",
    version: env!("CARGO_PKG_VERSION"),
  });
  app.get("/", |req: Request| async move {
    let info = req.require_state::<AppInfo>()?;
    Ok::<Response, Error>(Response::json_ok(serde_json::json!({
      "name": info.name,
      "version": info.version,
      "nested": ["/app-a", "/app-b", "/api", "/tenants/:id"],
      "merged": ["/ping"],
    })))
  });

  // The API sub-router keeps its state and its JSON error renderer: both
  // apply inside `/api` when nested.
  app.nest_with("/api", |api| {
    api.set_state(ApiState {
      items: ["alpha", "beta", "gamma"],
    });
    api.set_error_handler(|err| {
      Response::builder()
        .status(err.status())
        .header_str("x-api-error", "json")
        .json(serde_json::json!({ "error": err.public_message() }))
        .unwrap()
    });
    api.get("/items/:id", |req: Request| async move {
      let state = req.require_state::<ApiState>()?;
      let id: usize = req.param("id")?;
      let item = state
        .items
        .get(id)
        .ok_or_else(|| Error::with_status(StatusCode::NOT_FOUND, format!("no item {id}")))?;
      let response = match req.preferred_media_type(&[JSON, HTML]) {
        Some(JSON) => Response::json_ok(serde_json::json!({ "id": id, "name": item })),
        // The demo names are fixed literals. Escape any untrusted HTML content.
        Some(HTML) => Response::html(format!("<h1>{item}</h1>")),
        _ => Response::status_text(StatusCode::NOT_ACCEPTABLE, "Expected JSON or HTML"),
      };
      Ok::<Response, Error>(response.vary(header::ACCEPT))
    });
    api.post("/items", |_req: Request| async {
      Err::<Response, Error>(Error::with_status(
        StatusCode::CONFLICT,
        "items are read-only in this demo",
      ))
    });
  });

  app.nest("/app-a", spa("app-a", root));
  app.nest("/app-b", spa("app-b", root));

  // A router mounted under a parameterized prefix: `:id` reaches the handler.
  app.nest_with("/tenants/:id", |tenants| {
    tenants.get("/", |req: Request| async move {
      Ok::<Response, Error>(Response::json_ok(serde_json::json!({
        "tenant": req.param::<String>("id")?,
      })))
    });
  });

  app.merge(merged);
  let conflicts = app.route_conflicts();
  assert!(
    conflicts.is_empty(),
    "unexpected route conflicts: {conflicts:?}"
  );
  app
}

#[tokio::main]
async fn main() -> desirable::Result<()> {
  let root = std::env::temp_dir().join("desirable-composition-demo");
  let _ = std::fs::remove_dir_all(&root);
  let app = build_app(&root, 0);
  println!(
    "serving on http://127.0.0.1:3000 (demo sites in {})",
    root.display()
  );
  desirable::new("127.0.0.1:3000").run(app).await
}

#[cfg(test)]
mod tests {
  use super::*;
  use desirable::test::TestClient;

  #[tokio::test]
  async fn composition_demo_serves_spas_api_and_tenant_params() {
    let root = std::env::temp_dir().join(format!(
      "desirable-composition-demo-test-{}",
      std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let client = TestClient::new(build_app(&root, 4));

    // Root: typed state resolves.
    let res = client.get("/").await;
    let root_json = res.json::<serde_json::Value>();
    assert_eq!(root_json["name"], "examples/composition");
    assert_eq!(root_json["nested"][0], "/app-a");

    // Nested SPA: unknown paths serve that SPA's index.html.
    let res = client.get("/app-a/deep/link").await;
    assert_eq!(res.status(), 200u16);
    assert!(res.text().contains("<h1>app-a</h1>"));
    let res = client.get("/app-b/anything").await;
    assert!(res.text().contains("<h1>app-b</h1>"));

    // Nested API router: its own state, its own JSON error renderer.
    let res = client.get("/api/items/1").await;
    assert_eq!(res.status(), 200u16);
    assert_eq!(res.json::<serde_json::Value>()["name"], "beta");
    let res = client.get("/api/items/not-a-number").await;
    assert_eq!(res.status(), 400u16);
    assert_eq!(
      res.json::<serde_json::Value>(),
      serde_json::json!({"error":"bad request"})
    );
    let res = client.get("/api/items/99").await;
    assert_eq!(res.status(), 404u16);
    assert_eq!(res.header_str("x-api-error"), Some("json"));
    assert_eq!(
      res.json::<serde_json::Value>(),
      serde_json::json!({ "error": "no item 99" })
    );
    let res = client.post("/api/items", "{}").await;
    assert_eq!(res.status(), 409u16);
    assert_eq!(
      res.json::<serde_json::Value>(),
      serde_json::json!({ "error": "items are read-only in this demo" })
    );

    for (path, accept, status, expected) in [
      ("/api/items/1", "text/html", 200, "<h1>beta</h1>"),
      ("/api/items/1", "image/png", 406, "Expected JSON or HTML"),
      ("/ping", "text/plain", 200, "pings=4"),
      ("/ping", "image/png", 406, "Expected JSON or text"),
    ] {
      let res = client
        .request_with("GET", path, &[("accept", accept)], None)
        .await;
      assert_eq!(res.status(), status);
      assert_eq!(res.header_str("vary"), Some("accept"));
      assert_eq!(res.text(), expected);
    }

    // Mount parameter: `:id` reaches the nested handler.
    let res = client.get("/tenants/acme").await;
    assert_eq!(
      res.json::<serde_json::Value>(),
      serde_json::json!({ "tenant": "acme" })
    );

    // A merged router's routes live at the root and keep their own state type.
    let res = client.get("/ping").await;
    assert_eq!(
      res.json::<serde_json::Value>(),
      serde_json::json!({ "pings": 4 })
    );
  }
}
