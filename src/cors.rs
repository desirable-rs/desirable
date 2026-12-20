use std::panic::RefUnwindSafe;
use std::sync::Arc;

use hyper::header;

use crate::{Middleware, Next, Request, Response, Result};

type Predicate = dyn Fn(&str) -> bool + Send + Sync + RefUnwindSafe;

#[derive(Clone)]
struct OriginFilter(Arc<Predicate>);

impl std::fmt::Debug for OriginFilter {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_str("OriginFilter")
  }
}

// Only accept a single HTTP(S) origin, without credentials, path or query.
pub(crate) fn valid_origin(value: &str) -> bool {
  let Some(authority) = value
    .strip_prefix("https://")
    .or_else(|| value.strip_prefix("http://"))
  else {
    return false;
  };
  if authority.contains(['@', ',', '/', '?', '#', '%', '\\']) || authority.ends_with(':') {
    return false;
  }
  let Ok(parsed) = authority.parse::<hyper::http::uri::Authority>() else {
    return false;
  };
  let host = parsed.host();
  let valid_host = if let Some(ip) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
    ip.parse::<std::net::Ipv6Addr>().is_ok()
  } else {
    !host.is_empty()
      && host
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
  };
  valid_host && (host.len() == authority.len() || parsed.port_u16().is_some())
}

pub(crate) fn single_header<'a>(req: &'a Request, name: &str) -> Option<&'a header::HeaderValue> {
  let mut values = req.inner.headers().get_all(name).iter();
  let first = values.next()?;
  values.next().is_none().then_some(first)
}

/// CORS (Cross-Origin Resource Sharing) middleware.
///
/// Adds appropriate `Access-Control-*` headers to responses and handles
/// OPTIONS preflight requests automatically.
///
/// Uses a builder pattern for configuration.
///
/// # Default Configuration
///
/// - `allow_origin`: `"*"`
/// - `allow_methods`: `"GET, POST, PUT, DELETE, PATCH, OPTIONS, HEAD"`
/// - `allow_headers`: `"Content-Type, Authorization"`
/// - `allow_credentials`: `false`
/// - `max_age`: `86400` (24 hours)
///
/// # Example
///
/// ```rust
/// # use desirable::Router;
/// use desirable::Cors;
///
/// let mut router = Router::new();
/// router.with(Cors::new());
///
/// // Or with custom configuration:
/// router.with(
///     Cors::new()
///         .allow_origin("https://example.com")
///         .allow_credentials(true)
///         .max_age(3600)
/// );
/// ```
#[derive(Clone, Debug)]
pub struct Cors {
  allow_origin: header::HeaderValue,
  filter: Option<OriginFilter>,
  allow_methods: header::HeaderValue,
  allow_headers: header::HeaderValue,
  allow_credentials: bool,
  max_age: header::HeaderValue,
  expose_headers: Option<header::HeaderValue>,
}

/// Parses a configured CORS value into a header value once, at construction
/// time, so the request path never validates or allocates.
fn header_value(value: &str) -> header::HeaderValue {
  value.parse().expect("invalid CORS header value")
}

impl Cors {
  /// Creates a new CORS middleware with permissive defaults.
  #[must_use]
  pub fn new() -> Self {
    Self {
      allow_origin: header_value("*"),
      filter: None,
      allow_methods: header_value("GET, POST, PUT, DELETE, PATCH, OPTIONS, HEAD"),
      allow_headers: header_value("Content-Type, Authorization"),
      allow_credentials: false,
      max_age: header_value("86400"),
      expose_headers: None,
    }
  }

  /// Sets the `Access-Control-Allow-Origin` header value.
  #[must_use]
  pub fn allow_origin(mut self, origin: &str) -> Self {
    self.filter = None;
    self.allow_origin = header_value(origin);
    self
  }

  /// Match a list of exact HTTP(S) origins. An empty list denies all.
  /// Panics at configuration time on an invalid origin.
  #[must_use]
  pub fn allow_origins(self, origins: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
    let allowed: Vec<String> = origins.into_iter().map(|s| s.as_ref().to_owned()).collect();
    assert!(
      allowed.iter().all(|o| valid_origin(o)),
      "invalid CORS origin"
    );
    self.allow_origin_if(move |origin| allowed.iter().any(|o| o == origin))
  }

  /// Reflect a single valid HTTP(S) origin only when the predicate accepts
  /// it. This replaces any earlier origin policy.
  #[must_use]
  pub fn allow_origin_if(
    mut self,
    predicate: impl Fn(&str) -> bool + Send + Sync + RefUnwindSafe + 'static,
  ) -> Self {
    self.filter = Some(OriginFilter(Arc::new(predicate)));
    self
  }

  /// Sets the `Access-Control-Allow-Methods` header value.
  #[must_use]
  pub fn allow_methods(mut self, methods: &str) -> Self {
    self.allow_methods = header_value(methods);
    self
  }

  /// Sets the `Access-Control-Allow-Headers` header value.
  #[must_use]
  pub fn allow_headers(mut self, headers: &str) -> Self {
    self.allow_headers = header_value(headers);
    self
  }

