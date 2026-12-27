# Deploying desirable

Desirable is an HTTP application framework. A deployment also owns database
migrations, secrets, probes, proxy trust, backend state and the order in
which a new binary replaces an old one. This guide describes those boundaries.
The [authentication stack](../examples/auth-stack/README.md) implements the
complete example.

## Build one immutable artifact

Pin the Rust toolchain used by CI, build with a committed lockfile and enable
only the feature flags the application uses.

```sh
cargo build --locked --release --all-targets
cargo test --locked
```

The `tls`, `compression`, `websocket` and `multipart` features add their
corresponding dependency trees. Verify the final feature set with
`cargo tree -e features` and package the resulting binary once. Promote the
same artifact through staging and production.

The reference [Dockerfile](../examples/auth-stack/Dockerfile) builds a small
runtime image as an unprivileged user. Adapt the base image, CA certificates
and libc choice to the operating system you support.

## Separate migrations from serving

Run schema migrations as a one-shot deployment job before the new
application replicas receive traffic. Multiple replicas must not race to
apply startup migrations, and a serving process must not silently rewrite
bootstrap accounts.

Use an expand and contract sequence for rolling upgrades:

1. Add nullable columns, new tables, indexes built concurrently and dual-read
   compatibility in an additive migration.
2. Deploy application code that understands both the old and new shape.
3. Backfill and verify data while the old replicas remain able to run.
4. Switch reads and writes to the new shape.
5. Remove the old shape in a later release after every rollback target no
   longer needs it.

Keep each migration small, observable and safe to retry. Do not combine a
destructive schema change with the first application release that stops using
the old field.

## Configure at startup

Read deployment configuration from the environment or an injected secret
store. Validate every value before binding a listener. Fail startup for
missing secrets, zero limits, malformed bind addresses or invalid proxy
networks.

Keep these values outside the image:

- database and Redis connection strings;
- session signing keys and token signing keys;
- administrator bootstrap credentials;
- cookie security flags and public proxy networks;
- optional metrics credentials.

Generate independent keys with at least 32 random bytes. Every replica that
must read the same session uses the same signing key. Rotate keys with a
versioned verification set or a controlled sign-out window, because replacing
the key invalidates every existing cookie.

Set `COOKIE_SECURE=true` whenever the public origin uses HTTPS. Local HTTP
development is the exception. Keep `HttpOnly` enabled for session cookies.
The CSRF token cookie is intentionally readable by same-origin frontend code.

## Publish liveness and readiness

Use two endpoints with different meanings.

- Liveness answers whether the process is running. It must not check
  databases, Redis or other dependencies, because an outage should not make
  the orchestrator restart every healthy process.
- Readiness answers whether this instance should receive traffic. Check
  `Request::is_ready()` and the dependencies required to serve the next
  request. Apply a short timeout and return `503` without leaking backend
  details.

Configure `Server::drain_notice` longer than the load balancer probe interval
multiplied by the number of failed probes needed to remove an instance.
Readiness flips immediately when shutdown starts. The listener remains open
during the notice so probes can observe the change. After the notice,
listeners close and in-flight connections and tracked work drain within
`Server::drain_timeout`.

```rust,no_run
use std::time::Duration;

use desirable::{Health, Router, Server};

#[tokio::main]
async fn main() -> desirable::Result<()> {
  let mut app = Router::new();
  app.get("/healthz", Health::live());
  app.get("/readyz", Health::ready());

  Server::try_bind("0.0.0.0:3000")?
    .drain_notice(Duration::from_secs(5))
    .drain_timeout(Duration::from_secs(15))
    .max_connections(10_000)
    .http1_header_read_timeout(Duration::from_secs(10))
    .body_limit(64 * 1024)
    .run(app)
    .await
}
```

Long-lived SSE streams, WebSockets and background work started with
`Request::spawn_tracked` participate in the drain. Size the timeout for the
longest accepted request and make handlers observe `Request::shutdown()`.
The drain timeout stops waiting. It does not forcibly cancel every task.

For WebSocket routes, configure `WebSocketOptions` heartbeat and idle
timeouts shorter than the edge idle timeout. The default drain behavior sends
`1001 Going Away`, so clients can reconnect during a rolling deployment.
Set `send_timeout` below the edge write timeout so one peer that stops reading
cannot retain the outbound writer or a blocked receive task indefinitely.
Size `outbound_queue_capacity` for the per-connection burst that should absorb
normal jitter. Use `try_send` for room or presence fan-out so a full queue is
handled for that peer instead of delaying every other recipient.
Advertise only subprotocols the application implements through
`WebSocketOptions::subprotocols`, ordered by server preference.
Authenticate the HTTP upgrade before it reaches the WebSocket callback. A
middleware can insert a cloneable identity extension and the route can opt in
with `WebSocketOptions::capture_extension::<CurrentUser>()`. The callback reads
it through `conn.context().extension::<CurrentUser>()`, along with route
parameters, headers and router state. Captured extensions are snapshots and do
not inherit request-middleware cleanup or persistence after the upgrade.
Expose `WebSocketMetrics` beside HTTP metrics to observe active connections,
message volume, connection duration, close reasons, send timeouts and full
outbound queues after response handoff.

## Terminate TLS at a trusted edge

A reverse proxy, load balancer or service mesh may terminate TLS. Enable TLS
inside the process when the connection from the proxy to the application is
untrusted or when the deployment requires end-to-end encryption.

Declare only the immediate proxy networks in `Server::trusted_proxies`.
Forwarded address headers from every other peer are ignored. Use the
rightmost untrusted address when making access-control or quota decisions.
Never trust a client-supplied forwarding header from a direct internet peer.

