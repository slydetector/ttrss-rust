//! Shared setup for the DB-backed parity test binaries (the test-parity
//! program in `docs/01-plan.md`, rows 8–14).
//!
//! The `#[ctor]` function (which runs before the test harness's `main`)
//! starts/attaches to the dedicated test Postgres, exports `DATABASE_URL`,
//! and ensures the versioned template database
//! ([`test_db::template::ensure_template`]). Each test then calls
//! [`test_db::template::with_test_db`], which clones a fresh versioned copy
//! of the template (schema + baseline + `seed.sql` already applied) per
//! test and drops it when the test finishes.
//!
//! [`make_db_from_url`] wraps the clone's URL in a core [`Db`] with the
//! server's exact per-connection session setup
//! (`ttrss::core::db::SESSION_SETUP`: `TIME ZONE 0`,
//! `datestyle = 'ISO, european'`, …) so test connections behave exactly
//! like the server's and the PHP reference's.

// Every test binary links this module but uses only a subset of the helpers,
// so dead-code linting per binary is noise by design.
#![allow(dead_code)]

use sqlx::AssertSqlSafe;
use sqlx::pool::PoolOptions;
use sqlx::postgres::{PgConnectOptions, PgConnection, Postgres};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ttrss::core::db::{Db, SESSION_SETUP};

#[ctor::ctor(unsafe)]
fn init_test_pg() {
    // Mirror the PHP integration-test environment: with this set,
    // `urlhelper::validate` skips the extended (safe-port / disallowed-IP)
    // block, so these DB-backed tests can fetch loopback mock feeds
    // (`http://127.0.0.1:<port>/…`). `tests/url_validate.rs` does NOT link
    // this module, so it runs with the flag unset and still exercises the
    // extended rejections.
    unsafe { std::env::set_var("IS_INTEGRATION_TESTING", "1") };
    test_db::init_database_url();
    // Build the shared template DB (no-op if already current).
    let url = test_db::master_url();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("ctor: build tokio runtime");
    rt.block_on(test_db::template::ensure_template(&url))
        .unwrap_or_else(|e| panic!("ctor: template setup failed: {e}"));
}

/// Create a [`Db`] from a database URL (for use with [`test_db::with_test_db`]).
///
/// Applies the PHP per-connection session setup (statement cache disabled,
/// `SESSION_SETUP` on every connection).
pub async fn make_db_from_url(url: &str) -> anyhow::Result<Db> {
    use url::Url;
    let u: Url = url.parse()?;
    let mut opts = PgConnectOptions::new().statement_cache_capacity(0);
    if let Some(host) = u.host_str() {
        opts = opts.host(host);
    }
    if let Some(port) = u.port() {
        opts = opts.port(port);
    }
    let user = u.username();
    if !user.is_empty() {
        opts = opts.username(user);
    }
    if let Some(pwd) = u.password() {
        opts = opts.password(pwd);
    }
    let db = u.path().trim_start_matches('/');
    if !db.is_empty() {
        opts = opts.database(db);
    }

    let pool = PoolOptions::<Postgres>::new()
        .max_connections(5)
        .acquire_timeout(Duration::from_secs(120))
        .before_acquire(|conn: &mut PgConnection, _meta| {
            Box::pin(async move {
                for stmt in SESSION_SETUP {
                    sqlx::query(AssertSqlSafe(*stmt))
                        .execute(&mut *conn)
                        .await?;
                }
                Ok(true)
            })
        })
        .connect_with(opts)
        .await?;
    Ok(Db::from_pool(pool))
}

// ── Consolidated test helpers (replaces per-file test_config + setup) ──────

/// Standard test [`Config`]: `Config::for_test()` with the default test plugin.
pub fn test_config() -> ttrss::core::config::Config {
    let mut cfg = ttrss::core::config::Config::for_test();
    cfg.plugins = "auth_internal".into();
    cfg
}

