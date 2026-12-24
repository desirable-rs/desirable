//! Streaming `multipart/form-data` parsing (feature `multipart`).
//!
//! Enabled by the `multipart` cargo feature (the [`multer`] crate).
//!
//! [`Request::multipart`](crate::Request::multipart) returns a [`Multipart`]
//! iterator over the request's fields; file fields expose
//! [`MultipartField::chunk`] for incremental consumption, so uploads stream
//! to disk (or anywhere else) without ever being buffered in memory. The
//! body limit — server default or [`BodyLimit`](crate::BodyLimit) — applies
//! while parsing, aborting oversized uploads with 413.
//!
//! Field methods: `name()`, `file_name()`, `content_type()`, `headers()`,
//! `index()`, `bytes()`, `text()`, and `chunk()`. Read errors are the
//! framework's own [`MultipartError`], and every error converts into
//! [`crate::Error::Multipart`] (400) or [`crate::Error::BodyTooLarge`] (413
//! when the body limit tripped), so `field.bytes().await?` works directly in
//! handlers returning [`crate::Result`]. Fields cannot be inspected with
//! `field.name()` after `bytes()`/`text()` consume `self`; capture metadata
//! first.

use std::error::Error as _;

/// An opaque malformed-multipart error.
///
/// The underlying parser error is retained as the error source for server-side
/// diagnostics, but never appears in the framework's public type signatures.
#[derive(Debug)]
pub struct MultipartError {
  inner: multer::Error,
}

impl MultipartError {
  pub(crate) fn new(inner: multer::Error) -> Self {
    Self { inner }
  }
}

impl std::fmt::Display for MultipartError {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    self.inner.fmt(f)
  }
}

impl std::error::Error for MultipartError {
  fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
    self.inner.source()
  }
}

fn map_field_error(err: multer::Error) -> crate::Error {
  let too_large = err
    .source()
    .and_then(|src| src.downcast_ref::<crate::Error>())
    .is_some_and(|src| matches!(src, crate::Error::BodyTooLarge));
  if too_large {
    crate::Error::BodyTooLarge
  } else {
    crate::Error::Multipart(MultipartError::new(err))
  }
}

/// Streaming parser over a `multipart/form-data` request body.
///
/// Created by [`Request::multipart`](crate::Request::multipart); consume it
/// by repeatedly calling [`Multipart::next_field`] until it returns `None`.
pub struct Multipart<'a> {
  pub(super) inner: multer::Multipart<'a>,
}

impl<'a> Multipart<'a> {
  /// Yields the next field, or `None` when the body is exhausted.
  ///
  /// # Errors
  ///
  /// Returns [`crate::Error::Multipart`] for malformed multipart data, and
  /// [`crate::Error::BodyTooLarge`] (413) when the body limit is exceeded
  /// mid-parse.
  pub async fn next_field(&mut self) -> crate::Result<Option<MultipartField<'a>>> {
    match self.inner.next_field().await {
      Ok(Some(field)) => Ok(Some(MultipartField { inner: field })),
      Ok(None) => Ok(None),
      Err(err) => Err(map_field_error(err)),
    }
  }
}

/// One field of a multipart body: a form value or an uploaded file.
///
/// Check `name()` / `file_name()` to tell form fields from file uploads, and
/// `content_type()` / `headers()` for metadata. `chunk()` streams the data
/// incrementally; `bytes()` and `text()` buffer it (the body limit still
/// applies).
///
/// Reading methods return [`crate::Result`]; a body-limit failure surfaced
/// while reading a field maps to `413`, malformed multipart data to `400`.
pub struct MultipartField<'r> {
  inner: multer::Field<'r>,
}

impl<'r> MultipartField<'r> {
  /// The field name from the `Content-Disposition` header.
  pub fn name(&self) -> Option<&str> {
    self.inner.name()
  }

  /// The file name from the `Content-Disposition` header, for file uploads.
  pub fn file_name(&self) -> Option<&str> {
    self.inner.file_name()
  }

  /// The field's `Content-Type` value, if one was provided.
  pub fn content_type(&self) -> Option<&str> {
    self.inner.content_type().map(AsRef::as_ref)
  }

  /// All part headers for this field.
  pub fn headers(&self) -> &hyper::HeaderMap {
    self.inner.headers()
  }

  /// The field's zero-based position in the multipart stream.
  pub fn index(&self) -> usize {
    self.inner.index()
  }

  /// Streams the next chunk of this field's data.
  ///
  /// Returns `Ok(None)` at the end of the field.
  pub async fn chunk(&mut self) -> crate::Result<Option<bytes::Bytes>> {
    self.inner.chunk().await.map_err(map_field_error)
  }

  /// Buffers and returns the complete field data.
  pub async fn bytes(self) -> crate::Result<bytes::Bytes> {
    self.inner.bytes().await.map_err(map_field_error)
  }

  /// Buffers the field data as UTF-8 text (BOM and charset aware).
  pub async fn text(self) -> crate::Result<String> {
    self.inner.text().await.map_err(map_field_error)
  }

  /// Buffers the field data as text using `default_encoding` when the field
  /// has no charset parameter.
  pub async fn text_with_charset(self, default_encoding: &str) -> crate::Result<String> {
    self
      .inner
      .text_with_charset(default_encoding)
      .await
      .map_err(map_field_error)
  }
}
