use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use anyhow::{Context, bail};
use ipnet::IpNet;

use desirable::AnyResult;

#[derive(Clone)]
pub(super) struct DatabaseConfig {
  pub(super) url: String,
  pub(super) max_connections: u32,
}

impl DatabaseConfig {
  pub(super) fn from_env() -> AnyResult<Self> {
    Self::from_lookup(|name| std::env::var(name).ok())
  }

  fn from_lookup<F>(lookup: F) -> AnyResult<Self>
  where
    F: Fn(&str) -> Option<String>,
  {
    let url = required(&lookup, "DATABASE_URL")?;
    let max_connections = positive_u64(&lookup, "DATABASE_MAX_CONNECTIONS", 10)?;
    let max_connections =
      u32::try_from(max_connections).context("DATABASE_MAX_CONNECTIONS must fit in u32")?;
    Ok(Self {
      url,
      max_connections,
    })
  }
}

#[derive(Clone)]
pub(super) struct ServeConfig {
  pub(super) bind_addr: SocketAddr,
  pub(super) database: DatabaseConfig,
  pub(super) redis_url: String,
  pub(super) session_signing_key: String,
  pub(super) jwt_secret: String,
  pub(super) cookie_secure: bool,
  pub(super) max_connections: usize,
  pub(super) body_limit_bytes: usize,
  pub(super) request_timeout: Duration,
  pub(super) header_read_timeout: Duration,
  pub(super) drain_notice: Duration,
  pub(super) drain_timeout: Duration,
  pub(super) trusted_proxies: Vec<String>,
  pub(super) metrics_token: Option<String>,
}

impl ServeConfig {
  pub(super) fn from_env() -> AnyResult<Self> {
    Self::from_lookup(|name| std::env::var(name).ok())
  }

  fn from_lookup<F>(lookup: F) -> AnyResult<Self>
  where
    F: Fn(&str) -> Option<String>,
  {
    let bind_addr = optional(&lookup, "BIND_ADDR")
      .unwrap_or_else(|| "127.0.0.1:3000".to_owned())
      .parse()
      .context("BIND_ADDR must be a socket address such as 127.0.0.1:3000")?;
    let database = DatabaseConfig::from_lookup(&lookup)?;
    let redis_url = required(&lookup, "REDIS_URL")?;
    let session_signing_key = required_secret(&lookup, "SESSION_SIGNING_KEY", 32)?;
    let jwt_secret = required_secret(&lookup, "JWT_SECRET", 32)?;
    let cookie_secure = optional_bool(&lookup, "COOKIE_SECURE", true)?;
    let max_connections = positive_usize(&lookup, "MAX_CONNECTIONS", 10_000)?;
    let body_limit_bytes = positive_usize(&lookup, "REQUEST_BODY_LIMIT_BYTES", 64 * 1024)?;
    let request_timeout = duration_secs(&lookup, "REQUEST_TIMEOUT_SECS", 30)?;
    let header_read_timeout = duration_secs(&lookup, "HEADER_READ_TIMEOUT_SECS", 10)?;
    let drain_notice = duration_secs(&lookup, "DRAIN_NOTICE_SECS", 5)?;
    let drain_timeout = duration_secs(&lookup, "DRAIN_TIMEOUT_SECS", 15)?;
    let trusted_proxies = parse_trusted_proxies(optional(&lookup, "TRUSTED_PROXIES"))?;
    let metrics_token = optional_secret(&lookup, "METRICS_TOKEN", 16)?;

    Ok(Self {
      bind_addr,
      database,
      redis_url,
      session_signing_key,
      jwt_secret,
      cookie_secure,
      max_connections,
      body_limit_bytes,
      request_timeout,
      header_read_timeout,
      drain_notice,
      drain_timeout,
      trusted_proxies,
      metrics_token,
    })
  }
}

#[derive(Clone)]
pub(super) struct BootstrapConfig {
  pub(super) database: DatabaseConfig,
  pub(super) admin_username: String,
  pub(super) admin_password: String,
}

