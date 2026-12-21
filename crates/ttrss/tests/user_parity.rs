//! Test parity: 1:1 port of `tt-rss/tests_integration/UserHelperTest.php`
//! (8 cases, auth via the `auth_internal` plugin in multi-user mode).
//!
//! Starting state, matching the PHP suite:
//!
//! * the PHP runner boots a fresh Postgres, runs `update.php
//!   --update-schema=force-yes` (base `schema.sql` + `ttrss_version` = 151;
//!   the initial `admin` user is created by `schema.sql` itself), and
//!   `DbTestCase::setUp` re-applies `seed.sql` per test;
//! * `UserHelperTest::setUp` then inserts a `testuser` with a known
//!   SSHA-512 password hash.
//!
//! The Rust side gets the same state from the shared test-database template
//! (`with_test_db`: a fresh per-test database restored from the versioned
//! `schema` + `baseline` + `seed` fixtures) plus the same user insert.
//!
//! The PHP suite runs with `TTRSS_SINGLE_USER_MODE` unset (multi-user mode);
//! the Rust server only implements the multi-user `authenticate` path, so the
//! conditions match.

use crate::common;

use test_db::template::with_test_db;
use ttrss::auth::{self, AuthOutcome};
use ttrss::core::db::Db;
use ttrss::core::user;

/// `UserHelperTest::setUp` on top of the harness-injected pool: a `testuser`
/// with the known SSHA-512 password `testpass123` (fresh salt, as in PHP).
/// Returns the DB and the new user's id.
async fn setup(url: &str) -> (Db, i32) {
    let db = common::make_db_from_url(url).await.expect("test db");
    let (hash, salt) = test_db::ssha512_password("testuser", "testpass123");
    let uid: i32 = sqlx::query_scalar(
        "INSERT INTO ttrss_users (login, pwd_hash, salt, access_level)
         VALUES ($1, $2, $3, 0)
         RETURNING id",
    )
    .bind("testuser")
    .bind(&hash)
    .bind(&salt)
    .fetch_one(db.pool())
    .await
    .expect("insert testuser");
    (db, uid)
}

fn expect_success(outcome: AuthOutcome) -> (i32, String, i32) {
    match outcome {
        AuthOutcome::Success {
            id,
            login,
            access_level,
            ..
        } => (id, login, access_level),
        other => panic!("expected success, got {other:?}"),
    }
}

fn expect_failure(outcome: AuthOutcome) -> String {
    match outcome {
        AuthOutcome::Failure { message } => message,
        other => panic!("expected failure, got {other:?}"),
    }
}

// ── Happy paths ──────────────────────────────────────────────────────────────

// PHP: test_correct_credentials_returns_true_and_sets_session
#[tokio::test]
async fn test_correct_credentials_returns_true_and_sets_session() {
    with_test_db(|url| {
        Box::pin(async move {
            let (db, uid) = setup(&url).await;

            let (id, login, access_level) = expect_success(
                auth::authenticate(db.pool(), "testuser", "testpass123", None).await,
            );

            // PHP asserts $_SESSION['uid'], $_SESSION['name'], and
            // $_SESSION['access_level'] == UserHelper::ACCESS_LEVEL_USER (0).
            assert_eq!(id, uid);
            assert_eq!(login, "testuser");
            assert_eq!(access_level, ttrss::core::user::ACCESS_LEVEL_USER);
            // NOTE: PHP also asserts $_SESSION['auth_module'] == 'auth_internal'; the
            // Rust handler layer (main.rs login_flow) sets that session key from the
            // same Success value — asserted at the handler/session layer (parity row
            // 9, SessionsIntegrationTest).
            Ok(())
        })
    })
    .await
    .unwrap();
}

