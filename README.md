# desirable

> desirable is a minimal and pragmatic Rust web application framework.

[![Crates.io](https://img.shields.io/crates/v/desirable.svg)](https://crates.io/crates/desirable)
[![Documentation](https://docs.rs/desirable/badge.svg)](https://docs.rs/desirable)
[![Build](https://github.com/desirable-rs/desirable/actions/workflows/rust.yml/badge.svg)](https://github.com/desirable-rs/desirable/actions)
[![License](https://img.shields.io/crates/l/desirable.svg)](https://github.com/desirable-rs/desirable#license)
[![MSRV](https://img.shields.io/badge/MSRV-1.88-blue)](https://github.com/desirable-rs/desirable#install)

Built on [hyper](https://github.com/hyperium/hyper) and [tokio](https://github.com/tokio-rs/tokio), desirable keeps the concepts you already know — plain functions as handlers, one-line middleware, typed state — and skips the rest. No macros, no extractor generics, no tower ecosystem required.

## Performance

**First-tier request throughput with plain functions, no macros and no extractor generics.**

Local Apple M1 Pro microbenchmark, simple HTTP/1.1 keep-alive responses, median of 3 rounds. Lower retired instructions per request is better; higher RPS is better.

<!-- framework-performance:start -->
| Implementation | Retired instructions / request | `/` RPS (k) | `/users/42` RPS (k) | `/json` RPS (k) |
|---|---:|---:|---:|---:|
| Hyper baseline | 64.5k | 53.2 | 54.6 | 55.4 |
| warp | 67.4k | 56.2 | 55.9 | 57.4 |
| **desirable** | **70.8k** | **57.3** | **55.1** | **52.5** |
| actix-web | 71.0k | 52.7 | 54.2 | 53.1 |
| axum | 72.0k | 56.4 | 56.0 | 54.0 |
| poem | 73.9k | 53.7 | 54.4 | 57.2 |
| rocket | 115.7k | 51.7 | 51.5 | 53.4 |
<!-- framework-performance:end -->

`desirable` is within roughly 5% of `warp` and about 10% of the raw Hyper baseline in instruction count, while using fewer instructions than `axum`, `actix-web`, `poem` and `rocket`. In the same RPS run its median p99 latency was 1.23 ms, within 0.03 ms of the fastest framework.

Measured on an 8-core Apple M1 Pro with Rust 1.100, `opt-level=3`, thin LTO, 4 server workers, 4 `oha` worker threads and 50 keep-alive connections. Server and load generator share one host, so absolute RPS is host-limited. These are framework hot-path microbenchmarks, not application-level guarantees. See the [reproducible harness](benchmarks/framework-compare/README.md), [raw result](benchmarks/framework-compare/results/2026-12-23-apple-m1-pro.json) and [Benchmark details](#benchmark-details).

Upgrading from 6.x? Read the [7.0 migration guide](docs/migration-7.md).
From 5.x? Start with the [6.0 migration guide](docs/migration-6.md), then
the [5.0 migration guide](docs/migration-5.md).
For 3.x projects, start with the [4.0 migration guide](docs/migration-4.md).

## Quick start

```toml
[dependencies]
desirable = "7"
tokio = { version = "1", features = ["full"] }
serde = { version = "1", features = ["derive"] }
```

```rust,no_run
use desirable::{Router, Request, Result};

#[derive(serde::Serialize)]
struct User { id: i32, name: String }

#[tokio::main]
async fn main() -> Result<()> {
    let mut app = Router::new().with_state(vec![
        User { id: 1, name: "Alice".into() },
    ]);

    app.get("/", |_| async { "Hello, World!" });
    app.get("/users/:id", |req: Request| async move {
        let users = req.require_state::<Vec<User>>()?;
        let id: i32 = req.param("id")?;
        let user = users.iter().find(|user| user.id == id).ok_or_else(|| {
            desirable::Error::with_status(desirable::http::StatusCode::NOT_FOUND, "user not found")
        })?;
        Ok::<_, desirable::Error>(desirable::Response::json_ok(user))
    });

    desirable::new("127.0.0.1:3000").run(app).await
}
```

## Highlights

**Handlers** — plain functions or closures. To use `?` in a handler, write it
as a named `async fn` returning `desirable::Result`; the concrete return type
lets inference do the rest (anonymous `async move` blocks need a
`Result`-turbofish):

```rust
# #[derive(serde::Serialize)]
# struct User { id: i32, name: String }
# async fn load_user(id: i32) -> desirable::Result<User> {
#     Ok(User { id, name: "Alice".into() })
# }
# use desirable::{Request, Result, Router};
async fn get_user(req: Request) -> Result {
    let id: i32 = req.param("id")?;
    let user = load_user(id).await?;
    Ok(desirable::Response::json_ok(user))
}
# #[tokio::main]
# async fn main() {
# let mut app = Router::new();
app.get("/users/:id", |req: Request| get_user(req));
# let server = desirable::test::TestServer::spawn(app).await;
# assert_eq!(
#     server.get("/users/7").await.text(),
#     r#"{"id":7,"name":"Alice"}"#
# );
# server.shutdown().await.unwrap();
# }
```

**Routing** — path parameters, all HTTP methods, trailing-slash tolerance, correct `404`/`405 + Allow` semantics. Static paths match in O(1) (exact-match index in front of the pattern tables); explicit HEAD routes are honored, and HEAD falls back to GET routes otherwise:

```rust
# use desirable::{Request, Router, test::TestServer};
# async fn handler(_req: Request) -> &'static str {
#     "ok"
# }
# #[tokio::main]
# async fn main() {
# let mut app = Router::new();
app.get("/users/:id", handler);        // GET /users/42 → 200
app.get("/users", handler);            // GET /users/  → 200 (trailing slash tolerated)
                                       // DELETE /users → 405 + Allow: GET
app.get("/a/:id/end", |_| async { "first" });
app.get("/a/x/:id", |_| async { "second" });
app.head("/health", handler);          // explicit HEAD; HEAD /users → GET's headers, no body
# let server = TestServer::spawn(app).await;
# assert_eq!(server.get("/users/42").await.status(), 200u16);
# assert_eq!(server.get("/a/x/end").await.text(), "first");
# assert_eq!(server.get("/users/").await.status(), 200u16);
# let res = server.request_with("DELETE", "/users", &[], None).await;
# assert_eq!(res.status(), 405u16);
# assert!(res.header("allow").unwrap().to_str().unwrap().contains("GET"));
# let res = server.request_with("HEAD", "/users/", &[], None).await;
# assert_eq!(res.status(), 200u16);
# assert_eq!(res.text(), "");
# server.shutdown().await.unwrap();
# }
```

For `GET /a/x/end` both example patterns match. The first wins in this
tie and captures `id=x`. Reversing them changes the capture to `id=end`.
When other routes share a prefix, the order in which branches were created
can also affect a tie. Identical dynamic shapes behave differently. Registering `/u/:id` and then
`/u/:key` selects the second handler. Prefer distinct path shapes or add an
exact route for the intersection when both handlers have different semantics.

**Selected methods** (unreleased) — share one handler and its scoped
middleware across a subset of HTTP methods, including extension methods.
Repeated methods within a call register once. An empty list adds no routes.

```rust
use desirable::{Request, Router, http::Method};

let mut app = Router::new();
app.methods([Method::PUT, Method::PATCH], "/items/:id", |req: Request| async move {
    format!("{} {}", req.method(), req.params()["id"])
});
# assert_eq!(app.routes().count(), 2);
```

**Route diagnostics** — call `app.route_conflicts()` in a test or at
startup. Each record names the method, the winning and shadowed templates,
and their zero-based positions in `app.routes()`. For identical static paths
the first registration wins. Dynamic shapes that differ only in capture
names keep the last handler. Merged registrations share a table. Each mount
has a separate table. Partial overlaps and mount collisions are outside this
check. Calling it does not change dispatch.

```rust
use desirable::Router;

let mut app = Router::new();
app.get("/users/:id", |_| async { "first" });
app.get("/users/:key", |_| async { "second" });
let conflicts = app.route_conflicts();
assert_eq!(conflicts[0].winner(), "/users/:key");
assert_eq!(conflicts[0].shadowed(), "/users/:id");
```

**Representation selection** — offer the actual Content-Type values you can
render. The selected string borrows from your offers. More specific Accept
ranges take precedence for each offer, including explicit refusals. Equal
weights across offers keep the supplied order. With no Accept field the
first valid offer wins. Empty fields alone or no match return `None`.
Choose your own fallback or 406 and vary the response on Accept either way.

```rust
use desirable::{Request, Response, Result, header};

async fn status(req: Request) -> Result {
    const JSON: &str = "application/json";
    const TEXT: &str = "text/plain; charset=utf-8";
    let response = match req.preferred_media_type(&[JSON, TEXT]) {
        Some(JSON) => Response::json_ok(serde_json::json!({ "ready": true })),
        Some(TEXT) => Response::from("ready"),
        _ => Response::status_text(desirable::http::StatusCode::NOT_ACCEPTABLE, "Expected JSON or text"),
    };
    Ok(response.vary(header::ACCEPT))
}
# #[tokio::main]
# async fn main() {
# let mut app = desirable::Router::new();
# app.get("/status", status);
# let client = desirable::test::TestClient::new(app);
# let res = client.request_with("GET", "/status", &[("accept", "text/plain")], None).await;
# assert_eq!(res.header_str("vary"), Some("accept"));
# assert_eq!(res.text(), "ready");
# }
```

`Response::vary` leaves existing values intact and skips names already
covered by another field or by `*`. See [the composition example](examples/composition/src/main.rs)
for a second representation pair and a startup check.

**Composition** — `Router::nest(prefix, router)` mounts a sub-application
whole: its routes live under the prefix, its request path is stripped to be
mount-relative, and its own 404/405 handlers, middleware, error renderer, and
state apply inside it — two SPAs can each own an `index.html` while the
parent's fallback handles everything else. Mount prefixes may contain
`:param` segments (`nest("/tenants/:id", app)` captures `id` for the child's
handlers and fallbacks; the longest, most literal prefix wins).
`Router::merge` flattens another router's routes (carrying its state types
and nested mounts); `Router::any` registers one handler for all nine standard
HTTP methods:

```rust
# use desirable::{Request, Router, test::TestClient};
# #[tokio::main]
# async fn main() {
let mut admin = Router::new();
admin.get("/users", |_| async { "admin users" });
admin.fallback(|_| async { "admin: not found" });

let mut tenants = Router::new();
tenants.get("/", |req: Request| async move {
    format!("tenant {}", req.param::<String>("id").unwrap())
});

let mut app = Router::new();
app.get("/", |_| async { "home" });
app.nest("/admin", admin);
app.nest("/tenants/:id", tenants);
app.any("/webhook", |req: Request| async move { req.method().to_string() });

let client = TestClient::new(app);
assert_eq!(client.get("/admin/users").await.text(), "admin users");
assert_eq!(client.get("/admin/nope").await.text(), "admin: not found");
assert_eq!(client.get("/tenants/acme").await.text(), "tenant acme");
assert_eq!(client.post("/webhook", "x").await.text(), "POST");
# }
```

For an inline child router, `app.nest_with("/api", |api| { ... })` is
equivalent to building a separate `Router` and calling `app.nest("/api", api)`.
`set_state` and `set_error_handler` configure a router in place, and
`req.require_state::<T>()` turns missing state into the standard internal 500.
See the [composition guide](docs/composition.md) for the isolation rules and
when to use `merge` instead.

**Built-in middleware** — one line each (gzip compression behind the
optional `compression` feature; everything else dependency-free):

```rust
# use std::time::Duration;
# #[tokio::main]
# async fn main() {
# let mut app = desirable::Router::new();
app.with(desirable::RequestId);                  // X-Request-Id on every response
app.with(desirable::Logger);                    // GET /users → 200 3ms (tracing)
app.with(desirable::Cors::new());               // CORS, builder-configurable
app.with(desirable::Timeout::new(Duration::from_secs(30)));   // → 408
app.with(desirable::BodyLimit::new(1024 * 1024));             // → 413
app.with(desirable::ConcurrencyLimit::new(32).except("/health")); // → 503 + Retry-After
app.with(desirable::RateLimit::per_second(100)
    .except("/health")
    .except("/api/pay/alipay/notify"));                      // → 429 + Retry-After + X-RateLimit-*
// feature = "compression":
# #[cfg(feature = "compression")]
app.with(desirable::Compression::new());          // gzip eligible responses
# }
```

`Router::with` is **router-wide**: it applies to routes registered before
*and* after the call, plus the 404 and 405 fallbacks — registration order
never bypasses it. Through `Router::merge`, a child router's middleware stays
scoped to the child's routes while the parent's middleware wraps everything.
To scope middleware around a block of registrations explicitly, use
`Router::scope(middleware, |r| { ... })`; routes added before or after the
closure are not wrapped. The 404/405 handlers
have ergonomic setters: `app.fallback(handler)` and
`app.method_not_allowed(handler)`.

```rust
# use desirable::{Request, Router, test::TestClient};
# struct Auth;
# #[async_trait::async_trait]
# impl desirable::Middleware for Auth {
#   async fn handle(&self, req: Request, next: desirable::Next<'_>) -> desirable::Result {
#     next.run(req).await
#   }
# }
let mut app = Router::new();
app.get("/", |_| async { "home" });
app.scope(Auth, |api| {
    api.get("/api/users", |_| async { "users" });
    api.post("/api/orders", |_| async { "created" });
});
# let _ = TestClient::new(app);
```

`RateLimit` and `ConcurrencyLimit` support path exemptions and per-path
policies without splitting routers. `except` / `skip_paths` match literal,
`:param` and `*` patterns (including a wildcard in the middle such as
`/api/pay/*/notify`); `RateLimit::for_path` and `Router::rate_limit_for`
select a different bucket for matching paths (buckets are namespaced per
override pattern). `RateLimit::on_store_error` picks the shared-store failure
policy (`Reject` 503 by default, `Allow`, or `MemoryFallback`); rejected `429`
responses carry `Retry-After`, `X-RateLimit-Limit`, `X-RateLimit-Remaining: 0`
and `X-RateLimit-Reset`.

Body limits and timeouts combine conservatively: when several `BodyLimit` or
`Timeout` middleware wrap a route, the smallest limit / shortest deadline
wins, so an outer `with(...)` cannot be bypassed by an inner
`scope(...)`. To allow a larger body or longer deadline for specific
paths without splitting routers, declare per-path overrides on the router
(or on the outer middleware instance with `for_path`):

```rust
# use desirable::{BodyLimit, Request, Router, Timeout};
use std::time::Duration;

let mut app = Router::new();
app.with(BodyLimit::new(1024 * 1024));            // 1 MiB for JSON routes
app.with(Timeout::new(Duration::from_secs(30)));  // 30 s default
app.body_limit_for("/uploads/*", 500 * 1024 * 1024);
app.timeout_for("/uploads/*", Duration::from_secs(300));
app.put("/uploads/:key", |mut req: Request| async move {
    let written = req.save_body_to("/tmp/upload.bin").await?;
    Ok::<_, desirable::Error>(format!("{written} bytes"))
});
# let _ = app;
```

Patterns are relative to the router (its `prefix` is applied automatically;
inside `nest` they match the child's route paths) and support literal
segments, `:name`, and `*` wildcards anywhere in the pattern (including the
middle, such as `/api/pay/*/notify`). More specific patterns win.

Middleware rejections (`BodyLimit` 413, `Timeout` 408, `Csrf` 403,
`RateLimit` 429/503, `ConcurrencyLimit` 503) render through the active error
renderer — `Router::error_handler` or `set_error_handler` — when one is
installed, keeping status-specific headers such as `Retry-After`, `Cache-Control`
and `Set-Cookie`. Without a custom renderer they stay the fixed plain-text
responses.

**Protect a slow dependency**

Suppose a report service has eight workers. Both preview and export call it.
Give those routes one shared limit and keep health checks available when all
eight workers are busy.

```rust
use desirable::{ConcurrencyLimit, Health, Router};
use std::time::Duration;

let workers = ConcurrencyLimit::new(8).retry_after(Duration::from_secs(2));
let mut reports = Router::new();
reports.with(workers);
reports.get("/preview", |_| async { "preview" });
reports.post("/export", |_| async { "export" });

let mut app = Router::new();
app.get("/health", Health::live());
app.nest("/reports", reports);
```

The ninth simultaneous request gets **503 Service Unavailable** immediately,
with `Retry-After: 2` and `Cache-Control: no-store`. The default hint is one
second. Clone the limit to share slots across sibling routers. Create a new
limit for a different resource. Each installation takes one slot, so avoid
installing the same pool on both a parent and its child.

The first middleware registered runs first. Put `ConcurrencyLimit` before
`RateLimit` to avoid spending rate quota on overload rejections. Reverse
them to charge every attempt. An outer `Timeout` cancels downstream work
and frees its slot. Put logging and request IDs outside the limit to include
rejected requests.

A slot covers the downstream future through response creation by default.
For SSE or download routes that should hold a slot while their body is active,
use `ConcurrencyLimit::new(n).hold_for_streaming_body()` inside a separate
`Router::scope`. The slot moves into the streaming body and is released on end,
error, reset or drop; `HEAD`, bodyless statuses, upgrades and full responses
still release at handoff. Keep health checks and ordinary handlers in their own
pool. A limiter outside `Compression` wraps the encoded stream. Holding a
WebSocket open or running a detached task still needs separate controls. See
the [deployment guide](docs/deployment.md#bound-work-at-every-layer) for a
bounded SSE example.

**Response compression**

Dynamic gzip and precompressed files honor `Accept-Encoding` weights across
multiple fields. An explicit refusal such as `gzip;q=0` overrides `*`.
Duplicate entries use the lowest weight. Invalid weights count as zero.
Static files prefer the highest accepted available encoding, with Brotli
winning ties. An explicitly higher `identity` weight favors plain content.
Missing or empty fields and requests with no usable coding fall back to
plain content. The framework does not automatically return 406.

`Compression` gzips buffered **and** streamed responses (streams go out
chunked, without `Content-Length`), adds `Vary: Accept-Encoding`, never
touches `206` or `text/event-stream`, and weakens a strong `ETag` on encoded
responses. Keep streamed responses byte-exact with
`Compression::builder().streaming(false).build()`.

**Typed state** — share DB pools and config without generics. States resolve
by type: `with_state` calls with different types coexist, same-type calls
replace, `merge` carries the target's types (the parent wins on a conflict),
and a `nest`ed app sees the parent's types with its own value winning for the
same type:

```rust
# use desirable::{Request, Router};
# struct DbPool;
# impl DbPool {
#     fn new() -> Self {
#         Self
#     }
# }
# struct Config {
#     name: &'static str,
# }
# #[tokio::main]
# async fn main() {
let mut app = Router::new()
    .with_state(DbPool::new())
    .with_state(Config { name: "demo" });
# #[allow(dead_code)]
# async fn handler(req: Request) -> desirable::Result {
// in handlers (`state::<T>()` returns `Option<Arc<T>>`):
let db = req
    .state::<DbPool>()
    .ok_or_else(|| desirable::error_msg("missing DbPool state"))?;
let name = req.state::<Config>().map(|config| config.name).unwrap_or("?");
# let _ = (db, name);
# Ok("ok".into())
# }
# app.get("/", handler);
# let server = desirable::test::TestServer::spawn(app).await;
# assert_eq!(server.get("/").await.text(), "ok");
# server.shutdown().await.unwrap();
# }
```

Use `ServeOptions::new().cache_control("no-cache").strong_etag(true)` with
`ServeFile::with_options` or `ServeDir::with_options` to share a policy.
Directory indexes, fallback files and per-path overrides remain local.

**Static files & SPA hosting** — `ServeFile` / `ServeDir` with extension-based `Content-Type` (including `.webmanifest`, `.avif`, `.map`, `.csv`, `.md`, …), directory `index.html` fallback, path-traversal protection (with public `resolve_within` for custom endpoints), conditional requests (`ETag`, `Last-Modified`, `304`), streaming responses with exact `Content-Length`, precompressed `.gz`/`.br` sibling serving, and `Cache-Control` configuration. `ServeDir::fallback("index.html")` plus `Router::fallback` serves a SPA directly:

```rust
# use std::path::PathBuf;
# use desirable::{Router, ServeDir, test::TestServer};
# #[tokio::main]
# async fn main() {
# let root = std::env::temp_dir().join(format!("desirable-readme-static-{}", std::process::id()));
# std::fs::create_dir_all(root.join("dist/assets")).unwrap();
# std::fs::write(root.join("dist/assets/app.js"), b"console.log(1)").unwrap();
# std::fs::write(root.join("dist/index.html"), b"<h1>app</h1>").unwrap();
# std::env::set_current_dir(&root).unwrap();
# let mut app = Router::new();
let dist = PathBuf::from("dist");
app.get("/assets/*file",
    desirable::ServeDir::new(dist.join("assets"))
        .cache_control("public, max-age=31536000, immutable"));
app.get("/static/*file",
    desirable::ServeDir::new(dist.clone())
        .precompressed(true)
        .cache_control("no-cache")
        .cache_control_for("assets/*", "public, max-age=31536000, immutable"));
// All unmatched paths resolve from dist; missing files serve index.html.
app.fallback(
    desirable::ServeDir::new(dist)
        .fallback("index.html")
        .cache_control("no-cache")
        .cache_control_for("index.html", "no-cache, no-store, must-revalidate"),
);
# let server = TestServer::spawn(app).await;
# assert_eq!(server.get("/assets/app.js").await.text(), "console.log(1)");
# assert_eq!(server.get("/nope").await.text(), "<h1>app</h1>");
# server.shutdown().await.unwrap();
# let _ = std::fs::remove_dir_all(&root);
# }
```

`ServeDir::cache_control_for(pattern, value)` matches the **actual served
relative path** — SPA fallback serving `index.html` uses the `index.html`
rule, directory indexes use `docs/index.html` rules, and precompressed
siblings use the logical `.js`/`.css` path. Exact patterns beat wildcards;
more literal characters win among wildcards; ties go to the later rule.
`immutable_assets()` is the common `assets/*` immutable-forever shortcut.
Fallback `ServeDir`s under a prefixed router resolve relative to that prefix
(`Router::new().prefix("/app").fallback(...)` maps `/app/x` to `<dist>/x`).

**File validators and downloads** — use `ServeDir::index_file("home.html")`
to select a directory index independently of the SPA fallback. Static
responses advertise byte ranges. For `If-Match` with explicit tags, enable
`strong_etag(true)`. The wildcard also matches weakly tagged files.
`If-Unmodified-Since` applies when `If-Match` is absent. A failed precondition
returns 412 before range processing. The optional `mime-guess` feature
extends the built-in extension table without changing existing MIME types.

Stream owned Tokio readers with `Body::from_reader` or `Response::from_reader`.
For attachments, supply the suggested name separately from the data source.

```rust
use desirable::{Response, Router};

let mut app = Router::new();
app.get("/report", |_| async {
    let reader = std::io::Cursor::new(b"month,total\n01,42\n");
    Response::download(reader, "月报 01.csv")
});
```

**Streaming bodies & SSE** — buffered or streamed, one body type. `Sse`
wraps `Body::channel` with the standard `text/event-stream` / `no-cache` /
`X-Accel-Buffering: no` headers, newline-safe `data:` framing, heartbeats,
and shutdown detection. `send_data`/`heartbeat` return `false` once the
client disconnected (the response body was dropped) or shutdown began, so a
producer loop can simply `break`:

```rust
# #[tokio::main]
# async fn main() {
use desirable::{Request, Sse};
# let mut app = desirable::Router::new();
app.get("/events", |req: Request| async move {
    let (sse, response) = Sse::new(&req, 16);
    tokio::spawn(async move {
        for i in 0.. {
            if !sse.send_data(format!("tick {i}")).await {
                break; // client went away or server is shutting down
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                _ = sse.cancelled() => break,
            }
        }
    });
    Ok::<_, desirable::Error>(response)
});
// Raw/channel bodies: desirable::Response::event_stream(body)
# let _ = app;
# }
```

**Resumable SSE** — share a topic between the producer and subscribers.
Keep a separate topic per authorized audience. Numeric IDs start at one
and reset on process restart. A reconnect with a valid `Last-Event-ID`
gets newer retained frames, then live updates. Missing or malformed IDs
start live. Clients falling behind the broadcast queue are disconnected.
For lossless recovery beyond the retained window, use durable storage.

```rust
use desirable::{Request, Router, Sse, SseReplay};
use std::time::Duration;

let changes = SseReplay::new(128).heartbeat_interval(Duration::from_secs(15));
let topic = changes.clone();
let mut app = Router::new();
app.get("/changes", move |req: Request| {
    let topic = topic.clone();
    async move { topic.subscribe(&req) }
});
let id = changes.publish_event("status", "ready");
assert_eq!(id, 1);
```

For a single connection, `Sse::new_with_heartbeat(&req, 16, interval)`
emits comments while idle. Use `send_event_with_id` for application IDs.
Comments never advance the replay cursor.

**File uploads & request streaming** — consume request bodies chunk by chunk
(or stream them straight to disk) without buffering, and parse
`multipart/form-data` (feature `multipart`) with fields streamed through —
the body limit still applies, aborting oversized uploads with `413`:

```rust
# #[cfg(feature = "multipart")]
# mod uploads_demo {
# use desirable::{Request, Response, Router};
# use tokio::io::AsyncWriteExt as _;
# #[tokio::main]
# async fn main() -> desirable::Result<()> {
# let mut app = Router::new();
// features = ["multipart"]
app.post("/upload", |mut req: Request| async move {
    let mut mp = req.multipart()?;
    while let Some(mut field) = mp.next_field().await? {
        if field.file_name().is_some() {
            // Use a server-controlled destination, never the client filename.
            let path = std::env::temp_dir().join("desirable-upload.bin");
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .await?;
            while let Some(chunk) = field.chunk().await? {
                file.write_all(&chunk).await?;
            }
        }
    }
    Ok::<_, desirable::Error>(Response::builder().text("uploaded")?)
});
# async fn handler(mut req: Request) -> desirable::Result<()> {
// raw body streaming, any content type:
let written = req.save_body_to("/tmp/upload.bin").await?;   // bytes on disk
let stream = req.body_stream();                             // chunk stream
# let _ = (written, stream);
# Ok(())
# }
# Ok(())
# }
# }
# fn main() {}
```

`MultipartField` exposes `name()`, `file_name()`, `content_type()` (as
`Option<&str>`), `headers()`, `bytes()`, `text()`, `chunk()`; errors convert
into `desirable::Error::Multipart` or `Error::BodyTooLarge`, so
`field.bytes().await?` and `field.chunk().await?` work directly in handlers
returning `desirable::Result`. A body-limit failure surfaced while reading a
field maps to `413`; other malformed multipart data maps to `400`.

For raw bodies that are not multipart, `req.bytes().await?` returns the raw
bytes as `Bytes` (honoring the body limit); `req.json().await?` parses JSON.

`save_body_to` commits through a temporary file in the destination directory.
An existing destination remains unchanged when the body fails, exceeds its
limit, or the handler is cancelled. Streaming reads that exceed the body limit
drain a bounded suffix before returning `413`, so clients that already sent the
body can reuse the HTTP/1.1 connection.

**WebSocket** (feature `websocket`) — handshake, upgrade, and connection
wrapper handled by the framework. `Router::websocket_with(path, limits,
handler)` caps message, frame, and write-buffer sizes through
`WebSocketLimits` (defaults match tungstenite: 64 MiB messages, 16 MiB
frames); an oversized message is answered with a `1009` close frame before
`recv` returns the error. `app.websocket(path, handler)` uses the defaults.
Both helpers register GET for HTTP/1.1 and extended CONNECT for HTTP/2.
The latter requires a client and any intervening proxy to support RFC 8441.
Call `let (mut tx, mut rx) = conn.split();` for concurrent sending and
receiving. Keep both tasks within the callback to include them in draining.

Use `Router::websocket_with_options` for production connection controls.
`WebSocketOptions` adds heartbeat Ping, idle timeout, connection metrics and
graceful shutdown policy, plus optional send timeouts and subprotocol
negotiation. Heartbeats run while the receive side is polled.
Listener drain sends `1001 Going Away` by default. Use
`close_on_shutdown(false)` when the callback needs to send its own close code.
`conn.context()` exposes the connection ID, request ID, client IP, readiness
and drain tokens, and the negotiated subprotocol. It also preserves the
mount-relative handshake path, query, headers, route parameters, nested-router
state and explicitly captured request extensions. Use
`WebSocketOptions::capture_extension::<T>()` to carry a cloneable value inserted
by authentication or other middleware into the socket callback, then read it
with `conn.context().extension::<T>()`. Captured values are snapshots. Cleanup
or persistence owned by request middleware does not continue after the
upgrade. Configure
`subprotocols(["chat.v2", "chat.v1"])` in server-preference order. A
configured list rejects handshakes that offer no supported protocol.
`send_timeout` bounds each write, including queue admission and the dedicated
writer, and wakes a blocked receiver when a slow peer exhausts the timeout. It
is disabled by default. Cloned
`WebSocketSender` values share one connection for multi-task producers.
Each connection has a bounded outbound queue, 64 messages by default, and a
dedicated writer task. `try_send` and `try_send_text` enqueue without waiting
and return `WebSocketTrySendError::Full(message)` when a peer falls behind, so
room broadcasts can drop or replace messages for one slow client without
blocking the others. Close frames stay behind already queued data and reject
new data after close starts.
`WebSocketMetrics` continues after HTTP response accounting ends and renders
Prometheus counters for active connections, messages, bytes, duration, close
reasons, send timeouts and full-queue rejections. `TestServer::websocket` and
`TestServer::websocket_h2` provide HTTP/1.1 and extended-CONNECT test clients.

```rust
# #[cfg(feature = "websocket")]
# mod websocket_demo {
# #[tokio::main]
# async fn main() {
// features = ["websocket"]
use desirable::{Router, WebSocketConn};
use desirable::websocket::Message;

let mut app = Router::new();
app.websocket("/ws", |mut conn: WebSocketConn| async move {
    while let Some(Ok(Message::Text(text))) = conn.recv().await {
        conn.send_text(text.to_string()).await.unwrap(); // echo
    }
});
# }
# }
# fn main() {}
```

```rust
# #[cfg(feature = "websocket")]
# mod websocket_lifecycle_demo {
# #[tokio::main]
# async fn main() {
use std::time::Duration;

use desirable::websocket::{Message, WebSocketOptions};
use desirable::{Router, WebSocketConn, WebSocketMetrics};

let websocket_metrics = WebSocketMetrics::new();
let mut app = Router::new();
app.websocket_with_options(
    "/ws",
    WebSocketOptions::new()
        .heartbeat_interval(Duration::from_secs(15))
        .idle_timeout(Duration::from_secs(45))
        .send_timeout(Duration::from_secs(10))
        .outbound_queue_capacity(64)
        .metrics(websocket_metrics.clone()),
    |mut conn: WebSocketConn| async move {
        while let Some(Ok(Message::Text(text))) = conn.recv().await {
            if conn.send_text(text.to_string()).await.is_err() {
                break;
            }
        }
    },
);
# }
# }
# fn main() {}
```

**TLS + HTTP/2** (feature `tls`) — rustls-based, ALPN negotiates h2/h1:

```rust,no_run
# #[cfg(feature = "tls")]
# mod tls_demo {
# use std::sync::Arc;
# use desirable::Router;
# #[tokio::main]
# async fn main() -> desirable::Result<()> {
# let app = Router::new();
# let cert_pem: Vec<u8> = Vec::new();
# let key_pem: Vec<u8> = Vec::new();
let config = desirable::tls::server_config_from_pem(&cert_pem, &key_pem)?;
desirable::Server::try_bind("0.0.0.0:443")?
    .tls_config(Arc::new(config))
    .run(app)
    .await?;
# Ok(())
# }
# }
# fn main() {}
```

**Sessions** — one line to enable; handlers mutate `req.session()` and the
`Set-Cookie` header is emitted automatically on changes or configured renewal
(`session.destroy()` emits a deletion cookie for logout).
Cookies are HMAC-SHA256 signed (tamper-proof), configurable via
`SessionConfig::new(key).secure(true).max_age_secs(86400)`:

```rust
# use desirable::{Request, Router, SessionConfig, SessionLayer, SessionManager};
# #[tokio::main]
# async fn main() {
# let mut app = Router::new();
# let config = SessionConfig::new(b"your-32-byte-secret-key-here!!!!");
app.with(SessionLayer::new(SessionManager::new(config)));

app.post("/login", |req: Request| async move {
    req.session().insert("user_id", 42)?;
    Ok::<_, desirable::Error>(desirable::Response::builder().text("logged in")?)
});
# }
```

**Server-side sessions** — install a `SessionStore` and the cookie carries
only the signed session ID while data lives server-side. That enables real
revocation (destroy deletes the stored entry, so stolen cookies die
immediately instead of surviving to `max_age`), unbounded session size, and
(with the built-in in-memory store) invalidation on restart. Implement
`SessionStore` for in-process or remote storage. `SessionLayer` fails closed
on load, save, refresh and revocation errors with a generic `503`. A load
error runs no handler, save and refresh errors discard its response, and
failed revocation sends no false success cookie:

```rust
# use desirable::SessionConfig;
# fn main() {
# let config = SessionConfig::new(b"your-32-byte-secret-key-here!!!!");
use desirable::{MemorySessionStore, SessionManager};

let manager = SessionManager::new(config).with_store(MemorySessionStore::new());
# let _ = manager;
# }
```

**Session lifetime** — keep an absolute limit from creation and select one
rolling policy. The last rolling builder wins. A sliding window of 30 minutes
renews on the first request at or after 15 minutes. For an exact inactivity
limit, use `idle_timeout_secs(1800)` instead. That refreshes on every
successful request carrying a live session. Neither policy changes the
creation timestamp. With `max_age_secs = None`, the browser cookie stays
session-only and the server still enforces the rolling window.

```rust
# use desirable::{MemorySessionStore, SessionConfig, SessionManager};
# #[tokio::main]
# async fn main() {
use std::time::Duration;
# let key = b"your-32-byte-secret-key-here!!!!";
let config = SessionConfig::new(key)
    .cookie_name("__Host-session")
    .secure(true)
    .max_age_secs(8 * 3600);
let manager = SessionManager::try_new(config).unwrap()
    .sliding_expiration_secs(1800)
    .with_store(MemorySessionStore::new()
        .with_sweep_interval(Duration::from_secs(60)));
# let _ = manager;
# }
```

Configure the optional sweeper inside a Tokio runtime. Expired entries are
rejected on load even without it. Custom stores need atomic `refresh` for
read-only renewals. See the [Redis store guide](docs/redis-stores.md) for
session TTLs, revocation and shared rate limits.

**Trusted proxies** — behind nginx/ALB, declare which peers may set `X-Forwarded-For`; the rightmost non-trusted address becomes `req.client_ip()` (also the rate-limit key). Off by default — a direct client's spoofed header is ignored:

```rust,no_run
# use desirable::{Request, Router};
# #[tokio::main]
# async fn main() -> desirable::Result<()> {
# let app = Router::new();
desirable::Server::try_bind("0.0.0.0:3000")?
    .trusted_proxies(["10.0.0.0/8", "172.17.0.1"])
    .run(app)
    .await?;
# Ok(())
# }
# fn handler(req: Request) -> Option<std::net::IpAddr> {
// in handlers:
let ip = req.client_ip();
# ip
# }
```

`req.scheme()` and `req.host()` honor `X-Forwarded-Proto` / `X-Forwarded-Host`
(leftmost value) only when the immediate peer is a trusted proxy; otherwise
they fall back to the absolute-form URI scheme / the `Host` header / the URI
authority. `req.bearer_token()` and `req.basic_auth()` parse the
`Authorization` header (parsing only — policy stays in your middleware).
`req.query::<T>()` returns `Option<T>`; when query parameters are mandatory,
`req.query_required::<T>()` rejects a missing query with `400 Bad Request`.
`req.bytes().await?` reads the raw request body (honoring `BodyLimit`).

**Request validation** (unreleased) — implement `Validate` once and reuse
the rules across inputs. Each helper decodes once and returns the original
typed value on success. Use `Validation` to report multiple fields at once.

```rust
use desirable::{Request, RequireContentType, Response, Result, Router, Validate, Validation};

#[derive(serde::Deserialize)]
struct Booking {
    #[serde(default)]
    name: String,
    start: u32,
    end: u32,
}

impl Validate for Booking {
    fn validate(&self) -> Result<()> {
        Validation::new()
            .required("name", &self.name)
            .length("name", &self.name, 2..=40)
            .range("start", self.start, 0..24)
            .range("end", self.end, 1..=24)
            .check("end", self.end > self.start, "after_start", "end must follow start")
            .finish()
    }
}

async fn book(mut req: Request) -> Result {
    let booking: Booking = req.validated_json().await?;
    Ok(format!("duration={}", booking.end - booking.start).into())
}

# #[tokio::main]
# async fn main() {
let mut app = Router::new().error_handler(|err| {
    Response::json(err.status(), serde_json::json!({
        "message": err.public_message(),
        "errors": err.validation_errors(),
    }))
});
app.scope(RequireContentType::json(), |api| {
    api.post("/bookings", book);
});
# let client = desirable::test::TestClient::new(app);
# let headers = [("content-type", "application/json")];
# let res = client.request_with("POST", "/bookings", &headers, Some(r#"{"name":"東京","start":3,"end":6}"#.into())).await;
# assert_eq!(res.text(), "duration=3");
# let res = client.request_with("POST", "/bookings", &headers, Some(r#"{"start":6,"end":3}"#.into())).await;
# assert_eq!(res.status(), 422);
# let body = res.json::<serde_json::Value>();
# assert_eq!(body["errors"][0]["code"], "required");
# assert_eq!(body["errors"][1]["code"], "after_start");
# }
```

The example returns 422 with one error per invalid field in rule order.
`required` rejects blank strings. `length` counts Unicode scalar values.
`#[serde(default)]` lets a missing name reach the rule as an empty string.
Missing required Serde fields and malformed inputs still return 400.
Body limits still return 413.

The default response for a failed batch is `validation failed`. To stop at
one failure, return `Err(Error::validation("end", "end must follow start"))`.
Its public message is returned verbatim. Both forms expose `field`, `code`
and `message` to custom renderers. Keep rejected values out of messages.

Use `req.validated_form::<Booking>().await?` or
`req.validated_query::<Booking>()?` for other inputs.
`req.validated_optional_query::<Booking>()?` returns `None` if the query
is absent. For path types implementing `FromStr` and `Validate`, use
`req.validated_param::<Id>("id")?`.

`RequireContentType::json()` accepts `application/json` and application
subtypes such as `application/problem+json`. Use `RequireContentType::form()`
for URL-encoded bodies. Both reject missing, repeated or unsupported types
with 415. Without these layers, parsers retain their permissive behavior.
For custom path, query or header checks, `guard(|req| ...)` takes a
synchronous check returning `desirable::Result<()>`. Use `Router::scope`
to keep the check off unrelated routes and fallbacks.

**Error responses** — the default renderer keeps client error messages
and hides 5xx details. Oversized bodies return 413. The server catches handler
and middleware panics, logs the panic and keeps the connection usable.
Handlers can also return `anyhow::Result` directly. Both `set_error_handler` and `Router::error_handler`
receive the original error, including diagnostics from `anyhow` and caught
panics. Use `public_message()` to build a custom response. It preserves
explicit 4xx messages verbatim, so only put client-facing text in them.
Framework parsing errors get short descriptions and all 5xx messages become
`internal server error`. The application chooses the response format.

```rust
use desirable::{Response, Router};

let api = Router::new().error_handler(|err| {
    Response::builder()
        .status(err.status())
        .json(serde_json::json!({ "error": err.public_message() }))
        .unwrap()
});
```

`Response::json(status, payload)` requires the HTTP status, and
`Response::json_ok(payload)` is the explicit `200 OK` shortcut. `Response::text`
and `Response::status_text` return `text/plain; charset=utf-8`;
`Response::builder().status(status).json(payload)` returns `Result` because
queued headers are validated there.

A common pattern is a single application error enum rendered into a JSON
envelope. `desirable::Error` converts framework failures (bad parameters,
JSON parse errors, body limits, multipart errors) and exposes `status()` and
`public_message()` for client-safe text:

```rust
# use desirable::{Response, Router, http::StatusCode};
# #[derive(Debug, thiserror::Error)]
# enum AppError {
#   #[error(transparent)]
#   Framework(#[from] desirable::Error),
#   #[error("email already taken")]
#   Conflict,
# }
impl From<AppError> for desirable::Error {
  fn from(err: AppError) -> Self {
    match err {
      AppError::Framework(err) => err,
      AppError::Conflict => desirable::Error::with_status(StatusCode::CONFLICT, "email already taken"),
    }
  }
}

let api = Router::new().error_handler(|err| {
  Response::json(
    err.status(),
    serde_json::json!({
      "code": err.status().as_u16(),
      "message": err.public_message(),
      "data": null,
    }),
  )
});
# let _ = api;
# let _ = AppError::Conflict;
```

Use the same idea for 404/405 fallbacks when the API should answer JSON:
`app.fallback(|_| async { Response::json(StatusCode::NOT_FOUND, serde_json::json!({ "code": 404, "message": "not found", "data": null })) })`
(and `app.method_not_allowed(...)` for 405; read `AllowedMethods` from request
extensions if the `Allow` header is needed).

Raise a domain error with `Error::with_status`. The default renderer and the
custom JSON example above both preserve the conflict message.

```rust
# use desirable::http::StatusCode;
# use desirable::{Error, Router, test::TestServer};
# #[tokio::main]
# async fn main() {
let mut app = Router::new();
app.post("/users", |_| async {
    Err::<&'static str, Error>(Error::with_status(StatusCode::CONFLICT, "email taken"))
});
// The default renderer returns 409 with the text "email taken".
# let server = TestServer::spawn(app).await;
# let res = server.post("/users", "{}").await;
# assert_eq!(res.status(), StatusCode::CONFLICT);
# assert_eq!(res.text(), "email taken");
# server.shutdown().await.unwrap();
# }
```

**Safe by default** — request bodies are capped at 2 MiB (`413` beyond), so one huge upload can't exhaust memory. Raise or lower it per server (`server.body_limit(16 * 1024 * 1024)`, `server.no_body_limit()`) or per route with the `BodyLimit` middleware, which overrides the server default; use `app.body_limit_for("/uploads/*", bytes)` (or `BodyLimit::for_path`) for path-specific allowances. Optionally cap concurrent connections (`server.max_connections(10_000)` — overflow is closed fail-fast). Every request is also wrapped in a `tracing` span carrying `http.method`/`http.path`/`http.request_id`, so handler logs are auto-correlated.

**Browser policies** — use an exact origin list for credentialed CORS,
or `allow_origin_if` with an explicit scheme and domain boundary. Dynamic
policies vary responses by Origin. CORS controls browser access to the
response. Configure CSRF separately on the routes that change state.

```rust
use desirable::{Cors, Csrf, Router, SecurityHeaders};
let mut app = Router::new();
app.with(SecurityHeaders::new()
    .permissions_policy("camera=(), microphone=()")
    .cross_origin_opener_policy("same-origin")
    .cross_origin_embedder_policy("require-corp")
    .cross_origin_resource_policy("same-site"));
app.with(Cors::new()
    .allow_origins(["https://app.example.org", "https://admin.example.org"])
    .allow_credentials(true)
    .allow_headers("Content-Type, X-App-CSRF"));
app.with(Csrf::new().secure(true).header_name("X-App-CSRF")
    .exempt_path("/webhooks/payment"));
```

An exemption matches the exact path visible to this router, ignoring the
query. Authenticate webhook requests independently. For a same-origin
browser application, `Csrf::new().verify_origin("https://app.example.org")`
replaces token checking. Unsafe requests need the exact Origin or, if
absent, `Sec-Fetch-Site: same-origin`. Conflicting or duplicate evidence
is rejected. This mode issues no token and rejects unsafe clients that
supply neither signal. Use the externally visible origin without a trailing
slash. Only opt in to isolation headers after testing embeds and popups.

**Security** — CSRF protection (double-submit cookie, constant-time token
compare), hardening headers, and session-fixation defense, all one line each:

```rust
# use desirable::{Request, Router};
# #[tokio::main]
# async fn main() {
# let mut app = Router::new();
use desirable::{Csrf, SecurityHeaders};

app.with(Csrf::new().secure(true));   // X-CSRF-Token checked on POST/PUT/PATCH/DELETE
app.with(
    SecurityHeaders::new()
        .nosniff()
        .frame_options_deny()
        .referrer_policy("strict-origin-when-cross-origin")
        .hsts(31_536_000)                          // HTTPS-only deployments
        .content_security_policy("default-src 'self'"),
);
# }
# async fn handler(req: Request) {
// Session fixation: rotate the ID at login — in store mode the pre-login
// session is revoked server-side automatically.
req.session().regenerate_id();
# }
```

**Background cleanup** — `req.spawn_tracked` returns a Tokio join handle.
An accepted job survives the request and counts toward graceful shutdown.
For example, keep one cleanup slot per cache and reject overlapping sweeps.

```rust
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use desirable::{Request, Response, Result, SpawnError, error_msg};
use tokio::sync::{Mutex, Semaphore};

struct Cache {
    entries: Mutex<HashMap<String, Instant>>,
    sweep: Arc<Semaphore>, // Initialize with Semaphore::new(1).
}

async fn cleanup(req: Request) -> Result {
    let cache = req.state::<Cache>().ok_or_else(|| error_msg("cache unavailable"))?;
    let Ok(slot) = cache.sweep.clone().try_acquire_owned() else {
        return Ok(Response::status_text(
            desirable::http::StatusCode::CONFLICT,
            "cleanup already running",
        ));
    };
    let stop = req.shutdown().ok_or(SpawnError::NoServer)?;
    let job = req.spawn_tracked(async move {
        let _slot = slot;
        tokio::select! {
            _ = stop.cancelled() => {}
            mut entries = cache.entries.lock() => {
                let now = Instant::now();
                entries.retain(|_, expires| *expires > now);
            }
        }
    })?;
    drop(job); // Release caller ownership while the listener continues tracking.
    Ok(Response::status_text(
        desirable::http::StatusCode::ACCEPTED,
        "accepted",
    ))
}
```

Use `TestServer` for lifecycle tests. In-memory `TestClient` and manual
requests without a listener return `SpawnError::NoServer`. Admission stays
open during the notice. At drain start, new jobs return `SpawnError::Draining`
(503 via `?`). The deadline stops waiting without aborting jobs. Keep the
handle to abort or observe task failure. Runtime exit can still interrupt
work. Use a durable queue for jobs that must survive process restarts.

**Graceful shutdown** — Ctrl+C, SIGTERM or `Server::shutdown_token()` start
shutdown. Readiness flips immediately. After any drain notice, the listener
stops accepting work and `req.shutdown()` signals handlers and tracked tasks.
Connections and tracked tasks share the drain timeout (10 seconds by default).

```rust,no_run
# use desirable::{Request, Router, Server};
# async fn wait_for_event() -> &'static str {
#     "event"
# }
# #[tokio::main]
# async fn main() -> desirable::Result<()> {
# let app = Router::new();
# let server = Server::try_bind("127.0.0.1:0")?;
# let my_signal = std::future::pending::<()>();
server.run(app).await?;                    // graceful on Ctrl+C / SIGTERM
# let app = Router::new();
server.run_with_shutdown(app, my_signal).await?;   // programmable
let token = server.shutdown_token();       // cancel to trigger shutdown
# let _ = token;
# Ok(())
# }
# async fn long_poll(req: Request) -> desirable::Result {
// In a long-poll handler:
let shutdown = req.shutdown().expect("served by Server");
tokio::select! {
    _ = shutdown.cancelled() => return Ok(desirable::Response::builder().text("")?),
    event = wait_for_event() => return Ok(desirable::Response::body(event)?),
}
# Ok("".into())
# }
```

For orchestrators, `Health::live()` is a liveness endpoint (`200 ok`,
always) and `Health::ready()` a readiness endpoint (`200 ok`, then
`503 shutting down`; both send `Cache-Control: no-store`). They intentionally
return plain text; if your API requires a JSON envelope, write small custom
handlers that read `req.is_ready()` and return `Response::json(desirable::http::StatusCode::SERVICE_UNAVAILABLE, ...)`.
`Server::drain_notice(duration)` keeps the server accepting and serving for
that window after the shutdown trigger fires — long enough for probes to see
`503` and load balancers to stop routing — while `Request::is_ready()` already
reports `false`; then the listener closes and the remaining requests drain.
Without a notice, readiness flips with the drain.

Connection errors are classified: expected client disconnects
(`IncompleteMessage`, closed/reset/broken-pipe, client timeouts) log at
`debug`; drain-phase disconnects log at `debug` (never `error`); genuine
protocol/response failures log at `warn`. Install
`Server::on_connection_error(|err, phase| ...)` to observe every error for
metrics/custom logging.

**Server capabilities** — Unix domain sockets, pre-bound listeners (systemd
socket activation, multi-listener deployments with a shared shutdown), and
slow-client protection:

```rust,no_run
# use std::time::Duration;
# use desirable::{Router, Server};
# #[tokio::main]
# async fn main() -> desirable::Result<()> {
# let app = Router::new();
# #[cfg(unix)]
desirable::Server::bind_unix("/tmp/app.sock")           // UDS instead of TCP
    .http1_header_read_timeout(Duration::from_secs(10)) // slow-loris guard
    .max_connections(10_000)                            // fail-fast cap
    .run(app).await?;
# let app = Router::new();
# let server = Server::try_bind("127.0.0.1:0")?;
# let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
server.run_tcp_listener(app, listener).await?;          // pre-bound listener
# Ok(())
# }
```

`bind_unix` replaces a stale socket, but preserves active sockets, regular
files, directories, and symlinks. On shutdown it removes the socket only if
the path still refers to the socket that server created.

Protocol knobs on `Server`: `http1_keep_alive(false)` closes HTTP/1
connections after one response; `http2_keep_alive(interval, timeout)` sends
PINGs while an h2 stream is open and the connection is quiet (dead-peer
detection during long requests); `http2_max_concurrent_streams(n)` caps
concurrent streams per connection. Unset, hyper's defaults apply.

**Structured access logs**

Use `Logger::structured()` to record the status after error rendering and
middleware rewrites. The existing `Logger` retains its formatted output.
Install a tracing subscriber in your application to choose the output format.

```rust
use desirable::{ConcurrencyLimit, Logger, Router, TraceContext};

let mut app = Router::new();
app.with(TraceContext)
    .with(Logger::structured())
    .with(ConcurrencyLimit::new(8));
app.get("/items/:id", |_| async { "item" });
```

A GET for `/items/42?debug=yes` can produce this INFO event on
`desirable::access`. The same middleware records a 503 when all slots are busy.

```text
access method="GET" route="/items/:id" status=200 duration_us=83 outcome="response"
```

Each registration reached emits once. Timing starts at middleware entry and
ends at response handoff, before body streaming or upgraded I/O. A dropped
request has `outcome="cancelled"` and no status. A rendered 500 is a response.

The event has no parent span and omits raw URLs, error text and arbitrary
headers. A preceding `TraceContext` supplies a validated `trace_id` when
present. To include `request_id`, register `RequestId` first and use
`Logger::structured().with_request_id()`. Client-supplied IDs are untrusted.
The separate request span, plain logger and diagnostic events can still
contain raw data. Filter to the access target for a template-only log stream.
`Logger::structured().on_response(|event| { ... })` calls a hook with the
final status, route template and duration without requiring a tracing
subscriber; the hook is shared across clones and runs at response handoff.

Try `cargo run -p example-middleware-tour` from `examples/` to see live events.

**Observability** — every request runs in a `tracing` span that carries
`http.method`, `http.path`, `http.request_id`, and, on completion,
`http.status` + `http.duration_ms` — so one span is the full request record
for structured subscribers. The zero-dependency `Metrics` middleware adds
counters (total, per status class, in-flight, cumulative duration) with a
snapshot API and Prometheus text output:

```rust
# use desirable::Router;
# #[tokio::main]
# async fn main() {
# let mut app = Router::new();
let metrics = desirable::Metrics::new().with_route_metrics();
let store = std::sync::Arc::new(desirable::MemoryRateLimitStore::default());
let limit = desirable::RateLimit::per_second(100).with_store(store.clone());
app.with(metrics.clone())
    .with(desirable::TraceContext)
    .with(limit);
app.get("/metrics", move |_| {
    let metrics = metrics.clone();
    async move { desirable::Response::builder().text(metrics.render_prometheus()) }
});
# }
```

This order records rejected requests too. With `with_route_metrics()`,
`metrics.route_snapshots()` and the Prometheus output group requests by
registered template, including nested prefixes. There are at most 1,024
labels plus `<overflow>`. Duration ends when the response is ready, before
streaming or upgraded IO. Route totals include cancellations and can lag
aggregate arrivals until the request finishes.

You can also install `Metrics`, structured logging or `TraceContext`
through `app.scope(...)`. Scoped observers see the matched template
and the final rendered status for requests that enter their scope.
Unrelated routes and router fallbacks stay outside the scope.

`TraceContext` accepts a single valid version-00 `traceparent`, records
`trace_id` and `parent_span_id` on the request span and echoes the parent
unless the response already provides one. This supports correlation only.
Outbound propagation and child spans belong to the application.
`req.trace_context()` exposes opaque `tracestate` (valid parent required)
and `baggage` values with an 8 KiB limit per family. Treat them as untrusted.

Share the same store across routers in one process. For separate processes,
enable the optional `redis` feature and pass `RedisRateLimitStore::new(connection)`
(or call `RateLimit::with_redis(connection)`); the store uses one atomic Lua
script reading Redis `TIME` per acquisition. Custom adapters implement
`RateLimitStore::acquire` with an atomic refill and debit in their backend.
Store failures stop dispatch with `503` by default; `on_store_error` can
select `Allow` or `MemoryFallback` when quota enforcement is traded for
availability during a backend outage. Use `key_by` after identity
verification to isolate tenants. A missing key falls back to client IP, then
to an anonymous bucket. Keep credentials out of keys.

```rust
# #[cfg(feature = "redis")]
# fn redis_example(connection: redis::aio::ConnectionManager) {
# use desirable::{RateLimit, RedisRateLimitStore};
# use std::sync::Arc;
let limit = RateLimit::new(100, 10.0)
    .with_store(Arc::new(RedisRateLimitStore::new(connection)))
    .except("/health")
    .except("/metrics")
    .on_store_error(desirable::StoreErrorPolicy::MemoryFallback);
# let _ = limit;
# }
```

```rust
use desirable::{MemoryRateLimitStore, RateLimit, Router};
use std::sync::Arc;

#[derive(Clone)]
struct VerifiedTenant(String);

let shared = Arc::new(MemoryRateLimitStore::default());
let build = || {
    let mut app = Router::new();
    // Authentication middleware inserts VerifiedTenant before the limiter.
    app.with(RateLimit::per_second(10).with_store(shared.clone())
        .key_by(|req| Some(req.extensions().get::<VerifiedTenant>()?.0.clone())));
    app
};
let (first, second) = (build(), build());
# let _ = (first, second);
```

**Testing** — `desirable::test` spawns your router on an ephemeral port and
speaks real HTTP to it; zero extra dependencies. `spawn_with` configures the
`Server` before binding, and `request_with` sends headers for auth/cookie
tests. In a real test module the function below carries `#[tokio::test]`:

```rust
# use desirable::http::StatusCode;
# use desirable::{Middleware, Next, Request, Response, Result};
# struct RequireApiKey;
# #[async_trait::async_trait]
# impl Middleware for RequireApiKey {
#     async fn handle(&self, req: Request, next: Next<'_>) -> Result {
#         if req.header("x-api-key").is_some() {
#             next.run(req).await
#         } else {
#             Ok(Response::builder().status(StatusCode::UNAUTHORIZED).text("sign in")?)
#         }
#     }
# }
// `#[tokio::test]` provides this runtime in a test module.
async fn protected_route() {
    let mut app = desirable::Router::new();
    app.with(RequireApiKey)                  // any Middleware
       .get("/api/me", |_| async { "me" });

    let server = desirable::test::TestServer::spawn_with(
        app,
        |s| s.body_limit(64 * 1024),
    )
    .await;

    let res = server.get("/api/me").await;
    assert_eq!(res.status(), desirable::http::StatusCode::UNAUTHORIZED);

    let res = server
        .request_with("GET", "/api/me", &[("x-api-key", "secret")], None)
        .await;
    assert_eq!(res.status(), desirable::http::StatusCode::OK);
    assert_eq!(res.text(), "me");

    server.shutdown().await.unwrap();
}
# #[tokio::main]
# async fn main() {
#     protected_route().await;
# }
```

Two dependency-free test tools: `TestClient::new(router)` is an
in-memory client — no socket, no port, no `await` to set up — that speaks
HTTP/1.1 over an in-process pipe into the same dispatch path `TestServer`
uses. It presents the loopback peer `127.0.0.1` and takes `body_limit(n)`,
`no_body_limit()`, and `trusted_proxies([...])` like the server. Both clients
grow an opt-in cookie jar (`server.cookie_jar()` stores `Set-Cookie` headers
and replays them unless a request carries its own `Cookie` header; `Max-Age`
and `Expires` are honored, and an empty value, non-positive `Max-Age`, or
past `Expires` deletes; `cookie(name)` and `clear_cookies()` inspect it) and
`request_stream(method, path, headers, Body)` for chunked uploads. Both also
provide `put`, `patch`, `delete`, and `head` helpers alongside `get` and
`post`, plus `post_multipart(path, &MultipartBody)` /
`request_multipart(...)` with `desirable::test::MultipartBody` for building
multipart forms (`.text(name, value)`, `.file(name, filename, content_type,
bytes)`) without curl, and `post_form` / `request_form` for urlencoded
callbacks. `TestClient::with_peer(ip)` changes the presented peer address so
distinct-IP rate-limit buckets and `client_ip()` behavior can be tested:

```rust
# use desirable::{Router, test::TestClient};
# #[tokio::main]
# async fn main() {
let mut app = Router::new();
app.get("/hello", |_| async { "hi" });
let client = TestClient::new(app);          // no socket, no port
assert_eq!(client.get("/hello").await.text(), "hi");
# }
```

Router registration and middleware methods — `at`, the verb helpers, `any`,
`websocket`, `with`, `scope`, `fallback`, `method_not_allowed`, `merge`,
and `nest` — return `&mut Self`, so a mutable router chains naturally
(`app.with(Auth).get("/", home).merge(sub).nest("/app-a", spa).fallback(not_found)`).
`prefix` consumes and returns `Self`. State and error rendering are available
in both forms: `with_state`/`error_handler` for builder setup and
`set_state`/`set_error_handler` for mutable setup that chains with route
registration.

## Install

Requires Rust **1.88** or newer (`rust-version = "1.88"`; let-chains are used
throughout).

```toml
[dependencies]
desirable = "7"
```

## Documentation

- [docs.rs/desirable](https://docs.rs/desirable) — full API reference; every Rust example in these docs and this README compiles in `cargo test --doc`
- [CHANGELOG](CHANGELOG.md) — release notes for every version
- [ROADMAP](ROADMAP.md) — what shipped, what comes next, what is deliberately deferred, and why
- [Composition guide](docs/composition.md) — `with` vs `scope`, `nest` vs `merge`, state and error scope
- [7.0 migration guide](docs/migration-7.md) — explicit response status, scopes, request/session/framework error cleanup
- [6.0 migration guide](docs/migration-6.md) — unified fail-closed session storage
- [Deployment guide](docs/deployment.md) — migrations, probes, proxy trust, limits, drain and rollout
- [Upgrade guide](docs/upgrading.md) — semantic-version policy, preflight checks and safe rollback
- [Redis adapters](docs/redis-stores.md) — fail-closed sessions and shared rate limits
- [Security policy](SECURITY.md) — supported versions and private vulnerability reporting
- [Threat model](docs/threat-model.md) — trust boundaries, untrusted inputs and audit scope
- [Framework comparison harness](benchmarks/framework-compare/README.md) — pinned versions, identical responses and raw performance results
- [examples/](examples/) — one focused runnable demo per feature: SSE, sessions, static files, middleware tour, composition/nesting, WebSocket, TLS, uploads

## Benchmark details

The release profile ships with LTO, `opt-level = "z"`, and stripped binaries.
The default build has 24 direct runtime dependencies. Six more are optional.
Static paths use an exact-match map. Startup-owned route and type-state maps
use a fixed-state fast hasher because request data is never inserted into
them. Desirable compiles dynamic paths into a per-method segment trie. It
follows a single path until a token has competing matches, then tracks
alternatives iteratively. Only the winner copies parameters. Method
probes skip capture collection.
`Request::params()` borrows `desirable::Params`. Nested routes move captured
strings into the request, with inner values taking precedence. Route and mount
parameter names are shared. The first parameter is stored inline, with
a sorted vector allocated when a second distinct name is captured.
Nested routers inspect candidate prefixes without collecting segments and
materialize captures only for the winning mount.

Run `cargo bench --bench routing` for HTTP/1.1 loopback measurements of
static and dynamic hits, overlapping routes, fallback, 404, 405 and nested
dispatch. The CSV repeats router build time and retained heap bytes for each
case at the same table size. Per-request measurements cover
allocation calls, requested bytes, p50, p99 and throughput. Both ends of the
connection run in one process, so these counts include the client. For
middleware overhead use `cargo bench --bench middleware_overhead`; it also
reports path-policy selection timing for 1, 16 and 128 rules (early hits,
misses, late hits and wildcard backtracking) and per-path body-limit dispatch.

Use `cargo bench --bench allocations` for matcher-only and in-memory service
allocation counts. `tests/performance_budgets.rs` enforces machine-independent
allocation budgets for probes, misses, captures, wildcard matching and path
policy selection. Router-level body limits, timeouts and rate limits share
one set of borrowed path segments per dispatch. Up to eight nonempty segments
fit on the stack. Longer paths use one allocation for segmentation. Each
nested router checks its own current URI.

Use `cargo bench --bench routing_load` for mixed HTTP/1.1 traffic on 1, 8
and 32 persistent connections. The benchmark checks client-specific captures,
fallback routes, wildcard splits, HEAD, 404 and 405 before reporting requests
per second and p50/p99 latency in microseconds. Run on an idle machine.

The committed cross-framework comparison lives in
`benchmarks/framework-compare/`. It pins every framework version, verifies
identical status codes, content types and bodies, records raw RPS/p99 samples
and renders the README performance table. Shared CI checks response
equivalence and table consistency without gating on noisy RPS thresholds.

`tools/soak/` exercises HTTP/1.1, HTTP/2, SSE disconnects, oversized bodies,
a saturated streaming scope, WebSocket churn and slow consumers against a real
socket. Short runs gate PRs; the scheduled workflow runs a 20-minute soak and
checks that in-flight work and WebSockets return to zero, the streaming scope
recovers during shutdown, file descriptors settle and RSS remains bounded.
`fuzz/` contains router matcher and registration targets used by the scheduled
fuzz workflow.

## References

This framework draws inspiration from:

- [axum](https://github.com/tokio-rs/axum)
- [tide](https://github.com/http-rs/tide)
- [tinyweb](https://github.com/zzzdong/tinyweb)
- [基于 hyper 构建一个 Web 框架](https://zhuanlan.zhihu.com/p/164920970)

## License

Licensed under [Apache-2.0](LICENSE).
