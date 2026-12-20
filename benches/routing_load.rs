//! Run with cargo bench --bench routing_load.
#[path = "../tests/support/routing_load.rs"]
mod routing_load;

#[tokio::main(worker_threads = 4)]
async fn main() {
  println!("round,routes,clients,requests,rps,p50_us,p99_us");
  for round in 1..=3 {
    for count in [10, 100, 1000] {
      for clients in [1, 8, 32] {
        let (elapsed, mut times) = routing_load::run(count, clients, 1200).await;
        times.sort_unstable();
        let n = times.len();
        println!(
          "{round},{count},{clients},{n},{:.0},{},{}",
          n as f64 / elapsed.as_secs_f64(),
          times[n / 2].as_micros(),
          times[n * 99 / 100].as_micros()
        );
      }
    }
  }
}