// PHP: test_admin_credentials_work
#[tokio::test]
async fn test_admin_credentials_work() {
    with_test_db(|url| {
        Box::pin(async move {
            let (db, _) = setup(&url).await;

            let (id, _login, access_level) =
                expect_success(auth::authenticate(db.pool(), "admin", "password", None).await);

            // PHP asserts uid == 1 and access_level == UserHelper::ACCESS_LEVEL_ADMIN.
            assert_eq!(id, 1);
            assert_eq!(access_level, ttrss::core::user::ACCESS_LEVEL_ADMIN);
            // NOTE: the `admin` row comes from `schema.sql` itself (password
            // 'password', SHA1 hash, access_level 10). PHP's check_password upgrades
            // the stored hash to SSHA-512 on success; the Rust port does the same in
            // `auth::authenticate` (the session receives the upgraded hash).
            Ok(())
        })
    })
    .await
    .unwrap();
}

// PHP: test_authenticate_regenerates_session_id
// Ported in `session_parity.rs` (parity row 9): the id change is a
// session-layer effect (`session_regenerate_id(true)`), asserted there on
// `auth::build_login_session`.

// PHP: test_authenticate_updates_last_login
#[tokio::test]
async fn test_authenticate_updates_last_login() {
    with_test_db(|url| {
        Box::pin(async move {
            let (db, _) = setup(&url).await;

            // PHP: usleep(100_000) before authenticating.
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            expect_success(auth::authenticate(db.pool(), "testuser", "testpass123", None).await);

            let last_login: Option<chrono::NaiveDateTime> =
                sqlx::query_scalar("SELECT last_login FROM ttrss_users WHERE login = 'testuser'")
                    .fetch_one(db.pool())
                    .await
                    .expect("query last_login");

            assert!(last_login.is_some());
            Ok(())
        })
    })
    .await
    .unwrap();
}

// ── Failures ─────────────────────────────────────────────────────────────────

// PHP: test_wrong_password_returns_false
#[tokio::test]
async fn test_wrong_password_returns_false() {
    with_test_db(|url| {
        Box::pin(async move {
            let (db, _) = setup(&url).await;

            let _msg =
                expect_failure(auth::authenticate(db.pool(), "testuser", "wrong", None).await);
            Ok(())
        })
    })
    .await
    .unwrap();
}

// PHP: test_nonexistent_user_returns_false
#[tokio::test]
async fn test_nonexistent_user_returns_false() {
    with_test_db(|url| {
        Box::pin(async move {
            let (db, _) = setup(&url).await;

            let _msg =
                expect_failure(auth::authenticate(db.pool(), "ghost", "anything", None).await);
            Ok(())
        })
    })
    .await
    .unwrap();
}

// PHP: test_login_is_case_insensitive
#[tokio::test]
async fn test_login_is_case_insensitive() {
    with_test_db(|url| {
        Box::pin(async move {
            let (db, uid) = setup(&url).await;

            let (id, _login, _access_level) = expect_success(
                auth::authenticate(db.pool(), "TESTUSER", "testpass123", None).await,
            );

            assert_eq!(id, uid);
            Ok(())
        })
    })
    .await
    .unwrap();
}

// ── Disabled user ────────────────────────────────────────────────────────────

// PHP: test_disabled_user_cannot_authenticate
#[tokio::test]
async fn test_disabled_user_cannot_authenticate() {
    with_test_db(|url| {
        Box::pin(async move {
            let (db, _) = setup(&url).await;

            // PHP inserts: hash_password('nope', 'saltxx', HASH_ALGO_SSHA512),
            // access_level -2 (ACCESS_LEVEL_DISABLED).
            let hash = user::hash_password("nope", "saltxx", user::ALGO_SSHA512).unwrap();
            sqlx::query(
                "INSERT INTO ttrss_users (login, pwd_hash, salt, access_level)
         VALUES ('disabled', $1, 'saltxx', -2)",
            )
            .bind(&hash)
            .execute(db.pool())
            .await
            .expect("insert disabled user");

            let _msg =
                expect_failure(auth::authenticate(db.pool(), "disabled", "nope", None).await);
            Ok(())
        })
    })
    .await
    .unwrap();
}

// ── OTP throttling ─────────────────────────────────────────────────

