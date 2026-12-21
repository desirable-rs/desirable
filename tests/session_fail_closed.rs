//! Fail-closed behavior for server-side session backends.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use desirable::session::{OffsetDateTime, SessionData};
use desirable::test::{TestResponse, TestServer};
use desirable::{
  AnyResult, MemorySessionStore, Request, Response, Router, Session, SessionConfig, SessionLayer,
  SessionManager, SessionStore,
};

const KEY: &[u8] = b"test-key-32-bytes-0123456789abcd!";

#[derive(Default)]
struct Control {
  fail_load: AtomicBool,
  fail_save: AtomicBool,
  fail_refresh: AtomicBool,
  fail_remove: AtomicBool,
  loads: AtomicUsize,
  saves: AtomicUsize,
  refreshes: AtomicUsize,
  removes: AtomicUsize,
  handler_calls: AtomicUsize,
}

impl Control {
  fn set_failure(&self, operation: &str, fail: bool) {
    let flag = match operation {
      "load" => &self.fail_load,
      "save" => &self.fail_save,
      "refresh" => &self.fail_refresh,
      "remove" => &self.fail_remove,
      _ => panic!("unknown operation"),
    };
    flag.store(fail, Ordering::SeqCst);
  }
}

#[derive(Clone)]
struct ControlledStore {
  inner: Arc<MemorySessionStore>,
  control: Arc<Control>,
}

impl ControlledStore {
  fn new() -> (Self, Arc<Control>) {
    let control = Arc::new(Control::default());
    (
      Self {
        inner: Arc::new(MemorySessionStore::new()),
        control: Arc::clone(&control),
      },
      control,
    )
  }

  fn fail_if(flag: &AtomicBool) -> AnyResult<()> {
    if flag.load(Ordering::SeqCst) {
      anyhow::bail!("redis connection refused: internal-secret");
    }
    Ok(())
  }
}

#[async_trait::async_trait]
impl SessionStore for ControlledStore {
  async fn load(&self, id: &str) -> AnyResult<Option<SessionData>> {
    self.control.loads.fetch_add(1, Ordering::SeqCst);
    Self::fail_if(&self.control.fail_load)?;
    self.inner.load(id).await
  }

  async fn save(&self, data: &SessionData, ttl: Option<Duration>) -> AnyResult<()> {
    self.control.saves.fetch_add(1, Ordering::SeqCst);
    Self::fail_if(&self.control.fail_save)?;
    self.inner.save(data, ttl).await
  }

  async fn refresh(&self, id: &str, accessed: OffsetDateTime, ttl: Duration) -> AnyResult<bool> {
    self.control.refreshes.fetch_add(1, Ordering::SeqCst);
    Self::fail_if(&self.control.fail_refresh)?;
    self.inner.refresh(id, accessed, ttl).await
  }

  async fn remove(&self, id: &str) -> AnyResult<()> {
    self.control.removes.fetch_add(1, Ordering::SeqCst);
    Self::fail_if(&self.control.fail_remove)?;
    self.inner.remove(id).await
  }
}

fn manager(store: ControlledStore) -> SessionManager {
  SessionManager::new(SessionConfig::new(KEY).max_age_secs(3600))
    .idle_timeout_secs(60)
    .with_store(store)
}

fn app(manager: SessionManager, control: Arc<Control>) -> Router {
  let mut app = Router::new();
  app.with(SessionLayer::new(manager));

  let login_calls = Arc::clone(&control);
  app.post("/login", move |req: Request| {
    let calls = Arc::clone(&login_calls);
    async move {
      calls.handler_calls.fetch_add(1, Ordering::SeqCst);
      req.session().lock().unwrap().insert("user", "alice")?;
      Ok::<_, desirable::Error>(Response::builder().text("logged in"))
    }
  });

  let me_calls = Arc::clone(&control);
  app.get("/me", move |req: Request| {
    let calls = Arc::clone(&me_calls);
    async move {
      calls.handler_calls.fetch_add(1, Ordering::SeqCst);
      let user: Option<String> = req.session().lock().unwrap().get("user")?;
      Ok::<_, desirable::Error>(Response::builder().text(user.unwrap_or_else(|| "guest".into())))
    }
  });

  app.post("/logout", |req: Request| async move {
    req.session().lock().unwrap().destroy();
    Ok::<_, desirable::Error>(Response::builder().text("logged out"))
  });

  app.post("/rotate", |req: Request| async move {
    req.session().lock().unwrap().regenerate_id();
    Ok::<_, desirable::Error>(Response::builder().text("rotated"))
  });
  app
}

fn cookie(manager: &SessionManager, session: &Session) -> String {
  format!("desirable_session={}", manager.write_session(session))
}

fn assert_generic_503(response: TestResponse) {
  assert_eq!(response.status(), 503);
  assert!(response.header("set-cookie").is_none());
  let body = response.text();
  assert_eq!(body, "internal server error");
  assert!(!body.contains("internal-secret"));
}

