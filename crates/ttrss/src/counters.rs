//! Port of `classes/Counters.php` + `RPC::getAllCounters` — the global,
//! virtual-feed, label, feed, and category counter list the SPA polls.
//!
//! Row *order* matters: the PHP emits no `ORDER BY` on the aggregate queries
//! and the SPA (and the harness) see the natural PG order. The session setup
//! in `crate::core::db` reproduces `Db::pdo_connect()`'s
//! `set cpu_tuple_cost = 0.5`, so the same query text yields the same plan
//! and the same row order as the PHP oracle.

use crate::core::db::Db;
use serde_json::{Map, Value, json};
use sqlx::AssertSqlSafe;
use sqlx::Row;

use crate::AppState;
use crate::cats::CAT_LABELS;
use crate::feeds::{
    FEED_ALL, FEED_ARCHIVED, FEED_FRESH, FEED_PUBLISHED, FEED_RECENTLY_READ, FEED_STARRED,
};
use crate::headlines::PLUGIN_FEED_BASE_INDEX;
use crate::labels::{LABEL_BASE_INDEX, feed_to_label_id, label_to_feed_id};
use crate::prefs;
use crate::session::Sess;
use crate::time::TzCtx;
use crate::util::{php_int_cast, scalar_str, truncate_string};

/// `RPC::getAllCounters`.
pub async fn get_all_counters(state: &AppState, sess: &Sess, extra: &Map<String, Value>) -> Value {
    let data = sess.data();
    let uid = data.uid().unwrap_or(0);
    let profile = data.profile().map(|p| p as i32);
    let pool = state.db.pool();
    let rows = prefs::load_rows(&state.db, uid, profile).await;

    // `@$seq = (int) $_REQUEST['seq']`
    let seq = extra
        .get("seq")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(0);

    // `feed_id_count == -1 ? null : _param_to_int_array(...)` — "return all
    // counters" when absent.
    let feed_ids = parse_id_list(extra.get("feed_id_count"), extra.get("feed_ids"));
    let label_ids = parse_id_list(extra.get("label_id_count"), extra.get("label_ids"));

    let disable_conditional =
        prefs::resolve("DISABLE_CONDITIONAL_COUNTERS", &rows, profile).as_bool();

    let client_tz_offset = data.get_int("clientTzOffset").unwrap_or(0);

    // `get_conditional` passes `Feeds::_cats_of($feed_ids, uid, true)` as the
    // category list when feeds were given.
    let cat_ids = match feed_ids.as_ref() {
        Some(ids) if !disable_conditional && !ids.is_empty() => cats_of(pool, uid, ids, true).await,
        _ => Vec::new(),
    };

    let counters: Vec<Value> = match &feed_ids {
        Some(ids) if !disable_conditional => {
            all_counters(
                pool,
                uid,
                profile,
                &rows,
                &state.config.feed_icon_dir(),
                client_tz_offset,
                Some(ids),
                label_ids.as_deref(),
                Some(&cat_ids),
            )
            .await
        }
        _ => {
            all_counters(
                pool,
                uid,
                profile,
                &rows,
                &state.config.feed_icon_dir(),
                client_tz_offset,
                None,
                None,
                None,
            )
            .await
        }
    };

    let mut reply = json!({ "counters": counters, "seq": seq });

    // `#477` — the periodic full poll (no feed ids given) piggybacks the
    // runtime info, so the main UI needs no separate getruntimeinfo request
    // every minute (partial refreshes after marking articles etc. don't
    // carry it).
    if feed_ids.is_none() {
        reply["runtime-info"] = crate::rpc::make_runtime_info(state, sess).await;
    }

    reply
}

/// `Handler::_param_to_int_array`: the id list (or null). `feed_ids[]` /
/// `label_ids[]` arrive as a `Value::Array` (the form parser normalizes the
/// `[]` suffix to the bare key); a plain key stays a scalar CSV string —
/// mirroring PHP's `$_REQUEST['feed_ids']` being an array or a string. A
/// non-integer item rejects the whole input (null). `*_count == -1` (absent)
/// → null (no list); `*_count >= 0` → the list (possibly empty).
fn parse_id_list(count: Option<&Value>, ids: Option<&Value>) -> Option<Vec<i32>> {
    let count = count
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(-1);
    if count == -1 {
        return None;
    }
    let mut raw: Vec<String> = Vec::new();
    match ids {
        Some(Value::Array(items)) => {
            for it in items {
                if let Some(s) = scalar_str(it) {
                    raw.push(s);
                }
            }
        }
        Some(other) => {
            if let Some(s) = scalar_str(other) {
                raw.push(s);
            }
        }
        None => {}
    }
    let items: Vec<String> = raw
        .iter()
        .flat_map(|s| s.split(','))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    if items.is_empty() {
        return Some(Vec::new());
    }
    let parsed: Vec<i32> = items
        .iter()
        .map(|t| t.parse::<i32>())
        .collect::<Result<_, _>>()
        .ok()?;
    Some(parsed)
}

struct FeedStats {
    unread: i64,
    marked: i64,
    marked_unread: i64,
    published: i64,
    published_unread: i64,
    total: i64,
}

