//! DB tests for the `Pref_Feeds` write surface (M4: feed CRUD) — `editSave` /
//! `batchEditSave` (both `editsaveops`), `remove` (per-id `remove_feed`), and
//! the category add/rename/remove trio.
//!
//! Rust-only: the frozen PHP suite has no `Pref_Feeds` configuration tests, so
//! there is no 1:1 parity mapping — these exercise the ported handlers directly
//! on the versioned `schema` + `baseline` + `seed` fixtures: feeds 1-4
//! (categories 1-2), labels 1-2, entries 1-11 for owner 1.

use crate::common;

use serde_json::{Value, json};
use test_db::template::with_test_db;
use ttrss::AppState;
use ttrss::core::db::Db;
use ttrss::core::phpser::Value as PValue;

/// `$_REQUEST` payload as the handler's `extra` map.
/// One feed row: the columns `editsaveops` reads/writes.
struct Feed {
    id: i32,
    title: String,
    cat_id: Option<i32>,
    feed_url: String,
    site_url: String,
    update_interval: i32,
    purge_interval: i32,
    auth_login: String,
    private: bool,
    include_in_digest: bool,
    cache_images: bool,
    hide_images: bool,
    always_display_enclosures: bool,
    mark_unread_on_update: bool,
    feed_language: String,
    auth_pass: String,
    auth_pass_encrypted: bool,
}

async fn feed_row(db: &Db, id: i32) -> Option<Feed> {
    let row = sqlx::query(
        "SELECT id, title, cat_id, feed_url, site_url, update_interval, purge_interval,
                auth_login, private, include_in_digest, cache_images, hide_images,
                always_display_enclosures, mark_unread_on_update, feed_language,
                auth_pass, auth_pass_encrypted
         FROM ttrss_feeds WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(db.pool())
    .await
    .expect("feed row");
    row.map(|f| {
        use sqlx::Row as _;
        Feed {
            id: f.get(0),
            title: f.get(1),
            cat_id: f.get(2),
            feed_url: f.get(3),
            site_url: f.get(4),
            update_interval: f.get(5),
            purge_interval: f.get(6),
            auth_login: f.get(7),
            private: f.get(8),
            include_in_digest: f.get(9),
            cache_images: f.get(10),
            hide_images: f.get(11),
            always_display_enclosures: f.get(12),
            mark_unread_on_update: f.get(13),
            feed_language: f.get(14),
            auth_pass: f.get(15),
            auth_pass_encrypted: f.get(16),
        }
    })
}

async fn cat_count(db: &Db, title: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM ttrss_feed_categories WHERE owner_uid = 1 AND title = $1",
    )
    .bind(title)
    .fetch_one(db.pool())
    .await
    .expect("cat count")
}

/// The `ref_id` set for owner 1, ordered.
async fn ref_ids(db: &Db) -> Vec<i32> {
    let rows: Vec<i32> = sqlx::query_scalar(
        "SELECT ref_id FROM ttrss_user_entries WHERE owner_uid = 1 ORDER BY ref_id",
    )
    .fetch_all(db.pool())
    .await
    .expect("ref ids");
    rows
}

/// `editSave` updates a single feed's columns (owner-scoped).
#[tokio::test]
async fn test_edit_save_single() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        let result = ttrss::feeds::edit_save(
            &state,
            &sess,
            &common::params![
                ("id", json!("1")),
                ("title", json!("HN Renamed")),
                ("feed_url", json!("https://hnrss.org/frontpage")),
                ("site_url", json!("https://news.ycombinator.com/")),
                ("update_interval", json!("45")),
                ("purge_interval", json!("7")),
                ("auth_login", json!("user1")),
                ("private", json!("on")),
                ("cache_images", json!("on")),
                ("feed_language", json!("en")),
                ("cat_id", json!("2")),
            ],
        )
        .await;
        assert!(
            result.is_null(),
            "editSave returns no content, got {result}"
        );

        let f = feed_row(db, 1).await.expect("feed 1");
        assert_eq!(f.title, "HN Renamed");
        assert_eq!(f.site_url, "https://news.ycombinator.com/");
        assert_eq!(f.update_interval, 45);
        assert_eq!(f.purge_interval, 7);
        assert_eq!(f.auth_login, "user1");
        assert!(f.private);
        assert!(f.cache_images);
        assert_eq!(f.feed_language, "en");
        assert_eq!(f.cat_id, Some(2));
        // Untouched columns keep their seed values.
        assert!(!f.hide_images);
        assert!(!f.mark_unread_on_update);
        assert_eq!(f.feed_url, "https://hnrss.org/frontpage");
        Ok(())
    })
    .await
    .unwrap();
}

/// `editSave` with `cat_id = 0` clears the category (`NULL`).
#[tokio::test]
async fn test_edit_save_cat_id_null() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        // Feed 1 is in category 1; clearing it sets `cat_id` to NULL.
        let _ = ttrss::feeds::edit_save(
            &state,
            &sess,
            &common::params![("id", json!("1")), ("cat_id", json!("0"))],
        )
        .await;

        let f = feed_row(db, 1).await.expect("feed 1");
        assert_eq!(f.cat_id, None);
        Ok(())
    })
    .await
    .unwrap();
}

/// `editSave` on a feed the owner does not own is a no-op.
#[tokio::test]
async fn test_edit_save_nonexistent() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        // id 999 does not exist; no error, no row created.
        let _ = ttrss::feeds::edit_save(
            &state,
            &sess,
            &common::params![("id", json!("999")), ("title", json!("Ghost"))],
        )
        .await;
        assert!(feed_row(db, 999).await.is_none());
        // Feed 1 unchanged.
        assert_eq!(feed_row(db, 1).await.expect("feed 1").title, "Hacker News");
        Ok(())
    })
    .await
    .unwrap();
}

/// `batchEditSave` updates the given columns for each feed in `ids`, leaving
/// the rest of the owner's feeds untouched.
#[tokio::test]
async fn test_batch_edit_save() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        let _ = ttrss::feeds::batch_edit_save(
            &state,
            &sess,
            &common::params![
                ("ids", json!([1, 2, 3])),
                ("update_interval", json!("66")),
                ("purge_interval", json!("2")),
                ("private", json!("on")),
                ("hide_images", json!("on")),
            ],
        )
        .await;

        for id in [1i32, 2, 3] {
            let f = feed_row(db, id).await.expect("feed");
            assert_eq!(f.update_interval, 66, "feed {id}");
            assert_eq!(f.purge_interval, 2, "feed {id}");
            assert!(f.private, "feed {id}");
            assert!(f.hide_images, "feed {id}");
        }
        // Feed 4 is not in `ids` — untouched.
        let f4 = feed_row(db, 4).await.expect("feed 4");
        assert_eq!(f4.update_interval, 120);
        assert!(!f4.private);
        assert!(!f4.hide_images);
        Ok(())
    })
    .await
    .unwrap();
}

