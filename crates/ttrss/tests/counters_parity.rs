//! Test parity: 1:1 port of
//! `tt-rss/tests_integration/FeedsCountersIntegrationTest.php` (40 cases).
//!
//! Plus one Rust-only regression test for the `get_cats` `Some(ids)`
//! branch, which the PHP suite never exercises (see that section below).
//!
//! Starting state matches the PHP suite: fresh per-test database with the
//! versioned `schema` + `baseline` + `seed` fixtures, plus the PHP
//! `setUp()`'s `Prefs::set(Prefs::FRESH_ARTICLE_MAX_AGE, 999999, 1, null)`
//! (a `ttrss_user_prefs2` row) and `DbTestCase::setUp`'s
//! `$_SESSION["uid"] = 1` — expressed here as the explicit
//! `uid: 1` / `owner_uid` arguments on the Rust ports.
//!
//! The PHP `Feeds::_get_counters` / `Counters::{get_all, get_conditional,
//! get_labels}` are ported to `ttrss::counters::{get_counters,
//! get_all, get_conditional, get_labels}`.

use crate::common;

use serde_json::{Map, Value, json};
use test_db::template::with_test_db;
use ttrss::AppState;
use ttrss::core::db::Db;
use ttrss::core::phpser::Value as PValue;
use ttrss::core::session::Session;
use ttrss::counters::{self, FeedOrTag};
use ttrss::feeds::{FEED_ALL, FEED_ARCHIVED, FEED_FRESH, FEED_PUBLISHED, FEED_STARRED};
use ttrss::labels::label_to_feed_id;
use ttrss::session::Sess;

/// `DbTestCase::setUp`: `$_SESSION["uid"] = 1`.
const SESSION_UID: i32 = 1;

/// The per-process test cache dir (see `Config::for_test`). No icons for
/// these tests' feeds: `_has_icon` is a per-feed-id file check and the
/// update tests only create icons for their own (high-numbered) feeds.
const ICON_DIR: &str = "no-such-test-icon-dir"; // nonexistent on purpose — see above

/// Seed label ids for owner 1 (ttrss_labels2: 1 'test-label-1', 2 'test-label-2').
async fn seed_label_ids(db: &Db) -> Vec<i32> {
    sqlx::query_scalar::<_, i32>("SELECT id FROM ttrss_labels2 WHERE owner_uid = 1")
        .fetch_all(db.pool())
        .await
        .expect("label ids")
}

/// PHP test filter: an entry with a positive int id plus feed-only keys.
fn is_feed_entry(v: &Value) -> bool {
    let Some(m) = v.as_object() else {
        return false;
    };
    let Some(id) = m.get("id").and_then(Value::as_i64) else {
        return false;
    };
    id > 0 && m.get("title").is_some() && m.get("ts").is_some()
}

/// PHP test filter: a label entry (negative id + description).
fn is_label_entry(v: &Value) -> bool {
    let Some(m) = v.as_object() else {
        return false;
    };
    let Some(id) = m.get("id").and_then(Value::as_i64) else {
        return false;
    };
    id < 0 && m.get("description").is_some()
}

// ── Return type ─────────────────────────────────────────────────────────────

// PHP: test_get_counters_returns_int
/// A `Db` with `FRESH_ARTICLE_MAX_AGE` pinned so due-feed selection
/// is deterministic.
async fn setup(url: &str) -> Db {
    common::TestEnv::admin(url)
        .with_pref("FRESH_ARTICLE_MAX_AGE", "999999")
        .build()
        .await
        .db
}

/// A state/session over [`setup`]'s `Db`, with a self URL.
async fn setup_state(url: &str) -> (AppState, Sess) {
    let common::TestEnv { state, sess, .. } = common::TestEnv::admin(url)
        .with_pref("FRESH_ARTICLE_MAX_AGE", "999999")
        .with_self_url()
        .build()
        .await;
    (state, sess)
}

#[tokio::test]
async fn test_get_counters_returns_int() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let result =
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(-4), false, false, None).await;
        assert!(result >= 0);
        Ok(())
    })
    .await
    .unwrap();
}

// ── Virtual feeds ───────────────────────────────────────────────────────────

