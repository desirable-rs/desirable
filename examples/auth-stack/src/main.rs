mod redis_store;

use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use desirable::{
  AnyResult, Csrf, Middleware, Next, Request, Response, Router, SessionConfig, SessionLayer,
  SessionManager,
};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use rand_core::OsRng;
use redis::aio::ConnectionManager;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool, postgres::PgPoolOptions};

use crate::redis_store::RedisSessionStore;

const ISSUER: &str = "desirable-auth-stack-example";
const JWT_TTL_SECS: u64 = 15 * 60;

#[derive(Clone)]
struct AppState {
  pool: PgPool,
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

#[tokio::main]
async fn main() -> AnyResult<()> {
  let database_url = required_env("DATABASE_URL")?;
  let redis_url = required_env("REDIS_URL")?;
  let session_secret = required_secret("SESSION_SIGNING_KEY")?;
  let jwt_secret = required_secret("JWT_SECRET")?;
  let admin_username = required_env("ADMIN_USERNAME")?;
  let admin_password = required_env("ADMIN_PASSWORD")?;
  if admin_password.len() < 12 {
    anyhow::bail!("ADMIN_PASSWORD must contain at least 12 bytes");
  }
  let cookie_secure = std::env::var("COOKIE_SECURE")
    .map(|value| value.eq_ignore_ascii_case("true"))
    .unwrap_or(false);

  let pool = PgPoolOptions::new()
    .max_connections(10)
    .connect(&database_url)
    .await?;
  sqlx::migrate::Migrator::new(Path::new("examples/auth-stack/migrations"))
    .await?
    .run(&pool)
    .await?;

  let redis_client = redis::Client::open(redis_url)?;
  let redis = ConnectionManager::new(redis_client).await?;
  let session_store = RedisSessionStore::new(redis);
  let session_manager = SessionManager::new(
    SessionConfig::new(session_secret.as_bytes())
      .cookie_name("auth_stack_session")
      .max_age_secs(3600)
      .secure(cookie_secure),
  )
  .with_store(session_store);

  let dummy_password_hash = hash_password("not-a-real-user-password")?;
  let state = AppState {
    pool: pool.clone(),
    jwt_secret: Arc::new(jwt_secret),
    dummy_password_hash: Arc::new(dummy_password_hash),
  };
  seed_admin(&pool, &admin_username, &admin_password).await?;

  let mut app = Router::new();
  app.with(SessionLayer::new(session_manager));
  app.with(
    Csrf::new()
      .exempt_path("/jwt/token")
      .exempt_path("/jwt/admin/rotate-demo-key")
      .secure(cookie_secure),
  );

  app.get("/health", |_| async {
    Response::json(serde_json::json!({"status": "ok"}))
  });
  app.get("/csrf", |_| async {
    "CSRF cookie issued when absent; read csrf_token from Set-Cookie"
  });

  let mut session_routes = Router::new();
  let session_state = state.clone();
  session_routes.post("/login", move |mut req: Request| {
    let state = session_state.clone();
    async move { session_login(&mut req, &state).await }
  });
  session_routes.route_layer(SessionAuthentication { pool: pool.clone() });
  session_routes.get("/me", |req: Request| async move {
    Ok::<_, desirable::Error>(identity_response(&req))
  });
  session_routes.post("/logout", |req: Request| async move {
    req.session().lock().unwrap().destroy();
    Ok::<_, desirable::Error>(Response::json(serde_json::json!({"status": "logged_out"})))
  });
  session_routes.route_layer(RequirePermission("reports:read"));
  session_routes.get("/reports", |req: Request| async move {
    Ok::<_, desirable::Error>(Response::json(serde_json::json!({
      "source": "cookie-session",
      "report": "confidential quarterly report",
      "user": req.extensions().get::<AuthenticatedUser>().map(|u| &u.username),
    })))
  });
  session_routes.route_layer(RequirePermission("users:manage"));
  app.nest("/session", session_routes);

  let mut jwt_routes = Router::new();
  let jwt_state = state.clone();
  jwt_routes.post("/token", move |mut req: Request| {
    let state = jwt_state.clone();
    async move { mint_token(&mut req, &state).await }
  });
  jwt_routes.route_layer(BearerAuthentication {
    pool: pool.clone(),
    jwt_secret: Arc::clone(&state.jwt_secret),
  });
  jwt_routes.get("/me", |req: Request| async move {
    Ok::<_, desirable::Error>(identity_response(&req))
  });
  jwt_routes.route_layer(RequirePermission("reports:read"));
  jwt_routes.get("/reports", |req: Request| async move {
    Ok::<_, desirable::Error>(Response::json(serde_json::json!({
      "source": "bearer-jwt",
      "report": "confidential quarterly report",
      "user": req.extensions().get::<AuthenticatedUser>().map(|u| &u.username),
    })))
  });
  jwt_routes.route_layer(RequirePermission("users:manage"));
  jwt_routes.post("/admin/rotate-demo-key", |_| async {
    Ok::<_, desirable::Error>(Response::json(serde_json::json!({"status": "authorized"})))
  });
  app.nest("/jwt", jwt_routes);

  println!("auth example listening on http://127.0.0.1:3000");
  desirable::new("127.0.0.1:3000").run(app).await?;
  Ok(())
}

async fn session_login(req: &mut Request, state: &AppState) -> desirable::Result<Response> {
  let credentials: Credentials = req.body_json().await?;
  if !valid_credentials(&credentials) {
    return Ok(
      Response::builder()
        .status(desirable::http::StatusCode::BAD_REQUEST)
        .json(serde_json::json!({"error": "invalid credentials"})),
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
    .map(|record| record.password_hash.as_str())
    .unwrap_or(state.dummy_password_hash.as_str());
  let password_ok = verify_password(&credentials.password, password_hash);
  let Some(user) = user.filter(|_| password_ok) else {
    return Ok(unauthorized("invalid username or password"));
  };

  let session = req.session();
  let mut session = session.lock().unwrap();
  session.regenerate_id();
  session.insert("user_id", user.id)?;
  Ok(Response::json(serde_json::json!({
    "status": "logged_in",
    "username": user.username,
  })))
}

async fn mint_token(req: &mut Request, state: &AppState) -> desirable::Result<Response> {
  let credentials: Credentials = req.body_json().await?;
  if !valid_credentials(&credentials) {
    return Ok(
      Response::builder()
        .status(desirable::http::StatusCode::BAD_REQUEST)
        .json(serde_json::json!({"error": "invalid credentials"})),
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
    .map(|record| record.password_hash.as_str())
    .unwrap_or(state.dummy_password_hash.as_str());
  let password_ok = verify_password(&credentials.password, password_hash);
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
  Ok(Response::json(&TokenResponse {
    access_token: token,
    token_type: "Bearer",
    expires_in: JWT_TTL_SECS,
  }))
}

async fn seed_admin(pool: &PgPool, username: &str, password: &str) -> AnyResult<()> {
  let password_hash = hash_password(password)?;
  let user_id = sqlx::query_scalar::<_, i64>(
    "INSERT INTO users (username, password_hash) VALUES ($1, $2) \
     ON CONFLICT (username) DO UPDATE SET password_hash = EXCLUDED.password_hash \
     RETURNING id",
  )
  .bind(username)
  .bind(password_hash)
  .fetch_one(pool)
  .await?;
  sqlx::query(
    "INSERT INTO user_roles (user_id, role_id) \
     SELECT $1, id FROM roles WHERE name = 'admin' \
     ON CONFLICT DO NOTHING",
  )
  .bind(user_id)
  .execute(pool)
  .await?;
  Ok(())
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
    Some(user) => Response::json(serde_json::json!({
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
}

fn server_error(error: impl Into<anyhow::Error>) -> desirable::Error {
  desirable::Error::Any(error.into())
}

fn unix_time() -> AnyResult<u64> {
  Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn required_env(name: &str) -> AnyResult<String> {
  let value = std::env::var(name)?;
  if value.trim().is_empty() {
    anyhow::bail!("{name} must not be empty");
  }
  Ok(value)
}

fn required_secret(name: &str) -> AnyResult<String> {
  let secret = required_env(name)?;
  if secret.len() < 32 {
    anyhow::bail!("{name} must contain at least 32 bytes");
  }
  Ok(secret)
}

#[async_trait::async_trait]
impl Middleware for SessionAuthentication {
  async fn handle(&self, req: Request, next: Next<'_>) -> desirable::Result {
    let user_id = req.session().lock().unwrap().get::<i64>("user_id")?;
    let Some(user_id) = user_id else {
      return Ok(unauthorized("authentication required"));
    };
    let Some(user) = load_identity(&self.pool, user_id)
      .await
      .map_err(server_error)?
    else {
      req.session().lock().unwrap().destroy();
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
          .json(serde_json::json!({"error": "permission denied"})),
      );
    }
    next.run(req).await
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn password_hashes_verify_only_the_original_password() {
    let encoded = hash_password("a-long-example-password").unwrap();
    assert!(verify_password("a-long-example-password", &encoded));
    assert!(!verify_password("a-different-password", &encoded));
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
}
