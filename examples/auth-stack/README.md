# Authentication reference application

This application is a deployment-oriented reference for desirable. It combines:

- PostgreSQL users, roles and permissions managed by embedded SQLx migrations.
- Argon2id password hashing on Tokio's blocking pool with a shared concurrency
  bound.
- Redis-backed, signed, server-side sessions using `FallibleSessionStore`.
- Fail-closed session behavior. Redis errors return `503` instead of creating
  an anonymous replacement session or reporting a login that was not stored.
- Redis token-bucket quotas shared by login and token issuance across replicas.
- CSRF double-submit protection for cookie-authenticated mutations.
- Short-lived HS256 bearer JWTs alongside cookie sessions.
- Permission checks loaded from PostgreSQL for each protected request, so role
  changes apply to both authentication modes immediately.
- Separate liveness, dependency readiness, structured logs, request IDs,
  route metrics, body limits, request timeouts, concurrency limits and
  graceful drain windows.

It is still an authentication reference, not a complete account system. It
does not implement registration, password reset, email verification, MFA,
key rotation or account administration screens. The database password in the
local Compose file is only for local development.

## Commands

| Command | Purpose |
| --- | --- |
| `migrate` | Apply the embedded PostgreSQL migrations and exit |
| `bootstrap-admin` | Create the configured administrator once and assign the admin role |
| `serve` | Serve HTTP traffic, the default when no command is given |
| `help` | Print command help |

`serve` never applies migrations and never changes an existing password.
Running `bootstrap-admin` again assigns the admin role if needed but leaves
an existing password hash unchanged. This makes migration and account setup
safe as separate deployment jobs.

## Run locally

Start PostgreSQL and Redis from the repository root:

```sh
docker compose -f examples/auth-stack/compose.yaml up -d
cp examples/auth-stack/.env.example examples/auth-stack/.env
```

Replace the placeholder signing secrets and administrator password in
`examples/auth-stack/.env`. Generate independent values with:

```sh
openssl rand -hex 32
```

Put separate results in `SESSION_SIGNING_KEY` and `JWT_SECRET`. Do not reuse
the example values or commit a populated `.env`.

Export the file, then run the three phases from the examples workspace:

```sh
set -a
. examples/auth-stack/.env
set +a

cd examples
cargo run -p example-auth-stack -- migrate
cargo run -p example-auth-stack -- bootstrap-admin
cargo run -p example-auth-stack -- serve
```

`COOKIE_SECURE=false` is required for plain local HTTP. Production traffic
behind HTTPS must use `COOKIE_SECURE=true`, which is the default when the
variable is omitted. The session cookie is `HttpOnly` and `SameSite=Lax`.
The frontend reads the separate `csrf_token` cookie and sends its value in
`X-CSRF-Token` on mutating requests.

## Run the container stack

The default Compose services remain PostgreSQL and Redis only. The `app`
profile adds migration, bootstrap and serving containers:

```sh
cp examples/auth-stack/.env.example examples/auth-stack/.env
# Replace all required placeholder values in the copied file.

docker compose -f examples/auth-stack/compose.yaml --profile app \
  run --rm bootstrap-admin
docker compose -f examples/auth-stack/compose.yaml --profile app \
  up -d --build app
```

`bootstrap-admin` depends on the one-shot `migrate` service, and `app` waits
for migration completion plus healthy PostgreSQL and Redis services. The
application image runs as an unprivileged user. Build the image from the
repository root because the example uses the local desirable crate:

```sh
docker build \
  -f examples/auth-stack/Dockerfile \
  -t desirable-auth-reference:local .
```

## Exercise the endpoints

Check process liveness and full dependency readiness:

```sh
curl -i http://127.0.0.1:3000/healthz
curl -i http://127.0.0.1:3000/readyz
```

`/healthz` does not contact PostgreSQL or Redis. `/readyz` returns `503`
during shutdown or when either dependency fails its two-second check.