/// Test config + a per-test temp cache dir, deleted when the guard drops.
///
/// Tests that run the update pipeline must use this: favicon writes go to
/// `<cache_dir>/feed-icons/<feed_id>` and would otherwise be left on the
/// filesystem. The guard owns the dir; clone `cfg` for the test body.
pub struct TestCfg {
    pub cfg: ttrss::core::config::Config,
    _cache: tempfile::TempDir,
}

impl TestCfg {
    pub fn new() -> Self {
        let cache = tempfile::tempdir().expect("per-test cache dir");
        let mut cfg = test_config();
        cfg.cache_dir = cache.path().to_path_buf();
        Self { cfg, _cache: cache }
    }

    pub fn cache_dir(&self) -> &std::path::Path {
        self._cache.path()
    }
}

pub fn test_cfg() -> TestCfg {
    TestCfg::new()
}

/// The fixture admin's stored `pwd_hash` (the base `schema.sql`: SHA1 of
/// "password" — deliberately legacy, pre-SSHA-512, so login-upgrade paths
/// are testable).
pub const ADMIN_PWD_HASH: &str = "SHA1:5baa61e4c9b93f3f0682250b6cf8331b7ee68fd8";

/// Standard admin session: `uid = 1`, `access_level = 10`, the fixture
/// admin's `pwd_hash` (session validation compares it against the DB row).
pub fn admin_sess() -> ttrss::session::Sess {
    use ttrss::core::phpser::Value as PValue;
    use ttrss::core::session::Session;
    use ttrss::session::Sess;
    let mut data = Session::new();
    data.set("uid", PValue::Int(1));
    data.set("access_level", PValue::Int(10));
    data.set(
        "pwd_hash",
        PValue::Bytes(ADMIN_PWD_HASH.as_bytes().to_vec()),
    );
    let sess = Sess::new("test-sid".to_string());
    sess.replace("test-sid".to_string(), data);
    sess
}

/// Standard uid-only session: `uid` only (no access_level / pwd_hash).
pub fn sess_uid(uid: i32) -> ttrss::session::Sess {
    use ttrss::core::phpser::Value as PValue;
    use ttrss::core::session::Session;
    use ttrss::session::Sess;
    let mut data = Session::new();
    data.set("uid", PValue::Int(uid as i64));
    let sess = Sess::new("test-sid".to_string());
    sess.replace("test-sid".to_string(), data);
    sess
}

/// Standard auth-module session: `uid`, admin access level, `auth_internal`
/// module and the `admin` login name.
pub fn sess_auth_module(uid: i32) -> ttrss::session::Sess {
    use ttrss::core::phpser::Value as PValue;
    use ttrss::core::session::Session;
    use ttrss::session::Sess;
    let mut data = Session::new();
    data.set("uid", PValue::Int(uid as i64));
    data.set(
        "access_level",
        PValue::Int(ttrss::core::user::ACCESS_LEVEL_ADMIN as i64),
    );
    data.set("auth_module", PValue::Bytes(b"auth_internal".to_vec()));
    data.set("name", PValue::Bytes(b"admin".to_vec()));
    let sess = Sess::new("test-sid".to_string());
    sess.replace("test-sid".to_string(), data);
    sess
}

/// Full admin session (`uid = 1`, `ACCESS_LEVEL_ADMIN`, fixture `pwd_hash`,
/// `auth_internal`, `name = "admin"`) plus a CSRF token for `rpc::handler`.
pub fn admin_csrf_sess(csrf: &str) -> ttrss::session::Sess {
    use ttrss::core::phpser::Value as PValue;
    use ttrss::core::session::Session;
    use ttrss::session::Sess;
    let mut data = Session::new();
    data.set("uid", PValue::Int(1));
    data.set(
        "access_level",
        PValue::Int(ttrss::core::user::ACCESS_LEVEL_ADMIN as i64),
    );
    data.set(
        "pwd_hash",
        PValue::Bytes(ADMIN_PWD_HASH.as_bytes().to_vec()),
    );
    data.set("auth_module", PValue::Bytes(b"auth_internal".to_vec()));
    data.set("name", PValue::Bytes(b"admin".to_vec()));
    data.set("csrf_token", PValue::Bytes(csrf.as_bytes().to_vec()));
    let sess = Sess::new("test-sid".to_string());
    sess.replace("test-sid".to_string(), data);
    sess
}

