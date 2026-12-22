#!/usr/bin/env python3
import argparse
import json
import statistics
from pathlib import Path


ROOT = Path(__file__).resolve().parent
REPO = ROOT.parent.parent
README = REPO / "README.md"
START = "<!-- framework-performance:start -->"
END = "<!-- framework-performance:end -->"
PATHS = ["/", "/users/42", "/json"]
DISPLAY = {
  "desirable": "**desirable**",
  "hyper": "Hyper baseline",
  "actix": "actix-web",
}


def median_rps(records: list[dict], server: str, path: str) -> float:
  values = [
    record["rps"]
    for record in records
    if record["server"] == server and record["path"] == path
  ]
  if not values:
    raise RuntimeError(f"missing records for {server} {path}")
  return statistics.median(values)


def render(result: dict) -> str:
  records = result["records"]
  servers = result["config"]["servers"]
  instructions = result.get("instructions_per_request", {})
  order = sorted(
    servers,
    key=lambda server: (
      instructions.get(server, float("inf")),
      -median_rps(records, server, "/"),
    ),
  )
  lines = [
    START,
    "| Implementation | Retired instructions / request | `/` RPS (k) | `/users/42` RPS (k) | `/json` RPS (k) |",
    "|---|---:|---:|---:|---:|",
  ]
  for server in order:
    name = DISPLAY.get(server, server)
    instruction_value = instructions.get(server)
    instruction_text = (
      f"{instruction_value / 1000:.1f}k"
      if instruction_value is not None
      else "n/a"
    )
    rps = [median_rps(records, server, path) / 1000 for path in PATHS]
    if server == "desirable":
      instruction_text = f"**{instruction_text}**"
      rps_text = [f"**{value:.1f}**" for value in rps]
    else:
      rps_text = [f"{value:.1f}" for value in rps]
    lines.append(
      f"| {name} | {instruction_text} | {rps_text[0]} | {rps_text[1]} | {rps_text[2]} |"
    )
  lines.append(END)
  return "\n".join(lines)


def main() -> int:
  parser = argparse.ArgumentParser()
  parser.add_argument(
    "--result",
    type=Path,
    default=ROOT / "results" / "2026-12-23-apple-m1-pro.json",
  )
  parser.add_argument("--check", action="store_true")
  args = parser.parse_args()

  result = json.loads(args.result.read_text(encoding="utf-8"))
  generated = render(result)
  readme = README.read_text(encoding="utf-8")
  start = readme.find(START)
  end = readme.find(END)
  if start < 0 or end < 0 or end < start:
    raise RuntimeError("README performance markers are missing or out of order")
  end += len(END)
  current = readme[start:end]

  if args.check:
    if current != generated:
      print("README performance table is out of date", flush=True)
      return 1
    print("README performance table matches committed results")
    return 0

  README.write_text(readme[:start] + generated + readme[end:], encoding="utf-8")
  print(f"updated {README}")
  return 0


if __name__ == "__main__":
  raise SystemExit(main())
