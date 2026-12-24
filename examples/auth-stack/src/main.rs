mod config;
mod redis_store;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use config::{BootstrapConfig, DatabaseConfig, ServeConfig};
use desirable::{
  AnyResult, BodyLimit, ConcurrencyLimit, Csrf, Health, Logger, Metrics, Middleware, Next,
  RateLimit, Request, RequestId, Response, Router, SecurityHeaders, Server, SessionConfig,
  SessionLayer, SessionManager, Timeout, TraceContext,
};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use rand_core::OsRng;
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool, postgres::PgPoolOptions};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::redis_store::{RedisRateLimitStore, RedisSessionStore};

const ISSUER: &str = "desirable-auth-stack-example";
const JWT_TTL_SECS: u64 = 15 * 60;
const MAX_IN_FLIGHT_REQUESTS: usize = 1024;
const MAX_AUTH_CHECKS: usize = 4;
const AUTH_RATE_BURST: u64 = 10;
const AUTH_RATE_PER_SECOND: f64 = 0.2;
const READINESS_TIMEOUT: Duration = Duration::from_secs(2);
const REDIS_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone)]
struct AppState {
  pool: PgPool,
  redis: ConnectionManager,
  jwt_secret: Arc<String>,
  dummy_password_hash: Arc<String>,
}

#[derive(Clone, Debug)]
struct AuthenticatedUser {
  id: i64,
  username: String,
  permissions: Vec<String>,
}

#[derive(FromRow)]
struct UserRecord {
  id: i64,
  username: String,
  password_hash: String,
}

#[derive(FromRow)]
struct UserIdentity {
  id: i64,
  username: String,
  permissions: Vec<String>,
}

#[derive(Deserialize)]
struct Credentials {
  username: String,
  password: String,
}