/// `batchEditSave` with an empty `ids` is a no-op.
#[tokio::test]
async fn test_batch_edit_save_empty_ids() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        let _ = ttrss::feeds::batch_edit_save(
            &state,
            &sess,
            &common::params![("ids", json!([])), ("update_interval", json!("66"))],
        )
        .await;

        for id in [1i32, 2, 3, 4] {
            let before_update = [30i32, 60, 60, 120][(id - 1) as usize];
            assert_eq!(
                feed_row(db, id).await.expect("feed").update_interval,
                before_update
            );
        }
        Ok(())
    })
    .await
    .unwrap();
}

/// `batchEditSave` updates `cat_id` only when `ENABLE_FEED_CATS` is on (the
/// default); with it off the category is left untouched.
#[tokio::test]
async fn test_batch_edit_save_cat_respects_pref() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        // Default `ENABLE_FEED_CATS` is on: the category moves to 2.
        let _ = ttrss::feeds::batch_edit_save(
            &state,
            &sess,
            &common::params![("ids", json!([1])), ("cat_id", json!("2"))],
        )
        .await;
        assert_eq!(feed_row(db, 1).await.expect("feed 1").cat_id, Some(2));

        // Turn the pref off, then a `cat_id` batch update is a no-op.
        sqlx::query(
            "INSERT INTO ttrss_user_prefs2 (owner_uid, pref_name, profile, value) \
         VALUES (1, 'ENABLE_FEED_CATS', NULL, '0')",
        )
        .execute(db.pool())
        .await
        .expect("set pref");
        let _ = ttrss::feeds::batch_edit_save(
            &state,
            &sess,
            &common::params![("ids", json!([1])), ("cat_id", json!("1"))],
        )
        .await;
        assert_eq!(
            feed_row(db, 1).await.expect("feed 1").cat_id,
            Some(2),
            "cat_id should be untouched when the pref is off"
        );
        Ok(())
    })
    .await
    .unwrap();
}

/// `batchEditSave` stores the auth credentials; with no encryption key the
/// password is written verbatim and `auth_pass_encrypted` is cleared.
#[tokio::test]
async fn test_batch_edit_save_auth_pass() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        let _ = ttrss::feeds::batch_edit_save(
            &state,
            &sess,
            &common::params![
                ("ids", json!([1])),
                ("auth_login", json!("user1")),
                ("auth_pass", json!("s3cret")),
                ("include_in_digest", json!("on")),
                ("always_display_enclosures", json!("on")),
            ],
        )
        .await;

        let f = feed_row(db, 1).await.expect("feed 1");
        assert_eq!(f.id, 1);
        assert_eq!(f.auth_login, "user1");
        assert_eq!(f.auth_pass, "s3cret", "no encryption key → verbatim");
        assert!(
            !f.auth_pass_encrypted,
            "batch save clears the encrypted flag"
        );
        assert!(f.include_in_digest);
        assert!(f.always_display_enclosures);
        Ok(())
    })
    .await
    .unwrap();
}

/// `remove` (positive id): the feed row is deleted; the starred entries are
/// preserved with `feed_id = NULL` (archived); the non-starred entries cascade
/// away; the feed's access keys are removed.
#[tokio::test]
async fn test_remove_feed() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        // Seed an access key for feed 3 (removed alongside the feed).
        sqlx::query(
        "INSERT INTO ttrss_access_keys (access_key, feed_id, owner_uid) VALUES ('k-abc', '3', 1)",
    )
    .execute(db.pool())
    .await
    .expect("access key");

        let _ =
            ttrss::feeds::remove_feeds(&state, &sess, &common::params![("ids", json!([3]))]).await;

        // The feed row is gone.
        assert!(feed_row(db, 3).await.is_none());
        // The access key is gone.
        let keys: i64 =
            sqlx::query_scalar("SELECT count(*) FROM ttrss_access_keys WHERE feed_id = '3'")
                .fetch_one(db.pool())
                .await
                .expect("keys");
        assert_eq!(keys, 0);

        // Ref 7 (not starred) cascaded away; ref 8 (starred) survived, feedless.
        let ids = ref_ids(db).await;
        assert!(!ids.contains(&7), "ref 7 should be cascade-deleted");
        assert!(ids.contains(&8), "ref 8 (starred) should survive");
        let feed_id_8: Option<i32> =
            sqlx::query_scalar("SELECT feed_id FROM ttrss_user_entries WHERE ref_id = 8")
                .fetch_one(db.pool())
                .await
                .expect("ref 8 feed_id");
        assert_eq!(feed_id_8, None, "ref 8 feed_id should be NULL");
        // The other feeds' entries are untouched.
        assert!(ids.contains(&1) && ids.contains(&11));
        Ok(())
    })
    .await
    .unwrap();
}

/// Port of the PHP `PrefFeedsIntegrationTest::test_remove_feed_only_removes_icon_for_feed_owner`
/// (GHSA-4885-8vpj-663m): a non-owner's `remove_feed` must not delete the
/// feed's icon cache entry (or the feed itself).
#[tokio::test]
async fn test_remove_feed_only_removes_icon_for_feed_owner() {
    with_test_db(|url| async move {
        let cache = tempfile::tempdir().expect("cache dir");
        let common::TestEnv { state, .. } = common::TestEnv::uid(&url, 1)
            .with_cache_dir(cache.path().to_path_buf())
            .with_self_url()
            .build()
            .await;
        let icon = state.config.feed_icon_dir().join("1");
        std::fs::create_dir_all(icon.parent().unwrap()).unwrap();
        std::fs::write(&icon, "custom icon").unwrap();

        // Non-owner (uid 2): feed and icon survive.
        ttrss::feeds::remove_feed(&state, 1, 2, &state.config.self_url).await;
        assert!(icon.exists(), "non-owner must not remove the icon");
        assert!(feed_row(&state.db, 1).await.is_some());

        // Owner (uid 1): both go.
        ttrss::feeds::remove_feed(&state, 1, 1, &state.config.self_url).await;
        assert!(!icon.exists(), "owner removal drops the icon");
        assert!(feed_row(&state.db, 1).await.is_none());
        Ok(())
    })
    .await
    .unwrap();
}

/// `remove` (negative id) removes the label (and its assignments + cache).
#[tokio::test]
async fn test_remove_label() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        // Assign label 1 to refs 4 and 7.
        sqlx::query("INSERT INTO ttrss_user_labels2 (label_id, article_id) VALUES (1, 4), (1, 7)")
            .execute(db.pool())
            .await
            .expect("label assignments");

        // feed id = `label_to_feed_id(1)` = -1024 - 1 - 1 = -1026.
        let _ =
            ttrss::feeds::remove_feeds(&state, &sess, &common::params![("ids", json!([-1026]))])
                .await;

        let labels: i64 = sqlx::query_scalar("SELECT count(*) FROM ttrss_labels2 WHERE id = 1")
            .fetch_one(db.pool())
            .await
            .expect("labels");
        assert_eq!(labels, 0, "label 1 should be removed");
        let assigned: i64 =
            sqlx::query_scalar("SELECT count(*) FROM ttrss_user_labels2 WHERE label_id = 1")
                .fetch_one(db.pool())
                .await
                .expect("assignments");
        assert_eq!(assigned, 0, "label 1 assignments should be gone");
        Ok(())
    })
    .await
    .unwrap();
}