#[tokio::test]
async fn load_failure_stops_before_the_handler() {
  let (store, control) = ControlledStore::new();
  let manager = manager(store);
  let session = manager.create_session();
  let cookie = cookie(&manager, &session);
  control.set_failure("load", true);

  let server = TestServer::spawn(app(manager, Arc::clone(&control))).await;
  let response = server
    .request_with("GET", "/me", &[("cookie", &cookie)], None)
    .await;

  assert_generic_503(response);
  assert_eq!(control.loads.load(Ordering::SeqCst), 1);
  assert_eq!(control.handler_calls.load(Ordering::SeqCst), 0);
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn save_failure_never_reports_a_successful_login() {
  let (store, control) = ControlledStore::new();
  control.set_failure("save", true);
  let server = TestServer::spawn(app(manager(store), Arc::clone(&control))).await;

  let response = server.post("/login", "").await;

  assert_generic_503(response);
  assert_eq!(control.handler_calls.load(Ordering::SeqCst), 1);
  assert_eq!(control.saves.load(Ordering::SeqCst), 1);
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn refresh_failure_hides_the_handlers_protected_output() {
  let (store, control) = ControlledStore::new();
  let manager = manager(store);
  let mut data = SessionData::new();
  data.accessed -= time::Duration::seconds(31);
  let mut session = Session::new(data);
  session.insert("user", "alice").unwrap();
  manager.persist_session(&session).await.unwrap();
  let cookie = cookie(&manager, &session);
  control.set_failure("refresh", true);

  let server = TestServer::spawn(app(manager, Arc::clone(&control))).await;
  let response = server
    .request_with("GET", "/me", &[("cookie", &cookie)], None)
    .await;

  assert_generic_503(response);
  assert_eq!(control.refreshes.load(Ordering::SeqCst), 1);
  assert_eq!(control.handler_calls.load(Ordering::SeqCst), 1);
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn revocation_failure_keeps_the_session_and_allows_retry() {
  let (store, control) = ControlledStore::new();
  let manager = manager(store);
  let mut session = manager.create_session();
  session.insert("user", "alice").unwrap();
  manager.persist_session(&session).await.unwrap();
  let cookie = cookie(&manager, &session);
  control.set_failure("remove", true);

  let server = TestServer::spawn(app(manager, Arc::clone(&control))).await;
  let logout = server
    .request_with("POST", "/logout", &[("cookie", &cookie)], None)
    .await;
  assert_generic_503(logout);

  control.set_failure("remove", false);
  let still_live = server
    .request_with("GET", "/me", &[("cookie", &cookie)], None)
    .await;
  assert_eq!(still_live.status(), 200);
  assert_eq!(still_live.text(), "alice");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn rotation_does_not_store_a_replacement_when_revocation_fails() {
  let (store, control) = ControlledStore::new();
  let manager = manager(store);
  let mut session = manager.create_session();
  session.insert("user", "alice").unwrap();
  manager.persist_session(&session).await.unwrap();
  let cookie = cookie(&manager, &session);
  let saves_before = control.saves.load(Ordering::SeqCst);
  control.set_failure("remove", true);

  let server = TestServer::spawn(app(manager, Arc::clone(&control))).await;
  let rotation = server
    .request_with("POST", "/rotate", &[("cookie", &cookie)], None)
    .await;

  assert_generic_503(rotation);
  assert_eq!(control.saves.load(Ordering::SeqCst), saves_before);
  control.set_failure("remove", false);
  let original = server
    .request_with("GET", "/me", &[("cookie", &cookie)], None)
    .await;
  assert_eq!(original.status(), 200);
  assert_eq!(original.text(), "alice");
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_client_cookie_still_starts_a_fresh_session() {
  let (store, control) = ControlledStore::new();
  let server = TestServer::spawn(app(manager(store), Arc::clone(&control))).await;

  let response = server
    .request_with(
      "GET",
      "/me",
      &[("cookie", "desirable_session=not-signed")],
      None,
    )
    .await;

  assert_eq!(response.status(), 200);
  assert_eq!(response.text(), "guest");
  assert_eq!(control.loads.load(Ordering::SeqCst), 0);
  server.shutdown().await.unwrap();
}

#[tokio::test]
async fn direct_manager_operations_return_backend_errors() {
  let (store, control) = ControlledStore::new();
  let manager = manager(store);
  let session = manager.create_session();

  control.set_failure("save", true);
  let save = manager.persist_session(&session).await.unwrap_err();
  assert_eq!(save.status(), 503);
  assert!(save.to_string().contains("internal-secret"));

  control.set_failure("save", false);
  manager.persist_session(&session).await.unwrap();
  control.set_failure("remove", true);
  let remove = manager.revoke_session(session.id()).await.unwrap_err();
  assert_eq!(remove.status(), 503);
  assert!(remove.to_string().contains("internal-secret"));
}