impl BootstrapConfig {
  pub(super) fn from_env() -> AnyResult<Self> {
    Self::from_lookup(|name| std::env::var(name).ok())
  }

  fn from_lookup<F>(lookup: F) -> AnyResult<Self>
  where
    F: Fn(&str) -> Option<String>,
  {
    let database = DatabaseConfig::from_lookup(&lookup)?;
    let admin_username = required(&lookup, "ADMIN_USERNAME")?;
    if admin_username.len() > 128 {
      bail!("ADMIN_USERNAME must contain at most 128 bytes");
    }
    let admin_password = required_secret(&lookup, "ADMIN_PASSWORD", 12)?;
    if admin_password.len() > 1024 {
      bail!("ADMIN_PASSWORD must contain at most 1024 bytes");
    }
    Ok(Self {
      database,
      admin_username,
      admin_password,
    })
  }
}

fn optional<F>(lookup: &F, name: &str) -> Option<String>
where
  F: Fn(&str) -> Option<String>,
{
  lookup(name).filter(|value| !value.trim().is_empty())
}

fn required<F>(lookup: &F, name: &str) -> AnyResult<String>
where
  F: Fn(&str) -> Option<String>,
{
  optional(lookup, name).with_context(|| format!("{name} must not be empty"))
}

fn required_secret<F>(lookup: &F, name: &str, min_bytes: usize) -> AnyResult<String>
where
  F: Fn(&str) -> Option<String>,
{
  let secret = lookup(name).with_context(|| format!("{name} is required"))?;
  if secret.len() < min_bytes {
    bail!("{name} must contain at least {min_bytes} bytes");
  }
  Ok(secret)
}

fn optional_secret<F>(lookup: &F, name: &str, min_bytes: usize) -> AnyResult<Option<String>>
where
  F: Fn(&str) -> Option<String>,
{
  let Some(secret) = optional(lookup, name) else {
    return Ok(None);
  };
  if secret.len() < min_bytes {
    bail!("{name} must contain at least {min_bytes} bytes when configured");
  }
  Ok(Some(secret))
}

fn positive_u64<F>(lookup: &F, name: &str, default: u64) -> AnyResult<u64>
where
  F: Fn(&str) -> Option<String>,
{
  let Some(value) = optional(lookup, name) else {
    return Ok(default);
  };
  let value = value
    .trim()
    .parse::<u64>()
    .with_context(|| format!("{name} must be a positive integer"))?;
  if value == 0 {
    bail!("{name} must be greater than zero");
  }
  Ok(value)
}

fn positive_usize<F>(lookup: &F, name: &str, default: usize) -> AnyResult<usize>
where
  F: Fn(&str) -> Option<String>,
{
  let value = positive_u64(lookup, name, default as u64)?;
  usize::try_from(value).with_context(|| format!("{name} is too large for this platform"))
}

fn duration_secs<F>(lookup: &F, name: &str, default: u64) -> AnyResult<Duration>
where
  F: Fn(&str) -> Option<String>,
{
  Ok(Duration::from_secs(positive_u64(lookup, name, default)?))
}

fn optional_bool<F>(lookup: &F, name: &str, default: bool) -> AnyResult<bool>
where
  F: Fn(&str) -> Option<String>,
{
  let Some(value) = optional(lookup, name) else {
    return Ok(default);
  };
  match value.trim().to_ascii_lowercase().as_str() {
    "true" => Ok(true),
    "false" => Ok(false),
    _ => bail!("{name} must be true or false"),
  }
}

fn parse_trusted_proxies(value: Option<String>) -> AnyResult<Vec<String>> {
  let Some(value) = value else {
    return Ok(Vec::new());
  };
  let mut proxies = Vec::new();
  for entry in value
    .split(',')
    .map(str::trim)
    .filter(|entry| !entry.is_empty())
  {
    if entry.parse::<IpAddr>().is_err() && entry.parse::<IpNet>().is_err() {
      bail!("TRUSTED_PROXIES entry {entry:?} is not an IP address or CIDR network");
    }
    proxies.push(entry.to_owned());
  }
  Ok(proxies)
}