// PHP: test_get_counters_feed_all
#[tokio::test]
async fn test_get_counters_feed_all() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // All 11 seeded articles belong to owner_uid=1
        assert_eq!(
            11,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(-4), false, false, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_feed_starred
#[tokio::test]
async fn test_get_counters_feed_starred() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // seed.sql: articles 3, 8, 11 are marked=true
        assert_eq!(
            3,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(-1), false, false, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_feed_starred_unread_only
#[tokio::test]
async fn test_get_counters_feed_starred_unread_only() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // Starred articles: 3, 8, 11 — none are unread
        assert_eq!(
            0,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(-1), false, true, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_feed_published
#[tokio::test]
async fn test_get_counters_feed_published() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // No articles are published in seed data
        assert_eq!(
            0,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(-2), false, false, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_feed_fresh
#[tokio::test]
async fn test_get_counters_feed_fresh() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // Fresh = unread + score >= 0 + within FRESH_ARTICLE_MAX_AGE.
        // setUp() sets FRESH_ARTICLE_MAX_AGE=999999 so all unread articles are
        // fresh: 1,2,4,5,6,7,9,10 = 8
        assert_eq!(
            8,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(-3), false, false, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_feed_recently_read
#[tokio::test]
async fn test_get_counters_feed_recently_read() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // FEED_RECENTLY_READ always returns 0
        assert_eq!(
            0,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(-6), false, false, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_feed_archived
#[tokio::test]
async fn test_get_counters_feed_archived() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // Archived = feed_id IS NULL — no articles have null feed_id
        assert_eq!(
            0,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(0), false, false, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// ── Regular feed IDs ────────────────────────────────────────────────────────

// PHP: test_get_counters_by_feed_id
#[tokio::test]
async fn test_get_counters_by_feed_id() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // Default (unread_only=false) returns TOTAL count.
        assert_eq!(
            3,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(1), false, false, None).await,
            "Feed 1 (Hacker News): articles 1,2,3 → total = 3"
        );
        assert_eq!(
            3,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(2), false, false, None).await,
            "Feed 2 (The Register): articles 4,5,6 → total = 3"
        );
        assert_eq!(
            2,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(3), false, false, None).await,
            "Feed 3 (Ars Technica): articles 7,8 → total = 2"
        );
        assert_eq!(
            3,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(4), false, false, None).await,
            "Feed 4 (MIT Tech Review): articles 9,10,11 → total = 3"
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_by_feed_id_all
#[tokio::test]
async fn test_get_counters_by_feed_id_all() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        assert_eq!(
            3,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(1), false, false, None).await
        );
        assert_eq!(
            3,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(2), false, false, None).await
        );
        assert_eq!(
            2,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(3), false, false, None).await
        );
        assert_eq!(
            3,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(4), false, false, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_by_feed_id_unread_only
#[tokio::test]
async fn test_get_counters_by_feed_id_unread_only() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        assert_eq!(
            2,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(1), false, true, None).await
        );
        assert_eq!(
            3,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(2), false, true, None).await
        );
        assert_eq!(
            1,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(3), false, true, None).await
        );
        assert_eq!(
            2,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(4), false, true, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_nonexistent_feed
#[tokio::test]
async fn test_get_counters_nonexistent_feed() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // Feed 999 doesn't exist and has no user entries
        assert_eq!(
            0,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(999), false, false, None)
                .await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// ── Category view ───────────────────────────────────────────────────────────

// PHP: test_get_counters_category
#[tokio::test]
async fn test_get_counters_category() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // Category 1 (Technology): feeds 1,2,3 → articles 1-8
        // Unread: 1,2,4,5,6,7 = 6
        assert_eq!(
            6,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(1), true, false, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_category_all
#[tokio::test]
async fn test_get_counters_category_all() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // Category queries always call _get_cat_unread() → returns unread count
        assert_eq!(
            6,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(1), true, false, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_category_unread_only
#[tokio::test]
async fn test_get_counters_category_unread_only() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // is_cat=true always returns unread via _get_cat_unread()
        assert_eq!(
            6,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(1), true, true, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_category_science
#[tokio::test]
async fn test_get_counters_category_science() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // Category 2 (Science & Nature): feed 4 → articles 9,10,11
        // Unread: 9,10 = 2
        assert_eq!(
            2,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(2), true, false, None).await
        );

        // Total: 3 articles
        assert_eq!(
            3,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(2), false, false, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_category_uncategorized
#[tokio::test]
async fn test_get_counters_category_uncategorized() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // Category 0 = uncategorized — all seeded feeds have a category
        assert_eq!(
            0,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(0), true, false, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_category_special
#[tokio::test]
async fn test_get_counters_category_special() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // CATEGORY_SPECIAL (-1) returns 0
        assert_eq!(
            0,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(-1), true, false, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// ── Tag feed ────────────────────────────────────────────────────────────────

// PHP: test_get_counters_tag
#[tokio::test]
async fn test_get_counters_tag() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // Tags are stored in ttrss_tags table (not tag_cache).
        // Seed data only populates tag_cache strings, not ttrss_tags rows.
        assert_eq!(
            0,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Tag("rust"), false, false, None)
                .await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_tag_nonexistent
#[tokio::test]
async fn test_get_counters_tag_nonexistent() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        assert_eq!(
            0,
            counters::get_counters(
                &db,
                SESSION_UID,
                FeedOrTag::Tag("nonexistent-tag"),
                false,
                false,
                None
            )
            .await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_tag_all
#[tokio::test]
async fn test_get_counters_tag_all() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // No tags in ttrss_tags table from seed data
        assert_eq!(
            0,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Tag("ai"), false, false, None)
                .await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// Rust-only regression for upstream bb0c90e (no PHP test added): a tag
// named '-5 stars' casts to -5, outside every virtual-feed range, so
// `_get_counters` must fall back to looking the name up as a tag
// (previously the query had a syntax error; the port returned 0).
#[tokio::test]
async fn test_get_counters_negative_cast_tag_fallback() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let pool = db.pool();
        // Article 1 is unread; tag it with a negative-cast name.
        let int_id: i32 = sqlx::query_scalar(
            "SELECT int_id FROM ttrss_user_entries WHERE ref_id = 1 AND owner_uid = 1",
        )
        .fetch_one(pool)
        .await
        .expect("int_id");
        sqlx::query(
            "INSERT INTO ttrss_tags (tag_name, post_int_id, owner_uid) VALUES ('-5 stars', $1, 1)",
        )
        .bind(int_id)
        .execute(pool)
        .await
        .expect("insert tag");

        assert_eq!(
            1,
            counters::get_counters(
                &db,
                SESSION_UID,
                FeedOrTag::Tag("-5 stars"),
                false,
                true,
                None
            )
            .await
        );
        assert_eq!(
            1,
            counters::get_counters(
                &db,
                SESSION_UID,
                FeedOrTag::Tag("-5 stars"),
                false,
                false,
                None
            )
            .await
        );
        // A bare '-5' has no such tag row.
        assert_eq!(
            0,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Tag("-5"), false, true, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// ── Label IDs ───────────────────────────────────────────────────────────────

// PHP: test_get_counters_label_id
#[tokio::test]
async fn test_get_counters_label_id() {
    with_test_db(|url| async move {
    let db = setup(&url).await;
    // Insert label for uid=1
    let label_id: i32 = sqlx::query_scalar(
        "INSERT INTO ttrss_labels2 (owner_uid, caption) VALUES (1, 'test-counter-label') RETURNING id",
    )
    .fetch_one(db.pool())
    .await
    .expect("insert label");

    // Assign label to article 1 (which is unread)
    sqlx::query("INSERT INTO ttrss_user_labels2 (label_id, article_id) VALUES ($1, 1)")
        .bind(label_id as i64)
        .execute(db.pool())
        .await
        .expect("assign label");

    // Get the negative label reference ID
    let label_ref = ttrss::labels::label_to_feed_id(label_id);

    // Count unread articles with this label
    assert_eq!(
        1,
        counters::get_counters(
            &db,
            SESSION_UID,
            FeedOrTag::Feed(label_ref),
            false,
            false,
            None
        )
        .await
    );

    // Count all articles with this label (PHP's _get_label_unread always
    // filters unread = true, so this is the same count)
    assert_eq!(
        1,
        counters::get_counters(
            &db,
            SESSION_UID,
            FeedOrTag::Feed(label_ref),
            false,
            false,
            None
        )
        .await
    );
    // NOTE: the PHP test's cleanup DELETEs are unnecessary — the harness
    // drops the per-test database.
        Ok(())
    }).await.unwrap();
}

// ── Owner UID ───────────────────────────────────────────────────────────────

// PHP: test_get_counters_different_owner
#[tokio::test]
async fn test_get_counters_different_owner() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // Feed 1 exists but owner_uid=2 has no user entries
        assert_eq!(
            0,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(1), false, false, Some(2))
                .await
        );
        assert_eq!(
            0,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(-4), false, false, Some(2))
                .await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_category_different_owner
#[tokio::test]
async fn test_get_counters_category_different_owner() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // Category 1 has no entries for owner_uid=2
        assert_eq!(
            0,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(1), true, false, Some(2))
                .await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// ── Cross-feed totals ───────────────────────────────────────────────────────

// PHP: test_get_counters_all_total
#[tokio::test]
async fn test_get_counters_all_total() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // FEED_ALL for uid=1 should include all 11 articles
        assert_eq!(
            11,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(-4), false, false, None).await
        );

        // Unread-only should be 8
        assert_eq!(
            8,
            counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(-4), false, true, None).await
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_get_counters_sum_per_feed
#[tokio::test]
async fn test_get_counters_sum_per_feed() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        // Sum of individual feed counts should equal FEED_ALL total
        let mut total = 0;
        for i in 1..=4i32 {
            total +=
                counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(i), false, false, None)
                    .await;
        }
        assert_eq!(11, total);

        // Unread sum
        let mut unread_total = 0;
        for i in 1..=4i32 {
            unread_total +=
                counters::get_counters(&db, SESSION_UID, FeedOrTag::Feed(i), false, true, None)
                    .await;
        }
        assert_eq!(8, unread_total);
        Ok(())
    })
    .await
    .unwrap();
}

// ── Counters::get_conditional with feed_ids ────────────────────────────────

// PHP: test_counters_get_feeds_returns_array
#[tokio::test]
async fn test_counters_get_feeds_returns_array() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let result = counters::get_conditional(
            &db,
            SESSION_UID,
            Some(&[1, 2]),
            None,
            std::path::Path::new(ICON_DIR),
        )
        .await;
        assert!(!result.is_empty());
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_counters_get_feeds_contains_requested_feeds
#[tokio::test]
async fn test_counters_get_feeds_contains_requested_feeds() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let result = counters::get_conditional(
            &db,
            SESSION_UID,
            Some(&[1, 2]),
            None,
            std::path::Path::new(ICON_DIR),
        )
        .await;

        // Filter to only feed entries (see is_feed_entry for the PHP condition)
        let feed_entries: Vec<&Value> = result.iter().filter(|v| is_feed_entry(v)).collect();
        assert_eq!(
            2,
            feed_entries.len(),
            "Should contain exactly feeds 1 and 2"
        );

        // Build lookup by id
        let by_id: std::collections::HashMap<i64, &serde_json::Map<String, Value>> = feed_entries
            .iter()
            .map(|v| {
                let m = v.as_object().unwrap();
                (m.get("id").and_then(Value::as_i64).unwrap(), m)
            })
            .collect();

        // Feed 1 (Hacker News): 2 unread, 1 marked
        let f1 = by_id[&1];
        assert_eq!(1, f1.get("id").and_then(Value::as_i64).unwrap());
        assert_eq!(
            2,
            f1.get("counter").and_then(Value::as_i64).unwrap(),
            "Feed 1 should have 2 unread"
        );
        assert_eq!(
            1,
            f1.get("markedcounter").and_then(Value::as_i64).unwrap(),
            "Feed 1 should have 1 starred"
        );
        assert_eq!(
            0,
            f1.get("publishedcounter").and_then(Value::as_i64).unwrap()
        );
        assert!(f1.get("error").is_some());
        assert!(f1.get("updated").is_some());

        // Feed 2 (The Register): 3 unread, 0 marked
        let f2 = by_id[&2];
        assert_eq!(
            3,
            f2.get("counter").and_then(Value::as_i64).unwrap(),
            "Feed 2 should have 3 unread"
        );
        assert_eq!(0, f2.get("markedcounter").and_then(Value::as_i64).unwrap());
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_counters_get_feeds_empty_array
#[tokio::test]
async fn test_counters_get_feeds_empty_array() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let result = counters::get_conditional(
            &db,
            SESSION_UID,
            Some(&[]),
            None,
            std::path::Path::new(ICON_DIR),
        )
        .await;

        let feed_entries: Vec<&Value> = result
            .iter()
            .filter(|v| {
                v.as_object()
                    .and_then(|m| m.get("id"))
                    .and_then(Value::as_i64)
                    .is_some_and(|id| id > 0)
            })
            .collect();
        assert!(
            feed_entries.is_empty(),
            "Empty feed_ids should yield no feed entries"
        );
        Ok(())
    })
    .await
    .unwrap();
}

