use std::{convert::Infallible, env};

use bytes::Bytes;
use http_body_util::Full;
use hyper::{Request, Response, body::Incoming, service::service_fn};
use hyper_util::{
  rt::{TokioExecutor, TokioIo},
  server::conn::auto,
};
use serde::Serialize;
use tokio::net::TcpListener;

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

async fn handle(req: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
  let response = match req.uri().path() {
    "/" => Response::builder()
      .header("content-type", "text/plain; charset=utf-8")
      .body(Full::new(Bytes::from_static(b"Hello, World!")))
      .unwrap(),
    path if path.starts_with("/users/") => Response::builder()
      .header("content-type", "text/plain; charset=utf-8")
      .body(Full::new(Bytes::from_static(b"Hello, World!")))
      .unwrap(),
    "/json" => {
      let body = serde_json::to_vec(&Payload {
        message: "Hello, World!",
      })
      .unwrap();
      Response::builder()
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body)))
        .unwrap()
    }
    _ => Response::builder()
      .status(404)
      .body(Full::new(Bytes::from_static(b"not found")))
      .unwrap(),
  };
  Ok(response)
}

#[tokio::main(worker_threads = 4)]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
  let listener = TcpListener::bind(("127.0.0.1", port())).await?;
  loop {
    let (stream, _) = listener.accept().await?;
    let io = TokioIo::new(stream);
    tokio::spawn(async move {
      let service = service_fn(handle);
      let builder = auto::Builder::new(TokioExecutor::new());
      let _ = builder.serve_connection(io, service).await;
    });
  }
}
