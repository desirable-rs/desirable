# examples

Focused, runnable demos — one feature each. From this directory:

```sh
cargo run -p example-<name>
```

| Example | Feature flag | What it shows |
|---------|--------------|---------------|
| `example-sse` | — | SSE helper: framing, heartbeats, shutdown via `Sse` |
| `example-sessions` | — | Cookie sessions: login → whoami → logout, auto `Set-Cookie` |
| `example-static-files` | — | `ServeDir` with cache headers, precompressed siblings, ranges |
| `example-middleware-tour` | `compression` | Every built-in middleware, one line each |
| `example-websocket` | `websocket` | WebSocket echo with heartbeat, idle timeout, graceful `1001` drain and connection metrics |
| `example-tls` | `tls` | HTTPS with rustls; ALPN negotiates HTTP/2 |
| `example-uploads` | `multipart` | Streaming multipart file uploads + raw-body streaming to disk |
| `example-hello` | — | A full application: routing, controllers, services, state |
| `example-composition` | — | `Router::nest`/`nest_with`/`merge`/`any`: two nested SPAs, an API sub-router with its own state and JSON error renderer, mutable state/error setup, `require_state`, mount `:params`, route conflict checks, JSON/HTML and JSON/text negotiation with `Vary`, `Error::with_status` |
| `example-auth-stack` | — | PostgreSQL + Redis authentication reference: fail-closed sessions, CSRF, bearer JWTs, Redis quotas, probes, metrics, migrations and graceful drain |

Most examples run with zero setup. `example-websocket` needs a WS client
(e.g. `npx wscat -c ws://127.0.0.1:3000/ws`). `example-tls` embeds the
repository's *test* certificates — swap in your own PEM files for anything
real.

`example-auth-stack` is the exception to the zero-setup note. It needs
PostgreSQL, Redis and runtime secrets. See its
[reference guide](auth-stack/README.md) for the migration, bootstrap and serve
commands, or run its opt-in Compose profile.

`example-hello` predates the others and doubles as an integration exercise:

```sh
ENV_NAME=dev
cargo run -p example-hello dev
```