// ── Rust-only regression: `get_cats` with a filtered cat list ──────────────
//
// The PHP suite never exercises the `Some(ids)` branch of
// `Counters::get_cats`: its `get_conditional` cases pass either an empty
// `feed_ids` (which skips the cat query entirely) or assert only on the feed
// entries, and `get_all` uses the static unfiltered cat query. That branch
// builds `fc.id IN ($2..$n+1)` plus a trailing `${n+2}` at runtime, and
// `get_cats` swallows query errors (`unwrap_or_default()`), so a malformed
// placeholder (the `${}$` bug fixed in July 2026) silently dropped every
// category row without failing any test. This pins the branch directly:
// feeds [1, 2] → `cats_of` → [Technology(1)] → the dynamic query must return
// exactly the Technology and uncategorized rows, with the correct counters.
//
// Seed fixtures: Technology (cat 1) holds feeds 1-3 → 6 unread (articles
// 1,2,4,5,6,7), 2 marked (3, 8), 0 published, no child cats; no seeded feed
// lacks a category; Science & Nature (cat 2) holds none of feeds 1-2.
#[tokio::test]
async fn test_counters_get_conditional_feed_ids_category_rows() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let result = counters::get_conditional(
            &db,
            SESSION_UID,
            Some(&[1, 2]),
            None,
            std::path::Path::new(ICON_DIR),
        )
        .await;

        let cat_entries: Vec<&Value> = result
            .iter()
            .filter(|v| {
                v.as_object()
                    .and_then(|m| m.get("kind"))
                    .is_some_and(|k| k.as_str() == Some("cat"))
            })
            .collect();

        let by_id: std::collections::HashMap<i64, &Value> = cat_entries
            .iter()
            .map(|v| {
                let m = v.as_object().unwrap();
                (m.get("id").and_then(Value::as_i64).unwrap(), *v)
            })
            .collect();

        // Exactly the Labels entry, Technology, and uncategorized.
        assert_eq!(
            3,
            cat_entries.len(),
            "expected labels + Technology + uncategorized, got: {cat_entries:?}"
        );
        assert!(
            by_id.contains_key(&(ttrss::cats::CAT_LABELS as i64)),
            "Labels category entry missing: {result:?}"
        );

        // Technology (cat 1) holds feeds 1-3: 6 unread, 2 marked, 0 published.
        let tech = by_id[&1];
        assert_eq!(
            6,
            tech.get("counter").and_then(Value::as_i64).unwrap(),
            "Technology unread: {tech:?}"
        );
        assert_eq!(
            2,
            tech.get("markedcounter").and_then(Value::as_i64).unwrap(),
            "Technology marked: {tech:?}"
        );
        assert_eq!(
            0,
            tech.get("publishedcounter")
                .and_then(Value::as_i64)
                .unwrap(),
            "Technology published: {tech:?}"
        );

        // Uncategorized: no seeded feed lacks a category.
        assert_eq!(
            0,
            by_id[&0].get("counter").and_then(Value::as_i64).unwrap(),
            "uncategorized: {:?}",
            by_id[&0]
        );

        // Science & Nature (cat 2) holds none of the requested feeds → absent.
        assert!(
            !by_id.contains_key(&2),
            "cat 2 must not appear for feeds [1, 2]: {cat_entries:?}"
        );
        Ok(())
    })
    .await
    .unwrap();
}
// ── Counters::get_all() ─────────────────────────────────────────────────────

