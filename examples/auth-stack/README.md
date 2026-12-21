# Authentication stack example

This runnable example combines:

- PostgreSQL user, role, and permission tables managed by SQLx migrations.
- Argon2id password hashing with a per-password random salt.
- Redis-backed, signed, server-side cookie sessions with session ID rotation.
- CSRF double-submit protection for cookie-authenticated requests.
- Short-lived HS256 bearer JWTs alongside cookie sessions.
- Permission checks loaded from PostgreSQL on each protected request, so role
  changes take effect immediately for both authentication modes.

The sample seeds one administrator from environment variables at startup. It is
for learning and local development, not a complete account-management system:
there is no registration, password reset, email verification, or production
rate-limiting policy.

## Run locally

From the repository root:

```sh
docker compose -f examples/auth-stack/compose.yaml up -d
cp examples/auth-stack/.env.example examples/auth-stack/.env
# Replace the placeholder secrets and admin password in that file first.
set -a
. examples/auth-stack/.env
set +a
cargo run -p example-auth-stack
```

Generate separate secrets with `openssl rand -hex 32` and put each result in
`SESSION_SIGNING_KEY` and `JWT_SECRET`. Do not reuse the example credentials
or commit a populated `.env`. For a local HTTP server `COOKIE_SECURE=false`
is needed; set it to `true` behind HTTPS in deployment. The session cookie
uses HttpOnly and SameSite=Lax. Keep the CSRF token cookie readable by the
frontend and send it back as `X-CSRF-Token`.

The server applies migrations and upserts `ADMIN_USERNAME` with
`ADMIN_PASSWORD`, assigning the `admin` role. Changing the password env var
changes the seeded password on the next startup.

## Exercise both auth modes

Get the CSRF cookie, then use its value from `csrf_token` as the request header:

```sh
curl -i -c /tmp/auth-cookies http://127.0.0.1:3000/csrf
```

Read `csrf_token` from `/tmp/auth-cookies` and set `CSRF_TOKEN` before posting:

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

For an authenticated user without `reports:read`, `/session/reports` returns
`403`; a request without a valid session returns `401`.

Mint a JWT and call the same permission-protected resource:

```sh
TOKEN=$(curl -s -X POST -H 'Content-Type: application/json' \
  -d "{\"username\":\"$ADMIN_USERNAME\",\"password\":\"$ADMIN_PASSWORD\"}" \
  http://127.0.0.1:3000/jwt/token | sed -n 's/.*"access_token":"\([^"]*\)".*/\1/p')
curl -i -H "Authorization: Bearer $TOKEN" http://127.0.0.1:3000/jwt/reports
```

The Redis-backed session is revoked server-side on logout. JWTs are stateless
and expire after 15 minutes; in this example an account/role change takes
effect immediately because the user and permissions are reloaded from
PostgreSQL for every request.

`SessionStore` currently has no fallible methods, so this example logs Redis
store failures but cannot return them to the session middleware. Review that
framework interface limitation before using a custom store where fail-closed
behavior is required.
