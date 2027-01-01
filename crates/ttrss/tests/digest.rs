//! `Digest::prepare_headlines_digest` (classes/Digest.php) — the digest
//! preview (the `previewdigest` RPC, limit 16) and the daemon's digest
//! (limit 1000) both render per-article labels from
//! `Article::_get_labels(ref_id, user_id)` into the HTML template's
//! `<div><em>${ARTICLE_LABELS}</em></div>` slot. The port once hardcoded an
//! empty label string ("empty for the corpus"); this pins the populated form.
//!
//! The seed's articles sit in 2026-05, outside the digest's
//! `NOW() - INTERVAL '1 day'` window, so the test refreshes `date_updated` /
//! `last_updated` of the two picked articles first.

use crate::common;

use test_db::template::with_test_db;

const SESSION_UID: i32 = 1;

async fn setup(url: &str) -> common::TestEnv {
    common::TestEnv::uid(url, SESSION_UID)
        .with_self_url()
        .build()
        .await
}

#[tokio::test]
async fn test_digest_shows_article_labels() {
    with_test_db(|url| async move {
        let common::TestEnv { state, .. } = setup(&url).await;
        let p = state.db.pool();

        // Push two articles (feeds 1 and 2) into the digest window.
        // `date_updated` is per-article (ttrss_entries); the digest's
        // unqualified `last_updated` resolves to ttrss_feeds.last_updated.
        sqlx::query("UPDATE ttrss_entries SET date_updated = NOW() WHERE id IN (1, 4)")
            .execute(p)
            .await
            .unwrap();
        sqlx::query("UPDATE ttrss_feeds SET last_updated = NOW() WHERE id IN (1, 2)")
            .execute(p)
            .await
            .unwrap();

        // Article 1 gets both labels, article 4 gets label 2.
        sqlx::query(
            "INSERT INTO ttrss_user_labels2 (label_id, article_id)
                 VALUES (1, 1), (2, 1), (2, 4)",
        )
        .execute(p)
        .await
        .unwrap();

        let res = ttrss::digest::prepare_headlines_digest(
            &state,
            SESSION_UID,
            1,
            1000,
            "http://x/tt-rss/",
        )
        .await;
        let html = res.get(0).and_then(|v| v.as_str()).unwrap_or("");
        let text = res.get(3).and_then(|v| v.as_str()).unwrap_or("");

        // Two articles from two feeds, in (category, feed, score DESC,
        // date DESC) order.
        assert_eq!(
            res.get(1).and_then(|v| v.as_i64()),
            Some(2),
            "digest count = 2, got: {res:?}"
        );
        assert_eq!(
            res.get(2).and_then(|v| v.as_array()).map(|a| a.to_vec()),
            Some(vec![serde_json::json!(1), serde_json::json!(4)]),
            "affected ids, got: {res:?}"
        );

        // The HTML template renders the comma-joined captions in the
        // labels slot (Sanitizer: PHP `implode(", ", captions)`).
        assert!(
            html.contains("<div><em>test-label-1, test-label-2</em></div>"),
            "article 1's labels in the HTML digest, got: {html}"
        );
        assert!(
            html.contains("<div><em>test-label-2</em></div>"),
            "article 4's label in the HTML digest, got: {html}"
        );

        // The plain-text template has no labels/excerpt slots
        // (digest_template.txt emits title, updated, link only).
        assert!(
            !text.contains("test-label"),
            "text digest must not carry labels, got: {text}"
        );
        assert!(text.contains("Show HN: I built a distributed task queue in Rust"));
        assert!(text.contains("To unsubscribe, visit your configuration options"));

        // ENABLE_FEED_CATS defaults on: the feed heading is
        // "category / feed".
        assert!(
            html.contains("<h2>Technology / Hacker News</h2>"),
            "category-prefixed feed heading, got: {html}"
        );
        Ok(())
    })
    .await
    .unwrap();
}