// PHP: test_counters_get_all_returns_array
#[tokio::test]
async fn test_counters_get_all_returns_array() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let result = counters::get_all(&db, SESSION_UID, std::path::Path::new(ICON_DIR)).await;
        assert!(!result.is_empty());
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_counters_get_all_contains_global_unread
#[tokio::test]
async fn test_counters_get_all_contains_global_unread() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let result = counters::get_all(&db, SESSION_UID, std::path::Path::new(ICON_DIR)).await;

        let global: Vec<&Value> = result
            .iter()
            .filter(|v| {
                v.as_object()
                    .and_then(|m| m.get("id"))
                    .is_some_and(|id| id.as_str() == Some("global-unread"))
            })
            .collect();
        assert_eq!(1, global.len());
        let m = global[0].as_object().unwrap();
        assert!(m.get("counter").and_then(Value::as_i64).unwrap() >= 0);
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_counters_get_all_contains_virtual_feeds
#[tokio::test]
async fn test_counters_get_all_contains_virtual_feeds() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let result = counters::get_all(&db, SESSION_UID, std::path::Path::new(ICON_DIR)).await;

        // Feeds::{FEED_ARCHIVED, FEED_STARRED, FEED_PUBLISHED, FEED_FRESH, FEED_ALL}
        let virtual_ids = [0, -1, -2, -3, -4];
        let virtual_entries: Vec<&Value> = result
            .iter()
            .filter(|v| {
                v.as_object()
                    .and_then(|m| m.get("id"))
                    .and_then(Value::as_i64)
                    .is_some_and(|id| virtual_ids.contains(&id))
            })
            .collect();
        assert!(
            virtual_entries.len() >= 5,
            "Should contain at least 5 virtual feed entries"
        );

        for entry in &virtual_entries {
            assert!(entry.as_object().unwrap().get("counter").is_some());
        }
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_counters_get_all_contains_category_entries
#[tokio::test]
async fn test_counters_get_all_contains_category_entries() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let result = counters::get_all(&db, SESSION_UID, std::path::Path::new(ICON_DIR)).await;

        let cat_entries: Vec<&Value> = result
            .iter()
            .filter(|v| {
                v.as_object()
                    .and_then(|m| m.get("kind"))
                    .is_some_and(|k| k.as_str() == Some("cat"))
            })
            .collect();
        // At least the Labels category + the 2 seed categories
        assert!(!cat_entries.is_empty());
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_counters_get_all_contains_label_entries
#[tokio::test]
async fn test_counters_get_all_contains_label_entries() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let result = counters::get_all(&db, SESSION_UID, std::path::Path::new(ICON_DIR)).await;

        let label_entries: Vec<&Value> = result.iter().filter(|v| is_label_entry(v)).collect();
        // Seed data has 2 labels (test-label-1, test-label-2)
        assert_eq!(2, label_entries.len(), "Should contain seed label entries");
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_counters_get_all_matches_individual_counters
#[tokio::test]
async fn test_counters_get_all_matches_individual_counters() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let pool = db.pool();

        // archive everything in feed 3 (7 is unread, 8 is read and starred), leaving it without articles
        sqlx::query("UPDATE ttrss_user_entries SET feed_id = NULL WHERE ref_id IN (7, 8)")
            .execute(pool)
            .await?;
        sqlx::query("UPDATE ttrss_user_entries SET marked = true WHERE ref_id = 1")
            .execute(pool)
            .await?;
        sqlx::query("UPDATE ttrss_user_entries SET published = true WHERE ref_id IN (3, 4)")
            .execute(pool)
            .await?;

        let all = counters::get_all(&db, SESSION_UID, std::path::Path::new(ICON_DIR)).await;
        let by_id = |target: Value| {
            all.iter()
                .find(|e| e.get("kind").is_none() && e.get("id") == Some(&target))
                .cloned()
                .unwrap_or_else(|| panic!("missing entry for id {target}"))
        };

        assert_eq!(8, by_id(serde_json::json!("global-unread"))["counter"]);

        let expected = [
            //              (id, unread, total)
            (FEED_ARCHIVED, 1i64, 2i64),
            (FEED_STARRED, 1, 4),
            (FEED_PUBLISHED, 1, 2),
            (FEED_ALL, 8, 0),
        ];
        for (id, unread, total) in expected {
            let entry = by_id(serde_json::json!(id));
            assert_eq!(unread, entry["counter"], "unread of feed {id}");
            assert_eq!(total, entry["auxcounter"], "total of feed {id}");
        }

        let feeds_of = |list: &[Value]| -> std::collections::BTreeMap<i64, Value> {
            list.iter()
                .filter(|e| e.get("ts").is_some())
                .map(|e| (e["id"].as_i64().unwrap(), e.clone()))
                .collect()
        };

        let feeds = feeds_of(&all);
        let feed_ids: Vec<i64> = feeds.keys().copied().collect();
        assert_eq!(vec![1, 2, 4], feed_ids);

        for (id, feed) in &feeds {
            assert_eq!(
                counters::get_counters(
                    &db,
                    SESSION_UID,
                    FeedOrTag::Feed(*id as i32),
                    false,
                    true,
                    None
                )
                .await,
                feed["counter"].as_i64().unwrap(),
                "unread of feed {id}"
            );
        }

        let cond = counters::get_conditional(
            &db,
            SESSION_UID,
            Some(&[1, 2, 3, 4]),
            None,
            std::path::Path::new(ICON_DIR),
        )
        .await;
        assert_eq!(feeds_of(&cond), feeds);
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_counters_get_conditional_only_limits_feeds_categories_and_labels
#[tokio::test]
async fn test_counters_get_conditional_only_limits_feeds_categories_and_labels() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let all = counters::get_all(&db, SESSION_UID, std::path::Path::new(ICON_DIR)).await;
        let result = counters::get_conditional(
            &db,
            SESSION_UID,
            Some(&[4]),
            Some(&[1]),
            std::path::Path::new(ICON_DIR),
        )
        .await;

        // everything returned is the same as in get_all()
        for entry in &result {
            assert!(
                all.contains(entry),
                "conditional entry not in get_all(): {entry}"
            );
        }

        let id_str = |v: &Value| -> String {
            match v.get("id") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => panic!("entry without id: {v}"),
            }
        };
        let mut non_kind: Vec<String> = result
            .iter()
            .filter(|e| e.get("kind").is_none())
            .map(id_str)
            .collect();
        non_kind.sort();
        let mut expected_non_kind: Vec<String> = [
            "global-unread".to_string(),
            "subscribed-feeds".to_string(),
            FEED_ARCHIVED.to_string(),
            FEED_STARRED.to_string(),
            FEED_PUBLISHED.to_string(),
            FEED_FRESH.to_string(),
            FEED_ALL.to_string(),
            label_to_feed_id(1).to_string(),
            "4".to_string(),
        ]
        .into_iter()
        .collect();
        expected_non_kind.sort();
        assert_eq!(expected_non_kind, non_kind);

        // feed 4 is in category 2, labels and uncategorized (0) are always included
        let mut kind_ids: Vec<i64> = result
            .iter()
            .filter(|e| e.get("kind").is_some())
            .map(|e| e["id"].as_i64().unwrap())
            .collect();
        kind_ids.sort();
        assert_eq!(vec![ttrss::cats::CAT_LABELS as i64, 0, 2], kind_ids);
        Ok(())
    })
    .await
    .unwrap();
}

