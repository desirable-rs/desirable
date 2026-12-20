use crate::body::Body;
use crate::{Endpoint, Request, Response, Result};
use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use hyper::header;
use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

/// Returns the MIME type for a file based on its extension.
///
/// Covers common web file types; falls back to `application/octet-stream`.
/// Already-lowercase extensions (the common case) are matched without
/// allocating; only mixed-case extensions pay for a lowercase copy.
fn mime_for_path(path: &Path) -> &'static str {
  let ext = path
    .extension()
    .and_then(|e| e.to_str())
    .unwrap_or_default();
  let ext: Cow<'_, str> = if ext.bytes().any(|b| b.is_ascii_uppercase()) {
    Cow::Owned(ext.to_ascii_lowercase())
  } else {
    Cow::Borrowed(ext)
  };
  match ext.as_ref() {
    "html" | "htm" => "text/html; charset=utf-8",
    "css" => "text/css; charset=utf-8",
    "js" | "mjs" => "text/javascript; charset=utf-8",
    "json" | "map" => "application/json",
    "webmanifest" => "application/manifest+json",
    "txt" => "text/plain; charset=utf-8",
    "md" | "markdown" => "text/markdown; charset=utf-8",
    "csv" => "text/csv; charset=utf-8",
    "xml" => "application/xml",
    "pdf" => "application/pdf",
    "wasm" => "application/wasm",
    "png" => "image/png",
    "jpg" | "jpeg" => "image/jpeg",
    "gif" => "image/gif",
    "svg" => "image/svg+xml",
    "webp" => "image/webp",
    "avif" => "image/avif",
    "bmp" => "image/bmp",
    "tif" | "tiff" => "image/tiff",
    "ico" => "image/x-icon",
    "woff" => "font/woff",
    "woff2" => "font/woff2",
    "ttf" => "font/ttf",
    "otf" => "font/otf",
    "eot" => "application/vnd.ms-fontobject",
    "mp3" => "audio/mpeg",
    "mp4" => "video/mp4",
    "webm" => "video/webm",
    "ogg" => "audio/ogg",
    "wav" => "audio/wav",
    "zip" => "application/zip",
    "gz" => "application/gzip",
    #[cfg(feature = "mime-guess")]
    _ => mime_guess::from_path(path)
      .first_raw()
      .unwrap_or("application/octet-stream"),
    #[cfg(not(feature = "mime-guess"))]
    _ => "application/octet-stream",
  }
}

/// Joins a user-supplied relative path onto `base`, rejecting traversal.
///
/// Rejects absolute paths, prefixes, and `..` components that would escape
/// the base directory. Returns `None` when the path escapes.
///
/// This is lexical only: it does not resolve symlinks. When serving files,
/// combine it with a canonical-containment check (as [`ServeDir`] does).
///
/// # Example
///
/// ```rust
/// use std::path::Path;
/// use desirable::fs::resolve_within;
///
/// assert_eq!(
///     resolve_within(Path::new("/var/www"), "js/app.js"),
///     Some(Path::new("/var/www/js/app.js").to_path_buf())
/// );
/// assert_eq!(resolve_within(Path::new("/var/www"), "../etc/passwd"), None);
/// ```
pub fn resolve_within(base: &Path, relative: impl AsRef<Path>) -> Option<PathBuf> {
  let relative = relative.as_ref();
  let mut resolved = base.to_path_buf();
  for component in relative.components() {
    match component {
      Component::Normal(part) => resolved.push(part),
      Component::CurDir => {}
      // ParentDir, RootDir, Prefix would escape (or replace) the base dir.
      _ => return None,
    }
  }
  Some(resolved)
}

/// True when `path` is a non-empty relative path with no escaping components.
fn is_safe_relative(path: &Path) -> bool {
  let mut has_normal = false;
  for component in path.components() {
    match component {
      Component::Normal(_) => has_normal = true,
      Component::CurDir => {}
      Component::ParentDir | Component::RootDir | Component::Prefix(_) => return false,
    }
  }
  has_normal
}

/// Endpoint for serving a single static file.
///
/// Reads the file from disk and returns it as the response body.
/// The content type is inferred from the file extension.
///
/// # Example
///
/// ```rust
/// # #[tokio::main]
/// # async fn main() {
/// # use desirable::test::TestServer;
/// # let root = std::env::temp_dir().join(format!("desirable-doc-serve-file-{}", std::process::id()));
/// # std::fs::create_dir_all(root.join("static")).unwrap();
/// # std::fs::write(root.join("static/favicon.ico"), b"icon").unwrap();
/// # std::env::set_current_dir(&root).unwrap();
/// use desirable::{Router, ServeFile};
///
/// let mut router = Router::new();
/// router.get("/favicon.ico", ServeFile::new("static/favicon.ico".into()));
/// # let server = TestServer::spawn(router).await;
/// # assert_eq!(server.get("/favicon.ico").await.text(), "icon");
/// # server.shutdown().await.unwrap();
/// # let _ = std::fs::remove_dir_all(&root);
/// # }
/// ```
pub struct ServeFile {
  /// The path to the file to serve
  path: PathBuf,
  options: ServeOptions,
}

impl ServeFile {
  /// Replaces the shared cache, compression and validator policy.
  /// Directory index, fallback and path overrides are preserved.
  #[must_use]
  pub fn with_options(mut self, options: ServeOptions) -> Self {
    self.options = options;
    self
  }

  /// Creates a new ServeFile endpoint.
  ///
  /// # Arguments
  ///
  /// * `path` - The path to the file to serve
  ///
  /// # Returns
  ///
  /// A new ServeFile instance
  pub fn new(path: PathBuf) -> Self {
    ServeFile {
      path,
      options: ServeOptions::default(),
    }
  }

  /// Emits a `Cache-Control` header on responses.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::ServeFile;
  /// # let path = std::path::PathBuf::from("app.js");
  /// let file = ServeFile::new(path).cache_control("public, max-age=3600");
  /// # let _ = file;
  /// ```
  #[must_use]
  pub fn cache_control(mut self, value: &str) -> Self {
    self.options = self.options.cache_control(value);
    self
  }