#[derive(Serialize)]
struct TokenResponse {
  access_token: String,
  token_type: &'static str,
  expires_in: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Claims {
  sub: String,
  iss: String,
  iat: u64,
  exp: u64,
}

#[derive(Clone)]
struct SessionAuthentication {
  pool: PgPool,
}

#[derive(Clone)]
struct BearerAuthentication {
  pool: PgPool,
  jwt_secret: Arc<String>,
}

#[derive(Clone)]
struct RequirePermission(&'static str);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
  Serve,
  Migrate,
  BootstrapAdmin,
  Help,
}

#[tokio::main]
async fn main() -> AnyResult<()> {
  let command = parse_command(std::env::args().skip(1))?;
  if command == Command::Help {
    print_help();
    return Ok(());
  }
  init_tracing();
  match command {
    Command::Serve => serve().await,
    Command::Migrate => migrate().await,
    Command::BootstrapAdmin => bootstrap_admin().await,
    Command::Help => unreachable!(),
  }
}

async fn serve() -> AnyResult<()> {
  let config = ServeConfig::from_env()?;
  let pool = connect_pool(&config.database, None).await?;

  let redis_client = redis::Client::open(config.redis_url.as_str())?;
  let redis_config = ConnectionManagerConfig::new()
    .set_connection_timeout(REDIS_TIMEOUT)
    .set_response_timeout(REDIS_TIMEOUT)
    .set_number_of_retries(1);
  let redis = redis_client
    .get_connection_manager_with_config(redis_config)
    .await?;

  let dummy_password_hash = hash_password_async("not-a-real-user-password".to_owned()).await?;
  let state = AppState {
    pool: pool.clone(),
    redis: redis.clone(),
    jwt_secret: Arc::new(config.jwt_secret.clone()),
    dummy_password_hash: Arc::new(dummy_password_hash),
  };

  let session_manager = SessionManager::new(
    SessionConfig::new(config.session_signing_key.as_bytes())
      .cookie_name("auth_stack_session")
      .max_age_secs(3600)
      .secure(config.cookie_secure),
  )
  .with_store(RedisSessionStore::new(redis.clone()));
  let auth_rate_limit = RateLimit::new(AUTH_RATE_BURST, AUTH_RATE_PER_SECOND)
    .with_store(Arc::new(RedisRateLimitStore::new(redis)));
  let app = build_app(&config, state, session_manager, auth_rate_limit);

  let mut server = Server::try_bind(&config.bind_addr.to_string())?
    .drain_notice(config.drain_notice)
    .drain_timeout(config.drain_timeout)
    .body_limit(config.body_limit_bytes)
    .max_connections(config.max_connections)
    .http1_header_read_timeout(config.header_read_timeout);
  if !config.trusted_proxies.is_empty() {
    server = server.trusted_proxies(config.trusted_proxies.iter());
  }

  info!(
    bind = %config.bind_addr,
    max_connections = config.max_connections,
    drain_notice_secs = config.drain_notice.as_secs(),
    "authentication reference application starting"
  );
  server.run(app).await?;
  Ok(())
}

fn build_app(
  config: &ServeConfig,
  state: AppState,
  session_manager: SessionManager,
  auth_rate_limit: RateLimit,
) -> Router {
  let metrics = Metrics::new().with_route_metrics();
  let metrics_token = config.metrics_token.clone();
  let mut app = Router::new();

  app.with(metrics.clone());
  app.with(RequestId);
  app.with(TraceContext);
  app.with(Logger::structured().with_request_id());
  let mut security = SecurityHeaders::new()
    .nosniff()
    .frame_options_deny()
    .referrer_policy("no-referrer")
    .content_security_policy("default-src 'none'; frame-ancestors 'none'");
  if config.cookie_secure {
    security = security.hsts(31_536_000);
  }
  app.with(security);

  app.get("/healthz", Health::live());
  let ready_state = state.clone();
  app.get("/readyz", move |req: Request| {
    let state = ready_state.clone();
    async move { readiness_response(&req, &state).await }
  });

  if let Some(expected) = metrics_token {
    let metrics = metrics.clone();
    app.get("/metrics", move |req: Request| {
      let expected = expected.clone();
      let metrics = metrics.clone();
      async move {
        let authorized = req
          .bearer_token()
          .is_some_and(|provided| constant_time_eq(provided, &expected));
        if !authorized {
          return Response::builder()
            .status(desirable::http::StatusCode::UNAUTHORIZED)
            .header_str("www-authenticate", "Bearer")
            .text("unauthorized");
        }
        Response::builder()
          .header_str("content-type", "text/plain; version=0.0.4; charset=utf-8")
          .text(metrics.render_prometheus())
      }
    });
  }

  let mut application = Router::new();
  application.with(Timeout::new(config.request_timeout));
  application.with(BodyLimit::new(config.body_limit_bytes));
  application.with(ConcurrencyLimit::new(MAX_IN_FLIGHT_REQUESTS));
  application.with(
    Csrf::new()
      .exempt_path("/jwt/token")
      .exempt_path("/jwt/admin/rotate-demo-key")
      .secure(config.cookie_secure),
  );
  application.get("/csrf", |_| async {
    "CSRF cookie issued when absent; read csrf_token from Set-Cookie"
  });

  let auth_slots = ConcurrencyLimit::new(MAX_AUTH_CHECKS);
  let mut session_login_router = Router::new();
  session_login_router.scope(auth_rate_limit.clone(), |r| {
    r.scope(auth_slots.clone(), |r| {
      r.scope(SessionLayer::new(session_manager.clone()), |r| {
        let login_state = state.clone();
        r.post("/", move |mut req: Request| {
          let state = login_state.clone();
          async move { session_login(&mut req, &state).await }
        });
      });
    });
  });
  application.nest("/session/login", session_login_router);

  let mut session_routes = Router::new();
  session_routes.scope(SessionLayer::new(session_manager), |r| {
    r.scope(
      SessionAuthentication {
        pool: state.pool.clone(),
      },
      |r| {
        r.get("/me", |req: Request| async move {
          Ok::<_, desirable::Error>(identity_response(&req))
        });
        r.post("/logout", |req: Request| async move {
          req.session().destroy();
          Ok::<_, desirable::Error>(Response::json_ok(
            serde_json::json!({"status": "logged_out"}),
          ))
        });
        r.scope(RequirePermission("reports:read"), |r| {
          r.get("/reports", |req: Request| async move {
            Ok::<_, desirable::Error>(Response::json_ok(serde_json::json!({
              "source": "cookie-session",
              "report": "confidential quarterly report",
              "user": req.extensions().get::<AuthenticatedUser>().map(|u| &u.username),
            })))
          });
        });
      },
    );
  });
  application.nest("/session", session_routes);

  let mut jwt_token = Router::new();
  jwt_token.scope(auth_rate_limit, |r| {
    r.scope(auth_slots, |r| {
      let token_state = state.clone();
      r.post("/", move |mut req: Request| {
        let state = token_state.clone();
        async move { mint_token(&mut req, &state).await }
      });
    });
  });
  application.nest("/jwt/token", jwt_token);

  let mut jwt_routes = Router::new();
  jwt_routes.scope(
    BearerAuthentication {
      pool: state.pool.clone(),
      jwt_secret: Arc::clone(&state.jwt_secret),
    },
    |r| {
      r.get("/me", |req: Request| async move {
        Ok::<_, desirable::Error>(identity_response(&req))
      });
      r.scope(RequirePermission("reports:read"), |r| {
        r.get("/reports", |req: Request| async move {
          Ok::<_, desirable::Error>(Response::json_ok(serde_json::json!({
            "source": "bearer-jwt",
            "report": "confidential quarterly report",
            "user": req.extensions().get::<AuthenticatedUser>().map(|u| &u.username),
          })))
        });
      });
      r.scope(RequirePermission("users:manage"), |r| {
        r.post("/admin/rotate-demo-key", |_| async {
          Ok::<_, desirable::Error>(Response::json_ok(
            serde_json::json!({"status": "authorized"}),
          ))
        });
      });
    },
  );

  app.nest("/", application);
  app
}

async fn migrate() -> AnyResult<()> {
  let config = DatabaseConfig::from_env()?;
  let pool = connect_pool(&config, Some(2)).await?;
  sqlx::migrate!("./migrations").run(&pool).await?;
  info!("database migrations complete");
  Ok(())
}

async fn bootstrap_admin() -> AnyResult<()> {
  let config = BootstrapConfig::from_env()?;
  let pool = connect_pool(&config.database, Some(2)).await?;
  let role_id: Option<i64> = sqlx::query_scalar("SELECT id FROM roles WHERE name = 'admin'")
    .fetch_optional(&pool)
    .await?;
  let Some(role_id) = role_id else {
    anyhow::bail!("admin role is missing; run the migrate command first");
  };

  let existing: Option<i64> = sqlx::query_scalar("SELECT id FROM users WHERE username = $1")
    .bind(&config.admin_username)
    .fetch_optional(&pool)
    .await?;
  let (user_id, created) = if let Some(id) = existing {
    (id, false)
  } else {
    let password_hash = hash_password_async(config.admin_password).await?;
    let inserted: Option<i64> = sqlx::query_scalar(
      "INSERT INTO users (username, password_hash) VALUES ($1, $2) \
       ON CONFLICT (username) DO NOTHING RETURNING id",
    )
    .bind(&config.admin_username)
    .bind(password_hash)
    .fetch_optional(&pool)
    .await?;
    match inserted {
      Some(id) => (id, true),
      None => {
        let id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = $1")
          .bind(&config.admin_username)
          .fetch_one(&pool)
          .await?;
        (id, false)
      }
    }
  };
  sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
    .bind(user_id)
    .bind(role_id)
    .execute(&pool)
    .await?;
  info!(
    username = %config.admin_username,
    created,
    "administrator ready; existing passwords are never overwritten"
  );
  Ok(())
}

async fn connect_pool(config: &DatabaseConfig, max_override: Option<u32>) -> AnyResult<PgPool> {
  let max_connections = max_override.unwrap_or(config.max_connections);
  PgPoolOptions::new()
    .max_connections(max_connections)
    .acquire_timeout(Duration::from_secs(5))
    .connect(&config.url)
    .await
    .context("could not connect to PostgreSQL")
}

fn init_tracing() {
  let filter =
    EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,desirable=info"));
  tracing_subscriber::fmt()
    .json()
    .with_env_filter(filter)
    .init();
}

fn parse_command(args: impl IntoIterator<Item = String>) -> AnyResult<Command> {
  let args: Vec<String> = args.into_iter().collect();
  match args.as_slice() {
    [] => Ok(Command::Serve),
    [command] => match command.as_str() {
      "serve" => Ok(Command::Serve),
      "migrate" => Ok(Command::Migrate),
      "bootstrap-admin" => Ok(Command::BootstrapAdmin),
      "--help" | "-h" | "help" => Ok(Command::Help),
      other => anyhow::bail!("unknown command {other:?}; run with --help"),
    },
    _ => anyhow::bail!("expected one command; run with --help"),
  }
}

fn print_help() {
  println!(
    "Authentication reference application\n\n\
     Usage: example-auth-stack <COMMAND>\n\n\
     Commands:\n  \
       serve            Serve HTTP traffic (default)\n  \
       migrate          Apply embedded PostgreSQL migrations and exit\n  \
       bootstrap-admin  Create the configured administrator once\n  \
       help             Print this help\n\n\
     Configuration is read from the environment; see .env.example and README.md."
  );
}

async fn readiness_response(req: &Request, state: &AppState) -> desirable::Result<Response> {
  let ready = req.is_ready() && dependencies_ready(state).await;
  let response = if ready {
    Response::builder()
      .header_str("cache-control", "no-store")
      .json(serde_json::json!({"status": "ready"}))
      .expect("valid response")
  } else {
    Response::builder()
      .status(desirable::http::StatusCode::SERVICE_UNAVAILABLE)
      .header_str("cache-control", "no-store")
      .json(serde_json::json!({"status": "not_ready"}))
      .expect("valid response")
  };
  Ok(response)
}

async fn dependencies_ready(state: &AppState) -> bool {
  let check = async {
    let mut redis_connection = state.redis.clone();
    let database = sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&state.pool);
    let ping = redis::cmd("PING");
    let redis = ping.query_async::<String>(&mut redis_connection);
    let (database, redis) = tokio::join!(database, redis);
    match (database, redis) {
      (Ok(1), Ok(reply)) if reply == "PONG" => true,
      (database, redis) => {
        warn!(
          database_error = database.err().map(|err| err.to_string()),
          redis_error = redis.err().map(|err| err.to_string()),
          "readiness dependency check failed"
        );
        false
      }
    }
  };
  tokio::time::timeout(READINESS_TIMEOUT, check)
    .await
    .unwrap_or(false)
}

