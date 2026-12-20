# Redis adapters for desirable

Keep the Redis client in your application. Use a shared async pool with
bounded connection, command and checkout timeouts. Separate deployments
and policies into distinct key namespaces. Keep credentials, cookie values
and session data out of logs. These are adapter recipes, with no driver or
Redis server required by the framework.

## SessionStore

Implement the trait from [store.rs](../src/session/store.rs). Install the
adapter with `SessionManager::with_store`. Give every replica the same signing
key and cookie settings. A server-side cookie holds only a signed ID.

| Operation | Adapter behavior |
| --- | --- |
| load | GET the ID key, deserialize SessionData and verify the stored ID matches. Return None for a miss, invalid data or backend failure. |
| save | Store serialized data for legacy callers. Keep any deployment-wide retention cap. |
| save_with_ttl | Store data and its remaining lifetime together using [SET with PX](https://redis.io/docs/latest/commands/set/). Use positive integer milliseconds. Delete on zero and round positive fractions up. None means no manager deadline. |
| refresh | Atomically check existence, reject older timestamps and update only accessed plus the remaining TTL. Return false if the update fails. |
| remove | Delete the ID key. Repeated deletion should be harmless. |

For read-only refresh, use a bounded WATCH / GET / MULTI / SET XX PX / EXEC
transaction on one connection. Deserialize in Rust to compare timestamps
and preserve the latest application fields. Abort on a missing key. On a
watch conflict, restart from GET and subtract retry time from the supplied
TTL. Check the conditional SET result before returning true. A transaction
must not recreate a key removed by logout. Keep ID rotation and destructive
operations separate from refresh.

The existing save and remove signatures cannot propagate backend errors.
Record failures and alert on revocation errors. A failed delete can leave
a session live. For applications requiring confirmed revocation before
success, perform a fallible backend operation at the application boundary.
A concurrent full write also needs application-level coordination with
logout, such as a revocation marker checked atomically when writing.

## RateLimitStore

Use one key per policy and identity. Keep IP, verified application ID and
anonymous keys distinct, matching [RateLimitKey](../src/middleware/rate_limit.rs).
Pass the adapter as an Arc to `RateLimit::with_store`. Shared adapters must
satisfy RefUnwindSafe. Check the bounds of the chosen client and pool.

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