  /// Serves precompressed `.gz`/`.br` siblings when the client accepts
  /// them (brotli preferred). Responses gain `Content-Encoding` and
  /// `Vary: Accept-Encoding`.
  #[must_use]
  pub fn precompressed(mut self, yes: bool) -> Self {
    self.options = self.options.precompressed(yes);
    self
  }

  /// Uses a strong content-hash ETag instead of the default weak
  /// `mtime`+`size` validator. The hash is computed once per file version
  /// and cached.
  #[must_use]
  pub fn strong_etag(mut self, yes: bool) -> Self {
    self.options = self.options.strong_etag(yes);
    self
  }
}

/// Parses a configured `Cache-Control` value once, at construction time.
fn parse_cache_control(value: &str) -> header::HeaderValue {
  value
    .parse()
    .unwrap_or_else(|_| panic!("invalid Cache-Control value: {value:?}"))
}

/// One path-pattern-scoped `Cache-Control` override for [`ServeDir`].
#[derive(Clone, Debug)]
struct CacheRule {
  /// Normalized relative pattern (`assets/*`, `index.html`, ...).
  pattern: String,
  /// True when the pattern has no `*` wildcard (wins over wildcard rules).
  exact: bool,
  /// Number of literal (non-`*`) characters, used as specificity.
  literal_chars: usize,
  cache_control: header::HeaderValue,
}

impl CacheRule {
  fn new(pattern: &str, value: &str) -> Self {
    let normalized = normalize_cache_pattern(pattern);
    let exact = !normalized.contains('*');
    let literal_chars = normalized.chars().filter(|c| *c != '*').count();
    Self {
      pattern: normalized,
      exact,
      literal_chars,
      cache_control: parse_cache_control(value),
    }
  }

  fn matches(&self, relative: &str) -> bool {
    wildcard_match(&self.pattern, relative)
  }
}

/// Normalizes a relative cache pattern: trims surrounding whitespace and a
/// leading `/`, uses `/` separators, and rejects empty patterns or `..`.
fn normalize_cache_pattern(pattern: &str) -> String {
  let normalized = pattern.trim().trim_start_matches('/').replace('\\', "/");
  assert!(
    !normalized.is_empty() && !normalized.split('/').any(|segment| segment == ".."),
    "invalid Cache-Control pattern: {pattern:?}"
  );
  normalized
}

/// Matches `text` against `pattern`, where `*` matches any sequence of
/// characters (including `/`). Iterative with star backtracking: no regex,
/// no allocation.
fn wildcard_match(pattern: &str, text: &str) -> bool {
  let p = pattern.as_bytes();
  let t = text.as_bytes();
  let (mut pi, mut ti) = (0usize, 0usize);
  let mut star: Option<usize> = None;
  let mut star_ti = 0usize;

  while ti < t.len() {
    if pi < p.len() && p[pi] == b'*' {
      star = Some(pi);
      star_ti = ti;
      pi += 1;
    } else if pi < p.len() && p[pi] == t[ti] {
      pi += 1;
      ti += 1;
    } else if let Some(star_pi) = star {
      pi = star_pi + 1;
      star_ti += 1;
      ti = star_ti;
    } else {
      return false;
    }
  }
  while pi < p.len() && p[pi] == b'*' {
    pi += 1;
  }
  pi == p.len()
}

/// Relative path as a forward-slash string for pattern matching. Borrows on
/// Unix/UTF-8 (the common case); only a non-UTF-8 or Windows path allocates.
fn relative_match_key(relative: &Path) -> std::borrow::Cow<'_, str> {
  match relative.to_str() {
    Some(s) if cfg!(windows) => std::borrow::Cow::Owned(s.replace('\\', "/")),
    Some(s) => std::borrow::Cow::Borrowed(s),
    None => std::borrow::Cow::Owned(relative.to_string_lossy().replace('\\', "/")),
  }
}

#[async_trait::async_trait]
impl Endpoint for ServeFile {
  /// Serves the file content.
  ///
  /// # Arguments
  ///
  /// * `_req` - The incoming request (not used)
  ///
  /// # Returns
  ///
  /// The file contents as a response with `Content-Type`, `ETag`, and
  /// `Last-Modified` headers, or `304 Not Modified` when conditional request
  /// headers allow it, or an error
  async fn call(&self, req: Request) -> Result {
    serve_file_with_cache(&req, &self.path, &self.options).await
  }
}

/// Per-endpoint serving options (builder-configured). Parsed eagerly so the
/// request path never validates or re-parses configuration values.
#[derive(Clone, Debug, Default)]
pub struct ServeOptions {
  /// Emits `Cache-Control` on 200/304 when set.
  cache_control: Option<header::HeaderValue>,
  /// Serves `.br`/`.gz` siblings with `Content-Encoding` when the client
  /// accepts them.
  precompressed: bool,
  /// Strong content-hash ETag instead of the default weak validator.
  strong_etag: bool,
}

impl ServeOptions {
  /// Default policy with weak validators and no precompressed siblings.
  #[must_use]
  pub fn new() -> Self {
    Self::default()
  }

  /// Sets Cache-Control. Panics for an invalid header value.
  #[must_use]
  pub fn cache_control(mut self, value: &str) -> Self {
    self.cache_control = Some(parse_cache_control(value));
    self
  }

  /// Serves precompressed `.gz`/`.br` siblings when the client accepts
  /// them (brotli preferred). Responses gain `Content-Encoding` and
  /// `Vary: Accept-Encoding`.
  #[must_use]
  pub fn precompressed(mut self, yes: bool) -> Self {
    self.precompressed = yes;
    self
  }

  /// Uses a strong content-hash ETag instead of the default weak
  /// `mtime`+`size` validator. The hash is computed once per file version
  /// and cached.
  #[must_use]
  pub fn strong_etag(mut self, yes: bool) -> Self {
    self.strong_etag = yes;
    self
  }
}