### Cookie sessions

Get the CSRF cookie, then send its value in `X-CSRF-Token`:

```sh
curl -i -c /tmp/auth-cookies http://127.0.0.1:3000/csrf
```

Read `csrf_token` from `/tmp/auth-cookies` and set it in the shell:

```sh
export CSRF_TOKEN='the-value-of-the-csrf_token-cookie'
curl -i -b /tmp/auth-cookies -c /tmp/auth-cookies \
  -H "X-CSRF-Token: $CSRF_TOKEN" -H 'Content-Type: application/json' \
  -d "{\"username\":\"$ADMIN_USERNAME\",\"password\":\"$ADMIN_PASSWORD\"}" \
  http://127.0.0.1:3000/session/login
curl -i -b /tmp/auth-cookies http://127.0.0.1:3000/session/me
curl -i -b /tmp/auth-cookies http://127.0.0.1:3000/session/reports
curl -i -b /tmp/auth-cookies -X POST -H "X-CSRF-Token: $CSRF_TOKEN" \
  http://127.0.0.1:3000/session/logout
```

An authenticated user without `reports:read` receives `403`. A request
without a valid session receives `401`. Replaying a cookie after logout
cannot restore the Redis session.

### Bearer tokens

Token issuance is exempt from CSRF because it does not use the cookie session.
It shares the Redis credential quota and password-work limit with login:

```sh
TOKEN=$(curl -s -X POST -H 'Content-Type: application/json' \
  -d "{\"username\":\"$ADMIN_USERNAME\",\"password\":\"$ADMIN_PASSWORD\"}" \
  http://127.0.0.1:3000/jwt/token | sed -n 's/.*"access_token":"\([^"]*\)".*/\1/p')
curl -i -H "Authorization: Bearer $TOKEN" http://127.0.0.1:3000/jwt/me
curl -i -H "Authorization: Bearer $TOKEN" http://127.0.0.1:3000/jwt/reports
```

JWTs expire after 15 minutes. User existence and permissions are reloaded
from PostgreSQL for each request.

### Metrics

Leave `METRICS_TOKEN` empty to disable `/metrics`. When it contains at least
16 random bytes:

```sh
curl -i -H "Authorization: Bearer $METRICS_TOKEN" \
  http://127.0.0.1:3000/metrics
```

The endpoint returns Prometheus text with aggregate and route-template
counters. Protect this endpoint at the ingress even when the application
bearer token is enabled.

## Operational defaults

| Variable | Default | Notes |
| --- | --- | --- |
| `BIND_ADDR` | `127.0.0.1:3000` | Use `0.0.0.0:3000` in a container |
| `DATABASE_MAX_CONNECTIONS` | `10` | Must be positive |
| `MAX_CONNECTIONS` | `10000` | Accepted socket cap |
| `REQUEST_BODY_LIMIT_BYTES` | `65536` | Credentials are small |
| `REQUEST_TIMEOUT_SECS` | `30` | End-to-end handler budget |
| `HEADER_READ_TIMEOUT_SECS` | `10` | Slow-client protection |
| `DRAIN_NOTICE_SECS` | `5` | Readiness window before listener close |
| `DRAIN_TIMEOUT_SECS` | `15` | Remaining connection and task drain |
| `TRUSTED_PROXIES` | empty | Comma-separated IPs or CIDR networks |
| `METRICS_TOKEN` | empty | Disables `/metrics` |

The Redis session adapter stores each value and TTL in one `SET` command.
Read-only renewal uses compare-and-swap, so a concurrent full write wins and
logout cannot be undone. Login and token issuance share a burst of 10 and
refill at 0.2 tokens per second. Backend errors return `503`.

For rollout order, proxy trust, TLS termination, scaling and rollback, see the
[deployment guide](../../docs/deployment.md) and
[upgrade guide](../../docs/upgrading.md).
