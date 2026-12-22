# Threat model

This document describes the security boundaries of `desirable` 6.x. It is a
working model for code review, fuzzing and future external assessment.

## Assets

- process availability and memory
- request bodies and uploaded files
- session identifiers and server-side session data
- credentials and authorization state carried by middleware
- response integrity and routing decisions
- long-lived WebSocket connections and background work

## Trust boundaries

### Network to Hyper

All request bytes, framing, header names and values, HTTP versions and body
chunks are untrusted. Hyper owns wire parsing and protocol state. `desirable`
relies on Hyper for malformed framing rejection and applies framework limits
before application code consumes request data.

### Request to router

The request method, URI path, query and route captures are untrusted. Route
patterns are developer-controlled and are compiled at registration time. The
matcher bounds competing captures, tolerates malformed or unusual UTF-8 paths
and returns a normal response for misses and method mismatches.

### Reverse proxy to listener

Forwarded headers are untrusted unless the immediate peer matches
`Server::trusted_proxies`. `X-Forwarded-For`, `X-Forwarded-Proto` and
`X-Forwarded-Host` influence client identity, scheme or host only through that
trust boundary. Deployments behind a proxy must configure the proxy networks
explicitly.

### Application middleware to handler

Middleware and handlers are trusted application code. They may mutate the
request, inject typed state and return arbitrary responses. Middleware that
forwards to another service must apply its own outbound authorization and
response validation.

### Listener to background work

Tasks spawned with `Request::spawn_tracked`, SSE producers and WebSocket
sessions are owned by the listener lifecycle. Draining stops new admission and
bounds shutdown waiting. Work spawned directly with `tokio::spawn` is outside
framework tracking and remains the application's responsibility.

## Untrusted inputs and mitigations

| Surface | Untrusted input | Current mitigation |
|---|---|---|
| HTTP framing | headers, versions, chunked bodies, resets | Hyper parser, header-read timeout, connection and body limits |
| Routing | method, path, UTF-8 segments, wildcard depth | Ordered segment trie, bounded capture state, seeded differential tests and fuzz target |
| Request bodies | length, chunk order, JSON, urlencoded, multipart | 2 MiB server default, middleware override, streaming limits and bounded oversized drain |
| Proxy headers | forwarded address, scheme and host | Immediate-peer allowlist through `trusted_proxies` |
| Cookies and sessions | IDs, signatures, stale or replayed cookies | HMAC validation, server-side expiry, fixation defense and fail-closed stores |
| CSRF and CORS | origins, fetch metadata, tokens | Origin-aware CSRF, constant-time token comparison, explicit origin policy and `Vary` |
| Static files | paths, traversal attempts, ranges and validators | `resolve_within`, symlink checks, single-range handling and precondition validation |
| Uploads | filenames, sizes, cancellation and partial writes | Body limits, streaming parsing, atomic temporary-file commit and cleanup guards |
| WebSocket | origin, subprotocols, frame size, slow consumers | Origin policy, strict negotiation, message limits, heartbeats, send timeout and bounded outbound queues |
| Shutdown | slow in-flight work and long-lived streams | Readiness signal, drain notice, connection graceful shutdown, task tracker and drain deadline |

## Security properties

The framework aims to preserve these properties:

1. A malformed or hostile request produces a response or a bounded connection
   close. It does not panic the process or leave a connection permanently
   stuck.
2. Request data cannot select a route pattern, proxy trust decision or static
   filesystem path outside the configured boundary.
3. Session and rate-limit backend failures fail closed when the middleware
   contract requires persistence.
4. Shutdown stops admitting new tracked work and waits for work already
   admitted, subject to the configured drain deadline.
5. WebSocket delivery is bounded per connection. A slow peer cannot create an
   unbounded outbound queue.

## Residual risks

- `panic = "abort"` terminates the process on panic. Panic containment applies
  only to unwind builds.
- A compromised dependency or build environment is outside the framework's
  runtime boundary.
- Applications remain responsible for authentication policy, authorization,
  secrets, tenant isolation and outbound request security.
- Distributed sessions, rate limits, message ordering and offline delivery
  require application-selected shared infrastructure.
- The project has not yet undergone a third-party security audit.
- WebSocket compression and in-process request-body decompression are not
  implemented in 6.5.0.

## Audit focus

An external assessment should prioritize:

1. router pattern compilation, matching ambiguity and resource bounds
2. proxy trust, client IP and scheme/host derivation
3. session fixation, revocation, expiration and fail-closed behavior
4. body limits across HTTP/1.1, HTTP/2, multipart and cancellation
5. static-file resolution, symlinks, ranges and conditional headers
6. WebSocket handshake, framing, queue admission and shutdown
7. panic boundaries, task tracking and drain deadlines