/// Case-insensitive ASCII `starts_with` for a trimmed string — no
/// allocation (header paths call this per request).
fn starts_with_ignore_case(part: &str, prefix: &str) -> bool {
  let part = part.trim();
  part.len() >= prefix.len()
    && part.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// Returns true when the request's `Accept-Encoding` mentions `token`.
fn accepts_encoding(req: &Request, token: &str) -> bool {
  req
    .header("accept-encoding")
    .and_then(|v| v.to_str().ok())
    .is_some_and(|v| {
      v.split(',')
        .any(|part| starts_with_ignore_case(part, token))
    })
}

/// The outcome of parsing a `Range` header against a resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByteRange {
  /// No usable `Range` header: serve the full body with 200.
  None,
  /// Serve `len` bytes starting at `start` with 206.
  Satisfiable(u64, u64),
  /// The range is outside the resource: 416.
  Unsatisfiable,
}

/// Parses a single-range `bytes=` header (start-end, start-, or -suffix).
///
/// Multi-range and non-`bytes` units are not supported and yield
/// [`ByteRange::None`] (a full 200 response), which RFC 9110 permits.
fn parse_byte_range(header: &str, total: u64) -> ByteRange {
  let Some(spec) = header.strip_prefix("bytes=") else {
    return ByteRange::None;
  };
  if spec.contains(',') {
    return ByteRange::None;
  }
  let Some((start_str, end_str)) = spec.split_once('-') else {
    return ByteRange::None;
  };
  match (start_str.is_empty(), end_str.is_empty()) {
    // bytes=-N: final N bytes
    (true, false) => {
      let Ok(n) = end_str.parse::<u64>() else {
        return ByteRange::None;
      };
      if n == 0 || total == 0 {
        return ByteRange::Unsatisfiable;
      }
      let start = total.saturating_sub(n);
      ByteRange::Satisfiable(start, total - start)
    }
    // bytes=start-end / bytes=start-
    (false, _) => {
      let Ok(start) = start_str.parse::<u64>() else {
        return ByteRange::None;
      };
      let end = if end_str.is_empty() {
        total.saturating_sub(1)
      } else {
        match end_str.parse::<u64>() {
          Ok(v) => v,
          Err(_) => return ByteRange::None,
        }
      };
      if end < start || start >= total {
        return ByteRange::Unsatisfiable;
      }
      ByteRange::Satisfiable(start, end.min(total - 1) - start + 1)
    }
    (true, true) => ByteRange::None,
  }
}

/// `If-Range` gate: when the header is present it must match the current
/// ETag, otherwise the `Range` header is ignored.
fn if_range_allows(req: &Request, etag: &str) -> bool {
  match req.header("if-range").and_then(|v| v.to_str().ok()) {
    None => true,
    Some(if_range) => if_range == etag || if_range == etag.trim_start_matches("W/"),
  }
}

/// Builds a response for the file at `path`, honoring HTTP conditional
/// requests.
///
/// Always sets `Content-Type` (from the extension), `ETag`
/// (`W/"{mtime_secs:x}-{size:x}"`), and `Last-Modified`. When the request's
/// `If-None-Match` matches the ETag (or `If-Modified-Since` is not earlier
/// than the file's modification time and no `If-None-Match` is present),
/// responds `304 Not Modified` with an empty body.
/// Applies the validators/cache/encoding headers shared by every file
/// response (200/206/304/416).
fn common_headers(
  mut builder: hyper::http::response::Builder,
  etag: &str,
  last_modified: &str,
  options: &ServeOptions,
  cache_control: Option<&header::HeaderValue>,
  encoding: Option<&'static str>,
) -> hyper::http::response::Builder {
  builder = builder
    .header(header::ACCEPT_RANGES, "bytes")
    .header(header::ETAG, etag)
    .header(header::LAST_MODIFIED, last_modified);
  if let Some(cache_control) = cache_control {
    builder = builder.header(header::CACHE_CONTROL, cache_control.clone());
  }
  if let Some(enc) = encoding {
    builder = builder.header(header::CONTENT_ENCODING, enc);
  }
  if options.precompressed {
    builder = builder.header(header::VARY, "Accept-Encoding");
  }
  builder
}

/// Computes (and caches by path+mtime+size) a strong content-hash ETag.
///
/// The first request for each file version hashes the file — streamed in
/// 64 KiB chunks, so a large file never buffers into memory — and later
/// requests reuse the cache until the file changes.
async fn strong_etag_for(
  path: &Path,
  file: &mut tokio::fs::File,
  meta: &std::fs::Metadata,
) -> std::io::Result<String> {
  use sha2::{Digest, Sha256};
  use std::collections::HashMap;
  use std::sync::{Mutex, OnceLock};

  type EtagCache = Mutex<HashMap<PathBuf, (SystemTime, u64, String)>>;

  static CACHE: OnceLock<EtagCache> = OnceLock::new();
  let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));

  let mtime = meta.modified()?;
  let size = meta.len();

  if let Some((m, l, tag)) = cache.lock().unwrap().get(path)
    && *m == mtime
    && *l == size
  {
    return Ok(tag.clone());
  }

  let mut hasher = Sha256::new();
  let mut buf = vec![0u8; 64 * 1024];
  file.seek(std::io::SeekFrom::Start(0)).await?;
  loop {
    let n = file.read(&mut buf).await?;
    if n == 0 {
      break;
    }
    hasher.update(&buf[..n]);
  }
  file.seek(std::io::SeekFrom::Start(0)).await?;

  let digest = hasher.finalize();
  let mut hex = String::with_capacity(32);
  for byte in &digest[..16] {
    use std::fmt::Write as _;
    let _ = write!(hex, "{byte:02x}");
  }
  let tag = format!("\"{}-{}\"", hex, size);

  {
    let mut map = cache.lock().unwrap();
    if map.len() >= 1024 {
      map.clear();
    }
    map.insert(path.to_path_buf(), (mtime, size, tag.clone()));
  }
  Ok(tag)
}

/// Where to resolve the effective `Cache-Control` header for a served file.
enum CacheSource<'a> {
  /// Default-only (`ServeFile`, or a `ServeDir` without per-path rules).
  Default,
  /// Pattern rules evaluated against the actual served relative path.
  Dir {
    dir: &'a ServeDir,
    relative: &'a Path,
  },
}