async fn session_login(req: &mut Request, state: &AppState) -> desirable::Result<Response> {
  let credentials: Credentials = req.json().await?;
  if !valid_credentials(&credentials) {
    return Ok(
      Response::builder()
        .status(desirable::http::StatusCode::BAD_REQUEST)
        .json(serde_json::json!({"error": "invalid credentials"}))
        .unwrap(),
    );
  }
  let user = sqlx::query_as::<_, UserRecord>(
    "SELECT id, username, password_hash FROM users WHERE username = $1",
  )
  .bind(&credentials.username)
  .fetch_optional(&state.pool)
  .await
  .map_err(server_error)?;

  let password_hash = user
    .as_ref()
    .map(|record| record.password_hash.clone())
    .unwrap_or_else(|| state.dummy_password_hash.as_ref().clone());
  let password_ok = verify_password_async(credentials.password, password_hash)
    .await
    .map_err(server_error)?;
  let Some(user) = user.filter(|_| password_ok) else {
    return Ok(unauthorized("invalid username or password"));
  };

  req.session().regenerate_id();
  req.session().insert("user_id", user.id)?;
  Ok(Response::json_ok(serde_json::json!({
    "status": "logged_in",
    "username": user.username,
  })))
}

async fn mint_token(req: &mut Request, state: &AppState) -> desirable::Result<Response> {
  let credentials: Credentials = req.json().await?;
  if !valid_credentials(&credentials) {
    return Ok(
      Response::builder()
        .status(desirable::http::StatusCode::BAD_REQUEST)
        .json(serde_json::json!({"error": "invalid credentials"}))
        .unwrap(),
    );
  }
  let user = sqlx::query_as::<_, UserRecord>(
    "SELECT id, username, password_hash FROM users WHERE username = $1",
  )
  .bind(&credentials.username)
  .fetch_optional(&state.pool)
  .await
  .map_err(server_error)?;

  let password_hash = user
    .as_ref()
    .map(|record| record.password_hash.clone())
    .unwrap_or_else(|| state.dummy_password_hash.as_ref().clone());
  let password_ok = verify_password_async(credentials.password, password_hash)
    .await
    .map_err(server_error)?;
  let Some(user) = user.filter(|_| password_ok) else {
    return Ok(unauthorized("invalid username or password"));
  };

  let now = unix_time()?;
  let claims = Claims {
    sub: user.id.to_string(),
    iss: ISSUER.to_owned(),
    iat: now,
    exp: now + JWT_TTL_SECS,
  };
  let token = encode(
    &Header::new(Algorithm::HS256),
    &claims,
    &EncodingKey::from_secret(state.jwt_secret.as_bytes()),
  )
  .map_err(server_error)?;
  Ok(Response::json_ok(&TokenResponse {
    access_token: token,
    token_type: "Bearer",
    expires_in: JWT_TTL_SECS,
  }))
}