// PHP: OutputEscapingTest::test_digest_escapes_feed_values
#[tokio::test]
async fn test_digest_escapes_feed_values() {
    with_test_db(|url| async move {
            let common::TestEnv { state, .. } = setup(&url).await;
            let p = state.db.pool();

            sqlx::query("UPDATE ttrss_entries SET title = 'A &amp; B < C', link = 'mailto:a\"x=\"y', content = '&lt;b&gt;bold', date_updated = NOW() WHERE id = 1")
                .execute(p)
                .await
                .unwrap();
            sqlx::query("UPDATE ttrss_user_entries SET unread = true, score = 0 WHERE ref_id = 1")
                .execute(p)
                .await
                .unwrap();
            sqlx::query("UPDATE ttrss_feeds SET include_in_digest = true, title = '<b>Feed</b>', last_updated = NOW() WHERE id = 1")
                .execute(p)
                .await
                .unwrap();

            let res = ttrss::digest::prepare_headlines_digest(
                &state,
                SESSION_UID,
                1,
                1000,
                "http://x/tt-rss/",
            )
            .await;
            assert!(
                res.get(1).and_then(|v| v.as_i64()).unwrap_or(0) > 0,
                "digest count > 0, got: {res:?}"
            );
            let html = res.get(0).and_then(|v| v.as_str()).unwrap_or("");
            let text = res.get(3).and_then(|v| v.as_str()).unwrap_or("");

            // Link is escaped with double-encoding on; title/feed title/excerpt
            // keep existing entities (double_encode: false).
            assert!(
                html.contains("<a href=\"mailto:a&quot;x=&quot;y\">A &amp; B &lt; C</a>"),
                "escaped link + title, got: {html}"
            );
            assert!(html.contains("&lt;b&gt;Feed&lt;/b&gt;"), "escaped feed title, got: {html}");
            assert!(html.contains("<div>&lt;b&gt;bold</div>"), "excerpt not double-encoded, got: {html}");
            // The plain-text digest keeps the raw link.
            assert!(text.contains("mailto:a\"x=\"y"), "raw link in text, got: {text}");
            Ok(())
        }
    )
    .await
    .unwrap();
}

// PHP: test_digest_does_not_expose_foreign_category_title
#[tokio::test]
async fn test_digest_does_not_expose_foreign_category_title() {
    with_test_db(|url| async move {
        let common::TestEnv { state, .. } = common::TestEnv::uid(url, SESSION_UID)
            .with_pref("ENABLE_FEED_CATS", "true")
            .with_self_url()
            .build()
            .await;
        let p = state.db.pool();
        let other_uid: i32 = sqlx::query_scalar(
            "INSERT INTO ttrss_users (login, pwd_hash, access_level) \
             VALUES ('digest-other-user', 'SHA1:invalid', 1) RETURNING id",
        )
        .fetch_one(p)
        .await
        .expect("other user");
        let foreign_cat: i32 = sqlx::query_scalar(
            "INSERT INTO ttrss_feed_categories (owner_uid, title) \
             VALUES ($1, 'Private foreign category') RETURNING id",
        )
        .bind(other_uid)
        .fetch_one(p)
        .await
        .expect("foreign category");
        sqlx::query("UPDATE ttrss_feeds SET cat_id = $1, include_in_digest = true WHERE id = 1")
            .bind(foreign_cat)
            .execute(p)
            .await
            .expect("reassign feed");
        sqlx::query("UPDATE ttrss_entries SET date_updated = NOW() WHERE id = 1")
            .execute(p)
            .await
            .unwrap();
        sqlx::query("UPDATE ttrss_user_entries SET unread = true, score = 0 WHERE ref_id = 1")
            .execute(p)
            .await
            .unwrap();

        let res = ttrss::digest::prepare_headlines_digest(
            &state,
            SESSION_UID,
            1,
            1000,
            "http://x/tt-rss/",
        )
        .await;
        let html = res.get(0).and_then(|v| v.as_str()).unwrap_or("");
        let text = res.get(3).and_then(|v| v.as_str()).unwrap_or("");
        assert!(
            res.get(1).and_then(|v| v.as_i64()).unwrap_or(0) > 0,
            "digest count > 0, got: {res:?}"
        );
        assert!(
            !html.contains("Private foreign category"),
            "foreign category title leaked into HTML digest: {html}"
        );
        assert!(
            !text.contains("Private foreign category"),
            "foreign category title leaked into text digest: {text}"
        );
        assert!(
            html.contains("Uncategorized"),
            "falls back to Uncategorized: {html}"
        );
        Ok(())
    })
    .await
    .unwrap();
}