/// Serves a file, returning `None` when it does not exist (or is an
/// unservable symlink) so callers such as [`ServeDir`] can apply a fallback.
async fn try_serve_file_with_cache(
  req: &Request,
  path: &Path,
  options: &ServeOptions,
  cache_source: CacheSource<'_>,
) -> Result<Option<Response>> {
  // A missing file is a client-visible 404, not a server error.
  let index_name = match &cache_source {
    CacheSource::Default => "index.html",
    CacheSource::Dir { dir, .. } => dir.index_file.as_deref().unwrap_or("index.html"),
  };
  let (mut file, mut meta, index_fallback) = match open_for_serve(path, index_name).await {
    Ok(opened) => opened,
    Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
    Err(err) => return Err(err.into()),
  };

  // Resolve cache policy from the actual served relative path: directory
  // index resolution appends the configured filename; SPA fallback passes the fallback
  // path in as `relative`. Precompressed siblings keep the logical path.
  let cache_control = match cache_source {
    CacheSource::Default => options.cache_control.as_ref(),
    CacheSource::Dir { dir, relative } => {
      let served_relative = if index_fallback {
        std::borrow::Cow::Owned(relative.join(index_name))
      } else {
        std::borrow::Cow::Borrowed(relative)
      };
      dir.select_cache_control(&served_relative)
    }
  };
  let mut selected = if index_fallback {
    Cow::Owned(path.join(index_name))
  } else {
    Cow::Borrowed(path)
  };
  let mime = mime_for_path(&selected);
  let mut encoding: Option<&'static str> = None;
  if options.precompressed && !index_fallback {
    for (ext, token) in [(".br", "br"), (".gz", "gzip")] {
      if !accepts_encoding(req, token) {
        continue;
      }
      let mut sibling = path.as_os_str().to_os_string();
      sibling.push(ext);
      let sibling = PathBuf::from(sibling);
      if tokio::fs::symlink_metadata(&sibling)
        .await
        .is_ok_and(|m| m.is_file())
        && let Ok(compressed) = tokio::fs::File::open(&sibling).await
      {
        selected = Cow::Owned(sibling);
        meta = compressed.metadata().await?;
        file = compressed;
        encoding = Some(token);
        break;
      }
    }
  }

  let modified = meta.modified()?;
  let mtime_secs = modified
    .duration_since(UNIX_EPOCH)
    .unwrap_or_default()
    .as_secs();
  let last_modified = httpdate::fmt_http_date(modified);
  let served_len = meta.len();
  let etag = if options.strong_etag {
    strong_etag_for(&selected, &mut file, &meta).await?
  } else {
    format!("W/\"{:x}-{:x}\"", mtime_secs, served_len)
  };

  if let Some(status) = precondition_status(req, &etag, modified) {
    let response = common_headers(
      hyper::Response::builder().status(status),
      &etag,
      &last_modified,
      options,
      cache_control,
      encoding,
    )
    .body(Body::empty())?;
    return Ok(Some(response.into()));
  }

  let serve_range = req.method() == hyper::Method::GET;
  let mut partial: Option<(u64, u64)> = None; // (start, len)
  let mut unsatisfiable = false;
  if serve_range
    && let Some(spec) = req.header("range").and_then(|v| v.to_str().ok())
    && if_range_allows(req, &etag)
  {
    match parse_byte_range(spec, served_len) {
      ByteRange::Satisfiable(start, len) => {
        if file.seek(std::io::SeekFrom::Start(start)).await.is_ok() {
          partial = Some((start, len));
        }
      }
      ByteRange::Unsatisfiable => unsatisfiable = true,
      ByteRange::None => {}
    }
  }

  if unsatisfiable {
    let response = common_headers(
      hyper::Response::builder().status(hyper::StatusCode::RANGE_NOT_SATISFIABLE),
      etag.as_str(),
      &last_modified,
      options,
      cache_control,
      encoding,
    )
    .header(header::CONTENT_RANGE, format!("bytes */{}", served_len))
    .body(Body::empty())?;
    return Ok(Some(response.into()));
  }

  // Stream the file: memory use is one chunk, not the whole file. The exact
  // length from fstat is preserved as the size hint so hyper sends
  // Content-Length instead of chunked encoding.
  let (status, len, content_range) = match partial {
    Some((start, len)) => (
      hyper::StatusCode::PARTIAL_CONTENT,
      len,
      Some(format!(
        "bytes {}-{}/{}",
        start,
        start + len - 1,
        served_len
      )),
    ),
    None => (hyper::StatusCode::OK, served_len, None),
  };
  let stream = tokio_util::io::ReaderStream::with_capacity(file.take(len), 64 * 1024);
  let body = Body::Streaming(BoxBody::new(SizedBody {
    inner: Body::stream(stream),
    len,
  }));
  let mut builder = common_headers(
    hyper::Response::builder().status(status),
    etag.as_str(),
    &last_modified,
    options,
    cache_control,
    encoding,
  )
  .header(header::CONTENT_TYPE, mime);
  if let Some(cr) = content_range {
    builder = builder.header(header::CONTENT_RANGE, cr);
  }
  let response = builder.body(body)?;
  Ok(Some(response.into()))
}

/// Serves a file, rendering a plain 404 when it is missing.
async fn serve_file_with_cache(req: &Request, path: &Path, options: &ServeOptions) -> Result {
  match try_serve_file_with_cache(req, path, options, CacheSource::Default).await? {
    Some(response) => Ok(response),
    None => Ok(Response::static_text(
      hyper::StatusCode::NOT_FOUND,
      "not found",
    )),
  }
}

/// Wraps a streaming body whose exact length is known up front (from
/// `fstat`), so hyper can send `Content-Length` instead of chunked encoding.
struct SizedBody<B> {
  inner: B,
  len: u64,
}

impl<B> http_body::Body for SizedBody<B>
where
  B: http_body::Body<Data = Bytes, Error = crate::body::BoxError> + Unpin,
{
  type Data = Bytes;
  type Error = crate::body::BoxError;

  fn poll_frame(
    self: Pin<&mut Self>,
    cx: &mut Context<'_>,
  ) -> Poll<Option<std::result::Result<http_body::Frame<Self::Data>, Self::Error>>> {
    let this = self.get_mut();
    let frame = Pin::new(&mut this.inner).poll_frame(cx);
    if let Poll::Ready(Some(Ok(frame))) = &frame
      && let Some(data) = frame.data_ref()
    {
      this.len = this.len.saturating_sub(data.len() as u64);
    }
    frame
  }

  fn size_hint(&self) -> http_body::SizeHint {
    http_body::SizeHint::with_exact(self.len)
  }
}

