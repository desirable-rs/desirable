# Desirable 5.1 — Client messages in custom renderers

## Why this is first

The default renderer masks server errors. The global renderer example,
router example and composition application serialized Display instead.
That choice can expose I/O details, internal messages and panic text when
copied into an application. Display is still useful for diagnostics and
must stay unchanged. Applications already choose the status, format,
logging and request correlation policy.

## One additive operation

Use `Error::public_message(&self) -> &str` in a custom renderer. This
borrows a domain message or a static string. Do not allocate, log, consume
the error or impose a JSON schema. Only explicit 4xx messages cross the
boundary verbatim. The application is responsible for their content.

| Error | Client message |
| --- | --- |
| Explicit 400–499 status | Supplied message, including any untrusted input the application put there |
| Framework parsing, parameter and other 400 errors | `bad request` |
| Framework body limit or media type rejection | `request body too large` or `unsupported media type` |
| All 500–599 errors, including panic, I/O and explicit statuses | `internal server error` |
| Other status classes | `request failed` |

The helper does not replace the default policy. In particular, existing
default 400 bodies retain their diagnostic text. Existing custom renderers
continue receiving the original error. A serializer must still escape
values for its output context. No new dependency, feature flag, global
hook, content negotiation or automatic status rewrite.

## Acceptance

- Test explicit 400 and 409, framework body limits and parse failures,
  a non-error status, 500, 503 and a custom 5xx. Preserve Display.
- Send real requests through a nested JSON renderer. Assert status and
  complete body for an explicit conflict, parse error, panic and upstream
  failure. Check that a later success still works.
- Run the composition example tests and both renderer doctests. Keep the
  custom Display regression as evidence that existing policies still work.
- Run default and all-feature suites, isolated routing comparison, docs,
  MSRV, examples, advisories, packaging and semver against v5.0.0.
