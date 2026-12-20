//! Shared correctness workload for the socket test and the load benchmark.
use std::sync::Arc;
use std::time::{Duration, Instant};

use http_body_util::BodyExt;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::{net::TcpStream, sync::Barrier, task::JoinSet};

use desirable::{Body, Request, Router, test::TestServer};

fn router(count: usize) -> Router {
  let mut app = Router::new();
  for i in 0..count {
    app.get(&format!("/api/r{i}/:id"), move |req: Request| async move {
      format!("{i}/{}", req.params().find("id").unwrap())
    });
  }
  app.get("/api/:group/:id", |_| async { "fallback" });
  app.get("/files/*dirs/:name.:ext", |req: Request| async move {
    let p = req.params();
    format!(
      "{}|{}|{}",
      p.find("dirs").unwrap(),
      p.find("name").unwrap(),
      p.find("ext").unwrap()
    )
  });
  app
}

pub async fn run(count: usize, clients: usize, samples: usize) -> (Duration, Vec<Duration>) {
  let server = TestServer::spawn(router(count)).await;
  let barrier = Arc::new(Barrier::new(clients));
  let mut tasks = JoinSet::new();
  for id in 0..clients {
    let barrier = barrier.clone();
    let addr = server.addr();
    tasks.spawn(async move {
      let tcp = TcpStream::connect(addr).await.unwrap();
      tcp.set_nodelay(true).unwrap();
      let (mut client, conn) = http1::handshake::<_, Body>(TokioIo::new(tcp))
        .await
        .unwrap();
      let driver = tokio::spawn(conn);
      let route = id * 7919 % count;
      let hit = format!("/api/r{route}/{id}");
      let expected = format!("{route}/{id}");
      let file = format!("/files/a%2Fb/{id}/archive.tar.gz");
      let parts = format!("a%2Fb/{id}|archive.tar|gz");
      let cases = [
        ("GET", hit.as_str(), 200, Some(expected.as_str())),
        ("GET", "/api/other/42", 200, Some("fallback")),
        ("GET", file.as_str(), 200, Some(parts.as_str())),
        ("HEAD", hit.as_str(), 200, Some("")),
        ("POST", hit.as_str(), 405, None),
        ("GET", "/missing", 404, None),
      ];
      let mut times = Vec::with_capacity(samples);
      let mut start = Instant::now();
      const WARM: usize = 24;
      for i in 0..WARM + samples {
        if i == WARM {
          barrier.wait().await;
          start = Instant::now();
        }
        let (method, path, status, body) = cases[(i + id) % cases.len()];
        let t = Instant::now();
        let req = hyper::Request::builder()
          .method(method)
          .uri(path)
          .header("host", "localhost")
          .body(Body::empty())
          .unwrap();
        let res = client.send_request(req).await.unwrap();
        assert_eq!(res.status(), status, "{method} {path}");
        if status == 405 {
          assert_eq!(res.headers()["allow"], "GET");
        }
        let data = res.into_body().collect().await.unwrap().to_bytes();
        if let Some(body) = body {
          assert_eq!(data.as_ref(), body.as_bytes(), "{method} {path}");
        }
        if i >= WARM {
          times.push(t.elapsed());
        }
      }
      let end = Instant::now();
      drop(client);
      driver.await.unwrap().unwrap();
      (start, end, times)
    });
  }
  let result = tokio::time::timeout(Duration::from_secs(60), async {
    let mut first = Instant::now();
    let mut last = first;
    let mut times = Vec::with_capacity(clients * samples);
    let mut completed = 0;
    while let Some(task) = tasks.join_next().await {
      let (start, end, batch) = task.unwrap();
      if completed == 0 || start < first {
        first = start;
      }
      last = last.max(end);
      completed += 1;
      times.extend(batch);
    }
    assert_eq!(times.len(), clients * samples);
    (last - first, times)
  })
  .await
  .expect("routing clients stalled");
  server.shutdown().await.unwrap();
  result
}