/// Evaluates the request's conditional headers against the file state.
// Compare only against generated validators (hex digits and a dash).
fn matches_tag(
  headers: &hyper::HeaderMap,
  name: header::HeaderName,
  etag: &str,
  strong: bool,
) -> bool {
  headers
    .get_all(name)
    .iter()
    .filter_map(|v| v.to_str().ok())
    .any(|line| {
      line.trim() == "*"
        || line.split(',').any(|value| {
          let value = value.trim();
          if strong {
            !etag.starts_with("W/") && value == etag
          } else {
            value.strip_prefix("W/").unwrap_or(value) == etag.strip_prefix("W/").unwrap_or(etag)
          }
        })
    })
}

fn precondition_status(
  req: &Request,
  etag: &str,
  modified: SystemTime,
) -> Option<hyper::StatusCode> {
  use hyper::StatusCode;
  let headers = req.inner.headers();
  // HTTP dates have one-second resolution. Ignore repeated or invalid dates.
  let changed_since = |name: header::HeaderName| {
    let mut values = headers.get_all(name).iter();
    let date = httpdate::parse_http_date(values.next()?.to_str().ok()?).ok()?;
    if values.next().is_some() {
      return None;
    }
    Some(modified.duration_since(date).is_ok_and(|d| d.as_secs() > 0))
  };
  if headers.contains_key(header::IF_MATCH) {
    if !matches_tag(headers, header::IF_MATCH, etag, true) {
      return Some(StatusCode::PRECONDITION_FAILED);
    }
  } else if changed_since(header::IF_UNMODIFIED_SINCE) == Some(true) {
    return Some(StatusCode::PRECONDITION_FAILED);
  }
  let safe = matches!(*req.method(), hyper::Method::GET | hyper::Method::HEAD);
  if headers.contains_key(header::IF_NONE_MATCH) {
    if matches_tag(headers, header::IF_NONE_MATCH, etag, false) {
      return Some(if safe {
        StatusCode::NOT_MODIFIED
      } else {
        StatusCode::PRECONDITION_FAILED
      });
    }
  } else if safe && changed_since(header::IF_MODIFIED_SINCE) == Some(false) {
    return Some(StatusCode::NOT_MODIFIED);
  }
  None
}

/// Opens `path` for serving, falling back to the configured index when the
/// path resolves to a directory (directory-index fallback).
///
/// A regular file costs a single `open` + `fstat`; the extra open happens
/// only for directory hits.
async fn open_for_serve(
  path: &Path,
  index_name: &str,
) -> std::io::Result<(tokio::fs::File, std::fs::Metadata, bool)> {
  // Reject symlinks at the final component: uploaded or planted links must
  // not serve files from outside the base directory. (lstat does not follow
  // the last component; the handle-based fstat below still gives the real
  // file's metadata afterwards.)
  let meta = tokio::fs::symlink_metadata(path).await?;
  if meta.file_type().is_symlink() {
    return Err(std::io::Error::new(
      std::io::ErrorKind::NotFound,
      "symlinks are not served",
    ));
  }
  let file = tokio::fs::File::open(path).await?;
  let meta = file.metadata().await?;
  if meta.is_dir() {
    let index = path.join(index_name);
    let meta = tokio::fs::symlink_metadata(&index).await?;
    if !meta.is_file() {
      return Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "index must be a regular file",
      ));
    }
    let file = tokio::fs::File::open(&index).await?;
    let meta = file.metadata().await?;
    Ok((file, meta, true))
  } else {
    Ok((file, meta, false))
  }
}

/// Endpoint for serving files from a directory.
///
/// Mounted on a wildcard route, extracts the `:file` parameter from the URL
/// and serves the corresponding file from the configured directory. Mounted
/// through [`Router::fallback`](crate::Router::fallback) (where there is no
/// route parameter), it resolves the request path itself — combine with
/// [`ServeDir::fallback`] for SPA hosting.
///
/// # Path Parameters
///
/// * `file` - The relative path of the file within the directory. When the
///   parameter is absent (root/fallback mode), the request path (without its
///   leading `/`) is used instead.
///
/// # Directory Index
///
/// Directories serve `index.html` by default. Configure a different
/// filename with [`ServeDir::index_file`].
///
/// # Fallback
///
/// With [`ServeDir::fallback`], missing paths serve the configured file
/// (typically `index.html`) with HTTP 200. Traversal and symlink escapes
/// are still rejected; they never fall through to the fallback file.
///
/// # Security
///
/// Path traversal is blocked: requests whose relative path contains `..`
/// components (e.g. `/assets/../etc/passwd`) receive `403 Forbidden`.
///
/// # Example
///
/// ```rust
/// # #[tokio::main]
/// # async fn main() {
/// # use desirable::test::TestServer;
/// # let root = std::env::temp_dir().join(format!("desirable-doc-serve-dir-{}", std::process::id()));
/// # std::fs::create_dir_all(root.join("static/assets")).unwrap();
/// # std::fs::write(root.join("static/assets/app.css"), b"body{}").unwrap();
/// # std::env::set_current_dir(&root).unwrap();
/// use desirable::{Router, ServeDir};
///
/// let mut router = Router::new();
/// router.get("/assets/*file", ServeDir::new("static/assets".into()));
/// # let server = TestServer::spawn(router).await;
/// # assert_eq!(server.get("/assets/app.css").await.text(), "body{}");
/// # server.shutdown().await.unwrap();
/// # let _ = std::fs::remove_dir_all(&root);
/// # }
/// ```
///
/// With this configuration, a request to `/assets/js/app.js` would serve
/// the file `static/assets/js/app.js` with content type `text/javascript`.
#[derive(Clone)]
pub struct ServeDir {
  /// The directory to serve files from
  dir: PathBuf,
  index_file: Option<String>,
  /// Symlink-resolved `dir`, computed once (at construction, or on the
  /// first request when the directory did not exist yet); requests are
  /// required to canonicalize into this base.
  canonical_base: std::sync::OnceLock<PathBuf>,
  options: ServeOptions,
  /// Pattern-scoped `Cache-Control` overrides (see [`ServeDir::cache_control_for`]).
  cache_rules: Vec<CacheRule>,
  /// File (relative to `dir`) served when the requested path does not exist
  /// — the SPA index fallback.
  fallback: Option<PathBuf>,
}

