# Desirable 4.5 — Dynamic matcher decision

Preserve 4.x pattern syntax, Params, winning handler, route label and capture
values. A change in any of these can silently route a request incorrectly.
Compare both registration orders for ambiguous patterns, repeated separators,
Unicode and encoded values. Pin observed behavior over HTTP. Reject candidates
that fail compatibility before considering performance.

Compare full router registration time and retained requested heap bytes,
then HTTP allocation counts, throughput and p99 at 10, 100 and 1,000 routes.
Exercise competing dynamic prefixes and verify both the winner and fallback.
Rotate engine order across three rounds. Keep experiments outside the package
and retain the current adapter unless a compatible replacement demonstrates
a repeatable benefit. No public API or dependency change is planned.

## Decision

Keep route-recognizer 0.3.1. Both candidates can select a different handler
for a request accepted by both engines. This also changes handler parameters
and metric labels. The [HTTP regressions](../../../tests/route_contract.rs)
exercise both orders of three competing pairs.

The [original comparison](../../dependency-review-4.2.md) identified five
gaps. The current probe filters synthetic anonymous names and collects
captures into ordered maps with last-write-wins duplicate keys. These address
two gaps. A direct translation still cannot represent middle catch-alls,
multiple parameters per segment or conflicting registrations in matchit.

The new probe tries every ordered pair of 13 patterns, including self-pairs,
against 60 paths per pair. It checks the registration ID and capture map.
A registration error skips the whole pair for that engine.

| Engine | Rejected pairs / 169 | Compared paths | Differences |
| --- | ---: | ---: | ---: |
| Segment index | 0 | 10140 | 16 |
| matchit 0.9.2 | 109 | 3600 | 44 |

- For `/a/:id/end` and `/a/x/:id`, the current engine selects the first
  registration for `/a/x/end`. The prototype uses the higher registration
  ID to break ties. This is useful for identical shapes but wrong here.
- For `/a/*tail` and `/:group/x/:id`, the current engine chooses the latter
  for `/a/x/end`. matchit selects the literal prefix with a tail.
- The corpus intentionally concentrates on ambiguity. These counts do not
  estimate the frequency of incompatible application routes.

## Reproduction

Run from the repository root. The probe has its own temporary manifest.
The Python runner builds three executables in a temporary directory, then
runs each once per round with rotating start order.

```sh
probe=$(mktemp -d)
cargo new --quiet --edition 2024 --name compare_routes "$probe/probe"
cp docs/experiments/ambiguity.rs "$probe/probe/src/main.rs"
cp docs/experiments/segment_index.rs "$probe/probe/src/"
printf '\nroute-recognizer = "=0.3.1"\nmatchit = "=0.9.2"\n' >> "$probe/probe/Cargo.toml"
cargo +1.88.0 run --quiet --manifest-path "$probe/probe/Cargo.toml"
python3 docs/experiments/compare_dispatch.py > /tmp/dispatch.csv
```

## HTTP measurements

Each row below summarizes three runs on Apple Silicon. The table size counts
generated dynamic routes. Every router also includes one static route, two
overlapping routes and 16 child mounts. Build time includes all registrations.
Heap figures are the change in live requested bytes across construction,
excluding allocator overhead and server startup. Each HTTP case uses 100
warmups and 2,000 sequential requests over persistent loopback HTTP/1.1.
Cells show median requests per second / median run p99 in microseconds.
The benchmark also emits a static control, allocation counts, bytes and p50.

| Routes | Engine | Build µs | Heap bytes | Hit | 404 | 405 | Overlap | Fallback | Nested |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10 | current | 83 | 77744 | 19030/186 | 16066/216 | 17539/170 | 18788/144 | 19725/126 | 18249/151 |
| 10 | segment | 73 | 55816 | 21066/113 | 20833/114 | 20480/120 | 20392/136 | 20718/111 | 20004/118 |
| 10 | matchit | 74 | 60464 | 20925/125 | 21029/124 | 20780/114 | 20882/129 | 20776/126 | 20428/118 |
| 100 | current | 127 | 185108 | 18791/184 | 18617/130 | 19246/139 | 19480/133 | 20814/124 | 15958/140 |
| 100 | segment | 144 | 135388 | 20840/113 | 21029/111 | 20819/118 | 21240/111 | 20360/120 | 19917/126 |
| 100 | matchit | 158 | 167658 | 21241/112 | 21186/112 | 20851/111 | 20644/113 | 20209/120 | 19465/128 |
| 1000 | current | 926 | 1106072 | 20970/107 | 20560/119 | 20092/121 | 21401/112 | 20851/117 | 18295/156 |
| 1000 | segment | 1307 | 996304 | 20802/114 | 20667/121 | 20579/116 | 20827/115 | 20835/117 | 20201/117 |
| 1000 | matchit | 1149 | 1226162 | 20704/120 | 20705/116 | 19513/129 | 20263/122 | 23649/114 | 19369/158 |

At 1,000 routes the prototype retained about 10% fewer bytes and took 41%
longer to construct. Dynamic hits used 48 allocation calls for current, 35
for segment and 34 for matchit including the client. Neither candidate led
across sizes and workloads. These short local runs cannot predict behavior
under concurrent production traffic. Revisit after resolving precedence and
registration differences and testing representative application traffic.
