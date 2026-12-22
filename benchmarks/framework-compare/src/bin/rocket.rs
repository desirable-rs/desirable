use std::env;

use rocket::{get, launch, routes};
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

#[get("/")]
fn plain() -> &'static str {
  "Hello, World!"
}

#[get("/users/<id>")]
fn user(id: &str) -> &'static str {
  let _ = id;
  "Hello, World!"
}

#[get("/json")]
fn json() -> rocket::serde::json::Json<Payload> {
  rocket::serde::json::Json(Payload {
    message: "Hello, World!",
  })
}

#[launch]
fn rocket() -> _ {
  let config = rocket::Config::figment()
    .merge(("address", "127.0.0.1"))
    .merge(("port", port()))
    .merge(("workers", 4))
    .merge(("log_level", "off"));
  rocket::custom(config).mount("/", routes![plain, user, json])
}