impl ServeDir {
  /// Replaces the shared cache, compression and validator policy.
  /// Directory index, fallback and path overrides are preserved.
  #[must_use]
  pub fn with_options(mut self, options: ServeOptions) -> Self {
    self.options = options;
    self
  }

  /// Set the directory index filename. Defaults to index.html.
  /// Panics on empty names, traversal, path separators or NUL.
  #[must_use]
  pub fn index_file(mut self, name: &str) -> Self {
    assert!(
      !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', '\0', ':']),
      "index must be a single filename"
    );
    self.index_file = Some(name.to_owned());
    self
  }

  /// Creates a new ServeDir endpoint.
  ///
  /// The base directory is resolved (symlinks followed) once here; if it
  /// does not exist yet, resolution is retried on the first request.
  ///
  /// # Arguments
  ///
  /// * `dir` - The directory path to serve files from
  ///
  /// # Returns
  ///
  /// A new ServeDir instance
  pub fn new(dir: PathBuf) -> Self {
    let canonical_base = std::sync::OnceLock::new();
    if let Ok(resolved) = dir.canonicalize() {
      let _ = canonical_base.set(resolved);
    }
    ServeDir {
      dir,
      canonical_base,
      options: ServeOptions::default(),
      index_file: None,
      cache_rules: Vec::new(),
      fallback: None,
    }
  }

  /// Emits a `Cache-Control` header on responses.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::ServeDir;
  /// # let dir = std::path::PathBuf::from("dist");
  /// let static_files = ServeDir::new(dir).cache_control("public, max-age=31536000, immutable");
  /// # let _ = static_files;
  /// ```
  #[must_use]
  pub fn cache_control(mut self, value: &str) -> Self {
    self.options = self.options.cache_control(value);
    self
  }

  /// Adds a path-pattern-scoped `Cache-Control` override.
  ///
  /// `pattern` is relative to this directory's root (a leading `/` is
  /// accepted and trimmed); `*` matches any sequence, including `/`. Rules
  /// are matched against the **actual served file path** — directory
  /// `index.html` resolution and [`ServeDir::fallback`] paths included — so
  /// a SPA route falling back to `index.html` uses the `index.html` rule.
  ///
  /// Precedence: exact patterns beat wildcards; among wildcards the rule
  /// with more literal characters wins; ties go to the later registration;
  /// [`ServeDir::cache_control`] is the default when nothing matches.
  ///
  /// # Example
  ///
  /// ```rust
  /// # use desirable::ServeDir;
  /// # let dist = std::path::PathBuf::from("dist");
  /// let assets = ServeDir::new(dist)
  ///     .cache_control("no-cache")
  ///     .cache_control_for("assets/*", "public, max-age=31536000, immutable")
  ///     .cache_control_for("index.html", "no-cache, no-store, must-revalidate");
  /// # let _ = assets;
  /// ```
  ///
  /// # Panics
  ///
  /// Panics if `pattern` is empty or contains `..`, or if `value` is not a
  /// valid header value.
  #[must_use]
  pub fn cache_control_for(mut self, pattern: &str, value: &str) -> Self {
    self.cache_rules.push(CacheRule::new(pattern, value));
    self
  }

  /// Adds the conventional immutable caching rule for `assets/*`
  /// (`public, max-age=31536000, immutable`).
  ///
  /// Equivalent to
  /// `.cache_control_for("assets/*", "public, max-age=31536000, immutable")`.
  #[must_use]
  pub fn immutable_assets(self) -> Self {
    self.cache_control_for("assets/*", "public, max-age=31536000, immutable")
  }

  /// Selects the most specific matching `Cache-Control` rule for
  /// `relative` (falling back to [`ServeDir::cache_control`]).
  fn select_cache_control(&self, relative: &Path) -> Option<&header::HeaderValue> {
    let key = relative_match_key(relative);
    let mut best: Option<(&CacheRule, bool, usize)> = None;
    for rule in &self.cache_rules {
      if !rule.matches(&key) {
        continue;
      }
      let better = match best {
        None => true,
        Some((_, best_exact, best_literal)) => {
          (rule.exact, rule.literal_chars) >= (best_exact, best_literal)
        }
      };
      if better {
        best = Some((rule, rule.exact, rule.literal_chars));
      }
    }
    best
      .map(|(rule, _, _)| &rule.cache_control)
      .or(self.options.cache_control.as_ref())
  }

  /// Serves precompressed `.gz`/`.br` siblings when the client accepts
  /// them (brotli preferred). Responses gain `Content-Encoding` and
  /// `Vary: Accept-Encoding`.
  #[must_use]
  pub fn precompressed(mut self, yes: bool) -> Self {
    self.options = self.options.precompressed(yes);
    self
  }

  /// Uses a strong content-hash ETag instead of the default weak
  /// `mtime`+`size` validator. The hash is computed once per file version
  /// and cached.
  #[must_use]
  pub fn strong_etag(mut self, yes: bool) -> Self {
    self.options = self.options.strong_etag(yes);
    self
  }

