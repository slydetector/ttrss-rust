//! HTTP-level parity tests for the `public.php` handler (`ttrss::http`) — the
//! axum layer that the fn-direct tests in `public_getprofiles.rs` bypass.
//!
//! Regression guard: the login page's Profile dropdown POSTs
//! `op=getprofiles&login=…` in the **form body** (no query string). PHP reads
//! `$_REQUEST["login"]` (GET + POST merged); the port must accept the param
//! from either, otherwise the dropdown degrades to an empty disabled select
//! (the response for a missing login is `[]`, which wipes the placeholder).

use crate::common;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use serde_json::Value;
use test_db::template::with_test_db;
use tower::ServiceExt;
use ttrss::AppState;
use ttrss::http;

async fn make_state(url: &str) -> AppState {
    let db = common::make_db_from_url(url).await.expect("test db");
    AppState::new(common::test_config(), db)
}

/// The router as the binary builds it (state consumed by `with_state`).
fn app(state: AppState) -> Router {
    http::build_router(&state).with_state(state)
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("read body");
    serde_json::from_slice(&bytes).expect("response is JSON")
}

/// The response body as UTF-8 text (the HTML login-flow tests).
async fn form_html(resp: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Insert a user + profiles; returns the user id.
async fn add_user_with_profiles(state: &AppState, login: &str, profiles: &[&str]) -> i32 {
    let pool = state.db.pool();
    let uid: i32 = sqlx::query_scalar(
        sqlx::AssertSqlSafe(format!("INSERT INTO ttrss_users (login, pwd_hash, access_level) VALUES ($1, 'SHA1:x', {}) RETURNING id", ttrss::core::user::ACCESS_LEVEL_USER)),
    )
    .bind(login)
    .fetch_one(pool)
    .await
    .expect("user insert");
    for title in profiles {
        sqlx::query("INSERT INTO ttrss_settings_profiles (owner_uid, title) VALUES ($1, $2)")
            .bind(uid)
            .bind(title)
            .execute(pool)
            .await
            .expect("profile insert");
    }
    uid
}

/// POST form body to `/tt-rss/public.php` (the login page's actual request
/// shape: params in the body, none in the query string).
fn post_form(form: &str) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri("/tt-rss/public.php")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(Body::from(form.to_string()))
        .expect("request")
}

/// The expected response for `login`: `Default profile` first, then the
/// user's profiles title-asc, ids as `value`.
async fn expect_profiles(state: &AppState, v: &serde_json::Value, login: &str) {
    let uid: i32 = sqlx::query_scalar("SELECT id FROM ttrss_users WHERE login = $1")
        .bind(login)
        .fetch_one(state.db.pool())
        .await
        .expect("user row");
    let rows: Vec<(i32, String)> = sqlx::query_as(
        "SELECT id, title FROM ttrss_settings_profiles WHERE owner_uid = $1 ORDER BY title ASC",
    )
    .bind(uid)
    .fetch_all(state.db.pool())
    .await
    .expect("profile rows");
    let expected: Vec<serde_json::Value> = std::iter::once(serde_json::json!({
        "label": "Default profile",
        "value": 0,
    }))
    .chain(
        rows.into_iter()
            .map(|(id, title)| serde_json::json!({ "label": title, "value": id })),
    )
    .collect();
    assert_eq!(v, &serde_json::json!(expected), "login={login:?}");
}

