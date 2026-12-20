//! gzip response compression middleware.
//!
//! Enabled by the `compression` cargo feature.
//!
//! [`Compression`] gzips eligible responses when the client advertises
//! `gzip` support: buffered bodies as well as streamed ones (generated
//! output, static files without a precompressed sibling). Server-sent events
//! are left alone — a gzip stream buffers, which would delay events — and
//! static files should prefer precompressed `.gz`/`.br` siblings
//! (`ServeDir::precompressed`) to save the per-request CPU.
//!
//! # Example
//!
//! ```rust
//! # use desirable::{Router, test::TestServer};
//! # #[tokio::main]
//! # async fn main() {
//! let mut app = Router::new();
//! app.with(desirable::Compression::new());
//! app.get("/", |_| async { "a".repeat(1024) });
//!
//! # let server = TestServer::spawn(app).await;
//! # let res = server
//! #   .request_with("GET", "/", &[("accept-encoding", "gzip")], None)
//! #   .await;
//! # assert_eq!(res.header("content-encoding").unwrap(), "gzip");
//! # server.shutdown().await.unwrap();
//! # }
//! ```

use crate::body::BoxError;
use crate::{Body, Middleware, Next, Request, Result};
use async_compression::tokio::write::GzipEncoder;
use bytes::Bytes;
use http_body::Body as _;
use http_body::Frame;
use http_body_util::combinators::BoxBody;
use hyper::header::{self, HeaderMap, HeaderValue};
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::AsyncWrite as _;

/// Minimum body size worth compressing (bytes).
const MIN_SIZE: usize = 256;

/// Largest data frame the streaming encoder hands to hyper at a time.
const MAX_FRAME: usize = 64 * 1024;

/// Content types that are already compressed or compress poorly.
const SKIP_TYPE_PREFIXES: &[&str] = &[
  "image/",
  "video/",
  "audio/",
  "application/octet-stream",
  "application/zip",
  "application/gzip",
  "application/pdf",
  "application/wasm",
];

