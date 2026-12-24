# Redis adapters for desirable

Keep the Redis client in your application. Use a shared async pool with
bounded connection, command and checkout timeouts. Separate deployments
and policies into distinct key namespaces. Keep credentials, cookie values
and session data out of logs. These are adapter recipes, with no driver or
Redis server required by the framework.

## SessionStore

Implement [`SessionStore`](../src/session/store.rs) and install it with
`SessionManager::with_store`. The session middleware fails closed. A backend
error stops the request with a generic `503` instead of starting an anonymous
session or reporting a login that was never stored.

Give every replica the same signing key and cookie settings. A server-side
cookie holds only a signed ID.

| Operation | Adapter behavior |
| --- | --- |
| load | GET the ID key, deserialize `SessionData` and verify the stored ID matches. Return `Ok(None)` for a miss. Return `Err` for a Redis or decoding failure. |
| save | Store serialized data and its remaining lifetime together using [SET with PX](https://redis.io/docs/latest/commands/set/). Use positive integer milliseconds. Delete on zero and round positive fractions up. `None` means no deadline. |
| refresh | Atomically check existence, reject older timestamps and update only `accessed` plus the remaining TTL. Preserve concurrent full writes and never recreate a deleted key. Return `Ok(false)` when the entry no longer exists and `Err` when the backend cannot answer. |
| remove | Delete the ID key. Repeated deletion is harmless. Return `Err` when Redis cannot confirm the operation. |

For read-only refresh, compare and swap the exact stored value. Read and
decode in Rust, compare the timestamps, update `accessed`, then atomically
replace the value only when the stored bytes still match. Retry a bounded
number of times after a concurrent full write. A missing key stays missing,
so refresh cannot undo logout. Return an error when contention remains
unresolved rather than pretending that renewal succeeded.

`SessionLayer` owns the fail-closed ordering. Load errors stop before the
handler. Save and refresh errors replace the handler response with a generic
`503` and emit no session cookie. A failed logout or ID-rotation revocation
returns `503` so the client can retry while the old session is still live.
Direct manager callers use `SessionManager::persist_session` and
`SessionManager::revoke_session`, which return framework results.

## RateLimitStore

Use one key per policy and identity. Keep IP, verified application ID and
anonymous keys distinct, matching [RateLimitKey](../src/middleware/rate_limit.rs).
Pass the adapter as an Arc to `RateLimit::with_store`. Shared adapters must
satisfy RefUnwindSafe. Check the bounds of the chosen client and pool.

With the optional `redis` feature the framework ships
[`RedisRateLimitStore`](../src/middleware/redis_rate_limit.rs): an atomic Lua
token bucket that reads Redis `TIME` and stores the bucket with a bounded
TTL. Use `RateLimit::with_redis(connection)` or construct it with a custom
key prefix. `RateLimit::except` / `skip_paths` exempt paths (health checks,
metrics, provider callbacks), `RateLimit::for_path` and
`Router::rate_limit_for` select a separate namespaced bucket for matching
paths, and `RateLimit::on_store_error` chooses `Reject` (default 503),
`Allow` or `MemoryFallback` when the backend fails.

Use one [atomic Redis script](https://redis.io/docs/latest/develop/programmability/eval-intro/)
for each acquisition. Use [Redis TIME](https://redis.io/docs/latest/commands/time/)
for a consistent clock across application replicas.

1. Validate capacity and refill rate. For a positive rate, initialize a
   missing bucket at capacity and read its last refill time.
2. Add elapsed seconds times refill rate, clamping negative elapsed time to
   zero and the result to capacity. Keep fractional tokens.
3. Consume one token if available. Otherwise compute the delay in seconds
   as (1 − tokens) / refill rate. Persist the balance and timestamp even
   when denying. Expire no sooner than the time needed to refill completely.
   A non-refilling quota requires a separate reset or retention policy.
4. Return Allow or Deny with the delay. Map backend errors to Err so the
   middleware stops dispatch with 503. Avoid blindly retrying an ambiguous
   timeout because the first operation may have consumed a token.

Test the adapter with two replicas sharing a burst, separate tenant keys,
expiry, simultaneous logout and refresh, and a simulated backend outage.
