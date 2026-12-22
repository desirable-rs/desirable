#!/usr/bin/env python3
import argparse
import datetime
import http.client
import json
import os
import platform
import random
import re
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path


ROOT = Path(__file__).resolve().parent
BIN = ROOT / "target" / "release"
SERVERS = ["desirable", "axum", "actix", "rocket", "warp", "poem", "hyper"]
PATHS = ["/", "/users/42", "/json"]
EXPECTED = {
  "/": (200, "text/plain; charset=utf-8", "Hello, World!"),
  "/users/42": (200, "text/plain; charset=utf-8", "Hello, World!"),
  "/json": (200, "application/json", '{"message":"Hello, World!"}'),
}


def command_output(command: list[str]) -> str:
  try:
    return subprocess.check_output(
      command, text=True, stderr=subprocess.STDOUT
    ).strip()
  except (OSError, subprocess.CalledProcessError):
    return "unavailable"


def wait_ready(port: int, process: subprocess.Popen) -> None:
  deadline = time.monotonic() + 15
  while time.monotonic() < deadline:
    if process.poll() is not None:
      stderr = process.stderr.read().decode(errors="replace")
      raise RuntimeError(f"server exited early on port {port}: {stderr}")
    try:
      conn = http.client.HTTPConnection("127.0.0.1", port, timeout=0.3)
      conn.request("GET", "/")
      response = conn.getresponse()
      response.read()
      conn.close()
      if response.status == 200:
        return
    except OSError:
      time.sleep(0.05)
  raise RuntimeError(f"server did not become ready on port {port}")


def stop(process: subprocess.Popen) -> None:
  process.send_signal(signal.SIGTERM)
  try:
    process.wait(timeout=5)
  except subprocess.TimeoutExpired:
    process.kill()
    process.wait()


def start_server(binary: str, port: int) -> subprocess.Popen:
  env = os.environ.copy()
  env["PORT"] = str(port)
  return subprocess.Popen(
    [str(BIN / binary)],
    cwd=ROOT,
    env=env,
    stdout=subprocess.DEVNULL,
    stderr=subprocess.PIPE,
  )


def verify_responses(binary: str, port: int) -> None:
  process = start_server(binary, port)
  try:
    wait_ready(port, process)
    for path, expected in EXPECTED.items():
      conn = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
      conn.request("GET", path)
      response = conn.getresponse()
      body = response.read().decode()
      content_type = response.getheader("content-type")
      conn.close()
      actual = (response.status, content_type, body)
      if actual != expected:
        raise RuntimeError(
          f"{binary} {path} mismatch: expected {expected!r}, got {actual!r}"
        )
  finally:
    stop(process)


def run_oha(
  port: int,
  path: str,
  duration: str,
  connections: int,
  threads: int,
) -> dict:
  command = [
    "oha",
    "-z",
    duration,
    "-w",
    "-c",
    str(connections),
    "--no-tui",
    "--output-format",
    "json",
    "--worker-threads",
    str(threads),
    f"http://127.0.0.1:{port}{path}",
  ]
  result = subprocess.run(command, check=True, capture_output=True, text=True)
  return json.loads(result.stdout)


def measure_instructions(
  binary: str,
  port: int,
  warmup: str,
  duration: str,
  connections: int,
  threads: int,
) -> float | None:
  if platform.system() != "Darwin" or not Path("/usr/bin/time").exists():
    return None
  with tempfile.NamedTemporaryFile(delete=False) as log:
    log_path = Path(log.name)
  env = os.environ.copy()
  env["PORT"] = str(port)
  process = subprocess.Popen(
    ["/usr/bin/time", "-l", "-o", str(log_path), str(BIN / binary)],
    cwd=ROOT,
    env=env,
    stdout=subprocess.DEVNULL,
    stderr=subprocess.PIPE,
  )
  total_requests = 0
  try:
    wait_ready(port, process)
    warm = run_oha(port, "/", warmup, connections, threads)
    total_requests += warm["statusCodeDistribution"].get("200", 0)
    for path in PATHS:
      data = run_oha(port, path, duration, connections, threads)
      total_requests += data["statusCodeDistribution"].get("200", 0)
    children = subprocess.check_output(
      ["pgrep", "-P", str(process.pid)], text=True
    ).split()
    if not children:
      raise RuntimeError("could not find benchmark server child process")
    os.kill(int(children[0]), signal.SIGTERM)
    process.wait(timeout=5)
  finally:
    if process.poll() is None:
      process.kill()
      process.wait()
    text = log_path.read_text(encoding="utf-8")
    log_path.unlink()
  match = re.search(r"^\s*(\d+)\s+instructions retired$", text, re.MULTILINE)
  if not match or total_requests == 0:
    return None
  return int(match.group(1)) / total_requests