// ── Counters::get_labels() ──────────────────────────────────────────────────

// PHP: test_counters_get_labels_returns_array
#[tokio::test]
async fn test_counters_get_labels_returns_array() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let result = counters::get_labels(&db, SESSION_UID, None).await;
        assert!(!result.is_empty());
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_counters_get_labels_with_ids
#[tokio::test]
async fn test_counters_get_labels_with_ids() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let label_ids = seed_label_ids(&db).await;
        assert!(!label_ids.is_empty());

        let result = counters::get_labels(&db, SESSION_UID, Some(&label_ids)).await;
        assert_eq!(
            label_ids.len(),
            result.len(),
            "Should return entries for the requested labels"
        );

        for entry in &result {
            let m = entry.as_object().unwrap();
            assert!(m.get("id").is_some());
            assert!(m.get("counter").is_some());
            assert!(m.get("auxcounter").is_some());
            assert!(m.get("description").is_some());
        }
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_counters_get_labels_empty_array
#[tokio::test]
async fn test_counters_get_labels_empty_array() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let result = counters::get_labels(&db, SESSION_UID, Some(&[])).await;
        assert!(result.is_empty());
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_counters_get_labels_nonexistent_ids
#[tokio::test]
async fn test_counters_get_labels_nonexistent_ids() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let result = counters::get_labels(&db, SESSION_UID, Some(&[99999, 99998])).await;
        assert!(result.is_empty());
        Ok(())
    })
    .await
    .unwrap();
}

// ── Counters::get_conditional with label_ids ────────────────────────────────

// PHP: test_counters_get_conditional_with_label_ids
#[tokio::test]
async fn test_counters_get_conditional_with_label_ids() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let label_ids = seed_label_ids(&db).await;
        assert!(!label_ids.is_empty());

        let result = counters::get_conditional(
            &db,
            SESSION_UID,
            None,
            Some(&label_ids),
            std::path::Path::new(ICON_DIR),
        )
        .await;

        let label_entries: Vec<&Value> = result.iter().filter(|v| is_label_entry(v)).collect();
        assert_eq!(label_ids.len(), label_entries.len());
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_counters_get_conditional_with_both_feed_and_label_ids
#[tokio::test]
async fn test_counters_get_conditional_with_both_feed_and_label_ids() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let label_ids = seed_label_ids(&db).await;

        let result = counters::get_conditional(
            &db,
            SESSION_UID,
            Some(&[1, 2]),
            Some(&label_ids),
            std::path::Path::new(ICON_DIR),
        )
        .await;

        let feed_entries: Vec<&Value> = result.iter().filter(|v| is_feed_entry(v)).collect();
        let label_entries: Vec<&Value> = result.iter().filter(|v| is_label_entry(v)).collect();

        assert!(
            feed_entries.len() >= 2,
            "Should contain at least 2 requested feed entries"
        );
        assert_eq!(
            label_ids.len(),
            label_entries.len(),
            "Should contain label entries"
        );
        Ok(())
    })
    .await
    .unwrap();
}

