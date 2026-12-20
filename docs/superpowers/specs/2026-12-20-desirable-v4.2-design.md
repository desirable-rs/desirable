# Desirable 4.2 — Structured access events

Keep the existing unit Logger and its formatted output. Logger::structured()
returns a separate middleware using the shared request completion boundary.
Each registration reached by a request produces one INFO event on
`desirable::access` when that target is enabled. No global subscriber or
format is installed. Skip capture before cloning identifiers when disabled.

Use the final selected route label and rendered response code. Record method,
route, status, duration_us and outcome. A response, including 101 or 500,
has outcome "response". A dropped dispatch has outcome "cancelled" and no
status. Time runs from middleware entry to response handoff or cancellation.
Record the end before calling observers. Drain metrics before log callbacks
outside the completion lock. Retaining Request must not defer the event.

Emit a root event to avoid inheriting the raw request span. Include a validated
trace_id from an earlier TraceContext. Only copy an earlier RequestId value
when explicitly enabled with with_request_id(). Keep raw URI, header values,
baggage and error messages out of default events. Existing spans and legacy
logs have separate policies.

Capture typed tracing fields over real HTTP. Compare status and route with
metrics for nested errors, fallbacks, overload, timeout, panic, HTTP/2 reset
and upgrades. Check request retention, repeated registrations, default privacy
and opt-in IDs. Preserve Rust 1.88 and the existing dependency set.
