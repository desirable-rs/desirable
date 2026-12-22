# Security policy

## Supported versions

Security fixes are provided for the latest released `6.x` version. Older
minor releases may receive fixes at the maintainers' discretion when the issue
is critical and backporting is low risk.

## Reporting a vulnerability

Report vulnerabilities privately through GitHub Security Advisories:

<https://github.com/desirable-rs/desirable/security/advisories/new>

Do not open a public issue for a suspected vulnerability.

Please include:

- the affected `desirable` version and enabled features
- a minimal reproduction or proof of concept
- the expected and observed behavior
- the security impact and any known prerequisites
- relevant logs, request traces or crash output

We aim to acknowledge reports within three business days, provide an initial
assessment within seven business days and coordinate disclosure within 90
days. These are best-effort targets for a small open-source project. We will
credit reporters who want attribution and will coordinate an advisory and
patched release before public disclosure.

## Scope

In scope:

- routing, path parameters and request dispatch
- request body limits and streaming uploads
- proxy trust and client IP resolution
- sessions, CSRF, CORS, security headers and rate limiting
- static-file path resolution and conditional requests
- TLS integration and protocol configuration
- WebSocket handshakes, framing limits, queues and shutdown behavior
- panic containment, task tracking and graceful drain

Out of scope:

- vulnerabilities in an application built with `desirable`
- third-party session, rate-limit or message-bus implementations
- reverse proxies, load balancers and operating-system configuration
- unsupported releases or modified framework source

See [docs/threat-model.md](docs/threat-model.md) for the trust boundaries and
existing mitigations.