// ── get_all_counters handler (RPC glue) ─────────────────────────────────────
//
// Rust-only: the PHP suite has no handler-level test for
// `RPC::getAllCounters` (its tests cover the `Counters::*` methods above).
// These pin the handler glue rewritten with the July 2026 `feed_ids[]` fix:
// the `feed_id_count`/`label_id_count` == -1 → null ("return all counters")
// contract, the `DISABLE_CONDITIONAL_COUNTERS` pref gate (PHP: `is_array
// ($feed_ids) && !Prefs::get(...)` → `Counters::get_all()`), the `seq` echo
// (`(int)` cast from string or numeric), and the label-subset wiring on the
// conditional path (`get_conditional($feed_ids, $label_ids)`).

/// The feed-entry ids in a counters response, sorted.
fn feed_ids_in(counters: &[Value]) -> Vec<i64> {
    let mut ids: Vec<i64> = counters
        .iter()
        .filter(|v| is_feed_entry(v))
        .map(|v| v["id"].as_i64().unwrap())
        .collect();
    ids.sort_unstable();
    ids
}

/// The `kind: "cat"` entries in a counters response.
fn cat_entries(counters: &[Value]) -> Vec<&Value> {
    counters
        .iter()
        .filter(|v| {
            v.as_object()
                .and_then(|m| m.get("kind"))
                .is_some_and(|k| k.as_str() == Some("cat"))
        })
        .collect()
}

// Rust-only: `feed_ids[]` (string values, as the form parser produces) +
// `feed_id_count` → the conditional path: only the requested feeds, their
// category rows (Technology + uncategorized + Labels), all label entries
// (no `label_ids` param → PHP `get_labels(null)` = all labels), and the
// string `seq` echoed as an int.
#[tokio::test]
async fn test_get_all_counters_handler_feed_ids_array() {
    with_test_db(|url| async move {
        let (state, sess) = setup_state(&url).await;
        let extra = common::params![
            ("seq", json!("7")),
            ("feed_id_count", json!(2)),
            ("feed_ids", json!(["1", "2"])),
        ];
        let v = counters::get_all_counters(&state, &sess, &extra).await;

        assert_eq!(v["seq"], json!(7), "seq: (int) cast of the string '7'");
        let c = v["counters"].as_array().expect("counters array");

        assert_eq!(vec![1, 2], feed_ids_in(c), "only the requested feeds");
        let f1 = c.iter().find(|v| v["id"] == json!(1)).unwrap();
        assert_eq!(f1["counter"], json!(2), "feed 1 unread");
        assert_eq!(f1["markedcounter"], json!(1), "feed 1 marked");
        let f2 = c.iter().find(|v| v["id"] == json!(2)).unwrap();
        assert_eq!(f2["counter"], json!(3), "feed 2 unread");

        // Categories of feeds 1-2: Labels + Technology (feeds 1-3: 6 unread) +
        // uncategorized (0) — not Science & Nature (feed 4).
        let cats = cat_entries(c);
        let mut cat_ids: Vec<i32> = cats
            .iter()
            .map(|v| v["id"].as_i64().unwrap() as i32)
            .collect();
        cat_ids.sort_unstable();
        assert_eq!(
            vec![ttrss::cats::CAT_LABELS, 0, 1],
            cat_ids,
            "cat entries: {cats:?}"
        );

        // No label_ids param → PHP `get_labels(null)` → all seeded labels.
        let labels: Vec<&Value> = c.iter().filter(|v| is_label_entry(v)).collect();
        assert_eq!(2, labels.len(), "all seeded labels: {c:?}");
        Ok(())
    })
    .await
    .unwrap();
}

// Rust-only: absent `*_id_count` params → -1 → null → `Counters::get_all()`
// — every feed, every category, numeric `seq` echoed as-is.
#[tokio::test]
async fn test_get_all_counters_handler_no_counts_returns_all() {
    with_test_db(|url| async move {
        let (state, sess) = setup_state(&url).await;
        let extra = common::params![("seq", json!(3))];
        let v = counters::get_all_counters(&state, &sess, &extra).await;

        assert_eq!(v["seq"], json!(3));
        let c = v["counters"].as_array().expect("counters array");
        assert_eq!(vec![1, 2, 3, 4], feed_ids_in(c), "all seeded feeds");
        let mut cat_ids: Vec<i32> = cat_entries(c)
            .iter()
            .map(|v| v["id"].as_i64().unwrap() as i32)
            .collect();
        cat_ids.sort_unstable();
        assert_eq!(
            vec![ttrss::cats::CAT_LABELS, 0, 1, 2],
            cat_ids,
            "all categories + uncategorized + labels"
        );
        Ok(())
    })
    .await
    .unwrap();
}

// Rust-only: an explicit `feed_id_count: -1` overrides the supplied `feed_ids`
// (PHP: `$feed_id_count == -1 ? null : _param_to_int_array(...)`).
#[tokio::test]
async fn test_get_all_counters_handler_feed_id_count_minus_one() {
    with_test_db(|url| async move {
        let (state, sess) = setup_state(&url).await;
        let extra = common::params![
            ("feed_id_count", json!(-1)),
            ("feed_ids", json!(["1", "2"]))
        ];
        let v = counters::get_all_counters(&state, &sess, &extra).await;

        let c = v["counters"].as_array().expect("counters array");
        assert_eq!(
            vec![1, 2, 3, 4],
            feed_ids_in(c),
            "count -1 → null → all feeds"
        );
        Ok(())
    })
    .await
    .unwrap();
}

// Rust-only: `DISABLE_CONDITIONAL_COUNTERS` → `Counters::get_all()` even when
// feed ids were supplied (PHP: `is_array($feed_ids) && !Prefs::get(...)`).
#[tokio::test]
async fn test_get_all_counters_handler_disable_conditional() {
    with_test_db(|url| async move {
        let (state, sess) = setup_state(&url).await;
        sqlx::query(
            "INSERT INTO ttrss_user_prefs2 (owner_uid, pref_name, profile, value)
         VALUES (1, 'DISABLE_CONDITIONAL_COUNTERS', NULL, '1')",
        )
        .execute(state.db.pool())
        .await
        .expect("set DISABLE_CONDITIONAL_COUNTERS");

        let extra = common::params![("feed_id_count", json!(2)), ("feed_ids", json!(["1", "2"]))];
        let v = counters::get_all_counters(&state, &sess, &extra).await;

        let c = v["counters"].as_array().expect("counters array");
        assert_eq!(
            vec![1, 2, 3, 4],
            feed_ids_in(c),
            "pref gate → get_all() ignores the feed filter"
        );
        let mut cat_ids: Vec<i32> = cat_entries(c)
            .iter()
            .map(|v| v["id"].as_i64().unwrap() as i32)
            .collect();
        cat_ids.sort_unstable();
        assert_eq!(
            vec![ttrss::cats::CAT_LABELS, 0, 1, 2],
            cat_ids,
            "get_all() → all categories"
        );
        Ok(())
    })
    .await
    .unwrap();
}