/// `addCat` creates a category; a second call with the same title is a no-op.
#[tokio::test]
async fn test_add_cat() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        let _ =
            ttrss::feeds::add_cat(&state, &sess, &common::params![("cat", json!("News"))]).await;
        assert_eq!(cat_count(db, "News").await, 1);

        // Duplicate title → not created again.
        let _ =
            ttrss::feeds::add_cat(&state, &sess, &common::params![("cat", json!("News"))]).await;
        assert_eq!(cat_count(db, "News").await, 1);

        // The existing categories are unaffected.
        assert_eq!(cat_count(db, "Technology").await, 1);
        Ok(())
    })
    .await
    .unwrap();
}

/// `renameCat` renames an existing category; a missing id or empty title is a
/// no-op.
#[tokio::test]
async fn test_rename_cat() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        // Rename category 1 (Technology).
        let _ = ttrss::feeds::rename_cat(
            &state,
            &sess,
            &common::params![("id", json!("1")), ("title", json!("Tech"))],
        )
        .await;
        assert_eq!(cat_count(db, "Tech").await, 1);
        assert_eq!(cat_count(db, "Technology").await, 0);

        // Empty title → no-op (rename back then try empty).
        let _ = ttrss::feeds::rename_cat(
            &state,
            &sess,
            &common::params![("id", json!("1")), ("title", json!(""))],
        )
        .await;
        assert_eq!(
            cat_count(db, "Tech").await,
            1,
            "empty title should not rename"
        );

        // Non-existent id → no-op.
        let _ = ttrss::feeds::rename_cat(
            &state,
            &sess,
            &common::params![("id", json!("99")), ("title", json!("Nope"))],
        )
        .await;
        assert_eq!(cat_count(db, "Nope").await, 0);
        Ok(())
    })
    .await
    .unwrap();
}

/// `removeCat` deletes the category; the feeds keep their rows but their
/// `cat_id` is nulled (`ON DELETE SET NULL`).
#[tokio::test]
async fn test_remove_cat() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        // Category 1 contains feeds 1, 2, 3.
        let _ =
            ttrss::feeds::remove_cat(&state, &sess, &common::params![("ids", json!([1]))]).await;

        assert_eq!(cat_count(db, "Technology").await, 0);
        // The feeds survive, now uncategorized.
        for id in [1i32, 2, 3] {
            let f = feed_row(db, id).await.expect("feed");
            assert_eq!(f.cat_id, None, "feed {id} cat_id should be NULL");
        }
        // Category 2 (feed 4) is untouched.
        assert_eq!(feed_row(db, 4).await.expect("feed 4").cat_id, Some(2));
        Ok(())
    })
    .await
    .unwrap();
}

// ============================================================================
// Ordering + access keys + icons (M4: feed CRUD, second increment)
// ============================================================================

/// `(order_id, cat_id)` for a feed.
async fn feed_order_cat(db: &Db, id: i32) -> (i32, Option<i32>) {
    let r = sqlx::query("SELECT order_id, cat_id FROM ttrss_feeds WHERE id = $1")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .expect("feed");
    use sqlx::Row as _;
    (r.get(0), r.get(1))
}

/// `(order_id, parent_cat)` for a category.
async fn cat_order_parent(db: &Db, id: i32) -> (i32, Option<i32>) {
    let r = sqlx::query("SELECT order_id, parent_cat FROM ttrss_feed_categories WHERE id = $1")
        .bind(id)
        .fetch_one(db.pool())
        .await
        .expect("cat");
    use sqlx::Row as _;
    (r.get(0), r.get(1))
}

async fn access_key_count(db: &Db) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM ttrss_access_keys WHERE owner_uid = 1")
        .fetch_one(db.pool())
        .await
        .expect("count")
}

async fn access_key_for(db: &Db, feed_id: &str, is_cat: bool) -> Option<String> {
    sqlx::query_scalar(
        "SELECT access_key FROM ttrss_access_keys \
         WHERE owner_uid = 1 AND feed_id = $1 AND is_cat = $2",
    )
    .bind(feed_id)
    .bind(is_cat)
    .fetch_optional(db.pool())
    .await
    .expect("key")
}

/// `catsortreset` zeroes every category `order_id` for the owner.
#[tokio::test]
async fn test_catsortreset() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        sqlx::query("UPDATE ttrss_feed_categories SET order_id = 5 WHERE id = 1")
            .execute(db.pool())
            .await
            .unwrap();
        sqlx::query("UPDATE ttrss_feed_categories SET order_id = 7 WHERE id = 2")
            .execute(db.pool())
            .await
            .unwrap();

        ttrss::feeds::catsortreset(&state, &sess, &common::params![]).await;

        assert_eq!(cat_order_parent(db, 1).await.0, 0);
        assert_eq!(cat_order_parent(db, 2).await.0, 0);
        Ok(())
    })
    .await
    .unwrap();
}

/// `feedsortreset` zeroes every feed `order_id` for the owner.
#[tokio::test]
async fn test_feedsortreset() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        sqlx::query("UPDATE ttrss_feeds SET order_id = 9 WHERE id = 1")
            .execute(db.pool())
            .await
            .unwrap();

        ttrss::feeds::feedsortreset(&state, &sess, &common::params![]).await;

        for id in [1i32, 2, 3, 4] {
            assert_eq!(feed_order_cat(db, id).await.0, 0);
        }
        Ok(())
    })
    .await
    .unwrap();
}

/// `savefeedorder` reorders feeds within a category and categories at the top
/// level (the dojo `payload` tree).
#[tokio::test]
async fn test_savefeedorder_reorder() {
    with_test_db(|url| async move {
    let common::TestEnv { state, sess, .. } = common::TestEnv::uid(&url, 1).with_self_url().build().await;
    let db = &state.db;

    let payload = json!({
        "items": [
            { "id": "root", "items": [
                { "_reference": "CAT:1" }, { "_reference": "CAT:2" } ] },
            { "id": "CAT:1", "items": [
                { "_reference": "FEED:2" }, { "_reference": "FEED:1" }, { "_reference": "FEED:3" } ] },
            { "id": "CAT:2", "items": [ { "_reference": "FEED:4" } ] }
        ]
    });
    let _ = ttrss::feeds::savefeedorder(
        &state,
        &sess,
        &common::params![("payload", json!(payload.to_string()))],
    )
    .await;

    // Categories: top-level order + (top-level => parent NULL).
    assert_eq!(cat_order_parent(db, 1).await, (1, None));
    assert_eq!(cat_order_parent(db, 2).await, (2, None));
    // Feeds reordered inside CAT:1 (2,1,3) with cat_id kept.
    assert_eq!(feed_order_cat(db, 2).await, (1, Some(1)));
    assert_eq!(feed_order_cat(db, 1).await, (2, Some(1)));
    assert_eq!(feed_order_cat(db, 3).await, (3, Some(1)));
    // Feed 4 stays the sole (order 1) member of CAT:2.
    assert_eq!(feed_order_cat(db, 4).await, (1, Some(2)));
        Ok(())
    }).await.unwrap();
}