/// Case-insensitive ASCII `starts_with` for a trimmed string — no
/// allocation (both checks run per request).
fn starts_with_ignore_case(part: &str, prefix: &str) -> bool {
  let part = part.trim();
  part.len() >= prefix.len()
    && part.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// Returns the response's `Content-Type` and whether it starts with `prefix`.
fn content_type_is(headers: &HeaderMap, prefix: &str) -> bool {
  headers
    .get(header::CONTENT_TYPE)
    .and_then(|v| v.to_str().ok())
    .is_some_and(|ct| starts_with_ignore_case(ct, prefix))
}

/// Returns true when the response's content type is worth compressing.
fn compressible(headers: &HeaderMap) -> bool {
  let Some(ct) = headers
    .get(header::CONTENT_TYPE)
    .and_then(|v| v.to_str().ok())
  else {
    return false;
  };
  !SKIP_TYPE_PREFIXES
    .iter()
    .any(|prefix| starts_with_ignore_case(ct, prefix))
}

/// Whether `Vary` already lists `Accept-Encoding`.
fn varies_on_accept_encoding(headers: &HeaderMap) -> bool {
  headers
    .get_all(header::VARY)
    .iter()
    .filter_map(|value| value.to_str().ok())
    .flat_map(|value| value.split(','))
    .any(|token| token.trim().eq_ignore_ascii_case("accept-encoding"))
}

/// Adds `Accept-Encoding` to `Vary`, keeping whatever else the response
/// varies on (one header, every token). Without it a shared cache may hand
/// the gzip variant to a client that never asked for it.
fn add_vary_accept_encoding(headers: &mut HeaderMap) {
  if varies_on_accept_encoding(headers) {
    return;
  }
  let existing: Vec<&HeaderValue> = headers.get_all(header::VARY).iter().collect();
  if existing.is_empty() {
    headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    return;
  }
  let mut combined = String::new();
  for value in existing {
    if let Ok(value) = value.to_str() {
      if !combined.is_empty() {
        combined.push_str(", ");
      }
      combined.push_str(value.trim());
    }
  }
  if !combined.is_empty() {
    combined.push_str(", ");
  }
  combined.push_str("Accept-Encoding");
  headers.remove(header::VARY);
  if let Ok(value) = HeaderValue::from_str(&combined) {
    headers.insert(header::VARY, value);
  }
}

/// Weakens a strong `ETag` (`"x"` → `W/"x"`): the encoded bytes are no
/// longer the bytes the validator describes, and `If-Range` uses strong
/// comparison. Weak validators and responses without an `ETag` are untouched.
fn weaken_etag(headers: &mut HeaderMap) {
  let Some(etag) = headers.get(header::ETAG).and_then(|v| v.to_str().ok()) else {
    return;
  };
  if !etag.starts_with('"') {
    return;
  }
  if let Ok(weak) = HeaderValue::from_str(&format!("W/{etag}")) {
    headers.insert(header::ETAG, weak);
  }
}

/// Marks a response as gzip-coded: the `Content-Encoding`, the `Vary`, and
/// the weakened `ETag`.
fn mark_encoded(headers: &mut HeaderMap) {
  headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
  add_vary_accept_encoding(headers);
  weaken_etag(headers);
}

/// What a `Compression` middleware instance encodes.
#[derive(Clone, Copy, Debug)]
struct Settings {
  /// Encode `Body::Streaming` responses too.
  streaming: bool,
}

impl Default for Settings {
  fn default() -> Self {
    Self { streaming: true }
  }
}

/// gzip response compression (feature `compression`).
///
/// When the client sends `Accept-Encoding: gzip` and the response is
/// eligible, its body is gzipped, `Content-Encoding: gzip` and
/// `Vary: Accept-Encoding` are set, and a strong `ETag` is weakened.
///
/// A response is skipped when:
///
/// - the client did not accept gzip,
/// - the status is not `2xx`, is `206 Partial Content` (a range addresses the
///   coded representation, so it must stay byte-exact), or a
///   `Content-Encoding` header already exists (e.g. `identity`, to opt a
///   response out),
/// - the `Content-Type` is already-compressed media (images, video, …) or —
///   for streamed bodies — `text/event-stream`,
/// - the body is smaller than 256 bytes (a stream is skipped only when its
///   exact size is known), or
/// - streaming compression is turned off and the body is streamed.
///
/// Streamed bodies lose their `Content-Length` (the encoded size is not
/// known in advance) and are sent with chunked encoding or HTTP/2 data
/// frames.
///
/// Configure with [`Compression::builder`], e.g.
/// `Compression::builder().streaming(false).build()` keeps the pre-3.10
/// behavior where streamed bodies pass through untouched.
#[derive(Clone, Debug, Default)]
pub struct Compression;

/// Builder for a [`Compression`] middleware with explicit settings.
#[derive(Clone, Copy, Debug, Default)]
pub struct CompressionBuilder(Settings);

/// A [`Compression`] middleware with explicit settings, as built by
/// [`CompressionBuilder::build`].
#[derive(Clone, Copy, Debug)]
pub struct ConfiguredCompression(Settings);

impl Compression {
  /// Creates the middleware with the default settings: buffered and
  /// streamed eligible bodies are gzipped.
  #[must_use]
  pub fn new() -> Self {
    Self
  }

  /// Starts configuring the middleware.
  #[must_use]
  pub fn builder() -> CompressionBuilder {
    CompressionBuilder::default()
  }

  /// Returns true when the request's `Accept-Encoding` mentions gzip.
  fn accepts_gzip(req: &Request) -> bool {
    req
      .header("accept-encoding")
      .and_then(|v| v.to_str().ok())
      // Simplified negotiation: presence of the token, ignoring q-values.
      .is_some_and(|v| {
        v.split(',')
          .any(|part| starts_with_ignore_case(part, "gzip"))
      })
  }
}

impl CompressionBuilder {
  /// Creates a builder with the default settings.
  #[must_use]
  pub fn new() -> Self {
    Self::default()
  }

  /// Whether streamed bodies (`Body::Streaming`) are encoded. On by default;
  /// turn it off to keep streamed responses byte-exact with their
  /// `Content-Length`, as before 3.10.
  #[must_use]
  pub fn streaming(mut self, yes: bool) -> Self {
    self.0.streaming = yes;
    self
  }

  /// Builds the middleware.
  #[must_use]
  pub fn build(self) -> ConfiguredCompression {
    ConfiguredCompression(self.0)
  }
}

#[async_trait::async_trait]
impl Middleware for Compression {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    compress(req, next, Settings::default()).await
  }
}