  /// Sets whether `Access-Control-Allow-Credentials` is `true`.
  #[must_use]
  pub fn allow_credentials(mut self, yes: bool) -> Self {
    self.allow_credentials = yes;
    self
  }

  /// Sets the `Access-Control-Max-Age` header value in seconds.
  #[must_use]
  pub fn max_age(mut self, seconds: u32) -> Self {
    self.max_age = header_value(&seconds.to_string());
    self
  }

  /// Sets the `Access-Control-Expose-Headers` header value.
  #[must_use]
  pub fn expose_headers(mut self, headers: &str) -> Self {
    self.expose_headers = Some(header_value(headers));
    self
  }

  /// Applies CORS headers to a response's header map.
  fn apply_headers(&self, headers: &mut hyper::HeaderMap, origin: header::HeaderValue) {
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    headers.insert(
      header::ACCESS_CONTROL_ALLOW_METHODS,
      self.allow_methods.clone(),
    );
    headers.insert(
      header::ACCESS_CONTROL_ALLOW_HEADERS,
      self.allow_headers.clone(),
    );
    headers.insert(header::ACCESS_CONTROL_MAX_AGE, self.max_age.clone());
    if self.allow_credentials {
      headers.insert(
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        header::HeaderValue::from_static("true"),
      );
    }
    if let Some(ref expose) = self.expose_headers {
      headers.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, expose.clone());
    }
  }
}

impl Default for Cors {
  fn default() -> Self {
    Self::new()
  }
}

#[async_trait::async_trait]
impl Middleware for Cors {
  async fn handle(&self, req: Request, next: Next<'_>) -> Result {
    let is_preflight = req.method() == hyper::Method::OPTIONS;

    let origin = match &self.filter {
      None => Some(self.allow_origin.clone()),
      Some(filter) => single_header(&req, "origin")
        .filter(|value| {
          value
            .to_str()
            .is_ok_and(|s| valid_origin(s) && (filter.0)(s))
        })
        .cloned(),
    };
    let mut response = if is_preflight {
      // Preflight: return 204 No Content, don't call next
      Ok(Response::static_text(hyper::StatusCode::NO_CONTENT, ""))
    } else {
      // Normal request: run the handler
      next.run(req).await
    };

    if let Ok(ref mut res) = response {
      let headers = res.inner.headers_mut();
      if self.filter.is_some() {
        if !headers.get_all(header::VARY).iter().any(|v| {
          v.to_str().is_ok_and(|v| {
            v.split(',')
              .any(|s| s.trim() == "*" || s.trim().eq_ignore_ascii_case("origin"))
          })
        }) {
          headers.append(header::VARY, header::HeaderValue::from_static("Origin"));
        }
        headers.remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
        headers.remove(header::ACCESS_CONTROL_ALLOW_CREDENTIALS);
      }
      if let Some(origin) = origin {
        self.apply_headers(headers, origin);
      }
    }

    response
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_cors_defaults() {
    let cors = Cors::new();
    assert_eq!(cors.allow_origin, header_value("*"));
    assert_eq!(
      cors.allow_methods,
      header_value("GET, POST, PUT, DELETE, PATCH, OPTIONS, HEAD")
    );
    assert!(!cors.allow_credentials);
    assert_eq!(cors.max_age, header_value("86400"));
  }

  #[test]
  fn test_cors_builder() {
    let cors = Cors::new()
      .allow_origin("https://example.com")
      .allow_methods("GET, POST")
      .allow_headers("X-Custom")
      .allow_credentials(true)
      .max_age(3600)
      .expose_headers("X-Response-Id");

    assert_eq!(cors.allow_origin, header_value("https://example.com"));
    assert_eq!(cors.allow_methods, header_value("GET, POST"));
    assert_eq!(cors.allow_headers, header_value("X-Custom"));
    assert!(cors.allow_credentials);
    assert_eq!(cors.max_age, header_value("3600"));
    assert_eq!(cors.expose_headers, Some(header_value("X-Response-Id")));
  }

  #[test]
  fn test_cors_apply_headers() {
    let cors = Cors::new();
    let mut headers = hyper::HeaderMap::new();
    cors.apply_headers(&mut headers, cors.allow_origin.clone());
    assert_eq!(
      headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(),
      "*"
    );
    assert!(headers.contains_key(header::ACCESS_CONTROL_ALLOW_METHODS));
    assert!(headers.contains_key(header::ACCESS_CONTROL_MAX_AGE));
    assert!(!headers.contains_key(header::ACCESS_CONTROL_ALLOW_CREDENTIALS));
  }

  #[test]
  fn test_cors_apply_headers_with_credentials() {
    let cors = Cors::new().allow_credentials(true);
    let mut headers = hyper::HeaderMap::new();
    cors.apply_headers(&mut headers, cors.allow_origin.clone());
    assert_eq!(
      headers
        .get(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
        .unwrap(),
      "true"
    );
  }
}