/// `savefeedorder` can move a feed to a different category (its `cat_id`).
#[tokio::test]
async fn test_savefeedorder_move() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        let payload = json!({
            "items": [
                { "id": "root", "items": [
                    { "_reference": "CAT:1" }, { "_reference": "CAT:2" } ] },
                { "id": "CAT:1", "items": [
                    { "_reference": "FEED:1" }, { "_reference": "FEED:2" },
                    { "_reference": "FEED:3" }, { "_reference": "FEED:4" } ] },
                { "id": "CAT:2", "items": [] }
            ]
        });
        let _ = ttrss::feeds::savefeedorder(
            &state,
            &sess,
            &common::params![("payload", json!(payload.to_string()))],
        )
        .await;

        // Feed 4 moved from CAT:2 into CAT:1 as the 4th entry.
        assert_eq!(feed_order_cat(db, 4).await, (4, Some(1)));
        assert_eq!(feed_order_cat(db, 3).await, (3, Some(1)));
        // CAT:2 is now empty (still order 2, parent NULL).
        assert_eq!(cat_order_parent(db, 2).await, (2, None));
        Ok(())
    })
    .await
    .unwrap();
}

/// `clearKeys` deletes every access key for the owner.
#[tokio::test]
async fn test_clear_keys() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        sqlx::query(
            "INSERT INTO ttrss_access_keys (access_key, feed_id, is_cat, owner_uid) \
         VALUES ('aaa', '1', false, 1), ('bbb', '2', false, 1)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        assert_eq!(access_key_count(db).await, 2);

        ttrss::feeds::clear_keys(&state, &sess, &common::params![]).await;

        assert_eq!(access_key_count(db).await, 0);
        Ok(())
    })
    .await
    .unwrap();
}

/// `regenFeedKey` creates a key if absent, and re-rolls it on each call (while
/// keeping a single row per (feed, is_cat)).
#[tokio::test]
async fn test_regen_feed_key() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        let r1 = ttrss::feeds::regen_feed_key(
            &state,
            &sess,
            &common::params![("id", json!("1")), ("is_cat", json!("0"))],
        )
        .await;
        let key1 = r1["link"].as_str().expect("key1").to_string();
        assert!(!key1.is_empty());
        assert_eq!(access_key_for(db, "1", false).await, Some(key1.clone()));

        let r2 = ttrss::feeds::regen_feed_key(
            &state,
            &sess,
            &common::params![("id", json!("1")), ("is_cat", json!("0"))],
        )
        .await;
        let key2 = r2["link"].as_str().expect("key2").to_string();
        assert!(!key2.is_empty());
        assert_ne!(key1, key2, "regenerated key should differ");
        // Still exactly one key row for (feed 1, is_cat false).
        assert_eq!(access_key_count(db).await, 1);
        Ok(())
    })
    .await
    .unwrap();
}

/// `getSharedURL` builds the public RSS share URL for a feed (title + link).
#[tokio::test]
async fn test_get_shared_url() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;

        let r = ttrss::feeds::get_shared_url(
            &state,
            &sess,
            &common::params![("id", json!("1")), ("is_cat", json!("0"))],
        )
        .await;
        assert_eq!(r["title"].as_str(), Some("Hacker News"));
        let link = r["link"].as_str().expect("link");
        assert!(
            link.starts_with("http://127.0.0.1:9000/tt-rss/public.php?op=rss&id=1&is_cat=0&q="),
            "unexpected link: {link}"
        );
        // A key was created and is present + non-empty in the query string.
        let key = link.split("key=").nth(1).expect("key in link");
        assert!(!key.is_empty());
        assert_eq!(access_key_for(db, "1", false).await, Some(key.to_string()));
        Ok(())
    })
    .await
    .unwrap();
}

/// `op=rss` authorizes on the full `(access_key, feed_id, is_cat)` triple:
/// a feed key rejected for a category request, and vice versa.
#[tokio::test]
async fn test_rss_access_key_is_cat() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;

        // Feed 1's key is created with is_cat = false.
        let r = ttrss::feeds::get_shared_url(
            &state,
            &sess,
            &common::params![("id", json!("1")), ("is_cat", json!("0"))],
        )
        .await;
        let key = r["link"]
            .as_str()
            .expect("link")
            .split("key=")
            .nth(1)
            .expect("key in link")
            .to_string();

        let req = |is_cat: bool| ttrss::syndication::RssRequest {
            id: Some("1"),
            key: Some(&key),
            is_cat,
            limit: 0,
            offset: 0,
            search: "",
            view_mode: "",
            order: "",
            start_ts: "",
            format: "atom",
            orig_guid: "",
            noxml: false,
            accept_language: None,
        };

        // Matching is_cat → the feed is generated.
        let ok =
            ttrss::syndication::handle_rss(&state, &req(false), "http://127.0.0.1:9000/tt-rss/")
                .await;
        assert_eq!(ok.status(), axum::http::StatusCode::OK, "is_cat match");
        // The same key for a category request → 403.
        let bad =
            ttrss::syndication::handle_rss(&state, &req(true), "http://127.0.0.1:9000/tt-rss/")
                .await;
        assert_eq!(
            bad.status(),
            axum::http::StatusCode::FORBIDDEN,
            "is_cat mismatch"
        );
        Ok(())
    })
    .await
    .unwrap();
}