/// Counts all of the user's articles in a single pass, keyed by feed id
/// (archived articles with `feed_id IS NULL` are under `FEED_ARCHIVED`).
async fn get_stats_by_feed(
    pool: &sqlx::PgPool,
    uid: i32,
) -> std::collections::HashMap<i32, FeedStats> {
    let rows = sqlx::query(
        "SELECT feed_id,
                COUNT(*) FILTER (WHERE unread) AS unread,
                COUNT(*) FILTER (WHERE marked) AS marked,
                COUNT(*) FILTER (WHERE marked AND unread) AS marked_unread,
                COUNT(*) FILTER (WHERE published) AS published,
                COUNT(*) FILTER (WHERE published AND unread) AS published_unread,
                COUNT(*) AS total
         FROM ttrss_user_entries
         WHERE owner_uid = $1
         GROUP BY feed_id",
    )
    .bind(uid)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let mut stats = std::collections::HashMap::with_capacity(rows.len());
    for r in rows {
        let feed_id = r.get::<Option<i32>, _>(0).unwrap_or(FEED_ARCHIVED);
        stats.insert(
            feed_id,
            FeedStats {
                unread: r.get(1),
                marked: r.get(2),
                marked_unread: r.get(3),
                published: r.get(4),
                published_unread: r.get(5),
                total: r.get(6),
            },
        );
    }
    stats
}

fn build_tz(
    rows: &[(String, Option<i32>, String)],
    profile: Option<i32>,
    client_tz_offset: i64,
) -> TzCtx {
    TzCtx {
        user_tz: prefs::resolve(prefs::USER_TIMEZONE, rows, profile)
            .as_str()
            .to_string(),
        client_tz_offset,
        short_date_format: prefs::resolve(prefs::SHORT_DATE_FORMAT, rows, profile)
            .as_str()
            .to_string(),
        long_date_format: prefs::resolve(prefs::LONG_DATE_FORMAT, rows, profile)
            .as_str()
            .to_string(),
    }
}

/// `Counters::get_all` / `get_conditional` body (faithful port — the PHP
/// method takes this many parameters).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn all_counters(
    pool: &sqlx::PgPool,
    uid: i32,
    profile: Option<i32>,
    rows: &[(String, Option<i32>, String)],
    icon_dir: &std::path::Path,
    client_tz_offset: i64,
    feed_ids: Option<&[i32]>,
    label_ids: Option<&[i32]>,
    cat_ids: Option<&[i32]>,
) -> Vec<Value> {
    let fresh_max_age = prefs::resolve(prefs::FRESH_ARTICLE_MAX_AGE, rows, profile).as_int();

    if feed_ids.is_none() && label_ids.is_none() && cat_ids.is_none() {
        let stats = get_stats_by_feed(pool, uid).await;
        let tz = build_tz(rows, profile, client_tz_offset);

        let feeds = sqlx::query(
            "SELECT id, title, cat_id, last_error,
                    SUBSTRING_FOR_DATE(last_updated, 1, 19) AS last_updated
             FROM ttrss_feeds
             WHERE owner_uid = $1
             ORDER BY id ASC",
        )
        .bind(uid)
        .fetch_all(pool)
        .await
        .unwrap_or_default();

        let mut feed_counters: Vec<Value> = Vec::new();
        let mut direct_cat_counters: std::collections::HashMap<i32, (i64, i64, i64)> =
            std::collections::HashMap::new();

        for feed in &feeds {
            let id: i32 = feed.get(0);
            let Some(s) = stats.get(&id) else {
                continue;
            };
            let title: String = feed.get(1);
            let cat_id: i32 = feed.get::<Option<i32>, _>(2).unwrap_or(0);
            let last_error: String = feed.get(3);
            let last_updated: Option<String> = feed.get(4);

            feed_counters.push(format_feed(
                id,
                &title,
                &last_error,
                last_updated.as_deref(),
                s.unread,
                s.marked,
                s.published,
                icon_dir,
                &tz,
            ));

            let entry = direct_cat_counters.entry(cat_id).or_insert((0, 0, 0));
            entry.0 += s.unread;
            entry.1 += s.marked;
            entry.2 += s.published;
        }

        let global_unread: i64 = stats.values().map(|s| s.unread).sum();
        let archived = stats
            .get(&FEED_ARCHIVED)
            .map(|s| (s.unread, s.total))
            .unwrap_or((0, 0));
        let starred = (
            stats.values().map(|s| s.marked_unread).sum(),
            stats.values().map(|s| s.marked).sum(),
        );
        let published = (
            stats.values().map(|s| s.published_unread).sum(),
            stats.values().map(|s| s.published).sum(),
        );

        let mut virt_known = std::collections::HashMap::new();
        virt_known.insert(FEED_ARCHIVED, archived);
        virt_known.insert(FEED_STARRED, starred);
        virt_known.insert(FEED_PUBLISHED, published);
        virt_known.insert(FEED_ALL, (global_unread, 0));

        let mut out: Vec<Value> = Vec::new();
        out.extend(get_global(pool, uid, Some(global_unread)).await);
        out.extend(get_virt(pool, uid, fresh_max_age, &virt_known).await);
        out.extend(labels_counters(pool, uid, None).await);
        out.extend(feed_counters);
        out.extend(get_cats(pool, uid, None, fresh_max_age, Some(direct_cat_counters)).await);
        return out;
    }

    let empty_known = std::collections::HashMap::new();
    let mut out: Vec<Value> = Vec::new();
    out.extend(get_global(pool, uid, None).await);
    out.extend(get_virt(pool, uid, fresh_max_age, &empty_known).await);
    out.extend(labels_counters(pool, uid, label_ids).await);
    out.extend(
        get_feeds(
            pool,
            uid,
            feed_ids,
            icon_dir,
            rows,
            profile,
            client_tz_offset,
        )
        .await,
    );
    out.extend(get_cats(pool, uid, cat_ids, fresh_max_age, None).await);
    out
}