#[async_trait::async_trait]
impl Middleware for ConfiguredCompression {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    compress(req, next, self.0).await
  }
}

/// gzips `data` in memory, or returns `None` if the encoder fails.
async fn gzip_bytes(data: &[u8]) -> Option<Vec<u8>> {
  use tokio::io::AsyncWriteExt as _;

  let mut encoder = GzipEncoder::new(Vec::with_capacity(data.len() / 2));
  if encoder.write_all(data).await.is_err() || encoder.shutdown().await.is_err() {
    return None;
  }
  Some(encoder.into_inner())
}

async fn compress(req: Request, next: Next<'_>, settings: Settings) -> Result {
  let accepts = Compression::accepts_gzip(&req);
  let mut response = next.run(req).await;

  if !accepts {
    return response;
  }
  let Ok(res) = &mut response else {
    return response;
  };
  let headers = res.headers();
  let status_ok = res.status().is_success()
    // A range addresses the coded representation: encoding the slice
    // afterwards would yield gzip(range), not range(gzip).
    && res.status() != hyper::StatusCode::PARTIAL_CONTENT;
  let already_encoded = headers.contains_key(header::CONTENT_ENCODING);
  let compressible_type = compressible(headers);
  let is_event_stream = content_type_is(headers, "text/event-stream");
  let exact_size = res.as_inner().body().size_hint().exact();
  let stream_eligible = settings.streaming
    && compressible_type
    && !is_event_stream
    && exact_size.is_none_or(|len| len >= MIN_SIZE as u64);
  if !status_ok || already_encoded || !compressible_type {
    return response;
  }

  let body = std::mem::take(res.as_inner_mut().body_mut());
  match body {
    Body::Full(data) if data.len() >= MIN_SIZE => {
      match gzip_bytes(&data).await {
        Some(compressed) => {
          let headers = res.headers_mut();
          headers.insert(
            header::CONTENT_LENGTH,
            HeaderValue::from_str(&compressed.len().to_string())
              .expect("a byte count is a valid header value"),
          );
          mark_encoded(headers);
          *res.as_inner_mut().body_mut() = Body::Full(Bytes::from(compressed));
        }
        // Compression failed: serve the original body unchanged.
        None => *res.as_inner_mut().body_mut() = Body::Full(data),
      }
    }
    Body::Streaming(inner) if stream_eligible => {
      *res.as_inner_mut().body_mut() =
        Body::Streaming(BoxBody::new(GzipBody::new(Body::Streaming(inner))));
      let headers = res.headers_mut();
      // The encoded size is not known in advance.
      headers.remove(header::CONTENT_LENGTH);
      mark_encoded(headers);
    }
    other => *res.as_inner_mut().body_mut() = other,
  }

  response
}

/// An in-memory [`tokio::io::AsyncWrite`] that accepts everything
/// immediately: the streaming encoder's output buffer. It never blocks, so
/// the encoder only ever waits on the underlying body.
struct Sink(Vec<u8>);

impl tokio::io::AsyncWrite for Sink {
  fn poll_write(
    self: Pin<&mut Self>,
    _cx: &mut Context<'_>,
    buf: &[u8],
  ) -> Poll<io::Result<usize>> {
    self.get_mut().0.extend_from_slice(buf);
    Poll::Ready(Ok(buf.len()))
  }

  fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
    Poll::Ready(Ok(()))
  }

  fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
    Poll::Ready(Ok(()))
  }
}

#[derive(Debug, PartialEq, Eq)]
enum EncodeState {
  /// Pulling data from the underlying body.
  Streaming,
  /// The body ended; writing the gzip trailer.
  Closing,
  /// Nothing left to emit.
  Done,
}