/// The self URL round-trips: right key for the object type, `is_cat` and
/// `q` preserved.
#[tokio::test]
async fn test_self_url_carries_is_cat_and_search() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let base = "http://127.0.0.1:9000/tt-rss";

        let r = ttrss::feeds::get_shared_url(
            &state,
            &sess,
            &common::params![("id", json!("1")), ("is_cat", json!(0))],
        )
        .await;
        let feed_key = r["link"]
            .as_str()
            .expect("link")
            .split("key=")
            .nth(1)
            .expect("key in link")
            .to_string();
        let r = ttrss::feeds::get_shared_url(
            &state,
            &sess,
            &common::params![("id", json!("1")), ("is_cat", json!(1))],
        )
        .await;
        let cat_key = r["link"]
            .as_str()
            .expect("link")
            .split("key=")
            .nth(1)
            .expect("key in link")
            .to_string();
        assert_ne!(feed_key, cat_key, "separate key rows per object type");

        let feed_req = ttrss::syndication::RssRequest {
            id: Some("1"),
            key: Some(&feed_key),
            is_cat: false,
            limit: 0,
            offset: 0,
            search: "",
            view_mode: "",
            order: "",
            start_ts: "",
            format: "json",
            orig_guid: "",
            noxml: false,
            accept_language: None,
        };
        let ok = ttrss::syndication::handle_rss(&state, &feed_req, base).await;
        assert_eq!(ok.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(ok.into_body(), 1_048_576)
            .await
            .expect("body");
        let body = String::from_utf8(body.to_vec()).expect("utf8");
        assert!(
            body.contains(&format!(
                "public.php?op=rss&id=1&is_cat=0&q=&key={feed_key}"
            )),
            "feed self URL carries is_cat=0 + empty q + the feed's key"
        );

        let cat_req = ttrss::syndication::RssRequest {
            id: Some("1"),
            key: Some(&cat_key),
            is_cat: true,
            limit: 0,
            offset: 0,
            search: "hello world",
            view_mode: "",
            order: "",
            start_ts: "",
            format: "json",
            orig_guid: "",
            noxml: false,
            accept_language: None,
        };
        let ok = ttrss::syndication::handle_rss(&state, &cat_req, base).await;
        assert_eq!(ok.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(ok.into_body(), 1_048_576)
            .await
            .expect("body");
        let body = String::from_utf8(body.to_vec()).expect("utf8");
        assert!(
            body.contains(&format!(
                "public.php?op=rss&id=1&is_cat=1&q=hello+world&key={cat_key}"
            )),
            "category self URL carries is_cat=1 + the encoded search + the category's key"
        );
        Ok(())
    })
    .await
    .unwrap();
}

/// `removeIcon` deletes the favicon cache file and resets the feed's
/// `favicon_*` columns (only when the cached file exists and is removable).
#[tokio::test]
async fn test_remove_icon() {
    with_test_db(|url| async move {
    let common::TestEnv { state, sess, .. } = common::TestEnv::uid(&url, 1).with_self_url().build().await;
    let db = &state.db;
    // A real, writable icon dir for this test.
    let icon_dir = std::env::temp_dir().join(format!("ttrss-feedicon-{}", std::process::id()));
    std::fs::create_dir_all(icon_dir.join("feed-icons")).unwrap();
    let mut cfg = common::test_config();
    cfg.cache_dir = icon_dir.clone();
    let state = AppState::new(cfg, state.db.clone());

    // Mark feed 1 as a custom favicon and drop a cache file for it.
    sqlx::query(
        "UPDATE ttrss_feeds SET favicon_is_custom = true, favicon_avg_color = '#123456', \
         favicon_last_checked = '2024-01-01 00:00:00' WHERE id = 1",
    )
    .execute(db.pool())
    .await
    .unwrap();
    std::fs::write(icon_dir.join("feed-icons").join("1"), b"fake-favicon").unwrap();

    let _ = ttrss::feeds::remove_icon(&state, &sess, &common::params![("feed_id", json!("1"))]).await;

    assert!(!icon_dir.join("feed-icons").join("1").exists(), "icon file should be removed");
    let row = sqlx::query(
        "SELECT favicon_avg_color, favicon_last_checked, favicon_is_custom FROM ttrss_feeds WHERE id = 1",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    use sqlx::Row as _;
    assert_eq!(
        row.get::<Option<String>, _>(0),
        None,
        "avg color reset to NULL"
    );
    assert_eq!(
        row.get::<Option<bool>, _>(2),
        Some(false),
        "is_custom reset to false"
    );
    let _ = std::fs::remove_dir_all(&icon_dir);
        Ok(())
    }).await.unwrap();
}

/// Deviation from the reference (docs/19): removing a MISSING icon file
/// still resets the `favicon_*` columns — a feed with a custom flag but no
/// cached file (e.g. a migration that copied the flag but not the cache
/// dir) must not be stuck in the "custom, empty icon" state.
#[tokio::test]
async fn test_remove_icon_missing_file() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        let icon_dir =
            std::env::temp_dir().join(format!("ttrss-feedicon-miss-{}", std::process::id()));
        std::fs::create_dir_all(icon_dir.join("feed-icons")).unwrap();
        let mut cfg = common::test_config();
        cfg.cache_dir = icon_dir.clone();
        let state = AppState::new(cfg, state.db.clone());

        // Custom flag, no cache file.
        sqlx::query(
            "UPDATE ttrss_feeds SET favicon_is_custom = true, favicon_avg_color = '#654321', \
         favicon_last_checked = '2024-01-01 00:00:00' WHERE id = 1",
        )
        .execute(db.pool())
        .await
        .unwrap();
        assert!(!icon_dir.join("feed-icons").join("1").exists());

        let _ = ttrss::feeds::remove_icon(&state, &sess, &common::params![("feed_id", json!("1"))])
            .await;

        let row = sqlx::query(
            "SELECT favicon_avg_color, favicon_last_checked::text, favicon_is_custom \
         FROM ttrss_feeds WHERE id = 1",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        use sqlx::Row as _;
        assert_eq!(
            row.get::<Option<String>, _>(0),
            None,
            "avg color reset to NULL"
        );
        assert_eq!(
            row.get::<Option<&str>, _>(1),
            Some("1970-01-01 00:00:00"),
            "last_checked reset to epoch"
        );
        assert_eq!(
            row.get::<Option<bool>, _>(2),
            Some(false),
            "is_custom reset to false"
        );
        let _ = std::fs::remove_dir_all(&icon_dir);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_upload_icon() {
    with_test_db(|url| async move {
        use sqlx::Row as _;
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        let icon_dir =
            std::env::temp_dir().join(format!("ttrss-feedicon-up-{}", std::process::id()));
        std::fs::create_dir_all(icon_dir.join("feed-icons")).unwrap();
        let mut cfg = common::test_config();
        cfg.cache_dir = icon_dir.clone();
        let state = AppState::new(cfg, state.db.clone());

        // Success: upload a small icon for feed 1.
        let res = ttrss::feeds::upload_icon(
            &state,
            &sess,
            &common::params![("feed_id", json!("1"))],
            Some(b"PNGDATA"),
        )
        .await;
        assert_eq!(
            res.get("rc").and_then(|v| v.as_str()),
            Some("E_ICON_UPLOAD_SUCCESS"),
            "res: {res}"
        );
        assert!(
            icon_dir.join("feed-icons").join("1").is_file(),
            "icon file written"
        );
        let row = sqlx::query(
            "SELECT favicon_avg_color, favicon_is_custom FROM ttrss_feeds WHERE id = 1",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(
            row.get::<Option<String>, _>(0),
            None,
            "avg color reset to NULL"
        );
        assert!(row.get::<bool, _>(1), "is_custom set to true");
        let url = res.get("icon_url").and_then(|v| v.as_str()).unwrap_or("");

        assert!(
            url.contains("op=feed_icon&id=1") && url.contains("?ts="),
            "icon_url cache-buster: {url}"
        );

        // File too large: a 10-byte upload with a 4-byte cap.
        let mut cfg2 = common::test_config();
        cfg2.cache_dir = icon_dir.clone();
        cfg2.max_favicon_file_size = 4;
        let state2 = AppState::new(cfg2, state.db.clone());
        let res2 = ttrss::feeds::upload_icon(
            &state2,
            &sess,
            &common::params![("feed_id", json!("2"))],
            Some(&[0u8; 10]),
        )
        .await;
        assert_eq!(
            res2.get("rc").and_then(|v| v.as_str()),
            Some("E_ICON_FILE_TOO_LARGE"),
            "res2: {res2}"
        );
        assert!(
            !icon_dir.join("feed-icons").join("2").exists(),
            "no file written for too-large upload"
        );

        // No such feed.
        let res3 = ttrss::feeds::upload_icon(
            &state,
            &sess,
            &common::params![("feed_id", json!("999"))],
            Some(b"PNGDATA"),
        )
        .await;
        assert_eq!(
            res3.get("rc").and_then(|v| v.as_str()),
            Some("E_ICON_UPLOAD_FAILED")
        );

        // No file part at all.
        let res4 = ttrss::feeds::upload_icon(
            &state,
            &sess,
            &common::params![("feed_id", json!("3"))],
            None,
        )
        .await;
        assert_eq!(
            res4.get("rc").and_then(|v| v.as_str()),
            Some("E_ICON_UPLOAD_FAILED")
        );

        let _ = std::fs::remove_dir_all(&icon_dir);
        Ok(())
    })
    .await
    .unwrap();
}

// ---------------------------------------------------------------------------
// batchSubscribe / batchAddFeeds (the batch-add-feeds write surface)
// ---------------------------------------------------------------------------

/// `batchAddFeeds`: each line of the posted feed list becomes a `[Unknown]`
/// feed for the user (posted cat/login/pass, `update_method = 0`, pass stored
/// unencrypted).
#[tokio::test]
async fn test_batch_add_feeds() {
    with_test_db(|url| async move {
        use sqlx::Row as _;
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        ttrss::feeds::batch_add_feeds(
        &state,
        &sess,
        &common::params![
            ("cat", json!(1)),
            (
                "feeds",
                json!(
                    "http://example.com/feed1\nhttp://example.com/feed2\nhttps://example.org/rss"
                ),
            ),
            ("login", json!("user")),
            ("pass", json!("secret")),
        ],
    )
    .await;

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ttrss_feeds WHERE owner_uid = 1 AND title = '[Unknown]'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(count, 3, "three [Unknown] feeds inserted");

        let row = sqlx::query(
            "SELECT title, cat_id, auth_login, auth_pass, update_method, auth_pass_encrypted \
         FROM ttrss_feeds WHERE feed_url = 'http://example.com/feed1'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(row.get::<String, _>(0), "[Unknown]");
        assert_eq!(row.get::<Option<i32>, _>(1), Some(1));
        assert_eq!(row.get::<Option<String>, _>(2), Some("user".to_string()));
        assert_eq!(row.get::<Option<String>, _>(3), Some("secret".to_string()));
        assert_eq!(row.get::<i32, _>(4), 0);
        assert!(!row.get::<bool, _>(5), "auth_pass is stored unencrypted");
        Ok(())
    })
    .await
    .unwrap();
}

/// `batchAddFeeds`: a feed URL the user already has is not re-inserted (only
/// the new one is added).
#[tokio::test]
async fn test_batch_add_feeds_skip_existing() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        let before: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ttrss_feeds WHERE owner_uid = 1")
                .fetch_one(db.pool())
                .await
                .unwrap();
        // `https://hnrss.org/frontpage` is feed 1 (exists); the other is new.
        ttrss::feeds::batch_add_feeds(
            &state,
            &sess,
            &common::params![(
                "feeds",
                json!("https://hnrss.org/frontpage\nhttp://example.com/new"),
            )],
        )
        .await;
        let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ttrss_feeds WHERE owner_uid = 1")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(
            after,
            before + 1,
            "existing feed skipped, only the new one added"
        );
        let dup: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ttrss_feeds WHERE feed_url = 'https://hnrss.org/frontpage'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(dup, 1, "no duplicate of the existing feed");
        Ok(())
    })
    .await
    .unwrap();
}

