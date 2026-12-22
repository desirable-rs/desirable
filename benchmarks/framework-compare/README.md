# Framework performance comparison

This workspace reproduces the performance table at the top of the repository
README. It is intentionally separate from the published crate and does not add
dependencies to `desirable`.

The harness compares:

- `desirable`
- `axum`
- `actix-web`
- `warp`
- `poem`
- `rocket`
- raw `hyper` as a protocol-stack baseline

Every server implements the same three GET routes:

| Path | Status | Content-Type | Body |
|---|---:|---|---|
| `/` | 200 | `text/plain; charset=utf-8` | `Hello, World!` |
| `/users/42` | 200 | `text/plain; charset=utf-8` | `Hello, World!` |
| `/json` | 200 | `application/json` | `{"message":"Hello, World!"}` |

The runner verifies every response before accepting measurements. A status,
Content-Type or body mismatch fails the run.

## Prerequisites

- Rust 1.100 or newer for the committed result, matching the repository MSRV
  still applies to the framework itself
- Python 3.10 or newer
- [`oha` 1.17.0](https://github.com/hatoo/oha/releases/tag/v1.17.0)
- macOS if you want retired instruction counts. Other platforms collect RPS
  and latency only.

## Commands

```sh
cd benchmarks/framework-compare
cargo build --release --bins
python3 run_benchmarks.py --verify-only
python3 run_benchmarks.py \
  --rounds 3 \
  --duration 5s \
  --warmup 2s \
  --connections 50 \
  --threads 4 \
  --output results/latest.json
python3 render_table.py --check
```

`run_benchmarks.py` starts one server at a time, randomizes framework order
each round and records median-compatible raw samples as JSON. On macOS it also
runs a fixed workload under `/usr/bin/time -l` and reports retired
instructions per successful request.

`render_table.py` reads a committed result file and renders the block between
`framework-performance:start` and `framework-performance:end` in the root
README. Use `--result` to select a result file and omit `--check` to update the
README.

## Interpretation

The server and load generator share one machine. Absolute RPS is therefore
host-limited and should be compared within the same run. Retired instructions
per request are less sensitive to background load and are the primary metric
for framework overhead.

Do not add RPS thresholds to shared CI runners. CI checks response equivalence
and result consistency; full measurements run manually or on dedicated
hardware.