// Rust-only: `label_ids` on the conditional path → only the requested label
// entries (PHP `get_conditional($feed_ids, $label_ids)` → `get_labels($label_ids)`).
#[tokio::test]
async fn test_get_all_counters_handler_label_ids_subset() {
    with_test_db(|url| async move {
        let (state, sess) = setup_state(&url).await;
        let extra = common::params![
            ("feed_id_count", json!(2)),
            ("feed_ids", json!(["1", "2"])),
            ("label_id_count", json!(1)),
            ("label_ids", json!("1")),
        ];
        let v = counters::get_all_counters(&state, &sess, &extra).await;

        let c = v["counters"].as_array().expect("counters array");
        let labels: Vec<&Value> = c.iter().filter(|v| is_label_entry(v)).collect();
        assert_eq!(1, labels.len(), "only the requested label: {c:?}");
        assert_eq!(
            ttrss::labels::label_to_feed_id(1),
            labels[0]["id"].as_i64().unwrap() as i32
        );
        Ok(())
    })
    .await
    .unwrap();
}

/// `#477`: the periodic full counters poll (no feed ids) piggybacks the
/// runtime info, so the main UI needs no separate `getruntimeinfo` request;
/// a feed-scoped poll omits it.
#[tokio::test]
async fn test_all_counters_piggybacks_runtime_info_on_full_poll_only() {
    with_test_db(|url| async move {
        let db = setup(&url).await;
        let state = AppState::new(common::test_config(), db);
        let mut data = Session::new();
        data.set("uid", PValue::Int(1));
        data.set(
            "pwd_hash",
            PValue::Bytes(common::ADMIN_PWD_HASH.as_bytes().to_vec()),
        );
        data.set("access_level", PValue::Int(10));
        let sess = Sess::new("test-sid".to_string());
        sess.replace("test-sid".to_string(), data);

        // Full poll (no feed ids) → `runtime-info` present.
        let full = counters::get_all_counters(&state, &sess, &Map::new()).await;
        assert!(full.get("counters").is_some());
        let ri = full
            .get("runtime-info")
            .expect("full poll must carry runtime-info");
        assert!(ri.get("num_feeds").is_some());
        assert!(ri.get("max_feed_id").is_some());

        // Feed-scoped poll → no `runtime-info`.
        let extra = common::params![("feed_id_count", json!(1)), ("feed_ids", json!([1]))];
        let scoped = counters::get_all_counters(&state, &sess, &extra).await;
        assert!(scoped.get("counters").is_some());
        assert!(
            scoped.get("runtime-info").is_none(),
            "feed-scoped poll must omit runtime-info"
        );
        Ok(())
    })
    .await
    .unwrap();
}

// ──────────────────────────────────────────────────────────────────────
// FeedsNestedCategoriesIntegrationTest (94dae0b): nested category trees.
// ──────────────────────────────────────────────────────────────────────

/// PHP `setUp()`: nested tree on top of seed.sql — 1 Technology (feeds 1, 2),
/// 10 Hardware (feed 3) under 1, 11 Research (feed 4) under 10, 12 Empty
/// under 11; ref 7 published.
async fn nested_tree_setup(db: &Db) {
    sqlx::query(
        "INSERT INTO ttrss_feed_categories (id, owner_uid, title, parent_cat) VALUES
            (10, 1, 'Hardware', 1),
            (11, 1, 'Research', 10),
            (12, 1, 'Empty', 11)",
    )
    .execute(db.pool())
    .await
    .expect("nested cats");
    sqlx::query("UPDATE ttrss_feeds SET cat_id = 10 WHERE id = 3")
        .execute(db.pool())
        .await
        .expect("feed 3 -> 10");
    sqlx::query("UPDATE ttrss_feeds SET cat_id = 11 WHERE id = 4")
        .execute(db.pool())
        .await
        .expect("feed 4 -> 11");
    sqlx::query("UPDATE ttrss_user_entries SET published = true WHERE ref_id = 7")
        .execute(db.pool())
        .await
        .expect("ref 7 published");
}

/// PHP `cat_counters()`: category entries keyed by id.
fn cat_counters(entries: Vec<Value>) -> std::collections::HashMap<i64, Value> {
    let mut rv = std::collections::HashMap::new();
    for e in entries {
        if e.get("kind").and_then(Value::as_str) == Some("cat")
            && let Some(id) = e.get("id").and_then(Value::as_i64)
        {
            rv.insert(id, e);
        }
    }
    rv
}