/// `Counters::get_global`.
async fn get_global(pool: &sqlx::PgPool, uid: i32, unread: Option<i64>) -> Vec<Value> {
    let global_unread = match unread {
        Some(n) => n,
        None => sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(int_id)
             FROM ttrss_user_entries ue
             WHERE ue.unread = true AND ue.owner_uid = $1",
        )
        .bind(uid)
        .fetch_one(pool)
        .await
        .unwrap_or(0),
    };
    let subscribed =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ttrss_feeds WHERE owner_uid = $1")
            .bind(uid)
            .fetch_one(pool)
            .await
            .unwrap_or(0);
    vec![
        json!({ "id": "global-unread", "counter": global_unread }),
        json!({ "id": "subscribed-feeds", "counter": subscribed }),
    ]
}

/// `Counters::get_virt` (the five built-in virtual feeds; no plugin-provided
/// virtual feeds in this deployment).
async fn get_virt(
    pool: &sqlx::PgPool,
    uid: i32,
    fresh_max_age: i64,
    known: &std::collections::HashMap<i32, (i64, i64)>,
) -> Vec<Value> {
    let mut out = Vec::new();
    for feed_id in [
        FEED_ARCHIVED,
        FEED_STARRED,
        FEED_PUBLISHED,
        FEED_FRESH,
        FEED_ALL,
    ] {
        let (count, auxctr) = if let Some(&(c, a)) = known.get(&feed_id) {
            (c, a)
        } else {
            let c = feed_counters(pool, uid, feed_id, false, true, true, fresh_max_age).await;
            let a = if [FEED_ARCHIVED, FEED_STARRED, FEED_PUBLISHED].contains(&feed_id) {
                feed_counters(pool, uid, feed_id, false, false, true, fresh_max_age).await
            } else {
                0
            };
            (c, a)
        };
        let mut cv = Map::new();
        cv.insert("id".into(), json!(feed_id));
        cv.insert("counter".into(), json!(count));
        cv.insert("auxcounter".into(), json!(auxctr));
        if feed_id == FEED_STARRED {
            cv.insert("markedcounter".into(), json!(auxctr));
        } else if feed_id == FEED_PUBLISHED {
            cv.insert("publishedcounter".into(), json!(auxctr));
        }
        out.push(Value::Object(cv));
    }
    out
}