/// A streaming body gzip-encoded on the fly.
///
/// Polled by hyper — no task, no pipe. The encoder runs only when hyper asks
/// for the next frame, so backpressure stays exact: a slow client slows the
/// producer instead of growing memory. A sync flush whenever the underlying
/// body has nothing more ready keeps latency low without flushing between
/// back-to-back chunks (the compression ratio is preserved).
///
/// The encoder writes into a [`Sink`] it owns; [`GzipBody::collect_output`]
/// moves those bytes into `pending`, which `poll_frame` hands to hyper in
/// bounded frames.
struct GzipBody {
  inner: Body,
  encoder: Option<GzipEncoder<Sink>>,
  /// Encoded bytes not yet handed to hyper.
  pending: Vec<u8>,
  state: EncodeState,
}

impl GzipBody {
  fn new(inner: Body) -> Self {
    Self {
      inner,
      encoder: Some(GzipEncoder::new(Sink(Vec::new()))),
      pending: Vec::new(),
      state: EncodeState::Streaming,
    }
  }

  /// Moves everything the encoder has written so far into `pending`.
  fn collect_output(&mut self) {
    if let Some(encoder) = &mut self.encoder {
      let buffered = &mut encoder.get_mut().0;
      if !buffered.is_empty() {
        self.pending.append(buffered);
      }
    }
  }

  /// Ends the stream with `err`: the headers are already sent, so hyper
  /// truncates the response (the client sees an incomplete gzip stream
  /// rather than silent corruption).
  fn fail(&mut self, err: impl Into<BoxError>) -> BoxError {
    self.encoder = None;
    self.pending.clear();
    self.state = EncodeState::Done;
    err.into()
  }

  fn encoder_mut(&mut self) -> Pin<&mut GzipEncoder<Sink>> {
    Pin::new(self.encoder.as_mut().expect("encoder lives until Closing"))
  }
}

impl http_body::Body for GzipBody {
  type Data = Bytes;
  type Error = BoxError;

  fn poll_frame(
    self: Pin<&mut Self>,
    cx: &mut Context<'_>,
  ) -> Poll<Option<std::result::Result<Frame<Bytes>, BoxError>>> {
    // Every field is `Unpin`, so `get_mut` is all the projection needed.
    let this = self.get_mut();
    loop {
      this.collect_output();
      // Hand over what is ready, in bounded frames.
      if !this.pending.is_empty() {
        let chunk = if this.pending.len() <= MAX_FRAME {
          std::mem::take(&mut this.pending)
        } else {
          let rest = this.pending.split_off(MAX_FRAME);
          std::mem::replace(&mut this.pending, rest)
        };
        return Poll::Ready(Some(Ok(Frame::data(Bytes::from(chunk)))));
      }

      match this.state {
        EncodeState::Streaming => match Pin::new(&mut this.inner).poll_frame(cx) {
          Poll::Ready(Some(Ok(frame))) => {
            // Only data is encoded; trailers are not forwarded.
            let Ok(data) = frame.into_data() else {
              continue;
            };
            let mut offset = 0;
            // The sink never blocks, so the whole chunk goes in during this
            // poll.
            loop {
              let Poll::Ready(result) = this.encoder_mut().poll_write(cx, &data[offset..]) else {
                return Poll::Pending;
              };
              match result {
                Ok(0) => {
                  return Poll::Ready(Some(Err(
                    this.fail(io::Error::other("gzip encoder made no progress")),
                  )));
                }
                Ok(written) => {
                  offset += written;
                  if offset >= data.len() {
                    break;
                  }
                }
                Err(err) => return Poll::Ready(Some(Err(this.fail(err)))),
              }
            }
          }
          Poll::Ready(Some(Err(err))) => return Poll::Ready(Some(Err(this.fail(err)))),
          Poll::Ready(None) => this.state = EncodeState::Closing,
          Poll::Pending => {
            // Nothing more ready right now: push the encoder's buffered
            // output so the client sees progress without waiting for the
            // stream to end.
            match this.encoder_mut().poll_flush(cx) {
              Poll::Ready(Ok(())) => {}
              Poll::Ready(Err(err)) => return Poll::Ready(Some(Err(this.fail(err)))),
              Poll::Pending => return Poll::Pending,
            }
            this.collect_output();
            if this.pending.is_empty() {
              return Poll::Pending;
            }
            // Emit what was flushed.
          }
        },
        EncodeState::Closing => {
          match this.encoder_mut().poll_shutdown(cx) {
            Poll::Ready(Ok(())) => {
              // The trailer is in the encoder's writer; keep it, then drop
              // the encoder.
              this.collect_output();
              this.encoder = None;
              this.state = EncodeState::Done;
            }
            Poll::Ready(Err(err)) => return Poll::Ready(Some(Err(this.fail(err)))),
            Poll::Pending => return Poll::Pending,
          }
        }
        EncodeState::Done => return Poll::Ready(None),
      }
    }
  }

