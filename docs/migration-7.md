# Migrating from desirable 6.x to 7.0

Set `desirable = "7"` in `Cargo.toml`. Keep the Rust 1.88
minimum and edition 2024. No feature flags change and no default dependency is
added.

7.0 corrects misleading API shapes and removes compatibility layers. It is a
breaking release; 6.8.0 is the last 6.x release. The behavior changes are the
ones listed below — routing precedence, `Router::with` scoping, session cookie
format, body-limit enforcement, middleware ordering and server defaults
otherwise stay the same.

## Quick mapping

| 6.x | 7.0 |
| --- | --- |
| `Response::json(value)` | `Response::json(StatusCode::OK, value)` or `Response::json_ok(value)` |
| `Response::json_with_status(status, value)` | `Response::json(status, value)` |
| `Response::with_status(404, msg)` | `Response::text(StatusCode::NOT_FOUND, msg)` |
| `Response::with_status(404, msg)?` | `Response::text(StatusCode::NOT_FOUND, msg)` |
| `Response::redirect(302, url)?` | `Response::redirect(StatusCode::FOUND, url)?` |
| `Response::builder().status_u16(201)` | `Response::builder().status(StatusCode::CREATED)` |
| Handler returns `(404u16, body)` | `(StatusCode::NOT_FOUND, body)` |
| `Response::builder().status(s).json(x)` | `Response::builder().status(s).json(x)?` (now returns `Result`) |
| `Router::route_layer(mw)` + later routes | `Router::scope(mw, \|r\| { ... })` |
| `req.body::<T>().await?` / `req.body_json().await?` | `req.json().await?` |
| `req.inner` / `req.inner()` | `req.hyper()` / `req.hyper_mut()` |
| `req.params` (field) | `req.params()` |
| `req.remote_addr` (field) | `req.remote_addr()` |
| `req.session().lock().unwrap().insert(..)` | `req.session().insert(..)` |
| `req.session().lock().unwrap().get(..)` | `req.session().get(..)` |
| `Session::get_str` / `remove_str` / `data_mut` | `get::<String>` / `remove::<String>` / `with` |
| `SessionManager::try_new(cfg) -> Result<_, &str>` | `Result<_, SessionConfigError>` |
| `field.content_type() -> Option<&Mime>` | `field.content_type() -> Option<&str>` |
| `tungstenite::Error` in WebSocket callbacks | `desirable::WebSocketError` |
| `Server::run_graceful(router)` | `Server::run(router)` or `Server::run_with_shutdown` |
| `ServeDir::spa_fallback("index.html")` | `ServeDir::fallback("index.html")` |
| `Sse::with_replay(n)` | `SseReplay::new(n)` |
| `Logger::structured_on_response(hook)` | `Logger::structured().on_response(hook)` |

## Response status is explicit

The 6.x API had two JSON constructors and a text constructor whose name hid
its body type; sending an error envelope with `Response::json` produced HTTP
200. 7.0 requires the status in the constructor.

```rust
use desirable::http::StatusCode;
use desirable::{Response, Result};

async fn created() -> Result {
    Ok(Response::json(StatusCode::CREATED, serde_json::json!({ "id": 7 })))
}

async fn ok(payload: serde_json::Value) -> Response {
    Response::json_ok(payload) // HTTP 200
}

async fn unauthorized() -> Result {
    Ok(Response::text(
        StatusCode::UNAUTHORIZED,
        "authentication required".to_string(),
    ))
}

async fn redirect() -> Result {
    Response::redirect(StatusCode::FOUND, "/login")
}
```

Removed:

- `Response::json_with_status` and `Response::with_status` — use `json` and
  `text`.
- `Response::redirect(u16, &str)` — use `StatusCode`.
- `ResponseBuilder::status_u16` — use `status(StatusCode)`.
- `IntoResponse for (u16, String)` and `(u16, &'static str)` — use
  `(StatusCode, T)`.
- The debug-only warning for `{"code": 4xx}` JSON bodies. Explicit status
  replaces it.

`ResponseBuilder::json` now returns `Result<Response>` like `text`/`body`, so
invalid headers recorded by `.header`/`.header_str` are returned instead of
panicking at the terminal call:

```rust
# fn build(payload: serde_json::Value) -> desirable::Result<desirable::Response> {
use desirable::Response;
let response = Response::builder()
    .status(desirable::http::StatusCode::CREATED)
    .json(payload)?;
# Ok(response)
# }
```

## Router middleware scopes

Registration-order `route_layer` is removed. Use `Router::scope`; routes and
mounts registered inside the closure receive the middleware, and routes
before or after it do not. Fallbacks remain router-wide with `Router::with`.

```rust
# use desirable::{Middleware, Next, Request, Response, Result, Router};
# struct Auth;
# #[async_trait::async_trait]
# impl Middleware for Auth {
#   async fn handle(&self, req: Request, next: Next<'_>) -> Result {
#     next.run(req).await
#   }
# }
# fn example() {
let mut api = Router::new();
api.scope(Auth, |api| {
    api.get("/users", |_| async { "users" });
    api.post("/orders", |_| async { "created" });
});
# }
```

If a router previously relied on `route_layer` wrapping a mount registered
after it, move the `nest` call inside the same `scope` closure.

`Router::with` still covers every route and 404/405 fallback regardless of
registration order, and `merge` still carries child middleware as a scope.

## Request body and fields

JSON parsing is named after its format:

```rust
#[derive(serde::Deserialize)]
struct Login {
    username: String,
    password: String,
}

async fn login(mut req: desirable::Request) -> desirable::Result {
    let body: Login = req.json().await?; // parsed JSON body
    Ok(format!("hi {}", body.username).into())
}

async fn raw_upload(mut req: desirable::Request) -> desirable::Result {
    let raw = req.bytes().await?; // unchanged: raw bytes under the body limit
    Ok(format!("{} bytes", raw.len()).into())
}

async fn form_submit(mut req: desirable::Request) -> desirable::Result {
    let form: Login = req.form().await?; // unchanged
    let pairs = req.form_pairs().await?; // unchanged
    Ok(format!("{} {}", form.username, pairs.len()).into())
}
```

Each request body can be consumed once; choose one of `json`, `bytes`, `form`
or `form_pairs` per handler. `Request::body_json` and `Request::body::<T>()`
are removed.

Request fields are private in 7.0:

```rust
# use desirable::{Request, Response, Result};
async fn inspect(mut req: Request) -> Result {
    let path = req.uri().path().to_string();
    let peer = req.remote_addr().copied();
    let id = req.params().find("id").map(str::to_owned);
    let version = req.hyper().version();
    let _ = (path, peer, id, version);
    Ok(Response::status_text(
        desirable::http::StatusCode::OK,
        "ok",
    ))
}
```

Use `Request::into_parts` when a test or middleware needs to move the
underlying request, params and socket address together:

```rust
# use desirable::Request;
# fn split(req: Request) {
let (hyper_request, params, remote_addr) = req.into_parts();
# let _ = (hyper_request, params, remote_addr);
# }
```

## Sessions

`SessionHandle` is no longer a mutex wrapper. It offers the session methods
directly and recovers a poisoned lock instead of panicking:

```rust
use desirable::{Request, Response, Result};

async fn login(req: Request) -> Result {
    req.session().insert("user_id", 42)?;
    let user_id: Option<i32> = req.session().get("user_id")?;
    let _ = user_id;
    Ok(Response::status_text(
        desirable::http::StatusCode::OK,
        "logged in",
    ))
}

async fn logout(req: Request) -> Result {
    req.session().destroy();
    Ok(Response::status_text(
        desirable::http::StatusCode::NO_CONTENT,
        "",
    ))
}
```

Removed session helpers:

- `Session::get_str`, `Session::remove_str` — use typed
  `get::<String>`/`remove::<String>` or `with` for scoped access.
- `Session::data`, `Session::data_mut` — use `with`:
  ```rust
  # use desirable::Session;
  # let mut session = Session::default();
  session.with(|data| {
      data.insert("k".to_string(), "\"v\"".to_string());
  });
  ```
- `SessionError::NotFound` and `SessionError::KeyNotFound` — `get`/`remove`
  return `Ok(None)` for absent keys.