  /// Serves `file` (relative to the directory) when the requested path does
  /// not exist — the standard SPA `index.html` fallback.
  ///
  /// Typically combined with [`Router::fallback`](crate::Router::fallback),
  /// which mounts a `ServeDir` on all unmatched paths:
  ///
  /// ```rust
  /// # #[tokio::main]
  /// # async fn main() {
  /// # use desirable::{Router, ServeDir, test::TestServer};
  /// # use std::path::PathBuf;
  /// # let root = std::env::temp_dir().join(format!("desirable-doc-spa-{}", std::process::id()));
  /// # std::fs::create_dir_all(root.join("dist/assets")).unwrap();
  /// # std::fs::write(root.join("dist/assets/app.js"), b"console.log(1)").unwrap();
  /// # std::fs::write(root.join("dist/index.html"), b"<h1>app</h1>").unwrap();
  /// # std::env::set_current_dir(&root).unwrap();
  /// let dist = PathBuf::from("dist");
  /// let mut app = Router::new();
  /// app.get(
  ///   "/assets/*file",
  ///   ServeDir::new(dist.join("assets"))
  ///     .cache_control("public, max-age=31536000, immutable"),
  /// );
  /// app.fallback(ServeDir::new(dist.clone()).fallback("index.html"));
  /// # let server = TestServer::spawn(app).await;
  /// # // Unknown paths resolve from dist; missing files serve index.html.
  /// # let res = server.get("/assets/app.js").await;
  /// # assert_eq!(
  /// #   res.header("cache-control").unwrap(),
  /// #   "public, max-age=31536000, immutable"
  /// # );
  /// # assert_eq!(res.text(), "console.log(1)");
  /// # assert_eq!(server.get("/dashboard").await.text(), "<h1>app</h1>");
  /// # server.shutdown().await.unwrap();
  /// # let _ = std::fs::remove_dir_all(&root);
  /// # }
  /// ```
  ///
  /// In fallback position (outside a `*file` route) the directory resolves
  /// the request path itself: `/dashboard/settings` tries
  /// `<dir>/dashboard/settings` and, when missing, serves the fallback file.
  /// Traversal attempts (`..`) still receive `403 Forbidden`.
  ///
  /// # Panics
  ///
  /// Panics if `file` is empty, absolute, or contains `..` components.
  #[must_use]
  pub fn fallback(mut self, file: impl Into<PathBuf>) -> Self {
    let file = file.into();
    assert!(
      is_safe_relative(&file),
      "ServeDir fallback must be a relative path within the directory: {file:?}"
    );
    self.fallback = Some(file);
    self
  }

  /// Alias for [`ServeDir::fallback`] emphasizing the SPA use case.
  #[must_use]
  pub fn spa_fallback(self, file: impl Into<PathBuf>) -> Self {
    self.fallback(file)
  }

  /// Serves `relative` within this directory, applying traversal and symlink
  /// containment checks. Returns `Ok(None)` when the file does not exist so
  /// the caller can try the fallback.
  async fn serve_relative(&self, req: &Request, relative: &Path) -> Result<Option<Response>> {
    let resolved = match resolve_within(&self.dir, relative) {
      Some(path) => path,
      None => {
        return Ok(Some(Response::static_text(
          hyper::StatusCode::FORBIDDEN,
          "Forbidden",
        )));
      }
    };

    // Symlink hardening: fully resolve the path (following any directory or
    // file symlinks) and require it to stay inside the canonical base
    // directory. Catches planted directory symlinks that the final-
    // component lstat check cannot see. The base is resolved once (cached),
    // so the steady-state cost is a single canonicalize per request.
    if let Ok(actual) = resolved.canonicalize() {
      let base = self
        .canonical_base
        .get_or_init(|| self.dir.canonicalize().unwrap_or_else(|_| self.dir.clone()));
      if !actual.starts_with(base) {
        return Ok(Some(Response::static_text(
          hyper::StatusCode::NOT_FOUND,
          "not found",
        )));
      }
    }

    try_serve_file_with_cache(
      req,
      &resolved,
      &self.options,
      CacheSource::Dir {
        dir: self,
        relative,
      },
    )
    .await
  }
}