/// Admin-level session for `uid` with a CSRF token (no `pwd_hash`).
pub fn sess_admin_csrf(uid: i32, csrf: &str) -> ttrss::session::Sess {
    use ttrss::core::phpser::Value as PValue;
    use ttrss::core::session::Session;
    use ttrss::session::Sess;
    let mut data = Session::new();
    data.set("uid", PValue::Int(uid as i64));
    data.set(
        "access_level",
        PValue::Int(ttrss::core::user::ACCESS_LEVEL_ADMIN as i64),
    );
    data.set("csrf_token", PValue::Bytes(csrf.as_bytes().to_vec()));
    let sess = Sess::new("test-sid".to_string());
    sess.replace("test-sid".to_string(), data);
    sess
}

/// POST a form-encoded body to `/backend.php` through `ttrss::rpc::handler`
/// and return the response body as a `String`.
pub async fn post_backend(
    state: &ttrss::AppState,
    sess: ttrss::session::Sess,
    body: impl Into<String>,
) -> String {
    let req = axum::http::Request::builder()
        .method(axum::http::Method::POST)
        .uri("/backend.php")
        .header(
            axum::http::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(axum::body::Body::from(body.into()))
        .unwrap();
    let res = ttrss::rpc::handler(
        axum::extract::State(state.clone()),
        axum::extract::Extension(sess),
        req,
    )
    .await;
    let bytes = axum::body::to_bytes(res.into_body(), 10 * 1024 * 1024)
        .await
        .expect("body");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// POST a form-encoded body to `/backend.php` and parse the response as JSON.
pub async fn post_backend_json(
    state: &ttrss::AppState,
    sess: ttrss::session::Sess,
    body: impl Into<String>,
) -> serde_json::Value {
    let text = post_backend(state, sess, body).await;
    serde_json::from_str(&text).expect("json")
}

/// Extract raw text/HTML from a plugin `MethodOutput`, panicking on JSON.
pub fn method_raw(v: &ttrss::pluginhost::plugin::MethodOutput) -> &str {
    use ttrss::pluginhost::plugin::MethodOutput;
    match v {
        MethodOutput::Raw(s) => s,
        MethodOutput::Response { body, .. } => body,
        MethodOutput::Json(j) => panic!("expected raw output, got JSON: {j}"),
    }
}

/// Extract JSON from a plugin `MethodOutput`, panicking on raw/response output.
pub fn method_json(v: &ttrss::pluginhost::plugin::MethodOutput) -> &serde_json::Value {
    use ttrss::pluginhost::plugin::MethodOutput;
    match v {
        MethodOutput::Json(j) => j,
        MethodOutput::Raw(s) => panic!("expected JSON, got raw output: {s}"),
        MethodOutput::Response { .. } => panic!("expected JSON, got a response"),
    }
}

/// Build a `serde_json::Map` from `("key", value)` pairs, e.g.
/// `params![("cat_id", json!(1)), ("search", json!("rust"))]`.
macro_rules! params {
    () => {
        serde_json::Map::new()
    };
    // `tt` (not `expr`) so commas inside nested macro invocations
    // (`json!({...})`) don't end the value early.
    ($(($k:literal, $($v:tt)*)),* $(,)?) => {
        serde_json::Map::from_iter([$(($k.to_string(), $($v)*),)*].into_iter())
    };
}
pub(crate) use params;

/// Insert a user (`test-user-{uid}`, `SHA1:00` pwd hash) and return its id.
pub async fn create_user(db: &Db, uid: i32, access_level: i32) -> i32 {
    sqlx::query(
        "INSERT INTO ttrss_users (id, login, pwd_hash, access_level) VALUES ($1, $2, 'SHA1:00', $3)",
    )
    .bind(uid)
    .bind(format!("test-user-{uid}"))
    .bind(access_level)
    .execute(db.pool())
    .await
    .expect("create user");
    uid
}

/// Insert a user with a recent `last_login = NOW()` and return its id.
pub async fn create_user_active(db: &Db, uid: i32, access_level: i32) -> i32 {
    sqlx::query(
        "INSERT INTO ttrss_users (id, login, pwd_hash, access_level, last_login) \
         VALUES ($1, $2, 'SHA1:00', $3, NOW())",
    )
    .bind(uid)
    .bind(format!("test-user-{uid}"))
    .bind(access_level)
    .execute(db.pool())
    .await
    .expect("create user");
    uid
}

/// Count `ttrss_entries` rows linked to `feed_id` via `ttrss_user_entries`.
pub async fn entry_count(db: &Db, feed_id: i32) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM ttrss_entries e \
         JOIN ttrss_user_entries ue ON e.id = ue.ref_id WHERE ue.feed_id = $1",
    )
    .bind(feed_id)
    .fetch_one(db.pool())
    .await
    .expect("entry count")
}