/// `batchAddFeeds`: invalid / non-http lines are skipped by `UrlHelper::validate`.
#[tokio::test]
async fn test_batch_add_feeds_invalid_skipped() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        ttrss::feeds::batch_add_feeds(
            &state,
            &sess,
            &common::params![(
                "feeds",
                json!("http://example.com/valid\nnot a url\nftp://example.com/feed"),
            )],
        )
        .await;
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM ttrss_feeds WHERE owner_uid = 1 AND title = '[Unknown]'",
        )
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert_eq!(count, 1, "only the valid http feed is inserted");
        Ok(())
    })
    .await
    .unwrap();
}

/// `batchAddFeeds`: a read-only user is a no-op (no feeds added).
#[tokio::test]
async fn test_batch_add_feeds_readonly_noop() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        sess.with_mut(|s| {
            s.set(
                "access_level",
                PValue::Int(ttrss::core::user::ACCESS_LEVEL_READONLY as i64),
            )
        });
        let db = &state.db;
        let before: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ttrss_feeds WHERE owner_uid = 1")
                .fetch_one(db.pool())
                .await
                .unwrap();
        ttrss::feeds::batch_add_feeds(
            &state,
            &sess,
            &common::params![("feeds", json!("http://example.com/x"))],
        )
        .await;
        let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ttrss_feeds WHERE owner_uid = 1")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(after, before, "read-only user adds nothing");
        Ok(())
    })
    .await
    .unwrap();
}

/// `batchSubscribe`: returns `enable_cats` as an **int** (`1`/`0`, per the PHP
/// `(int)` cast) + the category `<select>`.
#[tokio::test]
async fn test_batch_subscribe() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let v = ttrss::feeds::batch_subscribe(&state, &sess).await;
        // The PHP `(int)` cast — an int, not a JSON boolean.
        let enable = v.get("enable_cats").and_then(|x| x.as_i64());
        assert!(
            enable == Some(0) || enable == Some(1),
            "enable_cats is 0/1: {v}"
        );
        let cat_select = v.get("cat_select").and_then(|x| x.as_str()).unwrap_or("");
        assert!(
            cat_select.contains("<select"),
            "cat_select is a select: {cat_select}"
        );
        assert!(
            cat_select.contains("Uncategorized"),
            "uncategorized option: {cat_select}"
        );
        Ok(())
    })
    .await
    .unwrap();
}

