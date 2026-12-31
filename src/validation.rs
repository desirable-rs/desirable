//! Opt-in application rules for already decoded request data.
use std::ops::RangeBounds;
use std::str::FromStr;

use serde::de::DeserializeOwned;

use crate::{Error, Request, Result};

/// Client-safe details of one failed rule. Never includes the rejected value.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub struct FieldError {
  /// Stable field name chosen by the application.
  pub field: &'static str,
  /// Machine-readable rule identifier for client logic or translations.
  pub code: &'static str,
  /// Public description of the failure.
  pub message: &'static str,
}

/// Collect the first failure for each field in rule order.
///
/// All expressions are evaluated. Keep checks synchronous and free of side
/// effects. No error storage is allocated when every check passes.
///
/// ```
/// use desirable::Validation;
///
/// let err = Validation::new()
///   .required("name", " ")
///   .length("name", " ", 2..=30)
///   .range("age", 17, 18..)
///   .finish().unwrap_err();
/// assert_eq!(err.validation_errors().len(), 2);
/// assert_eq!(err.validation_errors()[0].code, "required");
/// ```
#[derive(Debug, Default)]
#[must_use = "call finish() to return any validation errors"]
pub struct Validation {
  errors: Vec<FieldError>,
}

impl Validation {
  /// Start an empty set of checks.
  pub fn new() -> Self {
    Self::default()
  }

  /// Reject empty or whitespace-only text without changing the original.
  /// Use Serde defaults if an absent field should reach this rule.
  pub fn required(self, field: &'static str, value: &str) -> Self {
    self.check(
      field,
      !value.trim().is_empty(),
      "required",
      "must not be blank",
    )
  }

  /// Check length in Unicode scalar values, including whitespace.
  pub fn length(self, field: &'static str, value: &str, bounds: impl RangeBounds<usize>) -> Self {
    self.check(
      field,
      bounds.contains(&value.chars().count()),
      "length",
      "invalid length",
    )
  }

  /// Check an ordered value against a Rust range. Both open and inclusive
  /// bounds are supported, for example `1..` or `1..=100`.
  pub fn range<T: PartialOrd>(
    self,
    field: &'static str,
    value: T,
    bounds: impl RangeBounds<T>,
  ) -> Self {
    self.check(field, bounds.contains(&value), "range", "out of range")
  }

  /// Record a custom failure when `valid` is false. Use a stable rule code
  /// and client-safe message, e.g. for comparisons between fields.
  pub fn check(
    mut self,
    field: &'static str,
    valid: bool,
    code: &'static str,
    message: &'static str,
  ) -> Self {
    if !valid && !self.errors.iter().any(|error| error.field == field) {
      self.errors.push(FieldError {
        field,
        code,
        message,
      });
    }
    self
  }

  /// Return 422 [`Error::InvalidFields`] if any rule failed.
  pub fn finish(self) -> Result<()> {
    if self.errors.is_empty() {
      Ok(())
    } else {
      Err(Error::InvalidFields(self.errors))
    }
  }
}

/// Reusable, synchronous checks for a typed request value.
///
/// Return [`Error::validation`](crate::Error::validation) for an invalid
/// field or use [`Validation`] for multiple fields. Other errors propagate
/// unchanged. Keep database and network checks in the async handler.
///
/// ```rust
/// use desirable::{Error, Request, Result, Validate};
///
/// #[derive(serde::Deserialize)]
/// struct Page {
///   limit: u32,
/// }
///
/// impl Validate for Page {
///   fn validate(&self) -> Result<()> {
///     if !(1..=100).contains(&self.limit) {
///       return Err(Error::validation("limit", "limit must be 1 to 100"));
///     }
///     Ok(())
///   }
/// }
///
/// async fn list(req: Request) -> Result {
///   let page: Page = req.validated_query()?;
///   Ok(page.limit.to_string().into())
/// }
/// ```
pub trait Validate {
  /// Check the decoded value, returning an error if a rule fails.
  fn validate(&self) -> Result<()>;
}

fn validated<T: Validate>(value: T) -> Result<T> {
  value.validate()?;
  Ok(value)
}

impl Request {
  /// Decode a required query with [`Self::query_required`] and run [`Validate`].
  /// Missing or malformed queries return 400. Validation errors propagate.
  pub fn validated_query<T: DeserializeOwned + Validate>(&self) -> Result<T> {
    validated(self.query_required()?)
  }

  /// Validate a query when present. An absent query returns `Ok(None)`.
  /// Malformed queries still return 400, as with [`Self::query`].
  pub fn validated_optional_query<T: DeserializeOwned + Validate>(&self) -> Result<Option<T>> {
    self.query()?.map(validated).transpose()
  }

  /// Parse a path parameter with [`Self::param`] and validate the newtype.
  /// Missing or malformed values return 400 before any rules run.
  pub fn validated_param<T>(&self, name: &str) -> Result<T>
  where
    T: FromStr + Validate,
    T::Err: std::error::Error,
  {
    validated(self.param(name)?)
  }

  /// Read JSON once with [`Self::json`] and run [`Validate`].
  /// Preserves parsing errors (400), size limits (413) and validation errors.
  /// Add [`RequireContentType::json`](crate::RequireContentType::json) to
  /// require a JSON media type.
  pub async fn validated_json<T>(&mut self) -> Result<T>
  where
    T: DeserializeOwned + Validate + Send + Sync + 'static,
  {
    validated(self.json().await?)
  }

  /// Read a URL-encoded form once with [`Self::form`] and run [`Validate`].
  /// Preserves parsing errors (400), size limits (413) and validation errors.
  /// Add [`RequireContentType::form`](crate::RequireContentType::form) to
  /// require a form media type.
  pub async fn validated_form<T: DeserializeOwned + Validate>(&mut self) -> Result<T> {
    validated(self.form().await?)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn text_and_range_rules_follow_rust_boundaries() {
    Validation::new()
      .required("name", " 東京 ")
      .length("name", "東京", 2..=2)
      .length("emoji", "🙂", ..2)
      .range("age", 18, 18..)
      .range("limit", 100, 1..=100)
      .finish()
      .unwrap();
    let err = Validation::new()
      .required("name", "\u{3000}\t")
      .length("name", "", 1..)
      .length("emoji", "🙂", ..1)
      .range("age", 18, ..18)
      .range("ratio", f64::NAN, 0.0..=1.0)
      .finish()
      .unwrap_err();
    assert_eq!(err.public_message(), "validation failed");
    assert_eq!(
      err
        .validation_errors()
        .iter()
        .map(|e| (e.field, e.code))
        .collect::<Vec<_>>(),
      [
        ("name", "required"),
        ("emoji", "length"),
        ("age", "range"),
        ("ratio", "range")
      ]
    );
    assert_eq!(
      Error::validation("id", "invalid id").validation_errors()[0],
      FieldError {
        field: "id",
        code: "invalid",
        message: "invalid id"
      }
    );
    assert!(Error::BodyTooLarge.validation_errors().is_empty());
  }
}