async fn hash_password_async(password: String) -> AnyResult<String> {
  tokio::task::spawn_blocking(move || hash_password(&password))
    .await
    .context("password hashing task failed")?
}

async fn verify_password_async(password: String, encoded_hash: String) -> AnyResult<bool> {
  tokio::task::spawn_blocking(move || verify_password(&password, &encoded_hash))
    .await
    .context("password verification task failed")
}

fn hash_password(password: &str) -> AnyResult<String> {
  let salt = SaltString::generate(&mut OsRng);
  Ok(
    Argon2::default()
      .hash_password(password.as_bytes(), &salt)
      .map_err(|err| anyhow::anyhow!(err.to_string()))?
      .to_string(),
  )
}

fn verify_password(password: &str, encoded_hash: &str) -> bool {
  PasswordHash::new(encoded_hash).ok().is_some_and(|parsed| {
    Argon2::default()
      .verify_password(password.as_bytes(), &parsed)
      .is_ok()
  })
}

fn valid_credentials(credentials: &Credentials) -> bool {
  !credentials.username.trim().is_empty()
    && credentials.username.len() <= 128
    && !credentials.password.is_empty()
    && credentials.password.len() <= 1024
}

async fn load_identity(pool: &PgPool, user_id: i64) -> AnyResult<Option<AuthenticatedUser>> {
  let record = sqlx::query_as::<_, UserIdentity>(
    "SELECT u.id, u.username, \
       COALESCE(array_agg(DISTINCT p.name) FILTER (WHERE p.name IS NOT NULL), '{}') AS permissions \
     FROM users u \
     LEFT JOIN user_roles ur ON ur.user_id = u.id \
     LEFT JOIN role_permissions rp ON rp.role_id = ur.role_id \
     LEFT JOIN permissions p ON p.id = rp.permission_id \
     WHERE u.id = $1 \
     GROUP BY u.id, u.username",
  )
  .bind(user_id)
  .fetch_optional(pool)
  .await?;
  Ok(record.map(|record| AuthenticatedUser {
    id: record.id,
    username: record.username,
    permissions: record.permissions,
  }))
}