/// `Counters::get_labels` (PHP body).
async fn labels_counters(pool: &sqlx::PgPool, uid: i32, label_ids: Option<&[i32]>) -> Vec<Value> {
    let rows = match label_ids {
        Some([]) => return Vec::new(),
        Some(ids) => {
            let qmarks: Vec<String> = (3..=2 + ids.len())
                .map(|i| format!("${i}"))
                .collect();
            let q = format!(
                "SELECT id, caption,
                    SUM(CASE WHEN u1.unread = true THEN 1 ELSE 0 END) AS count_unread,
                    SUM(CASE WHEN u1.marked = true THEN 1 ELSE 0 END) AS count_marked,
                    SUM(CASE WHEN u1.published = true THEN 1 ELSE 0 END) AS count_published,
                    COUNT(u1.unread) AS total
                FROM ttrss_labels2 LEFT JOIN ttrss_user_labels2 ON
                    (ttrss_labels2.id = label_id)
                        LEFT JOIN ttrss_user_entries AS u1 ON u1.ref_id = article_id AND u1.owner_uid = $1
                            WHERE ttrss_labels2.owner_uid = $2 AND ttrss_labels2.id IN ({})
                                GROUP BY ttrss_labels2.id, ttrss_labels2.caption",
                qmarks.join(",")
            );
            let mut query = sqlx::query(AssertSqlSafe(q));
            query = query.bind(uid); // u1.owner_uid (ON clause)
            query = query.bind(uid); // ttrss_labels2.owner_uid (WHERE clause)
            for id in ids {
                query = query.bind(*id);
            }
            query.fetch_all(pool).await.unwrap_or_default()
        }
        _ => sqlx::query(
            "SELECT id, caption,
                SUM(CASE WHEN u1.unread = true THEN 1 ELSE 0 END) AS count_unread,
                SUM(CASE WHEN u1.marked = true THEN 1 ELSE 0 END) AS count_marked,
                SUM(CASE WHEN u1.published = true THEN 1 ELSE 0 END) AS count_published,
                COUNT(u1.unread) AS total
            FROM ttrss_labels2 LEFT JOIN ttrss_user_labels2 ON
                (ttrss_labels2.id = label_id)
                    LEFT JOIN ttrss_user_entries AS u1 ON u1.ref_id = article_id AND u1.owner_uid = $1
                        WHERE ttrss_labels2.owner_uid = $1
                            GROUP BY ttrss_labels2.id, ttrss_labels2.caption",
        )
        .bind(uid)
        .fetch_all(pool)
        .await
        .unwrap_or_default(),
    };

    rows.iter()
        .map(|r| {
            let label_id = r.get::<i32, _>(0);
            // SUM columns are NULL for labels without articles; PHP casts to 0.
            let mut cv = Map::new();
            cv.insert("id".into(), json!(label_to_feed_id(label_id)));
            cv.insert(
                "counter".into(),
                json!(r.get::<Option<i64>, _>(2).unwrap_or(0)),
            );
            cv.insert("auxcounter".into(), json!(r.get::<i64, _>(5)));
            cv.insert(
                "markedcounter".into(),
                json!(r.get::<Option<i64>, _>(3).unwrap_or(0)),
            );
            cv.insert(
                "publishedcounter".into(),
                json!(r.get::<Option<i64>, _>(4).unwrap_or(0)),
            );
            cv.insert("description".into(), json!(r.get::<String, _>(1)));
            Value::Object(cv)
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn format_feed(
    feed_id: i32,
    title: &str,
    last_error: &str,
    last_updated: Option<&str>,
    unread: i64,
    marked: i64,
    published: i64,
    icon_dir: &std::path::Path,
    tz: &TzCtx,
) -> Value {
    let feed_id_i64 = feed_id as i64;
    let updated = crate::time::make_local_datetime(last_updated, false, tz);
    let icon_path = icon_dir.join(feed_id_i64.to_string());
    let ts = if icon_path.is_file() {
        icon_path
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    } else {
        0
    };
    let mut out = Map::new();
    out.insert("id".into(), json!(feed_id_i64));
    out.insert(
        "title".into(),
        json!(truncate_string(title, 30, "&hellip;")),
    );
    out.insert("error".into(), json!(last_error));
    out.insert("updated".into(), json!(updated));
    out.insert("counter".into(), json!(unread));
    out.insert("markedcounter".into(), json!(marked));
    out.insert("publishedcounter".into(), json!(published));
    out.insert("ts".into(), json!(ts));
    Value::Object(out)
}

/// `Counters::get_feeds` (the idiorm query, verbatim).
async fn get_feeds(
    pool: &sqlx::PgPool,
    uid: i32,
    feed_ids: Option<&[i32]>,
    icon_dir: &std::path::Path,
    rows: &[(String, Option<i32>, String)],
    profile: Option<i32>,
    client_tz_offset: i64,
) -> Vec<Value> {
    if matches!(feed_ids, Some(ids) if ids.is_empty()) {
        return Vec::new();
    }

    let tz = build_tz(rows, profile, client_tz_offset);

    let q: String = match feed_ids {
        Some(ids) => {
            let qmarks: Vec<String> = (2..=1 + ids.len()).map(|i| format!("${i}")).collect();
            format!(
                "SELECT f.id, f.title, f.last_error,
                    SUM(CASE WHEN ue.unread THEN 1 ELSE 0 END) AS count,
                    SUM(CASE WHEN ue.marked THEN 1 ELSE 0 END) AS count_marked,
                    SUM(CASE WHEN ue.published THEN 1 ELSE 0 END) AS count_published,
                    SUBSTRING_FOR_DATE(f.last_updated,1,19) AS last_updated
                FROM ttrss_feeds AS f
                INNER JOIN ttrss_user_entries AS ue ON (ue.feed_id = f.id)
                WHERE (ue.owner_uid = $1) AND f.id IN ({})
                GROUP BY f.id",
                qmarks.join(",")
            )
        }
        _ => "SELECT f.id, f.title, f.last_error,
                    SUM(CASE WHEN ue.unread THEN 1 ELSE 0 END) AS count,
                    SUM(CASE WHEN ue.marked THEN 1 ELSE 0 END) AS count_marked,
                    SUM(CASE WHEN ue.published THEN 1 ELSE 0 END) AS count_published,
                    SUBSTRING_FOR_DATE(f.last_updated,1,19) AS last_updated
                FROM ttrss_feeds AS f
                INNER JOIN ttrss_user_entries AS ue ON (ue.feed_id = f.id)
                WHERE (ue.owner_uid = $1)
                GROUP BY f.id"
            .into(),
    };
    let mut query = sqlx::query(AssertSqlSafe(q));
    query = query.bind(uid);
    if let Some(ids) = feed_ids {
        for id in ids {
            query = query.bind(*id);
        }
    }
    let rows = query.fetch_all(pool).await.unwrap_or_default();

    rows.iter()
        .map(|r| {
            let feed_id: i32 = r.get(0);
            let title: String = r.get(1);
            let last_error: String = r.get(2);
            let count: i64 = r.get(3);
            let count_marked: i64 = r.get(4);
            let count_published: i64 = r.get(5);
            let last_updated: Option<String> = r.get(6);
            format_feed(
                feed_id,
                &title,
                &last_error,
                last_updated.as_deref(),
                count,
                count_marked,
                count_published,
                icon_dir,
                &tz,
            )
        })
        .collect()
}

/// Counts articles of feeds directly in each category (without subcategories).
async fn get_direct_cat_counters(
    pool: &sqlx::PgPool,
    uid: i32,
    wanted_cat_ids: Option<&[i32]>,
    children: &std::collections::HashMap<i32, Vec<i32>>,
) -> std::collections::HashMap<i32, (i64, i64, i64)> {
    let (filter, binds): (String, Vec<i32>) = match wanted_cat_ids {
        Some(ids) => {
            let mut counted = std::collections::HashSet::new();
            let mut pending: Vec<i32> = ids.to_vec();
            while let Some(id) = pending.pop() {
                if counted.insert(id) {
                    pending.extend(children.get(&id).cloned().unwrap_or_default());
                }
            }
            if counted.is_empty() {
                ("AND f.cat_id IS NULL".to_string(), Vec::new())
            } else {
                let mut sorted: Vec<i32> = counted.into_iter().collect();
                sorted.sort_unstable();
                let qmarks: Vec<String> = (2..=1 + sorted.len()).map(|i| format!("${i}")).collect();
                (
                    format!(
                        "AND (f.cat_id IS NULL OR f.cat_id IN ({}))",
                        qmarks.join(",")
                    ),
                    sorted,
                )
            }
        }
        None => (String::new(), Vec::new()),
    };
    let mut query = sqlx::query(AssertSqlSafe(format!(
        "SELECT f.cat_id,
                SUM(CASE WHEN unread THEN 1 ELSE 0 END) AS count,
                SUM(CASE WHEN marked THEN 1 ELSE 0 END) AS count_marked,
                SUM(CASE WHEN published THEN 1 ELSE 0 END) AS count_published
         FROM ttrss_feeds f
            JOIN ttrss_user_entries ue ON (ue.feed_id = f.id)
         WHERE ue.owner_uid = $1 {filter}
         GROUP BY f.cat_id"
    )));
    query = query.bind(uid);
    for id in &binds {
        query = query.bind(id);
    }
    let own_rows = query.fetch_all(pool).await.unwrap_or_default();
    let mut own: std::collections::HashMap<i32, (i64, i64, i64)> = std::collections::HashMap::new();
    for r in &own_rows {
        own.insert(
            r.get::<Option<i32>, _>(0).unwrap_or(0),
            (
                r.get::<Option<i64>, _>(1).unwrap_or(0),
                r.get::<Option<i64>, _>(2).unwrap_or(0),
                r.get::<Option<i64>, _>(3).unwrap_or(0),
            ),
        );
    }
    own
}

/// `Counters::get_cats` — the Labels category entry, then uncategorized
/// (id 0) and the wanted categories, each with its subtree counters added.
/// The category tree and per-category counters are loaded once and summed
/// in Rust (memoised, cycle-guarded), so the query count does not grow with
/// category nesting depth.
async fn get_cats(
    pool: &sqlx::PgPool,
    uid: i32,
    cat_ids: Option<&[i32]>,
    _fresh_max_age: i64,
    direct_cat_counters: Option<std::collections::HashMap<i32, (i64, i64, i64)>>,
) -> Vec<Value> {
    if matches!(cat_ids, Some([])) {
        return Vec::new();
    }

    let mut out: Vec<Value> = vec![json!({
        "id": CAT_LABELS,
        "kind": "cat",
        "counter": cat_unread(pool, uid, CAT_LABELS, 0).await,
    })];

    let tree = sqlx::query("SELECT id, parent_cat FROM ttrss_feed_categories WHERE owner_uid = $1")
        .bind(uid)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    let mut all_cat_ids: Vec<i32> = Vec::new();
    let mut children: std::collections::HashMap<i32, Vec<i32>> = std::collections::HashMap::new();
    for r in &tree {
        let id: i32 = r.get(0);
        all_cat_ids.push(id);
        if let Some(parent) = r.get::<Option<i32>, _>(1) {
            children.entry(parent).or_default().push(id);
        }
    }
    let wanted_cat_ids: Vec<i32> = match cat_ids {
        Some(ids) => all_cat_ids
            .iter()
            .copied()
            .filter(|id| ids.contains(id))
            .collect(),
        None => all_cat_ids.clone(),
    };

    let own = match direct_cat_counters {
        Some(map) => map,
        None => {
            let filter_ids = cat_ids.map(|_| wanted_cat_ids.as_slice());
            get_direct_cat_counters(pool, uid, filter_ids, &children).await
        }
    };

    // Sum a category's own counters with all its descendants (post-order
    // work stack; `visiting` cuts cycles, `totals` memoises).
    let mut totals: std::collections::HashMap<i32, (i64, i64, i64)> =
        std::collections::HashMap::new();
    let mut visiting: std::collections::HashSet<i32> = std::collections::HashSet::new();
    let mut stack: Vec<(i32, bool)> = Vec::new();
    // Evaluate wanted cats (0 is uncategorized: no descendants).
    for root in wanted_cat_ids.iter().copied() {
        if !totals.contains_key(&root) && !visiting.contains(&root) {
            stack.push((root, false));
        }
        while let Some((cat, expanded)) = stack.pop() {
            if expanded {
                let mut total = own.get(&cat).copied().unwrap_or((0, 0, 0));
                for child in children.get(&cat).cloned().unwrap_or_default() {
                    if let Some(child_total) = totals.get(&child) {
                        total.0 += child_total.0;
                        total.1 += child_total.1;
                        total.2 += child_total.2;
                    }
                }
                totals.insert(cat, total);
                visiting.remove(&cat);
            } else if !totals.contains_key(&cat) && !visiting.contains(&cat) {
                visiting.insert(cat);
                stack.push((cat, true));
                for child in children.get(&cat).cloned().unwrap_or_default() {
                    if !totals.contains_key(&child) && !visiting.contains(&child) {
                        stack.push((child, false));
                    }
                }
            }
        }
    }

    for id in std::iter::once(0).chain(wanted_cat_ids.iter().copied()) {
        let (unread, marked, published) = if id == 0 {
            own.get(&0).copied().unwrap_or((0, 0, 0))
        } else {
            totals.get(&id).copied().unwrap_or((0, 0, 0))
        };
        let mut out_r = Map::new();
        out_r.insert("id".into(), json!(id));
        out_r.insert("kind".into(), json!("cat"));
        out_r.insert("markedcounter".into(), json!(marked));
        out_r.insert("publishedcounter".into(), json!(published));
        out_r.insert("counter".into(), json!(unread));
        out.push(Value::Object(out_r));
    }
    out
}

/// `Feeds::_get_counters` (the general form; `is_cat` routes to the cat
/// unread counters). `feed_is_int` is PHP's `$n_feed === Feeds::FEED_ARCHIVED`
/// strictness: string feeds (e.g. `"0"`) take `feed_id = 0`, not
/// `feed_id IS NULL`.
async fn feed_counters(
    pool: &sqlx::PgPool,
    uid: i32,
    n_feed: i32,
    is_cat: bool,
    unread_only: bool,
    feed_is_int: bool,
    fresh_max_age: i64,
) -> i64 {
    if is_cat {
        return cat_unread(pool, uid, n_feed, fresh_max_age).await;
    }
    if n_feed < PLUGIN_FEED_BASE_INDEX && n_feed > LABEL_BASE_INDEX {
        // plugin virtual feeds — none in this deployment
        return 0;
    }
    if n_feed == FEED_RECENTLY_READ {
        return 0;
    }

    let unread_qpart = if unread_only { "unread = true" } else { "true" };

    let (match_part, need_entries) = match n_feed {
        FEED_STARRED => ("marked = true".to_string(), false),
        FEED_PUBLISHED => ("published = true".to_string(), false),
        FEED_FRESH => (
            format!(
                "unread = true AND score >= 0 AND date_entered > NOW() - INTERVAL '{fresh_max_age} hour'"
            ),
            true,
        ),
        FEED_ALL => ("true".to_string(), false),
        n if n >= 0 => {
            if n == FEED_ARCHIVED && feed_is_int {
                ("feed_id IS NULL".to_string(), false)
            } else {
                (format!("feed_id = {n}"), false)
            }
        }
        n if n < LABEL_BASE_INDEX => {
            // labels — handled by the dedicated counter below
            return label_unread(pool, uid, feed_to_label_id(n)).await;
        }
        _ => return 0,
    };

    let sql = if need_entries {
        format!(
            "SELECT count(int_id) AS unread FROM ttrss_user_entries,ttrss_entries
             WHERE ttrss_entries.id = ttrss_user_entries.ref_id
               AND {unread_qpart} AND ({match_part}) AND ttrss_user_entries.owner_uid = $1"
        )
    } else {
        format!(
            "SELECT count(int_id) AS unread FROM ttrss_user_entries
             WHERE {unread_qpart} AND ({match_part}) AND ttrss_user_entries.owner_uid = $1"
        )
    };
    sqlx::query_scalar::<_, i64>(AssertSqlSafe(sql))
        .bind(uid)
        .fetch_one(pool)
        .await
        .unwrap_or(0)
}

/// `Feeds::_get_counters(int|string $n_feed, …)` — a n_feed id **or** a tag name.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FeedOrTag<'a> {
    /// A numeric feed id (real, virtual, or label reference).
    Feed(i32),
    /// A tag name (`ttrss_tags.tag_name`).
    Tag(&'a str),
}

impl FeedOrTag<'_> {
    /// PHP `(int) $feed`.
    pub fn as_int(self) -> i64 {
        match self {
            FeedOrTag::Feed(n) => n as i64,
            FeedOrTag::Tag(s) => php_int_cast(s),
        }
    }
}

/// PHP `is_numeric()` (the form relevant here: optional sign, digits and a
/// single dot; no exponents needed by the callers).
fn php_is_numeric(s: &str) -> bool {
    let t = s.trim();
    let t = t.strip_prefix(['+', '-']).unwrap_or(t);
    !t.is_empty()
        && t.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && t.bytes().any(|b| b.is_ascii_digit())
}

/// `Feeds::_get_counters` (the tag branch of the `$feed != "0" &&
/// $n_feed == 0` case).
async fn tag_counters(pool: &sqlx::PgPool, uid: i32, unread_only: bool, tag: &str) -> i64 {
    let unread_qpart = if unread_only { "unread = true" } else { "true" };
    let n: Option<i64> = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT SUM((SELECT COUNT(int_id)
            FROM ttrss_user_entries,ttrss_entries WHERE int_id = post_int_id
                AND ref_id = id AND {unread_qpart})) AS count FROM ttrss_tags
            WHERE owner_uid = $1 AND tag_name = $2"
    )))
    .bind(uid)
    .bind(tag)
    .fetch_one(pool)
    .await
    .unwrap_or(None);
    // `SUM()` is NULL when the tag has no rows.
    n.unwrap_or(0)
}

