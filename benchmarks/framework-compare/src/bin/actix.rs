use std::env;

use actix_web::{App, HttpResponse, HttpServer, Responder, web};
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

async fn plain() -> impl Responder {
  "Hello, World!"
}

async fn user(_id: web::Path<String>) -> impl Responder {
  "Hello, World!"
}

async fn json() -> impl Responder {
  HttpResponse::Ok().json(Payload {
    message: "Hello, World!",
  })
}

#[actix_web::main]
async fn main() -> std::io::Result<()> {
  HttpServer::new(|| {
    App::new()
      .route("/", web::get().to(plain))
      .route("/users/{id}", web::get().to(user))
      .route("/json", web::get().to(json))
  })
  .workers(4)
  .bind(("127.0.0.1", port()))?
  .run()
  .await
}