fn identity_response(req: &Request) -> Response {
  match req.extensions().get::<AuthenticatedUser>() {
    Some(user) => Response::json_ok(serde_json::json!({
      "id": user.id,
      "username": user.username,
      "permissions": user.permissions,
    })),
    None => unauthorized("authentication required"),
  }
}

fn unauthorized(message: &str) -> Response {
  Response::builder()
    .status(desirable::http::StatusCode::UNAUTHORIZED)
    .json(serde_json::json!({"error": message}))
    .unwrap()
}

fn server_error(error: impl Into<anyhow::Error>) -> desirable::Error {
  desirable::Error::Any(error.into())
}

fn unix_time() -> AnyResult<u64> {
  Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn constant_time_eq(left: &str, right: &str) -> bool {
  let left = Sha256::digest(left.as_bytes());
  let right = Sha256::digest(right.as_bytes());
  left.as_slice() == right.as_slice()
}

#[async_trait::async_trait]
impl Middleware for SessionAuthentication {
  async fn handle(&self, req: Request, next: Next<'_>) -> desirable::Result {
    let user_id = req.session().get::<i64>("user_id")?;
    let Some(user_id) = user_id else {
      return Ok(unauthorized("authentication required"));
    };
    let Some(user) = load_identity(&self.pool, user_id)
      .await
      .map_err(server_error)?
    else {
      req.session().destroy();
      return Ok(unauthorized("authentication required"));
    };
    let mut req = req;
    req.extensions_mut().insert(user);
    next.run(req).await
  }
}

#[async_trait::async_trait]
impl Middleware for BearerAuthentication {
  async fn handle(&self, mut req: Request, next: Next<'_>) -> desirable::Result {
    let Some(token) = req.bearer_token() else {
      return Ok(unauthorized("bearer token required"));
    };
    let mut validation = Validation::new(Algorithm::HS256);
    validation.set_issuer(&[ISSUER]);
    validation.leeway = 0;
    let claims = match decode::<Claims>(
      token,
      &DecodingKey::from_secret(self.jwt_secret.as_bytes()),
      &validation,
    ) {
      Ok(token) => token.claims,
      Err(_) => return Ok(unauthorized("invalid or expired bearer token")),
    };
    let Ok(user_id) = claims.sub.parse::<i64>() else {
      return Ok(unauthorized("invalid or expired bearer token"));
    };
    let Some(user) = load_identity(&self.pool, user_id)
      .await
      .map_err(server_error)?
    else {
      return Ok(unauthorized("invalid or expired bearer token"));
    };
    req.extensions_mut().insert(user);
    next.run(req).await
  }
}

#[async_trait::async_trait]
impl Middleware for RequirePermission {
  async fn handle(&self, req: Request, next: Next<'_>) -> desirable::Result {
    let permitted = req
      .extensions()
      .get::<AuthenticatedUser>()
      .is_some_and(|user| {
        user
          .permissions
          .iter()
          .any(|permission| permission == self.0)
      });
    if !permitted {
      return Ok(
        Response::builder()
          .status(desirable::http::StatusCode::FORBIDDEN)
          .json(serde_json::json!({"error": "permission denied"}))
          .unwrap(),
      );
    }
    next.run(req).await
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn command_parser_has_explicit_operational_actions() {
    assert_eq!(parse_command(Vec::new()).unwrap(), Command::Serve);
    for (arg, expected) in [
      ("serve", Command::Serve),
      ("migrate", Command::Migrate),
      ("bootstrap-admin", Command::BootstrapAdmin),
      ("--help", Command::Help),
    ] {
      assert_eq!(parse_command([arg.to_owned()]).unwrap(), expected);
    }
    assert!(parse_command(["unknown".to_owned()]).is_err());
    assert!(parse_command(["serve".to_owned(), "extra".to_owned()]).is_err());
  }

  #[tokio::test]
  async fn password_hashing_runs_off_the_async_worker() {
    let encoded = hash_password_async("a-long-example-password".to_owned())
      .await
      .unwrap();
    assert!(
      verify_password_async("a-long-example-password".to_owned(), encoded.clone())
        .await
        .unwrap()
    );
    assert!(
      !verify_password_async("a-different-password".to_owned(), encoded)
        .await
        .unwrap()
    );
  }

  #[test]
  fn credentials_reject_empty_and_oversized_values() {
    assert!(valid_credentials(&Credentials {
      username: "admin".to_owned(),
      password: "password".to_owned(),
    }));
    assert!(!valid_credentials(&Credentials {
      username: "  ".to_owned(),
      password: "password".to_owned(),
    }));
    assert!(!valid_credentials(&Credentials {
      username: "admin".to_owned(),
      password: String::new(),
    }));
    assert!(!valid_credentials(&Credentials {
      username: "x".repeat(129),
      password: "password".to_owned(),
    }));
  }

  #[test]
  fn jwt_requires_the_example_issuer_and_expiration() {
    let secret = b"unit-test-jwt-signing-secret-that-is-long-enough";
    let now = unix_time().unwrap();
    let claims = Claims {
      sub: "7".to_owned(),
      iss: ISSUER.to_owned(),
      iat: now,
      exp: now + JWT_TTL_SECS,
    };
    let token = encode(
      &Header::new(Algorithm::HS256),
      &claims,
      &EncodingKey::from_secret(secret),
    )
    .unwrap();
    let mut validation = Validation::new(Algorithm::HS256);
    validation.set_issuer(&[ISSUER]);
    validation.leeway = 0;
    assert!(decode::<Claims>(&token, &DecodingKey::from_secret(secret), &validation).is_ok());
    validation.set_issuer(&["untrusted-issuer"]);
    assert!(decode::<Claims>(&token, &DecodingKey::from_secret(secret), &validation).is_err());
  }

  #[test]
  fn metrics_tokens_compare_by_digest() {
    assert!(constant_time_eq("shared-secret", "shared-secret"));
    assert!(!constant_time_eq("shared-secret", "other-secret"));
    assert!(!constant_time_eq("shared-secret", "shared-secret-longer"));
  }

  #[tokio::test]
  async fn operational_routes_stay_outside_the_root_mounted_application() {
    let mut application = Router::new();
    application.get("/csrf", |_| async { "csrf" });
    let mut app = Router::new();
    app.get("/healthz", |_| async { "live" });
    app.nest("/", application);
    let client = desirable::test::TestClient::new(app);
    assert_eq!(client.get("/healthz").await.text(), "live");
    assert_eq!(client.get("/csrf").await.text(), "csrf");
  }
}