/// `Feeds::_get_counters` (public form of the PHP static; the session uid is
/// explicit, the session profile is unavailable in this context so the
/// `FRESH_ARTICLE_MAX_AGE` pref resolves against the default profile —
/// matching the integration-test session, which carries no profile).
pub async fn get_counters(
    db: &Db,
    uid: i32,
    feed: FeedOrTag<'_>,
    is_cat: bool,
    unread_only: bool,
    owner_uid: Option<i32>,
) -> i64 {
    let pool = db.pool();
    let n_feed: i32 = feed.as_int() as i32;
    // `if (!$owner_uid) $owner_uid = $_SESSION["uid"]`
    let owner = match owner_uid {
        Some(u) if u != 0 => u,
        _ => uid,
    };
    if is_cat {
        return cat_unread(pool, owner, n_feed, 0).await;
    }
    // `is_numeric($feed) && $feed < PLUGIN_FEED_BASE_INDEX && $feed >
    // LABEL_BASE_INDEX` — plugin virtual feeds (none in this deployment).
    let numeric = matches!(feed, FeedOrTag::Feed(_))
        || matches!(feed, FeedOrTag::Tag(s) if php_is_numeric(s));
    if numeric && n_feed < PLUGIN_FEED_BASE_INDEX && n_feed > LABEL_BASE_INDEX {
        return 0;
    }
    if n_feed == FEED_RECENTLY_READ {
        return 0;
    }
    // tags: `$feed != "0" && $n_feed == 0`
    if let FeedOrTag::Tag(s) = feed
        && s != "0"
        && n_feed == 0
    {
        return tag_counters(pool, owner, unread_only, s).await;
    }
    let fresh_max_age = if n_feed == FEED_FRESH {
        let rows = prefs::load_rows(db, owner, None).await;
        prefs::resolve(prefs::FRESH_ARTICLE_MAX_AGE, &rows, None).as_int()
    } else {
        0
    };
    feed_counters(
        pool,
        owner,
        n_feed,
        false,
        unread_only,
        matches!(feed, FeedOrTag::Feed(_)),
        fresh_max_age,
    )
    .await
}

