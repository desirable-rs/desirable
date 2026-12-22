# Desirable 6.6.0 production verification design

## Theme

Version 6.5.0 established first-tier request-path performance. Version 6.6.0
turns those measurements and the production claims into reproducible,
continuously checked assets.

This is an evidence and hardening release. It adds no public framework API and
no default runtime dependency.

## Reproducible framework comparison

`benchmarks/framework-compare/` is a separate workspace containing pinned
versions of `desirable`, `axum`, `actix-web`, `warp`, `poem`, `rocket` and raw
Hyper.

Every server implements identical `/`, `/users/42` and `/json` responses. The
runner verifies status, Content-Type and body before running `oha`. A mismatch
fails the run.

The runner records RPS, p50/p95/p99, success rate, errors and, on macOS,
retired instructions per successful request. Results are stored as JSON with
machine and toolchain metadata. `render_table.py` owns the README performance
table between explicit markers and supports `--check` in CI.

Shared CI checks compilation, response equivalence and table consistency.
Wall-clock RPS is not a PR gate because shared runners are noisy.

## Production soak

`tools/soak/` drives a real `TestServer` socket with HTTP/1.1 keep-alive and
churn, HTTP/2 cleartext requests, oversized bodies, SSE disconnects, normal
WebSocket traffic and slow WebSocket consumers.

The tool checks deterministic invariants:

- no worker or server errors
- in-flight HTTP requests return to zero
- active WebSocket connections return to zero
- file descriptors settle within eight handles of baseline
- RSS growth stays bounded after warmup
- graceful shutdown completes within five seconds

Pull requests run a short smoke. The scheduled workflow runs a 20-minute
profile.

## Fuzzing

`fuzz/` contains two `cargo-fuzz` targets:

- `router_matcher`, which embeds the production matcher and pattern compiler
- `router_registration`, which drives public route registration and conflict
  reporting with arbitrary pattern text

Regular CI checks that both targets compile. The scheduled fuzz workflow runs
each target on nightly.

## Security documentation

`SECURITY.md` defines supported versions and private vulnerability reporting.
`docs/threat-model.md` documents assets, trust boundaries, untrusted inputs,
existing mitigations, residual risks and the scope for an external audit.

## Compatibility and failure modes

- No public API changes and no default crate dependencies change.
- Harness workspaces are excluded from the published package.
- Benchmark response mismatch fails before measurements.
- Soak failures return non-zero and print a JSON report.
- Scheduled soak/fuzz jobs are separate from the release-blocking PR workflow.

## Acceptance

1. A contributor can reproduce the README table from committed sources.
2. All comparison servers return identical status, Content-Type and body.
3. The README table check fails when the result file and table diverge.
4. A 15-second soak passes with HTTP/1.1, HTTP/2, SSE and WebSocket traffic.
5. Fuzz targets compile on stable and are runnable with `cargo fuzz`.
6. Security and threat-model documents cover every untrusted input boundary.
