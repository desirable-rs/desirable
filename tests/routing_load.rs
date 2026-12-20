#[path = "support/routing_load.rs"]
mod routing_load;

#[tokio::test(worker_threads = 4, flavor = "multi_thread")]
async fn concurrent_requests_keep_captures_and_methods_isolated() {
  routing_load::run(100, 16, 120).await;
}