/// `Counters::get_all` (PHP) — the full counter list for the session user.
pub async fn get_all(db: &Db, uid: i32, icon_dir: &std::path::Path) -> Vec<Value> {
    let rows = prefs::load_rows(db, uid, None).await;
    all_counters(db.pool(), uid, None, &rows, icon_dir, 0, None, None, None).await
}

/// `Counters::get_conditional` (PHP) — global + virtual + the given labels
/// and feeds + the categories of the given feeds.
pub async fn get_conditional(
    db: &Db,
    uid: i32,
    feed_ids: Option<&[i32]>,
    label_ids: Option<&[i32]>,
    icon_dir: &std::path::Path,
) -> Vec<Value> {
    let rows = prefs::load_rows(db, uid, None).await;
    // `is_array($feed_ids) ? Feeds::_cats_of($feed_ids, uid, true) : null`
    // (an empty list yields an empty category list, not the full one).
    let cat_ids: Option<Vec<i32>> = match feed_ids {
        Some(ids) => Some(if ids.is_empty() {
            Vec::new()
        } else {
            cats_of(db.pool(), uid, ids, true).await
        }),
        None => None,
    };
    all_counters(
        db.pool(),
        uid,
        None,
        &rows,
        icon_dir,
        0,
        feed_ids,
        label_ids,
        cat_ids.as_deref(),
    )
    .await
}

