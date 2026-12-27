use std::env;

use desirable::{Request, Response, Router};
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

#[tokio::main(worker_threads = 4)]
async fn main() -> desirable::Result<()> {
  let mut app = Router::new();
  app.get("/", |_| async { "Hello, World!" });
  app.get("/users/:id", |req: Request| async move {
    let _id = req.param_str("id")?;
    Ok::<_, desirable::Error>("Hello, World!")
  });
  app.get("/json", |_| async {
    Response::json_ok(Payload {
      message: "Hello, World!",
    })
  });

  desirable::new(&format!("127.0.0.1:{}", port()))
    .run(app)
    .await
}