#[tokio::test]
async fn test_get_child_cats_returns_all_descendants() {
    with_test_db(|url| async move {
        let common::TestEnv { state, .. } = common::TestEnv::uid(&url, 1).build().await;
        nested_tree_setup(&state.db).await;
        let pool = state.db.pool();
        let mut cats = counters::child_cats(pool, 1, 1).await;
        cats.sort_unstable();
        assert_eq!(cats, vec![10, 11, 12]);
        assert_eq!(counters::child_cats(pool, 1, 11).await, vec![12]);
        assert!(counters::child_cats(pool, 1, 12).await.is_empty());
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_get_child_cats_other_owner() {
    with_test_db(|url| async move {
        let common::TestEnv { state, .. } = common::TestEnv::uid(&url, 1).build().await;
        nested_tree_setup(&state.db).await;
        assert!(counters::child_cats(state.db.pool(), 2, 1).await.is_empty());
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_get_cat_children_unread() {
    with_test_db(|url| async move {
        let common::TestEnv { state, .. } = common::TestEnv::uid(&url, 1).build().await;
        nested_tree_setup(&state.db).await;
        let pool = state.db.pool();
        assert_eq!(counters::cat_children_unread(pool, 1, 1).await, 3);
        assert_eq!(counters::cat_children_unread(pool, 1, 10).await, 2);
        assert_eq!(counters::cat_children_unread(pool, 1, 11).await, 0);
        assert_eq!(counters::cat_children_unread(pool, 1, 2).await, 0);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_counters_get_all_sums_descendants() {
    with_test_db(|url| async move {
        let common::TestEnv { state, .. } = common::TestEnv::uid(&url, 1).build().await;
        nested_tree_setup(&state.db).await;
        let cats =
            cat_counters(counters::get_all(&state.db, 1, std::path::Path::new(ICON_DIR)).await);
        for (id, (unread, marked, published)) in [
            (0, (0, 0, 0)),
            (1, (8, 3, 1)),
            (2, (0, 0, 0)),
            (10, (3, 2, 1)),
            (11, (2, 1, 0)),
            (12, (0, 0, 0)),
        ] {
            let e = cats.get(&id).unwrap_or_else(|| panic!("category {id}"));
            assert_eq!(e["counter"].as_i64().unwrap(), unread, "unread of {id}");
            assert_eq!(
                e["markedcounter"].as_i64().unwrap(),
                marked,
                "marked of {id}"
            );
            assert_eq!(
                e["publishedcounter"].as_i64().unwrap(),
                published,
                "published of {id}"
            );
        }
        assert!(cats.contains_key(&-2), "Labels category present");
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_counters_get_conditional_includes_ancestors_with_totals() {
    with_test_db(|url| async move {
        let common::TestEnv { state, .. } = common::TestEnv::uid(&url, 1).build().await;
        nested_tree_setup(&state.db).await;
        let raw = counters::get_conditional(
            &state.db,
            1,
            Some(&[4]),
            None,
            std::path::Path::new(ICON_DIR),
        )
        .await;
        let cats = cat_counters(raw);
        assert_eq!(cats[&1]["counter"].as_i64().unwrap(), 8);
        assert_eq!(cats[&10]["counter"].as_i64().unwrap(), 3);
        assert_eq!(cats[&11]["counter"].as_i64().unwrap(), 2);
        assert!(!cats.contains_key(&2));
        assert!(!cats.contains_key(&12));
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_counters_uncategorized() {
    with_test_db(|url| async move {
        let common::TestEnv { state, .. } = common::TestEnv::uid(&url, 1).build().await;
        nested_tree_setup(&state.db).await;
        sqlx::query("UPDATE ttrss_feeds SET cat_id = NULL WHERE id = 1")
            .execute(state.db.pool())
            .await
            .expect("uncategorize feed 1");
        let cats =
            cat_counters(counters::get_all(&state.db, 1, std::path::Path::new(ICON_DIR)).await);
        assert_eq!(cats[&0]["counter"].as_i64().unwrap(), 2);
        assert_eq!(cats[&0]["markedcounter"].as_i64().unwrap(), 1);
        assert_eq!(cats[&1]["counter"].as_i64().unwrap(), 6);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_category_cycle_terminates() {
    with_test_db(|url| async move {
        let common::TestEnv { state, .. } = common::TestEnv::uid(&url, 1).build().await;
        nested_tree_setup(&state.db).await;
        sqlx::query("UPDATE ttrss_feed_categories SET parent_cat = 11 WHERE id = 1")
            .execute(state.db.pool())
            .await
            .expect("cycle 1 -> 10 -> 11 -> 1");
        let mut cats = counters::child_cats(state.db.pool(), 1, 10).await;
        cats.sort_unstable();
        assert_eq!(cats, vec![1, 10, 11, 12]);
        let cats =
            cat_counters(counters::get_all(&state.db, 1, std::path::Path::new(ICON_DIR)).await);
        for id in [1, 10, 11, 12] {
            assert!(cats.contains_key(&id), "category {id}");
        }
        assert!(counters::cat_children_unread(state.db.pool(), 1, 10).await > 0);
        let cats = cat_counters(
            counters::get_conditional(
                &state.db,
                1,
                Some(&[3]),
                None,
                std::path::Path::new(ICON_DIR),
            )
            .await,
        );
        for id in [1, 10, 11] {
            assert!(cats.contains_key(&id), "category {id}");
        }
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_cats_of_multiple_feeds() {
    with_test_db(|url| async move {
        let common::TestEnv { state, .. } = common::TestEnv::uid(&url, 1).build().await;
        nested_tree_setup(&state.db).await;
        sqlx::query("UPDATE ttrss_feeds SET cat_id = NULL WHERE id = 2")
            .execute(state.db.pool())
            .await
            .expect("feed 2 uncategorized");
        let mut cats = counters::cats_of(state.db.pool(), 1, &[1, 2, 4], false).await;
        cats.sort_unstable();
        assert_eq!(cats, vec![0, 1, 11]);
        // 1 is both a feed's own category and an ancestor of 11: returned once.
        let mut cats = counters::cats_of(state.db.pool(), 1, &[1, 2, 4], true).await;
        cats.sort_unstable();
        assert_eq!(cats, vec![0, 1, 10, 11]);
        assert!(
            counters::cats_of(state.db.pool(), 2, &[1, 2, 4], true)
                .await
                .is_empty()
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_counters_get_conditional_multiple_categories() {
    with_test_db(|url| async move {
        let common::TestEnv { state, .. } = common::TestEnv::uid(&url, 1).build().await;
        nested_tree_setup(&state.db).await;
        sqlx::query("UPDATE ttrss_feeds SET cat_id = 2 WHERE id = 1")
            .execute(state.db.pool())
            .await
            .expect("feed 1 -> cat 2");
        let cats = cat_counters(
            counters::get_conditional(
                &state.db,
                1,
                Some(&[1, 4]),
                None,
                std::path::Path::new(ICON_DIR),
            )
            .await,
        );
        assert_eq!(cats[&2]["counter"].as_i64().unwrap(), 2);
        assert_eq!(cats[&11]["counter"].as_i64().unwrap(), 2);
        assert_eq!(cats[&10]["counter"].as_i64().unwrap(), 3);
        assert_eq!(cats[&1]["counter"].as_i64().unwrap(), 6);
        assert!(!cats.contains_key(&12));
        Ok(())
    })
    .await
    .unwrap();
}