Set the public scheme and host policy at the edge. Enable HSTS only on an
HTTPS-only deployment after every subdomain is ready for it. WebSocket
origin checks and CSRF origin checks must use the browser-visible origin.

## Share state between replicas

In-memory sessions and rate limits are process-local. Use a remote backend
when multiple replicas must revoke sessions or enforce one quota.

Implement `SessionStore` for production session storage. The session
middleware returns `503` when a load, save, refresh or revocation fails.
This prevents a backend outage from becoming an anonymous request or a
reported login with no stored session.

Implement `RateLimitStore` with one atomic operation in the shared backend.
Use Redis `TIME` or an equivalent server clock, keep refill and debit in one
script, and return an error on backend failure. Do not retry an ambiguous
timeout after the backend may already have consumed a token.

Session-backed authentication usually needs no sticky routing. WebSockets,
SSE replay and other connection-local state need a consistent session at the
edge or an application-level shared channel.

## Bound work at every layer

Limits serve different failure modes and belong together:

| Limit | Protects against |
| --- | --- |
| `Server::max_connections` | Too many accepted sockets |
| `http1_header_read_timeout` | Slow request headers |
| `body_limit` or `BodyLimit` | Large buffered request bodies |
| `ConcurrencyLimit` | Too many simultaneous expensive handlers |
| `Timeout` | Handlers waiting on slow downstream work |
| `RateLimit` | Repeated credential attempts or tenant abuse |

Keep health checks outside expensive authentication and database work.
Password hashing belongs on a blocking thread pool and needs its own
concurrency bound. A route-level limiter can share one Redis quota across
credential endpoints while leaving health checks available.

### Keep slots for long-lived streams

A `ConcurrencyLimit` releases its slot at response handoff by default. When
SSE connections or downloads should hold a slot for their full body lifetime,
opt in with `hold_for_streaming_body()` and install the limiter with
`Router::scope` around only those routes. Full responses, `HEAD`,
informational, `204` and `304` statuses and upgrades still release at handoff;
stream end, errors, resets, disconnects and dropped bodies release exactly
once. A body already at end at handoff needs no guard.

Keep health checks and ordinary routes outside the streaming scope with their
own pool. When combined with `Compression`, a limiter outside compression wraps
the encoded stream; a limiter inside compression is released when encoding
finishes or the encoded body drops.

```rust,no_run
use std::time::Duration;

use desirable::{ConcurrencyLimit, Health, Request, Router, Sse};

let mut app = Router::new();
app.get("/healthz", Health::live());

app.scope(
  ConcurrencyLimit::new(32).hold_for_streaming_body(),
  |streams| {
    streams.get("/events", |req: Request| async move {
      let (sse, response) = Sse::new(&req, 16);
      tokio::spawn(async move {
        while sse.send_data("tick").await {
          tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            _ = sse.cancelled() => break,
          }
        }
      });
      Ok::<_, desirable::Error>(response)
    });
  },
);

app.scope(ConcurrencyLimit::new(64), |routes| {
  routes.post("/jobs", |_req: Request| async { "accepted" });
});
# let _ = app;
```

## Observe the deployed process

Install a tracing subscriber in the application. The framework emits request
spans and, with `Logger::structured()`, completion events containing method,
route template, status, duration and outcome. Keep raw URLs, cookies, tokens
and error details out of the access-log stream. Use server-side diagnostic
logs for backend failures.

`RequestId` and `TraceContext` correlate requests without making client
input authoritative. A request ID is safe to echo for support. A trace ID is
validated before propagation.

`Metrics::render_prometheus()` exposes counters and optional route labels.
Restrict `/metrics` at the ingress, a private listener or an application
bearer-token check. Metrics can reveal route names and traffic volume.

## Run as a service

A systemd unit should restart the process on failure, send `SIGTERM` for
shutdown and keep secrets outside the unit file.

```ini
[Service]
ExecStart=/usr/local/bin/my-desirable-app
Restart=on-failure
TimeoutStopSec=30
EnvironmentFile=/etc/my-desirable-app/environment
User=desirable
Group=desirable
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
```

`TimeoutStopSec` must exceed the readiness notice plus the server drain
timeout. Container orchestrators should use the same relationship between
their termination grace period, readiness removal and drain timeout.

## Roll out and roll back

1. Build and scan one artifact.
2. Apply backward-compatible migrations.
3. Start one new replica and wait for readiness.
4. Send a small traffic share and compare errors, latency, saturation and
   authentication outcomes.
5. Continue the rollout. Each old replica becomes unready, receives no new
   traffic for the notice window, then drains.
6. Remove obsolete configuration and schema only after the rollback window.

Before rollout, verify that the previous application version can run against
the migrated schema. Rollback means routing traffic back to that version and
reversing only application changes. Reversing a destructive migration needs
restored data and is a separate recovery procedure.

## Production checklist

- [ ] Secrets are injected at runtime and differ by environment.
- [ ] Migrations run once before serving replicas.
- [ ] Bootstrap commands are idempotent and never overwrite existing
      credentials.
- [ ] Liveness is dependency-free and readiness checks required services.
- [ ] The load balancer removes unready instances before the drain starts.
- [ ] Grace termination exceeds readiness notice plus drain timeout.
- [ ] Only known proxy networks may set forwarded client addresses.
- [ ] Production cookies are `Secure` and sessions have a bounded lifetime.
- [ ] Remote session and quota stores report errors and fail closed.
- [ ] Connection, body, request, authentication and rate limits are set.
- [ ] Logs omit credentials and metrics have restricted access.
- [ ] The previous release remains compatible with the current schema.
