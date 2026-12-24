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
//! Field methods mirror [`multer::Field`]: `name()`, `file_name()`,
//! `content_type()`, `headers()`, `index()`, `bytes()`, `text()`, and
//! `chunk()`. Read errors are `multer::Error`; every error converts into
//! [`crate::Error::Multipart`] (400, or 413 when the body limit tripped), so
//! `field.bytes().await?` works directly in handlers returning
//! [`crate::Result`]. Fields cannot be inspected with `field.name()` after
//! `bytes()`/`text()` consume `self`; capture metadata first.

use std::error::Error as _;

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
      Ok(Some(field)) => Ok(Some(field)),
      Ok(None) => Ok(None),
      Err(err) => {
        // multer wraps upstream stream errors; recover the framework's own
        // body-limit error so oversized uploads still surface as 413.
        let is_too_large = err
          .source()
          .and_then(|src| src.downcast_ref::<crate::Error>())
          .is_some_and(|src| matches!(src, crate::Error::BodyTooLarge));
        if is_too_large {
          Err(crate::Error::BodyTooLarge)
        } else {
          Err(crate::Error::Multipart(err))
        }
      }
    }
  }
}

/// One field of a multipart body: a form value or an uploaded file.
///
/// Re-exported from [`multer`]; check `name()` / `file_name()` to tell form
/// fields from file uploads, and `content_type()` / `headers()` for
/// metadata. `chunk()` streams the data incrementally; `bytes()` and
/// `text()` buffer it (the body limit still applies).
///
/// Reading methods return `Result<_, multer::Error>`, which converts into
/// [`crate::Error::Multipart`] so `?` works in handlers returning
/// [`crate::Result`]. A body-limit failure surfaced while reading a field
/// maps to `413`; malformed multipart data maps to `400`.
pub type MultipartField<'r> = multer::Field<'r>;
