//! Session renewal and expiry through the HTTP layer.
use std::time::Duration;

use desirable::session::SessionData;
use desirable::test::{TestClient, TestResponse, TestServer};
use desirable::{
  MemorySessionStore, Request, Router, Session, SessionConfig, SessionLayer, SessionManager,
  SessionStore,
};
use time::OffsetDateTime;

const KEY: &[u8] = b"test-key-32-bytes-0123456789abcd!";

fn config() -> SessionConfig {
  SessionConfig::new(KEY).max_age_secs(3600)
}

fn aged(created: i64, accessed: i64) -> Session {
  let mut data = SessionData::new();
  data.created -= time::Duration::seconds(created);
  data.accessed -= time::Duration::seconds(accessed);
  let mut session = Session::new(data);
  session.insert("user", "alice").unwrap();
  session
}

fn app(manager: SessionManager) -> Router {
  let mut app = Router::new();
  app.with(SessionLayer::new(manager));
  app.get("/", |req: Request| async move {
    req
      .session()
      .lock()
      .unwrap()
      .get::<String>("user")
      .unwrap()
      .unwrap_or_else(|| "guest".to_owned())
  });
  app.post("/logout", |req: Request| async move {
    req.session().lock().unwrap().destroy();
    "ok"
  });
  app
}

fn cookie(manager: &SessionManager, s: &Session) -> String {
  format!("desirable_session={}", manager.write_session(s))
}

fn value(res: &TestResponse) -> &str {
  res
    .header_str("set-cookie")
    .unwrap()
    .split(';')
    .next()
    .unwrap()
    .split_once('=')
    .unwrap()
    .1
}

#[test]
fn validates_final_prefix_configuration() {
  for c in [
    config().cookie_name("__Host-id").secure(false),
    config().cookie_name("__Host-id").domain("example.org"),
    config().cookie_name("__Host-id").path("/admin"),
    config().secure(false).cookie_name("__Secure-id"),
    config().cookie_name("__hOST-id").secure(false),
  ] {
    assert!(SessionManager::try_new(c).is_err());
  }
  let manager = SessionManager::try_new(config().cookie_name("__Host-id")).unwrap();
  for header in [
    manager.make_cookie_header(&manager.create_session()),
    manager.make_deletion_cookie(),
  ] {
    let raw = header.to_str().unwrap();
    assert!(
      raw.starts_with("__Host-id=")
        && raw.contains("Secure")
        && raw.contains("Path=/")
        && !raw.contains("Domain=")
    );
  }
  assert!(
    SessionManager::try_new(config().cookie_name("__Secure-id").domain("example.org")).is_ok()
  );
}

#[tokio::test]
async fn sliding_refreshes_at_half_life_but_never_extends_absolute_expiry() {
  let manager = SessionManager::new(config()).sliding_expiration_secs(600);
  let client = TestClient::new(app(manager.clone()));
  assert!(client.get("/").await.header("set-cookie").is_none());
  for (age, access, who, renew) in [
    (500, 20, "alice", false),
    (500, 300, "alice", true),
    (500, 490, "alice", true),
    (900, 600, "guest", false),
    (3600, 5, "guest", false),
    (3500, 330, "alice", true),
  ] {
    let original = aged(age, access);
    let r = client
      .request_with(
        "GET",
        "/",
        &[("Cookie", &cookie(&manager, &original))],
        None,
      )
      .await;
    assert_eq!(r.header("set-cookie").is_some(), renew);
    if renew {
      let fresh = manager.read_session(value(&r)).await.unwrap().unwrap();
      assert_eq!(fresh.id(), original.id());
      assert_eq!(fresh.created(), original.created());
      assert!(fresh.accessed() > original.accessed());
      let max_age = cookie::Cookie::parse(r.header_str("set-cookie").unwrap())
        .unwrap()
        .max_age()
        .unwrap()
        .whole_seconds();
      assert!(max_age > 0 && max_age <= 600.min(3600 - age));
    }
    assert_eq!(r.text(), who);
  }
}

#[tokio::test]
async fn exact_idle_renews_only_live_sessions_even_without_absolute_max_age() {
  let mut cfg = config();
  cfg.max_age_secs = None;
  let manager = SessionManager::new(cfg).idle_timeout_secs(90);
  let client = TestClient::new(app(manager.clone()));
  for (access, who) in [(2, "alice"), (90, "guest")] {
    let r = client
      .request_with(
        "GET",
        "/",
        &[("Cookie", &cookie(&manager, &aged(7200, access)))],
        None,
      )
      .await;
    assert_eq!(r.header("set-cookie").is_some(), access == 2);
    if let Some(header) = r.header_str("set-cookie") {
      assert!(!header.contains("Max-Age="));
    }
    assert_eq!(r.text(), who);
  }
}

