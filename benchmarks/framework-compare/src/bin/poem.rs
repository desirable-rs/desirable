use std::env;

use poem::{Response, Route, Server, get, handler, listener::TcpListener, web::Path};
use serde::Serialize;

#[derive(Serialize)]
struct Payload {
  message: &'static str,
}

fn port() -> u16 {
  env::var("PORT")
    .unwrap_or_else(|_| "3000".to_string())
    .parse()
    .expect("PORT must be a valid u16")
}

#[handler]
fn plain() -> &'static str {
  "Hello, World!"
}

#[handler]
fn user(Path(id): Path<String>) -> &'static str {
  let _ = id;
  "Hello, World!"
}

#[handler]
fn json() -> Response {
  let body = serde_json::to_string(&Payload {
    message: "Hello, World!",
  })
  .expect("payload serialization cannot fail");
  Response::builder()
    .content_type("application/json")
    .body(body)
}

#[tokio::main(worker_threads = 4)]
async fn main() -> Result<(), std::io::Error> {
  let app = Route::new()
    .at("/", get(plain))
    .at("/users/:id", get(user))
    .at("/json", get(json));
  Server::new(TcpListener::bind(("127.0.0.1", port())))
    .run(app)
    .await
}
