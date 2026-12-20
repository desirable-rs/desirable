# 4.0.1 — Content coding selection

Both dynamic gzip and precompressed siblings currently accept token prefixes
and ignore weights. Use one private parser for all Accept-Encoding field lines.
Parse weights as integer thousandths. Exact names override wildcard. For
duplicate names take the minimum, so an explicit refusal always wins. Treat
invalid weights as refusals for the named coding. Prefer higher weights, then
Brotli over gzip. An explicit higher identity weight suppresses compression.
Absent identity remains a fallback. Missing or empty fields keep plain output.

Keep the current identity fallback when no supported coding is available.
Global 406 handling and media type negotiation are outside this patch.
Preserve Vary for eligible identity responses, including dynamic streams.
Exercise both paths over sockets and verify conditional, HEAD and range
responses against the selected file. No new public types or dependencies.