def metadata() -> dict:
  return {
    "generated_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
    "platform": platform.platform(),
    "machine": platform.machine(),
    "processor": platform.processor(),
    "rustc": command_output(["rustc", "--version"]),
    "cargo": command_output(["cargo", "--version"]),
    "oha": command_output(["oha", "--version"]),
  }


def parse_args() -> argparse.Namespace:
  parser = argparse.ArgumentParser()
  parser.add_argument("--rounds", type=int, default=3)
  parser.add_argument("--duration", default="5s")
  parser.add_argument("--warmup", default="2s")
  parser.add_argument("--connections", type=int, default=50)
  parser.add_argument("--threads", type=int, default=4)
  parser.add_argument(
    "--output",
    type=Path,
    default=ROOT / "results" / "latest.json",
  )
  parser.add_argument("--verify-only", action="store_true")
  parser.add_argument("--skip-instructions", action="store_true")
  return parser.parse_args()


def main() -> int:
  args = parse_args()
  if not BIN.is_dir():
    print(
      "missing release binaries; run cargo build --release --bins",
      file=sys.stderr,
    )
    return 1

  for index, server in enumerate(SERVERS):
    verify_responses(server, 32100 + index)
    print(f"verified {server}", flush=True)
  if args.verify_only:
    return 0

  records = []
  for round_index in range(args.rounds):
    order = SERVERS.copy()
    random.Random(6400 + round_index).shuffle(order)
    for server_index, server in enumerate(order):
      port = 32100 + server_index
      process = start_server(server, port)
      try:
        wait_ready(port, process)
        run_oha(port, "/", args.warmup, args.connections, args.threads)
        for path in PATHS:
          result = run_oha(
            port, path, args.duration, args.connections, args.threads
          )
          summary = result["summary"]
          latency = result["metrics"]["latency_ms"]
          record = {
            "round": round_index + 1,
            "server": server,
            "path": path,
            "rps": summary["requestsPerSec"],
            "success_rate": summary["successRate"],
            "p50_ms": latency["p50"],
            "p95_ms": latency["p95"],
            "p99_ms": latency["p99"],
            "mean_ms": latency["mean"],
            "requests": result["statusCodeDistribution"].get("200", 0),
            "errors": result.get("errorDistribution", {}),
          }
          records.append(record)
          print(
            f"round={record['round']} server={server:9} path={path:10} "
            f"rps={record['rps']:.0f} p50={record['p50_ms']:.3f}ms "
            f"p99={record['p99_ms']:.3f}ms success={record['success_rate']:.4f}",
            flush=True,
          )
      finally:
        stop(process)

  instructions = {}
  if not args.skip_instructions:
    for index, server in enumerate(SERVERS):
      value = measure_instructions(
        server,
        32200 + index,
        args.warmup,
        args.duration,
        args.connections,
        args.threads,
      )
      if value is not None:
        instructions[server] = value

  payload = {
    "schema_version": 1,
    "metadata": metadata(),
    "config": {
      "rounds": args.rounds,
      "duration": args.duration,
      "warmup": args.warmup,
      "connections": args.connections,
      "threads": args.threads,
      "paths": PATHS,
      "servers": SERVERS,
      "expected_responses": {
        path: {
          "status": expected[0],
          "content_type": expected[1],
          "body": expected[2],
        }
        for path, expected in EXPECTED.items()
      },
    },
    "instructions_per_request": instructions,
    "records": records,
  }
  args.output.parent.mkdir(parents=True, exist_ok=True)
  args.output.write_text(
    json.dumps(payload, indent=2, sort_keys=True) + "\n",
    encoding="utf-8",
  )
  print(f"wrote {args.output}")
  return 0


if __name__ == "__main__":
  raise SystemExit(main())