/// `Counters::get_labels` (PHP) — the label counter entries (all labels when
/// `label_ids` is `None`, the given subset otherwise).
pub async fn get_labels(db: &Db, uid: i32, label_ids: Option<&[i32]>) -> Vec<Value> {
    labels_counters(db.pool(), uid, label_ids).await
}

/// `Feeds::_get_label_unread`.
async fn label_unread(pool: &sqlx::PgPool, uid: i32, label_id: i32) -> i64 {
    sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(DISTINCT article_id) FROM ttrss_user_entries ue, ttrss_user_labels2 l
         WHERE article_id = ref_id AND unread IS true AND ue.owner_uid = $1 AND l.label_id = $2",
    )
    .bind(uid)
    .bind(label_id)
    .fetch_one(pool)
    .await
    .unwrap_or(0)
}

/// `Feeds::_get_cat_unread` (real cats + the special LABELS/UNCATEGORIZED ids).
async fn cat_unread(pool: &sqlx::PgPool, uid: i32, cat: i32, _fresh_max_age: i64) -> i64 {
    if cat >= 0 {
        let n = sqlx::query_scalar::<_, Option<i64>>(
            "SELECT SUM(CASE WHEN unread THEN 1 ELSE 0 END)
             FROM ttrss_user_entries
             WHERE feed_id IN (SELECT id FROM ttrss_feeds
                WHERE (cat_id = $2 OR ($2 IS NULL AND cat_id IS NULL))
                AND owner_uid = $1)
             AND owner_uid = $1",
        )
        .bind(uid)
        .bind(if cat == 0 { None } else { Some(cat) })
        .fetch_one(pool)
        .await
        .unwrap_or(None);
        return n.unwrap_or(0);
    } else if cat == CAT_LABELS {
        return sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(DISTINCT article_id)
             FROM ttrss_user_entries ue, ttrss_user_labels2 l
             WHERE article_id = ref_id AND unread IS true AND ue.owner_uid = $1",
        )
        .bind(uid)
        .fetch_one(pool)
        .await
        .unwrap_or(0);
    }
    0
}

/// PHP `Feeds::_get_child_cats` — all descendant category ids of `cat`
/// (single recursive CTE; `UNION` dedupes, so category cycles terminate).
pub async fn child_cats(pool: &sqlx::PgPool, uid: i32, cat: i32) -> Vec<i32> {
    sqlx::query(
        "WITH RECURSIVE child_cats AS (
            SELECT id FROM ttrss_feed_categories
                WHERE parent_cat = $1 AND owner_uid = $2
            UNION
            SELECT fc.id FROM ttrss_feed_categories fc
                JOIN child_cats cc ON (fc.parent_cat = cc.id)
                WHERE fc.owner_uid = $2
         )
         SELECT id FROM child_cats",
    )
    .bind(cat)
    .bind(uid)
    .fetch_all(pool)
    .await
    .unwrap_or_default()
    .iter()
    .map(|r| r.get::<i32, _>(0))
    .collect()
}

