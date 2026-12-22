use std::env;

use serde::Serialize;
use warp::Filter;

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

#[tokio::main(worker_threads = 4)]
async fn main() {
  let plain = warp::path::end().map(|| "Hello, World!");
  let user = warp::path!("users" / String).map(|_id: String| "Hello, World!");
  let json = warp::path!("json").map(|| {
    warp::reply::json(&Payload {
      message: "Hello, World!",
    })
  });
  let routes = plain.or(user).or(json);
  warp::serve(routes).run(([127, 0, 0, 1], port())).await;
}