/// Default-profile (`profile IS NULL`) pref override for owner 1.
pub async fn pref_value(db: &sqlx::PgPool, pref_name: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT value FROM ttrss_user_prefs2 \
         WHERE owner_uid = 1 AND pref_name = $1 AND profile IS NULL",
    )
    .bind(pref_name)
    .fetch_optional(db)
    .await
    .unwrap()
}

/// An empty [`ttrss::pluginhost::PluginHost`] for plugin-free update tests.
pub fn no_plugins() -> ttrss::pluginhost::PluginHost {
    ttrss::pluginhost::PluginHost::startup(&[])
}

/// Insert a feed owned by `owner_uid` (`Test Feed {id}`) and return its id.
pub async fn create_feed(db: &Db, id: i32, owner_uid: i32, feed_url: &str) -> i32 {
    sqlx::query("INSERT INTO ttrss_feeds (id, owner_uid, title, feed_url) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(owner_uid)
        .bind(format!("Test Feed {id}"))
        .bind(feed_url)
        .execute(db.pool())
        .await
        .expect("create feed");
    id
}

/// The standard test environment: state + session + db, built in one place.
pub struct TestEnv {
    pub state: ttrss::AppState,
    pub sess: ttrss::session::Sess,
    pub db: Db,
}

impl TestEnv {
    /// Start a builder for the standard admin session ([`admin_sess`]).
    /// Chain `with_*` setters, then `.build().await`.
    pub fn admin(url: impl Into<String>) -> TestEnvBuilder {
        TestEnvBuilder {
            url: url.into(),
            session: SessionKind::Admin,
            cache_dir: None,
            real_docroot: false,
            prefs: Vec::new(),
            self_url: false,
        }
    }

    /// Start a builder for an auth-module session ([`sess_auth_module`]).
    pub fn auth_module(url: impl Into<String>, uid: i32) -> TestEnvBuilder {
        TestEnvBuilder {
            url: url.into(),
            session: SessionKind::AuthModule(uid),
            cache_dir: None,
            real_docroot: false,
            prefs: Vec::new(),
            self_url: false,
        }
    }

    /// Start a builder for a uid-only session (no access_level / pwd_hash).
    pub fn uid(url: impl Into<String>, uid: i32) -> TestEnvBuilder {
        TestEnvBuilder {
            url: url.into(),
            session: SessionKind::Uid(uid),
            cache_dir: None,
            real_docroot: false,
            prefs: Vec::new(),
            self_url: false,
        }
    }

    /// Insert a per-user pref row (owner 1, no profile).
    pub async fn with_pref(&mut self, name: &str, value: &str) {
        sqlx::query(
            "INSERT INTO ttrss_user_prefs2 (owner_uid, pref_name, profile, value) \
             VALUES (1, $1, NULL, $2)",
        )
        .bind(name)
        .bind(value)
        .execute(self.db.pool())
        .await
        .expect("set pref");
    }
}

/// Builder for [`TestEnv`]: accumulate config synchronously, then `build()`
/// does the async work (db connect, state, session, prefs).
enum SessionKind {
    Admin,
    Uid(i32),
    AuthModule(i32),
}

pub struct TestEnvBuilder {
    url: String,
    session: SessionKind,
    cache_dir: Option<std::path::PathBuf>,
    real_docroot: bool,
    prefs: Vec<(String, String)>,
    self_url: bool,
}

impl TestEnvBuilder {
    /// Point `docroot` at the real `tt-rss/` submodule (gettext catalogs
    /// load from there).
    pub fn with_real_docroot(mut self) -> Self {
        self.real_docroot = true;
        self
    }

    /// Use a custom cache dir (the icon tests write favicons there).
    pub fn with_cache_dir(mut self, cache_dir: std::path::PathBuf) -> Self {
        self.cache_dir = Some(cache_dir);
        self
    }

    /// Insert a per-user pref row (owner 1, no profile) when building.
    pub fn with_pref(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.prefs.push((name.into(), value.into()));
        self
    }

    /// Seed the session's self_url from the state config.
    pub fn with_self_url(mut self) -> Self {
        self.self_url = true;
        self
    }

    pub async fn build(self) -> TestEnv {
        let mut config = test_config();
        if self.real_docroot {
            config.docroot = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join("tt-rss");
        }
        if let Some(dir) = self.cache_dir {
            config.cache_dir = dir;
        }
        let db = make_db_from_url(&self.url).await.expect("test db");
        let state = ttrss::AppState::new(config, db.clone());
        let sess = match self.session {
            SessionKind::Admin => admin_sess(),
            SessionKind::Uid(uid) => sess_uid(uid),
            SessionKind::AuthModule(uid) => sess_auth_module(uid),
        };
        if self.self_url {
            sess.set_self_url(&state.config.self_url_rtrim());
        }
        let mut env = TestEnv { state, sess, db };
        for (name, value) in self.prefs {
            env.with_pref(&name, &value).await;
        }
        env
    }
}

// ── Loopback mock HTTP server (shared by the fetch / on-demand-update tests) ─

/// A canned HTTP response served by [`MockServer`].
#[derive(Clone)]
#[allow(dead_code)]
pub struct Canned {
    pub status: u16,
    pub reason: &'static str,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

/// A minimal loopback HTTP/1.1 server (the origin). Serves canned responses in
/// order, repeating the last when exhausted.
#[allow(dead_code)]
pub struct MockServer {
    port: u16,
    responses: Arc<std::sync::Mutex<Vec<Canned>>>,
    _thread: std::thread::JoinHandle<()>,
}

#[allow(dead_code)]
impl MockServer {
    pub fn new(responses: Vec<Canned>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let responses = Arc::new(Mutex::new(responses));
        let count = Arc::new(AtomicUsize::new(0));
        let r = responses.clone();
        let c = count.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                // Read the request (its contents are irrelevant).
                let mut data: Vec<u8> = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            data.extend_from_slice(&buf[..n]);
                            if data.windows(4).any(|w| w == b"\r\n\r\n") || data.len() > 65536 {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let idx = c.fetch_add(1, Ordering::Relaxed);
                let resp = {
                    let resps = r.lock().unwrap();
                    resps[idx.min(resps.len().saturating_sub(1))].clone()
                };
                use std::fmt::Write as _;
                let mut have_cl = false;
                let mut s = format!("HTTP/1.1 {} {}\r\n", resp.status, resp.reason);
                for (k, v) in &resp.headers {
                    let _ = write!(s, "{k}: {v}\r\n");
                    if k.eq_ignore_ascii_case("content-length") {
                        have_cl = true;
                    }
                }
                if !have_cl {
                    let _ = write!(s, "Content-Length: {}\r\n", resp.body.len());
                }
                s.push_str("Connection: close\r\n\r\n");
                let mut out = s.into_bytes();
                out.extend_from_slice(&resp.body);
                let _ = stream.write_all(&out);
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        });
        Self {
            port,
            responses,
            _thread: thread,
        }
    }

    /// Replace the canned response at `idx` (before any request is served).
    pub fn set_response(&self, idx: usize, resp: Canned) {
        let mut r = self.responses.lock().unwrap();
        r[idx] = resp;
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }
}