#[tokio::test]
async fn test_getprofiles_form_post_populates_dropdown() {
    with_test_db(|url| {
        Box::pin(async move {
            let state = make_state(&url).await;
            // Inserted out of order; the response must be title-ascending.
            add_user_with_profiles(&state, "httpprofile", &["Work", "Home"]).await;
            let app = app(state.clone());

            let resp = app
                .oneshot(post_form("op=getprofiles&login=httpprofile"))
                .await
                .expect("response");
            assert_eq!(resp.status(), StatusCode::OK, "form POST must be 200");
            // The PHP session nocache limiter stamps every response (the
            // request carried no session cookie): no shared cache may store
            // an anonymous response and replay it to the next visitor.
            assert_eq!(
                resp.headers()
                    .get("cache-control")
                    .and_then(|v| v.to_str().ok()),
                Some("no-store, no-cache, must-revalidate"),
                "anonymous responses carry the nocache limiter headers"
            );
            let v = body_json(resp).await;
            expect_profiles(&state, &v, "httpprofile").await;
            Ok(())
        })
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_getprofiles_query_string_still_works() {
    with_test_db(|url| {
        Box::pin(async move {
            let state = make_state(&url).await;
            add_user_with_profiles(&state, "queryprofile", &["Solo"]).await;
            let app = app(state.clone());

            let req = Request::builder()
                .method(Method::GET)
                .uri("/tt-rss/public.php?op=getprofiles&login=queryprofile")
                .body(Body::empty())
                .expect("request");
            let resp = app.oneshot(req).await.expect("response");
            assert_eq!(resp.status(), StatusCode::OK);
            let v = body_json(resp).await;
            expect_profiles(&state, &v, "queryprofile").await;
            Ok(())
        })
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_getprofiles_form_post_missing_login_returns_empty() {
    with_test_db(|url| {
        Box::pin(async move {
            let state = make_state(&url).await;
            let app = app(state);

            // `$_REQUEST["login"]` unset in either layer -> PHP `if ($login)` is
            // false -> `[]` (the dropdown keeps its placeholder; the JS only fires
            // with a non-empty value anyway).
            let resp = app
                .oneshot(post_form("op=getprofiles&login="))
                .await
                .expect("response");
            assert_eq!(resp.status(), StatusCode::OK);
            assert_eq!(body_json(resp).await, serde_json::json!([]));
            Ok(())
        })
    })
    .await
    .unwrap();
}

// ── M5a.1: the client directory-URL API routes (`POST /api/`, `POST /api`) ──

/// Insert a user with a valid app password for the `_api` service (the
/// external-API credential, `ALGO:HASH:SALT`); returns the login name.
async fn add_user_with_api_password(state: &AppState) -> &'static str {
    let pool = state.db.pool();
    let uid: i32 = sqlx::query_scalar(
        sqlx::AssertSqlSafe(format!("INSERT INTO ttrss_users (login, pwd_hash, access_level) VALUES ($1, 'SHA1:x', {}) RETURNING id", ttrss::core::user::ACCESS_LEVEL_USER)),
    )
    .bind("apilogin")
    .fetch_one(pool)
    .await
    .expect("user insert");
    let salt = "testsalt";
    let inner = ttrss::core::user::hash_password("apipass", salt, ttrss::core::user::ALGO_SSHA512)
        .expect("hash");
    sqlx::query(
        "INSERT INTO ttrss_app_passwords (title, owner_uid, pwd_hash, service, created) \
         VALUES ('t', $1, $2, '_api', NOW())",
    )
    .bind(uid)
    .bind(format!("{inner}:{salt}"))
    .execute(pool)
    .await
    .expect("app password insert");
    // PHP's `ENABLE_API_ACCESS` pref defaults to **false** — the user must
    // have enabled API access for `API::login` to succeed.
    sqlx::query(
        "INSERT INTO ttrss_user_prefs2 (owner_uid, pref_name, value) \
         VALUES ($1, 'ENABLE_API_ACCESS', 't')",
    )
    .bind(uid)
    .execute(pool)
    .await
    .expect("pref insert");
    "apilogin"
}

/// POST a JSON body to the API at the given path (the client's request shape:
/// JSON body, params as keys, no query string).
fn post_json_api(path: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .expect("request")
}

/// The successful-login envelope: `status 0` with `session_id` + `api_level`
/// (the two fields the client stores after login).
async fn expect_api_login_envelope(resp: axum::response::Response) {
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or(""),
        "application/json"
    );
    let v = body_json(resp).await;
    assert_eq!(
        v.get("status").and_then(Value::as_i64),
        Some(0),
        "envelope={v:?}"
    );
    let content = v.get("content").expect("content");
    assert!(
        content
            .get("session_id")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty()),
        "session_id={content:?}"
    );
    assert_eq!(content.get("api_level").and_then(Value::as_i64), Some(25));
}

#[tokio::test]
async fn test_api_login_via_directory_url() {
    with_test_db(|url| {
        Box::pin(async move {
            let state = make_state(&url).await;
            add_user_with_api_password(&state).await;
            let app = app(state);

            // `ApiCommon.performRequest`: `<ttrss_url>/api/` (trailing slash, no
            // index.php) — the client's actual endpoint.
            let resp = app
                .oneshot(post_json_api(
                    "/tt-rss/api/",
                    r#"{"op":"login","user":"apilogin","password":"apipass"}"#,
                ))
                .await
                .expect("response");
            expect_api_login_envelope(resp).await;
            Ok(())
        })
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_api_login_via_bare_path() {
    with_test_db(|url| {
        Box::pin(async move {
            let state = make_state(&url).await;
            add_user_with_api_password(&state).await;
            let app = app(state);

            // The slash-less form: served directly (no Apache 301).
            let resp = app
                .oneshot(post_json_api(
                    "/tt-rss/api",
                    r#"{"op":"login","user":"apilogin","password":"apipass"}"#,
                ))
                .await
                .expect("response");
            expect_api_login_envelope(resp).await;
            Ok(())
        })
    })
    .await
    .unwrap();
}

/// Insert a user with a *main* (web) password and **no** `_api` app password;
/// returns the login name. Exercises the regular-password fallback in
/// `API::login` (and the OTP gate that disables it).
async fn add_user_with_main_password(
    state: &AppState,
    login: &'static str,
    password: &str,
    otp_enabled: bool,
) -> &'static str {
    let pool = state.db.pool();
    let salt = "mainsalt";
    let pwd_hash =
        ttrss::core::user::hash_password(password, salt, ttrss::core::user::ALGO_SSHA512)
            .expect("hash");
    let uid: i32 = sqlx::query_scalar(
        "INSERT INTO ttrss_users (login, pwd_hash, salt, access_level, otp_enabled) \
         VALUES ($1, $2, $3, 0, $4) RETURNING id",
    )
    .bind(login)
    .bind(&pwd_hash)
    .bind(salt)
    .bind(otp_enabled)
    .fetch_one(pool)
    .await
    .expect("user insert");
    // `ENABLE_API_ACCESS` defaults to false; enable it so `API::login` proceeds.
    sqlx::query(
        "INSERT INTO ttrss_user_prefs2 (owner_uid, pref_name, value) \
         VALUES ($1, 'ENABLE_API_ACCESS', 't')",
    )
    .bind(uid)
    .execute(pool)
    .await
    .expect("pref insert");
    login
}

/// `API::login` (service `_api`): a user with OTP **off** and no matching app
/// password authenticates via the *regular* password fallback — the `admin/admin`
/// scenario the Android client hits.
#[tokio::test]
async fn test_api_login_main_password_fallback() {
    with_test_db(|url| {
        Box::pin(async move {
            let state = make_state(&url).await;
            let login = add_user_with_main_password(&state, "mainlogin", "mainpass", false).await;
            let app = app(state);

            let resp = app
                .oneshot(post_json_api(
                    "/tt-rss/api/",
                    &format!(r#"{{"op":"login","user":"{login}","password":"mainpass"}}"#),
                ))
                .await
                .expect("response");
            expect_api_login_envelope(resp).await;
            Ok(())
        })
    })
    .await
    .unwrap();
}

/// The fallback must NOT apply to OTP-enabled accounts: with OTP on and no
/// app password, the regular password is rejected (app passwords only).
#[tokio::test]
async fn test_api_login_otp_enabled_requires_app_password() {
    with_test_db(|url| {
        Box::pin(async move {
            let state = make_state(&url).await;
            let login = add_user_with_main_password(&state, "otplogin", "otppass", true).await;
            let app = app(state);

            let resp = app
                .oneshot(post_json_api(
                    "/tt-rss/api/",
                    &format!(r#"{{"op":"login","user":"{login}","password":"otppass"}}"#),
                ))
                .await
                .expect("response");
            let v = body_json(resp).await;
            assert_eq!(
                v.get("status").and_then(Value::as_i64),
                Some(1),
                "envelope={v:?}"
            );
            assert_eq!(
                v.get("content")
                    .and_then(|c| c.get("error"))
                    .and_then(Value::as_str),
                Some("LOGIN_ERROR"),
                "envelope={v:?}"
            );
            Ok(())
        })
    })
    .await
    .unwrap();
}

/// Regression guard for the OTP challenge wiring: `login_flow` must hand the
/// challenge form's `otp` code to the auth plugin (PHP's `$_REQUEST['otp']`);
/// if it is dropped, an OTP-enabled user loops on the challenge page forever
/// because a valid code can never reach the verifier.
#[tokio::test]
async fn test_web_login_otp_challenge_then_code() {
    with_test_db(|url| {
        Box::pin(async move {
            let state = make_state(&url).await;
            let pool = state.db.pool();

            // OTP-enabled user with a known password and secret.
            let salt = "otpsalt";
            let pwd_hash =
                ttrss::core::user::hash_password("otppass", salt, ttrss::core::user::ALGO_SSHA512)
                    .expect("hash");
            const SECRET: &str = "test-secret";
            let _uid: i32 = sqlx::query_scalar(
                "INSERT INTO ttrss_users (login, pwd_hash, salt, access_level, otp_enabled, otp_secret)
                 VALUES ('otpweb', $1, $2, 0, true, $3) RETURNING id",
            )
            .bind(&pwd_hash)
            .bind(salt)
            .bind(SECRET)
            .fetch_one(pool)
            .await
            .expect("user insert");
            let app = app(state);

            // 1. No code → the challenge page.
            let resp = app
                .clone()
                .oneshot(post_form("op=login&login=otpweb&password=otppass"))
                .await
                .expect("response");
            let html = form_html(resp).await;
            assert!(
                html.contains("name=\"otp\""),
                "expected the OTP challenge form: {html}"
            );

            // 2. A valid code → login succeeds (the code reached the
            // verifier; a dropped code would re-render the challenge).
            // A 6-digit TOTP reading 0 is a 1-in-a-million — skip like
            // the plugin-level parity test (0 means "challenge form").
            let code = ttrss::core::user::totp_at(SECRET.as_bytes(), ttrss::util::now_unix() as u64);
            if code == "000000" {
                eprintln!("OTP code is zero; skipping (parity with the plugin-level test)");
                return Ok(());
            }
            let resp = app
                .oneshot(post_form(&format!(
                    "op=login&login=otpweb&password=otppass&otp={code}"
                )))
                .await
                .expect("response");
            assert_eq!(
                resp.status(),
                StatusCode::FOUND,
                "valid OTP code must complete the login (302)"
            );
            Ok(())
        })
    })
    .await
    .unwrap();
}

// docs/19 volume model: user themes live in `<data_dir>/themes.local` and are
// served at the docroot-relative URL `themes.local/<t>`. The static handler
// maps that prefix to the data dir.
#[tokio::test]
async fn test_local_theme_served_from_data_dir() {
    with_test_db(|url| {
        Box::pin(async move {
            let mut cfg = common::test_config();
            let tmp = tempfile::tempdir().expect("tempdir");
            std::fs::create_dir_all(tmp.path().join("themes.local")).expect("mkdir");
            std::fs::write(
                tmp.path().join("themes.local/mytheme.css"),
                "body { color: red; }",
            )
            .expect("write theme");
            cfg.data_dir = tmp.path().to_path_buf();

            let db = common::make_db_from_url(&url).await.expect("test db");
            let state = AppState::new(cfg, db);
            let app = app(state);

            let req = Request::builder()
                .method(Method::GET)
                .uri("/tt-rss/themes.local/mytheme.css")
                .body(Body::empty())
                .expect("request");
            let resp = app.oneshot(req).await.expect("response");
            assert_eq!(resp.status(), StatusCode::OK, "local theme must be served");
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .expect("read body");
            assert_eq!(&bytes[..], b"body { color: red; }");
            Ok(())
        })
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_base_path_redirects_to_trailing_slash() {
    with_test_db(|url| {
        Box::pin(async move {
            let state = make_state(&url).await;
            let app = app(state);

            // GET /tt-rss (no trailing slash) must 301 → /tt-rss/
            let req = Request::builder()
                .method(Method::GET)
                .uri("/tt-rss")
                .body(Body::empty())
                .expect("request");
            let resp = app.oneshot(req).await.expect("response");
            assert_eq!(
                resp.status(),
                StatusCode::MOVED_PERMANENTLY,
                "base path without slash must 301"
            );
            let location = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .expect("Location header");
            assert_eq!(location, "/tt-rss/", "redirect target");
            Ok(())
        })
    })
    .await
    .unwrap();
}

/// `backend.php` public-calls compatibility shim (PHP `backend.php:13-15`):
/// `op=rss|getProfiles|share` re-issues the request at `public.php` with the
/// original query string. Regression: the port once redirected to
/// `public.php?<self_url>` — the self URL in the query position.
#[tokio::test]
async fn test_backend_shim_preserves_query_string() {
    with_test_db(|url| {
        Box::pin(async move {
            let state = make_state(&url).await;
            let app = app(state);

            let req = Request::builder()
                .method(Method::GET)
                .uri("/tt-rss/backend.php?op=getProfiles&method=get&login=anon")
                .body(Body::empty())
                .expect("request");
            let resp = app.oneshot(req).await.expect("response");
            assert_eq!(resp.status(), StatusCode::FOUND, "shim must 302");
            let location = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .expect("Location header");
            assert_eq!(
                location, "public.php?op=getProfiles&method=get&login=anon",
                "original query string preserved"
            );
            Ok(())
        })
    })
    .await
    .unwrap();
}

/// The DirectorySlash 301 (`/tt-rss` → `/tt-rss/`) preserves the query
/// string (Apache's mod_dir does; a login redirect's `return_url` arrives
/// in the query, so dropping it would lose the return target).
#[tokio::test]
async fn test_base_path_redirect_preserves_query_string() {
    with_test_db(|url| {
        Box::pin(async move {
            let state = make_state(&url).await;
            let app = app(state);

            let req = Request::builder()
                .method(Method::GET)
                .uri("/tt-rss?return_url=%2Ftt-rss%2Findex.php")
                .body(Body::empty())
                .expect("request");
            let resp = app.oneshot(req).await.expect("response");
            assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
            let location = resp
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .expect("Location header");
            assert_eq!(
                location, "/tt-rss/?return_url=%2Ftt-rss%2Findex.php",
                "query string preserved"
            );
            Ok(())
        })
    })
    .await
    .unwrap();
}

/// Static files are served with validators (Apache parity: `Last-Modified` +
/// `ETag` + `Accept-Ranges`, no Cache-Control), and a matching conditional
/// request gets an empty 304 instead of a full re-download.
#[tokio::test]
async fn test_static_file_validators_and_304() {
    with_test_db(|url| {
        Box::pin(async move {
            // The test CWD is `crates/ttrss`; the repo's `tt-rss` docroot is
            // two levels up (the test config's relative path would miss it).
            let mut cfg = common::test_config();
            cfg.docroot = std::env::current_dir()
                .unwrap()
                .join("../..")
                .join("tt-rss");
            let db = common::make_db_from_url(&url).await.expect("test db");
            let state = AppState::new(cfg, db);
            let app = app(state);

            let req = Request::builder()
                .method(Method::GET)
                .uri("/tt-rss/COPYING")
                .body(Body::empty())
                .expect("request");
            let resp = app.clone().oneshot(req).await.expect("response");
            assert_eq!(resp.status(), StatusCode::OK);
            let etag = resp
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .expect("ETag header");
            assert!(
                resp.headers().get("last-modified").is_some(),
                "Last-Modified header"
            );
            assert!(
                resp.headers().get("cache-control").is_none(),
                "no Cache-Control (Apache parity)"
            );

            // Conditional request with the validator → 304, empty body.
            let req = Request::builder()
                .method(Method::GET)
                .uri("/tt-rss/COPYING")
                .header("if-none-match", etag)
                .body(Body::empty())
                .expect("request");
            let resp = app.oneshot(req).await.expect("response");
            assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            assert!(bytes.is_empty(), "304 has no body");
            Ok(())
        })
    })
    .await
    .unwrap();
}

/// mod_dir parity: a directory URL without a trailing slash 301s to the
/// slashed form (relative asset URLs resolve against the URL's folder); the
/// slashed form serves the directory's `index.html`; a directory without one
/// 404s. The 301 preserves the query string.
#[tokio::test]
async fn test_directory_urls_trailing_slash_redirect() {
    with_test_db(|url| {
        Box::pin(async move {
            let tmp = tempfile::tempdir().expect("docroot tempdir");
            let docroot = tmp.path().to_path_buf();
            // `sub/` with an index.html; `bare/` without one.
            let sub = docroot.join("sub");
            std::fs::create_dir_all(&sub).unwrap();
            std::fs::write(sub.join("index.html"), "<html>sub</html>").unwrap();
            std::fs::create_dir_all(docroot.join("bare")).unwrap();
            let mut cfg = common::test_config();
            cfg.docroot = docroot.clone();
            let db = common::make_db_from_url(&url).await.expect("test db");
            let app = app(AppState::new(cfg, db));

            // Slash-less directory URL → 301 to the slashed form.
            let req = Request::builder()
                .method(Method::GET)
                .uri("/tt-rss/sub")
                .body(Body::empty())
                .expect("request");
            let resp = app.clone().oneshot(req).await.expect("response");
            assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
            assert_eq!(
                resp.headers().get("location").and_then(|v| v.to_str().ok()),
                Some("/tt-rss/sub/")
            );

            // The 301 preserves the query string.
            let req = Request::builder()
                .method(Method::GET)
                .uri("/tt-rss/sub?a=1&b=2")
                .body(Body::empty())
                .expect("request");
            let resp = app.clone().oneshot(req).await.expect("response");
            assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
            assert_eq!(
                resp.headers().get("location").and_then(|v| v.to_str().ok()),
                Some("/tt-rss/sub/?a=1&b=2")
            );

            // The slashed form serves the index.html.
            let req = Request::builder()
                .method(Method::GET)
                .uri("/tt-rss/sub/")
                .body(Body::empty())
                .expect("request");
            let resp = app.clone().oneshot(req).await.expect("response");
            assert_eq!(resp.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&bytes), "<html>sub</html>");

            // A directory without an index.html 404s (both forms).
            for uri in ["/tt-rss/bare", "/tt-rss/bare/"] {
                let req = Request::builder()
                    .method(Method::GET)
                    .uri(uri)
                    .body(Body::empty())
                    .expect("request");
                let resp = app.clone().oneshot(req).await.expect("response");
                assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{uri}");
            }

            // A plain file is unaffected (no redirect).
            std::fs::write(docroot.join("file.txt"), "file").unwrap();
            let req = Request::builder()
                .method(Method::GET)
                .uri("/tt-rss/file.txt")
                .body(Body::empty())
                .expect("request");
            let resp = app.oneshot(req).await.expect("response");
            assert_eq!(resp.status(), StatusCode::OK);
            Ok(())
        })
    })
    .await
    .unwrap();
}