#[tokio::test]
async fn store_renewal_preserves_identity_and_logout_wins() {
  let manager = SessionManager::new(config())
    .idle_timeout_secs(600)
    .with_store(MemorySessionStore::new());
  let s = aged(200, 100);
  manager.persist_session(&s).await;
  let before = manager
    .read_session(&manager.write_session(&s))
    .await
    .unwrap()
    .unwrap();
  let server = TestServer::spawn(app(manager.clone())).await;
  let pair = cookie(&manager, &s);
  let headers = [("Cookie", pair.as_str())];
  let r = server.request_with("GET", "/", &headers, None).await;
  assert_eq!(value(&r), manager.write_session(&s));
  let fresh = manager.read_session(value(&r)).await.unwrap().unwrap();
  assert!(fresh.accessed() > before.accessed());
  assert_eq!(fresh.created(), before.created());
  let logout = server.request_with("POST", "/logout", &headers, None).await;
  assert!(
    logout
      .header_str("set-cookie")
      .unwrap()
      .contains("Max-Age=0")
  );
  let replay = server.request_with("GET", "/", &headers, None).await;
  assert!(replay.header("set-cookie").is_none());
  assert_eq!(replay.text(), "guest");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn refresh_does_not_replace_data_or_revive_a_deleted_entry() {
  let store = MemorySessionStore::new();
  let mut data = aged(300, 200).into_data();
  data.data.insert("new".into(), "true".into());
  let ttl = Duration::from_secs(60);
  store.save_with_ttl(&data, Some(ttl)).await;
  assert!(
    store
      .refresh(&data.id, OffsetDateTime::now_utc(), ttl)
      .await
  );
  assert!(!store.refresh(&data.id, data.accessed, ttl).await);
  assert_eq!(store.load(&data.id).await.unwrap().data, data.data);
  store.remove(&data.id).await;
  assert!(
    !store
      .refresh(&data.id, OffsetDateTime::now_utc(), ttl)
      .await
  );
  assert!(store.load(&data.id).await.is_none());
}

#[tokio::test]
async fn concurrent_logout_prevents_read_only_cookie_renewal() {
  let manager = SessionManager::new(config())
    .idle_timeout_secs(60)
    .with_store(MemorySessionStore::new());
  let s = aged(20, 10);
  manager.persist_session(&s).await;
  let pair = cookie(&manager, &s);
  let mut router = app(manager.clone());
  router.get("/revoke", move |req: Request| {
    let manager = manager.clone();
    async move {
      let id = req.session().lock().unwrap().id().to_owned();
      assert!(req.session().lock().unwrap().contains_key("user"));
      manager.revoke_session(&id).await;
      "ok"
    }
  });
  let client = TestClient::new(router);

  let r = client
    .request_with("GET", "/revoke", &[("cookie", &pair)], None)
    .await;
  assert_eq!(r.status(), 200);
  assert!(r.header("set-cookie").is_none());
  assert_eq!(
    client
      .request_with("GET", "/", &[("cookie", &pair)], None)
      .await
      .text(),
    "guest"
  );
}

#[tokio::test]
async fn legacy_store_saves_normally_and_declines_unsupported_refresh() {
  struct Legacy(MemorySessionStore);
  #[async_trait::async_trait]
  impl SessionStore for Legacy {
    async fn save(&self, data: &SessionData) {
      self.0.save(data).await;
    }
    async fn load(&self, id: &str) -> Option<SessionData> {
      self.0.load(id).await
    }
    async fn remove(&self, id: &str) {
      self.0.remove(id).await;
    }
  }
  let manager = SessionManager::new(config())
    .idle_timeout_secs(90)
    .with_store(Legacy(MemorySessionStore::new()));
  let s = aged(200, 10);
  manager.persist_session(&s).await;
  let client = TestClient::new(app(manager.clone()));
  let r = client
    .request_with("GET", "/", &[("Cookie", &cookie(&manager, &s))], None)
    .await;
  assert!(r.header("set-cookie").is_none());
  assert_eq!(r.text(), "alice");
}

// Signed by desirable 3.14.0. Do not regenerate with the current serializer.
#[tokio::test]
async fn reads_v3_cookie() {
  let mut cfg = SessionConfig::new(b"0123456789abcdef0123456789abcdef");
  cfg.max_age_secs = None;
  let session=SessionManager::new(cfg).read_session("eyJpZCI6ImxlZ2FjeSIsImNyZWF0ZWQiOiIyMDI2LTAxLTAyVDAzOjA0OjA1LjEyMzQ1Njc4OVoiLCJhY2Nlc3NlZCI6IjIwMjYtMDEtMDJUMDM6MDQ6MDUuMTIzNDU2Nzg5WiIsInVzZXIiOiJcImFsaWNlXCIifXyAe_ZbrD3JzNXbub2NvH_JPo-TBPZ7O0-qkHfLkQ4qAQ==").await.unwrap().unwrap();
  assert_eq!(session.id(), "legacy");
  assert_eq!(session.created(), session.accessed());
  assert_eq!(
    session.created().unix_timestamp_nanos(),
    1767323045123456789
  );
  assert_eq!(
    session.get::<String>("user").unwrap().as_deref(),
    Some("alice")
  );
}
