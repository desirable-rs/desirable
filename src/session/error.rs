//! Error type for session operations.

/// Errors that can occur during session operations.
///
/// This enum represents all possible errors that may arise when creating,
/// reading, or managing sessions. Each variant includes a user-friendly
/// error message suitable for debugging and logging.
///
/// # Example
///
/// ```rust
/// use desirable::SessionError;
///
/// fn handle_session_error(error: SessionError) {
///     match error {
///         SessionError::InvalidCookie => {
///             println!("The session cookie was malformed or tampered with");
///         }
///         SessionError::SignatureMismatch => {
///             println!("Session cookie signature verification failed");
///         }
///         SessionError::Expired => {
///             println!("The session has expired");
///         }
///         SessionError::Serialization(e) => {
///             println!("JSON serialization error: {}", e);
///         }
///         other => println!("Session error: {other}"),
///     }
/// }
/// ```
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SessionError {
  /// The session cookie is malformed, empty, or has an invalid format.
  ///
  /// This error occurs when:
  /// - The cookie value is empty
  /// - The cookie cannot be decoded from Base64URL
  /// - The cookie format doesn't match `data|signature`
  #[error("invalid session cookie")]
  InvalidCookie,

  /// The session cookie signature does not match the expected signature.
  ///
  /// This indicates potential tampering with the cookie. The cookie data
  /// may have been modified after it was signed, or the signing key
  /// may have changed.
  #[error("session signature mismatch")]
  SignatureMismatch,

  /// A server-side session backend could not complete an operation.
  ///
  /// The source is retained for server diagnostics. Middleware renders this
  /// variant as a generic `503 Service Unavailable` so backend details never
  /// reach the client.
  #[error("session store error: {0}")]
  Backend(#[from] anyhow::Error),

  /// The session has expired and is no longer valid.
  ///
  /// Sessions automatically expire after their configured maximum age.
  /// Consider creating a new session for the user.
  #[error("session expired")]
  Expired,

  /// An error occurred during session data serialization or deserialization.
  ///
  /// This typically indicates corrupted session data or a mismatch between
  /// the serialization format and the expected structure.
  ///
  /// # Arguments
  ///
  /// * `error` - The underlying serde_json error
  #[error("session serialization error: {0}")]
  Serialization(#[from] serde_json::Error),
}

/// Configuration validation errors returned by
/// [`SessionConfig::try_new`](crate::SessionConfig::try_new) and
/// [`SessionManager::try_new`](crate::SessionManager::try_new).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SessionConfigError {
  /// The signing key is shorter than the required 32 bytes.
  #[error("signing key must be at least 32 bytes")]
  KeyTooShort,
  /// A `__Host-` or `__Secure-` cookie name was configured without `Secure`.
  #[error("prefixed session cookies require Secure")]
  InsecurePrefix,
  /// A `__Host-` cookie requires `Path=/` and no `Domain`.
  #[error("__Host- requires Path=/ and no Domain")]
  HostPrefixScope,
}