#[cfg(test)]
mod tests {
  use std::collections::HashMap;

  use super::*;

  fn values() -> HashMap<&'static str, String> {
    HashMap::from([
      (
        "DATABASE_URL",
        "postgres://auth:auth@127.0.0.1/auth".to_owned(),
      ),
      ("REDIS_URL", "redis://127.0.0.1/".to_owned()),
      ("SESSION_SIGNING_KEY", "s".repeat(32)),
      ("JWT_SECRET", "j".repeat(32)),
    ])
  }

  fn serve(map: &HashMap<&str, String>) -> AnyResult<ServeConfig> {
    ServeConfig::from_lookup(|name| map.get(name).cloned())
  }

  #[test]
  fn serve_defaults_are_safe_and_positive() {
    let config = serve(&values()).unwrap();
    assert_eq!(config.bind_addr, "127.0.0.1:3000".parse().unwrap());
    assert!(config.cookie_secure);
    assert_eq!(config.max_connections, 10_000);
    assert_eq!(config.body_limit_bytes, 64 * 1024);
    assert_eq!(config.request_timeout, Duration::from_secs(30));
    assert_eq!(config.drain_notice, Duration::from_secs(5));
    assert_eq!(config.drain_timeout, Duration::from_secs(15));
    assert!(config.trusted_proxies.is_empty());
    assert!(config.metrics_token.is_none());
  }

  #[test]
  fn serve_parses_overrides_and_validates_proxy_entries() {
    let mut map = values();
    map.insert("BIND_ADDR", "0.0.0.0:8080".to_owned());
    map.insert("COOKIE_SECURE", "false".to_owned());
    map.insert("MAX_CONNECTIONS", "512".to_owned());
    map.insert("TRUSTED_PROXIES", "10.0.0.0/8, 127.0.0.1".to_owned());
    map.insert("METRICS_TOKEN", "m".repeat(16));
    let config = serve(&map).unwrap();
    assert_eq!(config.bind_addr, "0.0.0.0:8080".parse().unwrap());
    assert!(!config.cookie_secure);
    assert_eq!(config.max_connections, 512);
    assert_eq!(
      config.trusted_proxies,
      ["10.0.0.0/8".to_owned(), "127.0.0.1".to_owned()]
    );
    assert_eq!(config.metrics_token.as_deref(), Some("mmmmmmmmmmmmmmmm"));

    map.insert("TRUSTED_PROXIES", "not-a-network".to_owned());
    assert!(serve(&map).is_err());
  }

  #[test]
  fn serve_rejects_weak_secrets_and_invalid_limits() {
    for (name, value) in [
      ("SESSION_SIGNING_KEY", "short".to_owned()),
      ("JWT_SECRET", "short".to_owned()),
      ("COOKIE_SECURE", "sometimes".to_owned()),
      ("MAX_CONNECTIONS", "0".to_owned()),
      ("REQUEST_TIMEOUT_SECS", "0".to_owned()),
      ("BIND_ADDR", "localhost".to_owned()),
      ("METRICS_TOKEN", "short".to_owned()),
    ] {
      let mut map = values();
      map.insert(name, value);
      assert!(serve(&map).is_err(), "{name} should be rejected");
    }
  }

  #[test]
  fn bootstrap_validates_admin_credentials() {
    let mut map = values();
    map.insert("ADMIN_USERNAME", "admin".to_owned());
    map.insert("ADMIN_PASSWORD", "a-long-password".to_owned());
    let config = BootstrapConfig::from_lookup(|name| map.get(name).cloned()).unwrap();
    assert_eq!(config.admin_username, "admin");
    assert_eq!(config.admin_password, "a-long-password");

    map.insert("ADMIN_PASSWORD", "too-short".to_owned());
    assert!(BootstrapConfig::from_lookup(|name| map.get(name).cloned()).is_err());
  }
}