/// The dispatcher matches methods **case-insensitively** (PHP `backend.php`
/// lowercases `$method`, so `call`/`method_exists` resolve case-insensitively).
/// Verified through the public `rpc::handler`: the frontend's lowercase
/// `inactivefeeds`/`batchaddfeeds`/`batchsubscribe`, a corpus-style camelCase
/// `markSelected`, and a mixed-case `getFeedTree` all route to a real handler
/// (not `E_UNKNOWN_METHOD`).
#[tokio::test]
async fn test_dispatch_case_insensitive() {
    with_test_db(|url| async move {
        let db: Db = common::make_db_from_url(&url).await.expect("test db");
        let state = AppState::new(common::test_config(), db);

        async fn call(state: &AppState, body: &str) -> Value {
            common::post_backend_json(state, common::admin_csrf_sess("tok"), body).await
        }

        // `batchsubscribe` (lowercased from the frontend's `batchSubscribe`) returns
        // the dialog data — proving the route AND the handler ran (needs a valid
        // session).
        let v = call(&state, "op=Pref_Feeds&method=batchsubscribe&csrf_token=tok").await;
        assert!(
            v.get("enable_cats").is_some(),
            "batchsubscribe dialog data: {v}"
        );

        // These must route (not `E_UNKNOWN_METHOD`), across cases the frontend/corpus
        // actually send.
        for body in [
            "op=Pref_Feeds&method=inactivefeeds&csrf_token=tok",
            "op=Pref_Feeds&method=inactiveFeeds&csrf_token=tok",
            "op=Pref_Feeds&method=getFeedTree&csrf_token=tok",
            "op=Pref_Feeds&method=batchaddfeeds&csrf_token=tok&feeds=http://example.com/rt",
            "op=RPC&method=markSelected&csrf_token=tok",
        ] {
            let v = call(&state, body).await;
            assert_ne!(
                v["error"]["code"].as_str(),
                Some("E_UNKNOWN_METHOD"),
                "routed for {body:?}: {v}"
            );
        }
        Ok(())
    })
    .await
    .unwrap();
}

/// The regular `FEED:<id>` ids (id > 0 — the mode-2 tree also carries the
/// special feeds + labels under the same `FEED:` prefix with negative/zero
/// ids) anywhere in the (nested) tree — an explicit work stack over the
/// `items` arrays, not recursion.
fn feed_ids(node: &Value, out: &mut Vec<i64>) {
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if let Some(id) = n.get("id").and_then(Value::as_str)
            && let Some(n) = id.strip_prefix("FEED:")
            && let Ok(v) = n.parse::<i64>()
            && v > 0
        {
            out.push(v);
        }
        if let Some(items) = n.get("items").and_then(Value::as_array) {
            stack.extend(items.iter());
        }
    }
}

/// `getfeedtree` (mode 2) with an optional `search` term → the sorted
/// deduped feed ids in the reply.
async fn fetch_ids(url: &str, search: Option<&str>) -> Vec<i64> {
    let common::TestEnv { state, sess, .. } =
        common::TestEnv::uid(url, 1).with_self_url().build().await;
    let mut req = common::params![("mode", json!("2"))];
    if let Some(s) = search {
        req.insert("search".to_string(), json!(s));
    }
    let v = ttrss::feeds::getfeedtree(&state, &sess, &req).await;
    let mut ids: Vec<i64> = Vec::new();
    feed_ids(&v, &mut ids);
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// The feed-tree search term restricts the feeds by
/// `(LOWER(title) LIKE %s% OR LOWER(feed_url) LIKE %s%)` — PHP
/// `Pref_Feeds::get_category_items`. Rust-only regression (the frozen PHP
/// suite has no getfeedtree tests): before the fix the param was read into
/// `$_REQUEST`-scoped state and then dropped.
#[tokio::test]
async fn test_getfeedtree_search_filters_feeds() {
    with_test_db(|url| async move {
        // "register" → The Register (id 2) by title (and URL).
        assert_eq!(fetch_ids(&url, Some("register")).await, vec![2]);
        // "hnrss" → Hacker News (id 1) by feed_url only (the title
        // never mentions it) — proves the `OR feed_url` half.
        assert_eq!(fetch_ids(&url, Some("hnrss")).await, vec![1]);
        // Uppercase → case-insensitive title match (ids 3-4).
        assert_eq!(fetch_ids(&url, Some("TECH")).await, vec![3, 4]);
        // The term is interpolated unescaped like the PHP: `_` is a
        // LIKE wildcard, so "tech_review" matches "Tech Review"
        // (the space is the wildcard position) → MIT Tech Review (4).
        // (All lowercase: the PHP only lowers the pattern in the
        // feed_url branch, so a mixed-case term would not match the
        // title branch — same here.)
        assert_eq!(fetch_ids(&url, Some("tech_review")).await, vec![4]);
        // No search term → unfiltered (all four fixture feeds).
        assert_eq!(fetch_ids(&url, None).await, vec![1, 2, 3, 4]);
        Ok(())
    })
    .await
    .unwrap();
}

/// `getfeedtree` mode 0 (the prefs tab): the search term comes from the
/// session (`$_SESSION["prefs_feed_search"]`, stamped by the tab's index
/// page), not `$_REQUEST`. PHP `Pref_Feeds::_makefeedtree()`. Rust-only
/// regression: before the fix the port hardcoded `""` here, so a search
/// like "ha dev blog" showed every feed.
async fn fetch_ids_mode0(url: &str, session_search: Option<&str>) -> Vec<i64> {
    let common::TestEnv { state, sess, .. } =
        common::TestEnv::uid(url, 1).with_self_url().build().await;
    if let Some(s) = session_search {
        sess.with_mut(|d| {
            d.set("prefs_feed_search", PValue::Bytes(s.as_bytes().to_vec()));
        });
    }
    let v = ttrss::feeds::getfeedtree(&state, &sess, &common::params![]).await;
    let mut ids: Vec<i64> = Vec::new();
    feed_ids(&v, &mut ids);
    ids.sort_unstable();
    ids.dedup();
    ids
}

#[tokio::test]
async fn test_getfeedtree_mode0_session_search() {
    with_test_db(|url| async move {
        // No stamped search → all fixture feeds.
        assert_eq!(fetch_ids_mode0(&url, None).await, vec![1, 2, 3, 4]);
        // Multi-word term: the WHOLE phrase must occur (contiguous
        // substring), case-insensitively → The Register only.
        assert_eq!(fetch_ids_mode0(&url, Some("the register")).await, vec![2]);
        assert_eq!(fetch_ids_mode0(&url, Some("hacker news")).await, vec![1]);
        // PHP quirk: the pattern is only lowered in the feed_url branch
        // (`LOWER(title) LIKE ?` with an unlowered pattern), so an
        // all-uppercase term matches nothing.
        assert_eq!(
            fetch_ids_mode0(&url, Some("HACKER NEWS")).await,
            Vec::<i64>::new()
        );
        // No feed contains this phrase as a substring → empty.
        assert_eq!(
            fetch_ids_mode0(&url, Some("hacker register")).await,
            Vec::<i64>::new()
        );
        // A cleared search (empty string) restores the full list
        // (PHP: `$search` is falsy → no filter, empty cats shown).
        assert_eq!(fetch_ids_mode0(&url, Some("")).await, vec![1, 2, 3, 4]);
        Ok(())
    })
    .await
    .unwrap();
}

/// Mode 2 with `ENABLE_FEED_CATS` off: PHP flattens the special and label
/// feeds directly into the root items (`array_push($root['items'],
/// ...$cat['items'])`) — no category wrapper. Rust-only regression: before
/// the fix the port dropped them entirely in that configuration.
#[tokio::test]
async fn test_getfeedtree_mode2_cats_disabled_flattens_specials() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        sqlx::query(
            "INSERT INTO ttrss_user_prefs2 (owner_uid, pref_name, profile, value) \
         VALUES (1, 'ENABLE_FEED_CATS', NULL, '0')",
        )
        .execute(db.pool())
        .await
        .expect("set pref");
        let v =
            ttrss::feeds::getfeedtree(&state, &sess, &common::params![("mode", json!("2"))]).await;
        let items = v
            .get("items")
            .and_then(Value::as_array)
            .expect("mode-2 root items");
        // No category wrappers at the root in this configuration.
        assert!(
            items
                .iter()
                .all(|i| i.get("type").and_then(Value::as_str) != Some("category"))
        );
        // The six special feeds are present directly (bare ids -4, -3, -1,
        // -2, 0, -6).
        let bare: Vec<i64> = items
            .iter()
            .filter_map(|i| i.get("bare_id").and_then(Value::as_i64))
            .collect();
        for special in [-4i64, -3, -1, -2, 0, -6] {
            assert!(bare.contains(&special), "missing special {special}");
        }
        // The two fixture labels are present directly (label_to_feed_id:
        // 1 → -1026, 2 → -1027).
        assert!(bare.contains(&-1026), "missing label feed 1");
        assert!(bare.contains(&-1027), "missing label feed 2");
        Ok(())
    })
    .await
    .unwrap();
}