/// PHP `Feeds::_get_cat_children_unread` — the total unread across all
/// *descendant* categories of `cat` (one query over the descendant set).
pub async fn cat_children_unread(pool: &sqlx::PgPool, uid: i32, cat: i32) -> i64 {
    let child_cats = child_cats(pool, uid, cat).await;
    if child_cats.is_empty() {
        return 0;
    }
    let qmarks: Vec<String> = (2..=1 + child_cats.len())
        .map(|i| format!("${i}"))
        .collect();
    let q = format!(
        "SELECT COUNT(*) FROM ttrss_user_entries ue
            JOIN ttrss_feeds f ON (f.id = ue.feed_id)
         WHERE f.cat_id IN ({}) AND ue.unread = true AND ue.owner_uid = $1",
        qmarks.join(",")
    );
    let mut query = sqlx::query_scalar::<_, i64>(AssertSqlSafe(q));
    query = query.bind(uid);
    for id in &child_cats {
        query = query.bind(id);
    }
    query.fetch_one(pool).await.unwrap_or(0)
}
/// `Feeds::_cats_of` — distinct cats of the given feeds (+ parent cats when
/// `with_parents`).
/// `Feeds::_cats_of` — unique ids of the categories containing `feeds`
/// (uncategorized as 0), plus all ancestors when `with_parents`. One
/// recursive CTE; `UNION` dedupes and stops the recursion on cycles.
pub async fn cats_of(pool: &sqlx::PgPool, uid: i32, feeds: &[i32], with_parents: bool) -> Vec<i32> {
    if feeds.is_empty() {
        return Vec::new();
    }
    let qmarks: Vec<String> = (2..=1 + feeds.len()).map(|i| format!("${i}")).collect();
    let (parents_qpart, extra_bind) = if with_parents {
        (
            "UNION
                SELECT fc.parent_cat FROM ttrss_feed_categories fc
                    JOIN cats c ON (fc.id = c.id)
                    WHERE fc.owner_uid = $X AND fc.parent_cat IS NOT NULL"
                .to_string(),
            true,
        )
    } else {
        (String::new(), false)
    };
    let mut q = format!(
        "WITH RECURSIVE cats AS (
            SELECT DISTINCT cat_id AS id FROM ttrss_feeds
                WHERE owner_uid = $1 AND id IN ({})
            {parents_qpart}
         )
         SELECT id FROM cats",
        qmarks.join(",")
    );
    // The parent arm binds `uid` again; number it after the feed ids.
    if extra_bind {
        q = q.replace("$X", &format!("${}", feeds.len() + 2));
    }
    let mut query = sqlx::query_scalar::<_, Option<i32>>(AssertSqlSafe(q));
    query = query.bind(uid);
    for id in feeds {
        query = query.bind(id);
    }
    if extra_bind {
        query = query.bind(uid);
    }
    query
        .fetch_all(pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|id| id.unwrap_or(0))
        .collect()
}

/// `Feeds::_get_parent_cats` — ancestor chain, nearest first (iterative;
/// a cycle would loop forever, so guard with the visited set).
pub(crate) async fn parent_cats(pool: &sqlx::PgPool, uid: i32, cat: i32) -> Vec<i32> {
    let mut rv = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut current = cat;
    while seen.insert(current) {
        let parent: Option<i32> = sqlx::query_scalar(
            "SELECT parent_cat FROM ttrss_feed_categories
             WHERE id = $1 AND owner_uid = $2 AND parent_cat IS NOT NULL",
        )
        .bind(current)
        .bind(uid)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
        match parent {
            Some(p) => {
                rv.push(p);
                current = p;
            }
            None => break,
        }
    }
    rv
}

#[cfg(test)]
mod tests {
    use super::*;

    // `parse_id_list` — the `feed_ids[]` / `label_ids[]` reader. PHP's
    // `$_REQUEST['feed_ids']` is an array (from the `[]` field) or a CSV
    // string; `Handler::_param_to_int_array` handles both.

    #[test]
    fn array_param() {
        // `feed_ids[]=36` → `Value::Array(["36"])`, `feed_id_count=1`.
        assert_eq!(
            parse_id_list(Some(&json!(1)), Some(&json!(["36"]))),
            Some(vec![36])
        );
    }

    #[test]
    fn array_param_multi() {
        assert_eq!(
            parse_id_list(Some(&json!(2)), Some(&json!(["36", "7"]))),
            Some(vec![36, 7])
        );
    }

    #[test]
    fn csv_string_param() {
        assert_eq!(
            parse_id_list(Some(&json!(3)), Some(&json!("1,2,3"))),
            Some(vec![1, 2, 3])
        );
    }

    #[test]
    fn absent_count() {
        // `feed_id_count` absent (JS sends -1 for a null list) → null (all).
        assert_eq!(parse_id_list(None, None), None);
        assert_eq!(parse_id_list(Some(&json!(-1)), None), None);
    }

    #[test]
    fn empty_list() {
        // `feed_id_count=0` with no ids → empty list (not null).
        assert_eq!(parse_id_list(Some(&json!(0)), None), Some(Vec::new()));
        assert_eq!(
            parse_id_list(Some(&json!(0)), Some(&json!([]))),
            Some(Vec::new())
        );
    }

    #[test]
    fn non_int_rejects_all() {
        // PHP: a non-int token rejects the whole input (null).
        assert_eq!(
            parse_id_list(Some(&json!(2)), Some(&json!(["36", "x"]))),
            None
        );
        assert_eq!(parse_id_list(Some(&json!(2)), Some(&json!("36,abc"))), None);
    }
}
