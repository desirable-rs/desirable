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

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use async_compression::tokio::write::GzipEncoder;
use bytes::{Buf, Bytes};
use http_body::Body as _;
use http_body::Frame;
use http_body_util::combinators::BoxBody;
use hyper::header::{self, HeaderMap, HeaderValue};
use tokio::io::AsyncWrite as _;

use crate::body::BoxError;
use crate::{Body, Middleware, Next, Request, Result};

/// Minimum body size worth compressing (bytes).
const MIN_SIZE: usize = 256;

/// Limit both input per poll and output per frame to 64 KiB.
const MAX_FRAME: usize = 64 * 1024;

/// Also bound the work for a stream of tiny or empty frames.
const MAX_INPUT_FRAMES: usize = 128;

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

/// Adds `Accept-Encoding` to `Vary`, keeping whatever else the response
/// varies on (one header, every token). Without it a shared cache may hand
/// the gzip variant to a client that never asked for it.
fn add_vary_accept_encoding(headers: &mut HeaderMap) {
  if crate::response::varies_on(headers, "Accept-Encoding") {
    return;
  }
  let mut combined = String::new();
  for value in headers.get_all(header::VARY) {
    let Ok(value) = value.to_str() else {
      headers.append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
      return;
    };
    if !combined.is_empty() {
      combined.push_str(", ");
    }
    combined.push_str(value.trim());
  }
  if combined.is_empty() {
    headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    return;
  }
  combined.push_str(", Accept-Encoding");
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

/// Sets the gzip coding and weakens the ETag after successful encoding.
fn mark_encoded(headers: &mut HeaderMap) {
  headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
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
  let accepts = crate::encoding::Encodings::parse(req.hyper().headers()).gzip > 0;
  let mut response = next.run(req).await;

  let Ok(res) = &mut response else {
    return response;
  };
  let headers = res.headers();
  let status_ok = res.status().is_success()
    // A range addresses the coded representation: encoding the slice
    // afterwards would yield gzip(range), not range(gzip).
    && res.status() != hyper::StatusCode::PARTIAL_CONTENT;
  let already_encoded = headers.contains_key(header::CONTENT_ENCODING);
  if !status_ok || already_encoded || !compressible(headers) {
    return response;
  }
  let eligible = match res.as_inner().body() {
    Body::Full(data) => data.len() >= MIN_SIZE,
    Body::Streaming(body) => {
      settings.streaming
        && !content_type_is(headers, "text/event-stream")
        && body
          .size_hint()
          .exact()
          .is_none_or(|len| len >= MIN_SIZE as u64)
    }
  };
  if !eligible {
    return response;
  }
  // Caches must distinguish both representations even when identity wins.
  add_vary_accept_encoding(res.headers_mut());
  if !accepts {
    return response;
  }
  let body = std::mem::take(res.as_inner_mut().body_mut());
  match body {
    Body::Full(data) => {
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
    Body::Streaming(inner) => {
      *res.as_inner_mut().body_mut() =
        Body::Streaming(BoxBody::new(GzipBody::new(Body::Streaming(inner))));
      let headers = res.headers_mut();
      // The encoded size is not known in advance.
      headers.remove(header::CONTENT_LENGTH);
      mark_encoded(headers);
    }
  }

  response
}

#[derive(Debug, PartialEq, Eq)]
enum EncodeState {
  /// Pulling data from the underlying body.
  Streaming,
  /// The body ended; writing the gzip trailer.
  Closing,
  /// No more writes. Any pending output still needs to be sent.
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
/// Large input frames stay in `input` while the encoder consumes them in
/// slices. The output Vec moves into Bytes so splitting it never copies
/// the remaining compressed data.
struct GzipBody {
  inner: Body,
  encoder: GzipEncoder<Vec<u8>>,
  input: Bytes,
  pending: Bytes,
  state: EncodeState,
}

impl GzipBody {
  fn new(inner: Body) -> Self {
    Self {
      inner,
      encoder: GzipEncoder::new(Vec::new()),
      input: Bytes::new(),
      pending: Bytes::new(),
      state: EncodeState::Streaming,
    }
  }

  /// End the stream without writing a valid trailer after an error.
  fn fail(&mut self, err: impl Into<BoxError>) -> BoxError {
    self.input = Bytes::new();
    self.state = EncodeState::Done;
    err.into()
  }
}

impl http_body::Body for GzipBody {
  type Data = Bytes;
  type Error = BoxError;

  fn poll_frame(
    self: Pin<&mut Self>,
    cx: &mut Context<'_>,
  ) -> Poll<Option<std::result::Result<Frame<Bytes>, BoxError>>> {
    let this = self.get_mut();
    let mut bytes_left = MAX_FRAME;
    let mut frames_left = MAX_INPUT_FRAMES;
    while this.pending.is_empty() {
      // A ready producer may exhaust the budget without producing any
      // compressed output. Arrange another poll without waiting for I/O.
      if bytes_left == 0 || (frames_left == 0 && this.input.is_empty()) {
        cx.waker().wake_by_ref();
        return Poll::Pending;
      }
      match this.state {
        EncodeState::Streaming if !this.input.is_empty() => {
          let chunk = &this.input[..bytes_left.min(this.input.len())];
          let written = match ready!(Pin::new(&mut this.encoder).poll_write(cx, chunk)) {
            Ok(0) => {
              return Poll::Ready(Some(Err(
                this.fail(io::Error::other("gzip encoder made no progress")),
              )));
            }
            Ok(n) => n,
            Err(err) => return Poll::Ready(Some(Err(this.fail(err)))),
          };
          bytes_left -= written;
          if written == this.input.len() {
            // Release the allocation even if the next frame takes a long time.
            this.input = Bytes::new();
          } else {
            this.input.advance(written);
          }
        }
        EncodeState::Streaming => match Pin::new(&mut this.inner).poll_frame(cx) {
          Poll::Ready(Some(Ok(frame))) => {
            frames_left -= 1;
            // Empty data and trailers require no write.
            this.input = frame.into_data().unwrap_or_default();
            continue;
          }
          Poll::Ready(Some(Err(err))) => return Poll::Ready(Some(Err(this.fail(err)))),
          Poll::Ready(None) => {
            this.state = EncodeState::Closing;
            continue;
          }
          Poll::Pending => {
            // Flush before waiting for the producer so readers see progress.
            if let Err(err) = ready!(Pin::new(&mut this.encoder).poll_flush(cx)) {
              return Poll::Ready(Some(Err(this.fail(err))));
            }
            if this.encoder.get_ref().is_empty() {
              return Poll::Pending;
            }
          }
        },
        EncodeState::Closing => {
          if let Err(err) = ready!(Pin::new(&mut this.encoder).poll_shutdown(cx)) {
            return Poll::Ready(Some(Err(this.fail(err))));
          }
          this.state = EncodeState::Done;
        }
        EncodeState::Done => return Poll::Ready(None),
      }
      if !this.encoder.get_ref().is_empty() {
        this.pending = Bytes::from(std::mem::take(this.encoder.get_mut()));
      }
    }
    let chunk = this.pending.split_to(MAX_FRAME.min(this.pending.len()));
    Poll::Ready(Some(Ok(Frame::data(chunk))))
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
  fn vary_keeps_non_ascii_fields() {
    let mut headers = HeaderMap::new();
    let opaque = HeaderValue::from_bytes(b"x-\xff").unwrap();
    headers.append(header::VARY, opaque.clone());
    add_vary_accept_encoding(&mut headers);
    add_vary_accept_encoding(&mut headers);
    let mut values = headers.get_all(header::VARY).iter();
    assert_eq!(values.next(), Some(&opaque));
    assert_eq!(values.next().unwrap(), "Accept-Encoding");
    assert!(values.next().is_none());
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
  async fn gzip_skips_empty_data_frames() {
    use http_body_util::BodyExt as _;

    let (sender, body) = Body::channel(5);
    for chunk in ["", "one", "", "two", ""] {
      sender.send(chunk).await.unwrap();
    }
    drop(sender);
    let encoded = GzipBody::new(body).collect().await.unwrap().to_bytes();
    assert_eq!(gunzip(encoded.to_vec()).await, b"onetwo");
  }

  #[tokio::test]
  async fn gzip_resumes_after_yielding_without_output() {
    use http_body_util::BodyExt as _;
    use tokio::time::{Duration, timeout};

    let (sender, body) = Body::channel(MAX_INPUT_FRAMES + 1);
    for _ in 0..MAX_INPUT_FRAMES {
      sender.send(Bytes::new()).await.unwrap();
    }
    let data = Bytes::from(vec![b'a'; 4 * MAX_FRAME]);
    sender.send(data.clone()).await.unwrap();
    drop(sender);

    let encoded = timeout(Duration::from_secs(5), GzipBody::new(body).collect())
      .await
      .expect("the encoder must wake itself when it exhausts its budget")
      .unwrap()
      .to_bytes();
    assert_eq!(gunzip(encoded.to_vec()).await, data);
  }

  #[tokio::test]
  async fn gzip_bounds_output_for_a_large_input_frame() {
    use http_body_util::BodyExt as _;
    use rand::{Rng as _, SeedableRng, rngs::SmallRng};

    let mut data = vec![0; 16 * MAX_FRAME];
    SmallRng::seed_from_u64(42).fill_bytes(&mut data);
    let data = Bytes::from(data);
    let (sender, body) = Body::channel(1);
    sender.send(data.clone()).await.unwrap();
    drop(sender);

    let mut gz = GzipBody::new(body);
    let mut encoded = Vec::new();
    while let Some(frame) = gz.frame().await {
      let chunk = frame.unwrap().into_data().unwrap();
      assert!(!chunk.is_empty() && chunk.len() <= MAX_FRAME);
      assert!(
        gz.pending.len() <= MAX_FRAME,
        "queued {} bytes",
        gz.pending.len()
      );
      encoded.extend_from_slice(&chunk);
    }
    assert!(gz.is_end_stream());
    assert_eq!(gunzip(encoded).await, data);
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