`SessionConfig::try_new(key)` and `SessionManager::try_new(config)` return
`SessionConfigError` (key shorter than 32 bytes, reserved cookie prefix without
`Secure`, `__Host-` with a path/domain) instead of panicking or returning
`&'static str`. `SessionConfig::new` and `SessionManager::new` remain panicking
convenience constructors; prefer `try_new` when configuration comes from the
environment. Cookie serialization, signatures, expiry and rolling policies are
unchanged, so existing session cookies remain valid.

## Multipart and WebSocket errors

Optional dependencies no longer appear in the framework's public error types.

```rust
# #[cfg(feature = "multipart")]
# async fn multipart(mut req: desirable::Request) -> desirable::Result {
let mut multipart = req.multipart()?;
while let Some(mut field) = multipart.next_field().await? {
    let name = field.name().map(str::to_owned);
    let file = field.file_name().map(str::to_owned);
    let content_type = field.content_type().map(str::to_owned); // Option<&str>
    let size = field.bytes().await?.len();
    let _ = (name, file, content_type, size);
}
# Ok("".into())
# }
```

- `MultipartField` is a framework wrapper. Its `chunk`, `bytes`, `text` and
  `text_with_charset` return `desirable::Result`. Body-limit failures map to
  `Error::BodyTooLarge` (`413`); other parse errors map to
  `Error::Multipart(MultipartError)` (`400`).
- `content_type()` returns `Option<&str>` instead of `Option<&mime::Mime>`.
- WebSocket send/receive/close methods return `desirable::WebSocketError`
  instead of `tungstenite::Error`. Match its variants or use `is_closed`,
  `is_timeout`, `is_capacity` helpers. `Message`, `CloseFrame` and `CloseCode`
  stay exported from `desirable::websocket`.

## Default error rendering and global renderer

The default error renderer now uses `Error::public_message()`:

- Explicit `Error::with_status(4xx, message)` still sends `message`.
- Framework client errors use short safe descriptions: `bad request`,
  `request body too large`, `unsupported media type`.
- Every 5xx sends `internal server error`, keeping the status and logging the
  full `Display`/source server-side.

If a test or client asserted the old parser diagnostics in a 400 body, assert
the status and `public_message()` instead. Full diagnostics remain available
through `err.to_string()` and server logs.

`set_error_handler` is replaceable process-wide:

```rust
use desirable::{set_error_handler, clear_error_handler, Error, Response};

fn install() {
    set_error_handler(|err: Error| {
        Response::text(err.status(), err.public_message().to_string())
    });
}

fn reset_for_test() {
    clear_error_handler();
}
```

Calling `set_error_handler` again replaces the previous renderer, and
`clear_error_handler()` restores the default policy.

## Removed aliases and constructor names

| 6.x | 7.0 |
| --- | --- |
| `Server::run_graceful(router)` | `Server::run(router)` (already graceful) |
| `ServeDir::spa_fallback("index.html")` | `ServeDir::fallback("index.html")` |
| `Sse::with_replay(n)` | `SseReplay::new(n)` |
| `Logger::structured_on_response(hook)` | `Logger::structured().on_response(hook)` |
| `HookedStructuredLogger` | `StructuredLogger` |

`StructuredLogger` is `Clone` (not `Copy`) because it may hold an `Arc` hook.
`Logger::structured()` without a hook still emits the same access events.

## Canonical exports

Import commonly used dependency types from the crate root instead of adding a
direct dependency:

```rust
use desirable::{AllowedMethods, BodyLimitValue, Bytes, ClientIp, Cookie, SameSite};
```

Existing module paths (`desirable::http`, `desirable::header`) remain.

## Verify the migration

1. Replace removed constructors and aliases using the table above.
2. Compile without private `Request` fields: `cargo check --all-targets`.
3. Run unit and integration tests, then the full feature matrix:
   ```sh
   cargo test
   cargo test --all-features
   ```
4. Review any test asserting 400 body text or matching `multer`/`tungstenite`
   errors.
5. Run a socket-level smoke test of authentication, sessions, uploads and
   WebSockets against real backend services.