#[async_trait::async_trait]
impl Endpoint for ServeDir {
  /// Serves a file from the directory.
  ///
  /// # Arguments
  ///
  /// * `req` - The incoming request containing the `:file` parameter
  ///
  /// # Returns
  ///
  /// The requested file as a response with `Content-Type`, `ETag`, and
  /// `Last-Modified` headers, or `304 Not Modified` when conditional request
  /// headers allow it
  ///
  /// # Errors
  ///
  /// Returns a 403 response when the resolved path attempts to escape the
  /// directory, a 404 when the file is missing and no fallback applies, and
  /// an error if a file cannot be read.
  async fn call(&self, req: Request) -> Result {
    // Route-mounted mode (`/assets/*file`) resolves the matched `file`
    // parameter; root/fallback mode resolves the request path itself. In a
    // prefixed router's fallback, the prefix is stripped first.
    let relative = match req.param_str("file") {
      Ok(file) => PathBuf::from(file),
      Err(_) => {
        let path = match req.extensions().get::<crate::request::RouterPrefixLen>() {
          Some(prefix) if prefix.0 <= req.path().len() => &req.path()[prefix.0..],
          _ => req.path(),
        };
        PathBuf::from(path.trim_start_matches('/'))
      }
    };

    if let Some(response) = self.serve_relative(&req, &relative).await? {
      return Ok(response);
    }
    if let Some(fallback) = &self.fallback
      && let Some(response) = self.serve_relative(&req, fallback).await?
    {
      return Ok(response);
    }
    Ok(Response::static_text(
      hyper::StatusCode::NOT_FOUND,
      "not found",
    ))
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_starts_with_ignore_case() {
    assert!(starts_with_ignore_case("br", "br"));
    assert!(starts_with_ignore_case("BR", "br"));
    assert!(starts_with_ignore_case(" GZip ; q=0.1", "gzip"));
    assert!(!starts_with_ignore_case("b", "br"));
    assert!(!starts_with_ignore_case("deflate", "gzip"));
  }

  #[test]
  fn test_serve_file_new() {
    let path = PathBuf::from("/var/www/index.html");
    let serve_file = ServeFile::new(path);
    assert_eq!(serve_file.path, PathBuf::from("/var/www/index.html"));
  }

  #[test]
  fn test_serve_dir_new() {
    let dir = PathBuf::from("/var/www/static");
    let serve_dir = ServeDir::new(dir);
    assert_eq!(serve_dir.dir, PathBuf::from("/var/www/static"));
  }

  #[test]
  fn test_mime_for_path() {
    assert_eq!(
      mime_for_path(Path::new("a.html")),
      "text/html; charset=utf-8"
    );
    assert_eq!(mime_for_path(Path::new("a.CSS")), "text/css; charset=utf-8");
    assert_eq!(
      mime_for_path(Path::new("a.js")),
      "text/javascript; charset=utf-8"
    );
    assert_eq!(mime_for_path(Path::new("a.json")), "application/json");
    assert_eq!(mime_for_path(Path::new("a.png")), "image/png");
    assert_eq!(mime_for_path(Path::new("a.SVG")), "image/svg+xml");
    assert_eq!(mime_for_path(Path::new("a.woff2")), "font/woff2");
    assert_eq!(
      mime_for_path(Path::new("a.unknownext")),
      "application/octet-stream"
    );
    assert_eq!(
      mime_for_path(Path::new("noext")),
      "application/octet-stream"
    );
    assert_eq!(
      mime_for_path(Path::new("site.webmanifest")),
      "application/manifest+json"
    );
    assert_eq!(mime_for_path(Path::new("pic.AVIF")), "image/avif");
    assert_eq!(mime_for_path(Path::new("app.js.map")), "application/json");
    assert_eq!(
      mime_for_path(Path::new("data.csv")),
      "text/csv; charset=utf-8"
    );
    assert_eq!(
      mime_for_path(Path::new("README.md")),
      "text/markdown; charset=utf-8"
    );
  }

  #[test]
  fn test_wildcard_match_and_cache_rule_precedence() {
    assert!(wildcard_match("assets/*", "assets/app.js"));
    assert!(wildcard_match("assets/*", "assets/js/app.js"));
    assert!(!wildcard_match("assets/*", "static/app.js"));
    assert!(wildcard_match("*.js", "app.js"));
    assert!(!wildcard_match("*.js", "app.css"));
    assert!(wildcard_match("index.html", "index.html"));

    let dir = ServeDir::new(PathBuf::from("/tmp"))
      .cache_control("no-cache")
      .cache_control_for("assets/*", "public, max-age=31536000, immutable")
      .cache_control_for("assets/logo.svg", "public, max-age=60")
      .cache_control_for("*.js", "public, max-age=30");
    let cc = |path: &str| {
      dir
        .select_cache_control(Path::new(path))
        .map(|v| v.to_str().unwrap())
    };
    assert_eq!(cc("index.html"), Some("no-cache"));
    assert_eq!(
      cc("assets/app.js"),
      Some("public, max-age=31536000, immutable")
    );
    // Exact rule beats wildcard even though the wildcard has more literals.
    assert_eq!(cc("assets/logo.svg"), Some("public, max-age=60"));
    assert_eq!(cc("app.js"), Some("public, max-age=30"));
  }

  #[test]
  #[should_panic(expected = "invalid Cache-Control pattern")]
  fn test_cache_rule_rejects_traversal_pattern() {
    let _ = ServeDir::new(PathBuf::from("/tmp")).cache_control_for("../secret", "no-cache");
  }

  #[test]
  fn test_resolve_within_accepts_normal() {
    let base = PathBuf::from("/var/www/static");
    let resolved = resolve_within(&base, "js/app.js").unwrap();
    assert_eq!(resolved, PathBuf::from("/var/www/static/js/app.js"));
  }

  #[test]
  fn test_resolve_within_allows_cur_dir() {
    let base = PathBuf::from("/var/www/static");
    let resolved = resolve_within(&base, "./js/app.js").unwrap();
    assert_eq!(resolved, PathBuf::from("/var/www/static/js/app.js"));
  }

  #[test]
  fn test_resolve_within_rejects_traversal() {
    let base = PathBuf::from("/var/www/static");
    assert!(resolve_within(&base, "../secrets.txt").is_none());
    assert!(resolve_within(&base, "js/../../../etc/passwd").is_none());
    // On Windows, backslashes separate path components; on Unix they are
    // just characters within a (harmless) filename.
    if cfg!(windows) {
      assert!(resolve_within(&base, "..\\windows\\system32").is_none());
    }
  }

  #[test]
  fn test_resolve_within_rejects_absolute() {
    let base = PathBuf::from("/var/www/static");
    // On unix, "/etc/passwd" has a RootDir component and must be rejected.
    assert!(resolve_within(&base, "/etc/passwd").is_none());
  }

  #[test]
  fn test_parse_byte_range() {
    use super::ByteRange;
    use super::parse_byte_range;

    let total = 100;
    // Full forms
    assert_eq!(
      parse_byte_range("bytes=0-9", total),
      ByteRange::Satisfiable(0, 10)
    );
    assert_eq!(
      parse_byte_range("bytes=10-", total),
      ByteRange::Satisfiable(10, 90)
    );
    assert_eq!(
      parse_byte_range("bytes=-5", total),
      ByteRange::Satisfiable(95, 5)
    );
    // End beyond the resource clamps to the last byte.
    assert_eq!(
      parse_byte_range("bytes=95-200", total),
      ByteRange::Satisfiable(95, 5)
    );
    // Unsatisfiable
    assert_eq!(
      parse_byte_range("bytes=100-", total),
      ByteRange::Unsatisfiable
    );
    assert_eq!(
      parse_byte_range("bytes=-0", total),
      ByteRange::Unsatisfiable
    );
    assert_eq!(
      parse_byte_range("bytes=5-4", total),
      ByteRange::Unsatisfiable
    );
    assert_eq!(parse_byte_range("bytes=-5", 0), ByteRange::Unsatisfiable);
    // Unsupported forms: full 200
    assert_eq!(parse_byte_range("bytes=0-4,10-19", total), ByteRange::None);
    assert_eq!(parse_byte_range("items=0-9", total), ByteRange::None);
    assert_eq!(parse_byte_range("garbage", total), ByteRange::None);
  }

  #[tokio::test]
  async fn test_open_for_serve_falls_back_to_index_html() {
    let base = std::env::temp_dir().join(format!("desirable-dir-index-{}", std::process::id()));
    let subdir = base.join("site");
    std::fs::create_dir_all(&subdir).unwrap();
    std::fs::write(subdir.join("index.html"), "<h1>hi</h1>").unwrap();

    // A directory opens its index.html.
    let (file, meta, _fallback) = open_for_serve(&subdir, "index.html").await.unwrap();
    assert!(!meta.is_dir());
    drop(file);

    // A file opens directly.
    let file_path = base.join("app.js");
    std::fs::write(&file_path, b"console.log(1)").unwrap();
    let (_, meta, _fallback) = open_for_serve(&file_path, "index.html").await.unwrap();
    assert_eq!(meta.len(), 14);

    std::fs::remove_dir_all(&base).ok();
  }
}
