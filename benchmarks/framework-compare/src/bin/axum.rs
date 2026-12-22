use std::env;

use axum::{Json, Router, extract::Path, routing::get};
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

async fn plain() -> &'static str {
  "Hello, World!"
}

async fn user(Path(_id): Path<String>) -> &'static str {
  "Hello, World!"
}

async fn json() -> Json<Payload> {
  Json(Payload {
    message: "Hello, World!",
  })
}

#[tokio::main(worker_threads = 4)]
async fn main() {
  let app = Router::new()
    .route("/", get(plain))
    .route("/users/{id}", get(user))
    .route("/json", get(json));
  let listener = tokio::net::TcpListener::bind(("127.0.0.1", port()))
    .await
    .expect("bind listener");
  axum::serve(listener, app).await.expect("serve");
}