/// A second user plus one of their categories (GHSA-g6vj-qj23-m5wq tests).
async fn foreign_category(db: &Db) -> i32 {
    let other_uid: i32 = sqlx::query_scalar(
        "INSERT INTO ttrss_users (login, pwd_hash, access_level) \
         VALUES ('other-user', 'SHA1:invalid', 1) RETURNING id",
    )
    .fetch_one(db.pool())
    .await
    .expect("other user");
    sqlx::query_scalar(
        "INSERT INTO ttrss_feed_categories (owner_uid, title) \
         VALUES ($1, 'Foreign category') RETURNING id",
    )
    .bind(other_uid)
    .fetch_one(db.pool())
    .await
    .expect("foreign category")
}

// PHP: test_category_references_must_belong_to_feed_owner
#[tokio::test]
async fn test_subscribe_rejects_foreign_category() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        let foreign = foreign_category(db).await;

        let rc = ttrss::feeds::subscribe(
            &state.config,
            state.db.pool(),
            &state.plugins,
            &sess.self_url(),
            1,
            1,
            "https://example.com/foreign-category-feed.xml",
            foreign,
            "",
            "",
            0,
            false,
        )
        .await;
        assert_eq!(rc, json!({ "code": 9, "parameters": ["cat_id"] }));
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM ttrss_feeds WHERE feed_url = $1")
            .bind("https://example.com/foreign-category-feed.xml")
            .fetch_one(db.pool())
            .await
            .expect("feed count");
        assert_eq!(0, n);
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_edit_save_ignores_foreign_category
#[tokio::test]
async fn test_edit_save_ignores_foreign_category() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        let foreign = foreign_category(db).await;

        let _ = ttrss::feeds::edit_save(
            &state,
            &sess,
            &common::params![
                ("id", json!("1")),
                ("title", json!("Hacker News")),
                ("cat_id", json!(foreign.to_string())),
                ("feed_url", json!("https://hnrss.org/frontpage")),
            ],
        )
        .await;
        assert_eq!(feed_row(db, 1).await.expect("feed 1").cat_id, Some(1));
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_batch_edit_save_ignores_foreign_category
#[tokio::test]
async fn test_batch_edit_save_ignores_foreign_category() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        let foreign = foreign_category(db).await;

        let _ = ttrss::feeds::batch_edit_save(
            &state,
            &sess,
            &common::params![("ids", json!("1")), ("cat_id", json!(foreign.to_string())),],
        )
        .await;
        assert_eq!(feed_row(db, 1).await.expect("feed 1").cat_id, Some(1));
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_batch_add_ignores_foreign_category
#[tokio::test]
async fn test_batch_add_ignores_foreign_category() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        let foreign = foreign_category(db).await;

        let _ = ttrss::feeds::batch_add_feeds(
            &state,
            &sess,
            &common::params![
                ("cat", json!(foreign.to_string())),
                (
                    "feeds",
                    json!("https://example.com/batch-foreign-category.xml")
                ),
                ("login", json!("")),
                ("pass", json!("")),
            ],
        )
        .await;
        let n: i64 = sqlx::query_scalar("SELECT count(*) FROM ttrss_feeds WHERE feed_url = $1")
            .bind("https://example.com/batch-foreign-category.xml")
            .fetch_one(db.pool())
            .await
            .expect("feed count");
        assert_eq!(0, n);
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: test_category_order_rejects_foreign_tree_nodes
#[tokio::test]
async fn test_category_order_rejects_foreign_tree_nodes() {
    with_test_db(|url| async move {
        let common::TestEnv { state, sess, .. } =
            common::TestEnv::uid(&url, 1).with_self_url().build().await;
        let db = &state.db;
        let foreign = foreign_category(db).await;
        let own: i32 = sqlx::query_scalar(
            "INSERT INTO ttrss_feed_categories (owner_uid, title) \
             VALUES (1, 'Own child') RETURNING id",
        )
        .fetch_one(db.pool())
        .await
        .expect("own category");

        let payload = json!({
            "items": [
                { "id": "root", "items": [
                    { "id": format!("CAT:{foreign}"), "_reference": format!("CAT:{foreign}") } ] },
                { "id": format!("CAT:{foreign}"), "items": [
                    { "id": "FEED:1", "_reference": "FEED:1" },
                    { "id": format!("CAT:{own}"), "_reference": format!("CAT:{own}") } ] },
                { "id": format!("CAT:{own}"), "items": [] }
            ]
        });
        let _ = ttrss::feeds::savefeedorder(
            &state,
            &sess,
            &common::params![("payload", json!(payload.to_string()))],
        )
        .await;

        assert_eq!(feed_row(db, 1).await.expect("feed 1").cat_id, Some(1));
        assert_eq!(cat_order_parent(db, own).await.1, None);
        Ok(())
    })
    .await
    .unwrap();
}