// PHP: test_otp_login_throttles_wrong_password
#[tokio::test]
async fn test_otp_login_throttles_wrong_password() {
    with_test_db(|url| {
        Box::pin(async move {
            assert_otp_failure_is_throttled(&url, true).await;
            Ok(())
        })
    })
    .await
    .unwrap();
}

// PHP: test_otp_login_throttles_wrong_code
#[tokio::test]
async fn test_otp_login_throttles_wrong_code() {
    with_test_db(|url| {
        Box::pin(async move {
            assert_otp_failure_is_throttled(&url, false).await;
            Ok(())
        })
    })
    .await
    .unwrap();
}

/// PHP: `assert_otp_failure_is_throttled` — a failed OTP attempt (wrong
/// password or wrong code) must reserve the throttle window; the immediate
/// next correct attempt must be throttled; after the window expires, the
/// correct credentials succeed and clear the stamp.
async fn assert_otp_failure_is_throttled(url: &str, wrong_password: bool) {
    let (db, uid) = setup(url).await;
    let pool = db.pool();

    // PHP: Config::set(Config::AUTH_MIN_INTERVAL, 5) — ours is already 5
    // (the const). Enable OTP with a fixed secret (PHP: 'test-secret').
    const SECRET: &str = "test-secret";
    sqlx::query("UPDATE ttrss_users SET otp_enabled = true, otp_secret = $1 WHERE id = $2")
        .bind(SECRET)
        .bind(uid)
        .execute(pool)
        .await
        .expect("enable otp");

    // A code of 0 means "challenge form" (the `code != 0` guard); a 6-digit
    // TOTP reading 0 is a 1-in-a-million — skip like PHP's markTestSkipped.
    let code = user::totp_at(SECRET.as_bytes(), ttrss::util::now_unix() as u64);
    if code == "000000" {
        eprintln!("OTP code is zero; skipping (parity with PHP markTestSkipped)");
        return;
    }
    let code_i64: i64 = code.parse().expect("6-digit code");
    let wrong_code_i64: i64 = if code_i64 == 1 { 2 } else { 1 };

    // Attempt 1: wrong password + valid code, or valid password + wrong code.
    let (password, otp) = if wrong_password {
        ("wrong", code_i64)
    } else {
        ("testpass123", wrong_code_i64)
    };
    let _msg = expect_failure(auth::authenticate(pool, "testuser", password, Some(otp)).await);

    // The failed attempt must have reserved the window.
    let stamped: bool =
        sqlx::query_scalar("SELECT last_auth_attempt IS NOT NULL FROM ttrss_users WHERE id = $1")
            .bind(uid)
            .fetch_one(pool)
            .await
            .expect("read stamp");
    assert!(stamped, "failed OTP attempt must stamp last_auth_attempt");

    // Attempt 2: correct credentials immediately — still throttled.
    let _msg =
        expect_failure(auth::authenticate(pool, "testuser", "testpass123", Some(code_i64)).await);

    // Window expired (PHP: last_auth_attempt = Db::NOW(-6), interval 5).
    sqlx::query(
        "UPDATE ttrss_users SET last_auth_attempt = NOW() - interval '6 seconds' WHERE id = $1",
    )
    .bind(uid)
    .execute(pool)
    .await
    .expect("age the stamp");

    // Attempt 3: correct credentials — success.
    let (id, _login, _access_level) =
        expect_success(auth::authenticate(pool, "testuser", "testpass123", Some(code_i64)).await);
    assert_eq!(id, uid);

    // Success must have cleared the reservation.
    let cleared: bool =
        sqlx::query_scalar("SELECT last_auth_attempt IS NULL FROM ttrss_users WHERE id = $1")
            .bind(uid)
            .fetch_one(pool)
            .await
            .expect("read stamp");
    assert!(cleared, "successful login must clear last_auth_attempt");

    // Attempt 4: immediately — success (not blocked by our own stamp).
    let (id, _login, _access_level) =
        expect_success(auth::authenticate(pool, "testuser", "testpass123", Some(code_i64)).await);
    assert_eq!(id, uid);
}