  /// Unknown: the encoded size is not known in advance.
  fn size_hint(&self) -> http_body::SizeHint {
    http_body::SizeHint::default()
  }

  fn is_end_stream(&self) -> bool {
    self.state == EncodeState::Done && self.pending.is_empty()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_compression_middleware_constructible() {
    let _ = Compression::new();
  }

  #[test]
  fn test_starts_with_ignore_case() {
    assert!(starts_with_ignore_case("gzip", "gzip"));
    assert!(starts_with_ignore_case("GZIP", "gzip"));
    assert!(starts_with_ignore_case("gZip;q=0.5", "gzip"));
    assert!(starts_with_ignore_case("  Image/png", "image/"));
    assert!(!starts_with_ignore_case("gzi", "gzip"));
    assert!(starts_with_ignore_case("gzipx", "gzip"));
  }

  fn header(name: &'static str, value: &'static str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
      hyper::header::HeaderName::from_static(name),
      HeaderValue::from_static(value),
    );
    headers
  }

  #[test]
  fn test_vary_is_added_when_absent() {
    let mut headers = HeaderMap::new();
    add_vary_accept_encoding(&mut headers);
    assert_eq!(headers.get(header::VARY).unwrap(), "Accept-Encoding");
  }

  #[test]
  fn test_vary_merges_with_existing_tokens() {
    let mut headers = header("vary", "Origin");
    add_vary_accept_encoding(&mut headers);
    let vary: Vec<_> = headers.get_all(header::VARY).iter().collect();
    assert_eq!(vary.len(), 1);
    assert_eq!(vary[0], "Origin, Accept-Encoding");
  }

  #[test]
  fn test_vary_is_not_duplicated() {
    let mut headers = header("vary", "Origin, accept-encoding");
    add_vary_accept_encoding(&mut headers);
    assert_eq!(
      headers.get(header::VARY).unwrap(),
      "Origin, accept-encoding"
    );
  }

  #[test]
  fn test_strong_etag_is_weakened_weak_untouched() {
    let mut headers = header("etag", "\"abc\"");
    weaken_etag(&mut headers);
    assert_eq!(headers.get(header::ETAG).unwrap(), "W/\"abc\"");
  }

  #[test]
  fn test_weak_etag_is_left_alone() {
    let mut headers = header("etag", "W/\"abc\"");
    weaken_etag(&mut headers);
    assert_eq!(headers.get(header::ETAG).unwrap(), "W/\"abc\"");
  }

  #[tokio::test]
  async fn test_gzip_body_round_trips_chunks() {
    use http_body_util::BodyExt as _;

    let (sender, body) = Body::channel(4);
    tokio::spawn(async move {
      sender.send("one,").await.unwrap();
      sender.send("two,").await.unwrap();
      sender.send("three").await.unwrap();
    });
    let mut gz = GzipBody::new(body);
    let mut encoded = Vec::new();
    while let Some(frame) = gz.frame().await {
      encoded.extend_from_slice(&frame.unwrap().into_data().unwrap());
    }
    let decoded = gunzip(encoded).await;
    assert_eq!(decoded, b"one,two,three");
  }

  #[tokio::test]
  async fn test_gzip_body_empty_stream() {
    use http_body_util::BodyExt as _;

    let (sender, body) = Body::channel(1);
    drop(sender);
    let gz = GzipBody::new(body);
    let encoded = gz.collect().await.unwrap().to_bytes();
    assert!(gunzip(encoded.to_vec()).await.is_empty());
  }

  async fn gunzip(bytes: Vec<u8>) -> Vec<u8> {
    use tokio::io::AsyncWriteExt as _;

    let mut decoder = async_compression::tokio::write::GzipDecoder::new(Vec::new());
    decoder.write_all(&bytes).await.unwrap();
    decoder.shutdown().await.unwrap();
    decoder.into_inner()
  }
}
