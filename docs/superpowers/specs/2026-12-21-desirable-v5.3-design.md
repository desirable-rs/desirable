# Desirable 5.3.0 reliability design

## Theme

Make failure paths finish what they start.

Desirable already contains handlers in a panic, bounds buffered bodies,
drains unread oversized bodies, caps connections, and tracks shutdown work.
The remaining reliability risk is at resource boundaries: an operating-system
file, a streaming upload, a TLS handshake, or an SSE producer can outlive the
request or listener that created it. Version 5.3.0 makes those boundaries
explicit and tests them over real sockets.

The release stays additive in its public API. It adds no dependency and no
feature flag. Existing handlers keep compiling and existing success behavior
is unchanged.

## Compatibility

Two failure-path behaviors become more deterministic:

- `Request::save_body_to` previously truncated the destination before reading
  the body and left a partial file after an error. It now writes a sibling
  temporary file and renames it only after the complete body has been written
  and flushed. An existing destination survives every failed or cancelled
  save.
- A streaming request body that crosses its configured limit now consumes a
  bounded suffix before yielding `413 Payload Too Large`. This matches the
  buffered-body path and lets an HTTP/1.1 connection receive the response and
  remain reusable when the client has already sent the complete body.

Applications that depended on observing a partial upload during the request
must write through `body_stream` themselves. `save_body_to` documents a
complete-file contract.

## Unix socket ownership

`Server::bind_unix` currently removes any path before binding. That can unlink
a live server's socket or an unrelated regular file. The replacement follows
the filesystem object instead:

1. Try to bind first.
2. If the path is in use, remove it only when it is a socket and a bounded
   connect probe reports that no listener owns it.
3. Never remove a regular file, symlink, directory, active socket, or socket
   whose state cannot be established.
4. Remember the bound socket's device and inode. On every exit path, remove the
   path only if it still identifies that exact socket.

The cleanup guard is owned by the `run_with_shutdown` future, so normal
return, listener error, task cancellation, and panic all release the path
without deleting a replacement created after the server stopped.

## Atomic upload files

`save_body_to` creates a uniquely named temporary file in the destination
directory. Keeping it beside the destination makes the final rename stay on
one filesystem. The sequence is:

1. Create the temporary file with `create_new` so concurrent uploads cannot
   share a name.
2. Stream and flush the complete body.
3. Close the file, then rename the temporary path over the destination.
4. Disarm the cleanup guard only after the rename succeeds.

Any read, limit, write, flush, or rename error returns through the existing
error type. A drop guard makes one best-effort unlink attempt if the future is
cancelled before commit. The destination is replaced atomically on success
and remains unchanged on failure. Memory use stays at one body chunk.

The guard uses a single synchronous unlink during `Drop`. This is deliberate:
spawning cleanup would make cancellation depend on a runtime that may already
be shutting down.

## Oversized streaming bodies

`RequestBodyStream` returns chunks incrementally. When a chunk crosses the
limit, returning immediately leaves the rest of the HTTP body unread. Closing
the connection with unread request bytes can reset TCP before the client reads
the `413`.

After the crossing, the stream enters a bounded drain state. It discards data
until EOF, an HTTP body error, the existing 8 MiB drain cap, or the existing
five-second drain deadline, then yields `Error::BodyTooLarge` once. Further
polls return `None`. The handler still never receives bytes beyond the limit.

The same constants and outcome as `collect_body_limited` are used, so buffered
and streaming reads agree on both status and connection lifecycle.

## TLS handshake cancellation

An accepted TCP connection waiting for a TLS ClientHello is tracked by the
listener. The handshake already has a ten-second timeout, but it does not
observe listener shutdown. A silent peer can therefore hold a connection
permit and delay graceful shutdown until the timeout or drain deadline.

The handshake future is selected against the listener shutdown token. Once
draining starts, the task drops the socket and permit immediately. The
ten-second timeout still protects normal serving.

## SSE replay ownership

`SseReplay::subscribe` starts a pump task that forwards retained and live
frames. On a listener request, the pump is admitted through
`Request::spawn_tracked` so shutdown waits for it alongside connection work.
The in-memory test client has no listener tracker and keeps using Tokio's
local spawn path. If admission reports that draining has started, no pump is
started and the response body closes immediately.

## Verification

The release adds deterministic tests for:

- stale socket replacement, active socket protection, non-socket preservation,
  graceful cleanup, and replacement inode protection;
- complete upload commit, preservation of an existing destination on limit or
  client-abort failure, and temporary-file cleanup after cancellation;
- reuse of one HTTP/1.1 connection after an oversized streaming upload;
- prompt listener shutdown while a TLS client holds an incomplete handshake;
- tracked SSE replay shutdown;
- seeded adversarial routing paths in the isolated differential oracle;
- multi-threaded connection churn followed by a health request.

The complete release gate remains formatting, Clippy with warnings denied,
default and all-feature tests, MSRV 1.88, rustdoc with warnings denied, the
examples workspace, the isolated routing oracle, and package verification.
