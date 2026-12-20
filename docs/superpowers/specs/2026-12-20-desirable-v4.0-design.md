# Desirable 4.0 design

Keep Rust 1.88 and HTTP behavior. Make public enums extensible and store explicit
statuses directly. Keep the default 5xx renderer opaque. Encapsulate router
registration and response storage. Expose registered method and path templates
including mounts without handing out mutable dispatch tables. Keep typed state
layers as the single source of router state.

Share static file policy across file and directory endpoints while keeping index
selection local to directories. Replace chrono with time using RFC 3339 on the
wire and parse TLS material through rustls pki-types. Verify against a signed
3.14 cookie, mounted routes, file responses and the full feature matrix.
