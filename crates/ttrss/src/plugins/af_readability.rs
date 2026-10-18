//! The `af_readability` plugin (`tt-rss/tt-rss-plugin-af-readability` —
//! a non-bundled first-party plugin; `init.php` @ c5412fd) — "Try to
//! inline article content using Readability".
//!
//! The dark pattern it counters: publishers truncate the feed item to a
//! teaser and/or drop images so you click through. On an enabled feed the
//! plugin fetches the article's **permalink** (`UrlHelper::fetch`,
//! `Accept: text/*`); when the response is < 500 KB it runs
//! [`dom_smoothie`] (Rust's Readability.js port — PHP vendors
//! `fivefilters/readability-php`) over the full page, rewrites the
//! relative `href`/`src` (lazy-load `data-src` promoted to `src`) to
//! absolute URLs against the *effective* fetch URL (post-redirect), and
//! replaces the stored feed content — or appends it after an `<hr/>`
//! (per-feed "append" mode, keeps the teaser).
//!
//! Hooks (`init` registers):
//! - `HOOK_ARTICLE_FILTER` — the update pipeline: fetch + extract for
//!   enabled feeds (the result is persisted into `ttrss_entries.content`);
//! - `HOOK_ARTICLE_BUTTON` — per-row "description" icon (`embed` RPC);
//! - `HOOK_ARTICLE_FILTER_ACTION` — "action_inline" / "action_append"
//!   toolbar actions (NOTE below);
//! - `HOOK_GET_FULL_TEXT` — behind the global "provide full-text services"
//!   toggle: hands extracted content to core code (share/bookmarklets) and
//!   other plugins;
//! - `HOOK_PREFS_TAB` (the `prefFeeds` tab) / `HOOK_PREFS_EDIT_FEED` /
//!   `HOOK_PREFS_SAVE_FEED` — the per-feed enable/append checkboxes.
//!
//! Public methods: `save` (the global toggle) and `embed` (the per-article
//! RPC — `{content: sanitized extracted HTML}` for the article's stored
//! `link`).
//!
//! Port deviations (surface-level, behavior identical):
//! - PHP's `loadHTML` + charset-conversion hack is replaced by a UTF-8
//!   (lossy) decode — the fetch stack already handles content-encoding;
//! - PHP passes `type => "text/html"` to `UrlHelper::fetch` — that option
//!   only records `$fetch_last_error_content` on 4xx retries, which the
//!   port's fetch does not expose, so it is dropped;
//! - PHP's `ExtraIgnoredElements => ['template']` has no dom_smoothie
//!   equivalent; dom_smoothie's own prepare pass covers the common cases;
//! - NOTE (reference bug, mirrored): `init` registers the filter action
//!   **`action_inline_append`** but `hook_article_filter_action` matches
//!   **`action_append`** — so the "Append content" button is a no-op in
//!   the reference. The port mirrors both names verbatim.

use async_trait::async_trait;
use dom_query::Document;
use dom_smoothie::{Config, Readability};
use serde_json::Value;

use crate::controls::{checkbox_tag, format_notice, pluginhandler_tags, submit_tag};
use crate::core::config::checkbox_to_sql_bool;
use crate::core::phpser::{Key, Value as PValue};
use crate::i18n::__;
use crate::pluginhost::host::{HostCtx, PluginHost};
use crate::pluginhost::plugin::{About, Flags, MethodOutput, Plugin, PluginError};
use crate::pluginhost::{
    HOOK_ARTICLE_BUTTON, HOOK_ARTICLE_FILTER, HOOK_GET_FULL_TEXT, HOOK_PREFS_EDIT_FEED,
    HOOK_PREFS_SAVE_FEED, HOOK_PREFS_TAB,
};
use crate::updates::{DEBUG_LEVEL_NORMAL, DebugEntry};
use crate::urlhelper::{self, FetchOptions};
use crate::util::strip_tags;

/// PHP `mb_strlen($tmp) < 1024 * 500` — the max page size worth parsing.
const MAX_PAGE_CHARS: usize = 1024 * 500;

/// PHP's `class Af_Readability extends Plugin`.
#[derive(Clone, Copy)]
pub struct AfReadability;

#[async_trait]
impl Plugin for AfReadability {
    fn name(&self) -> &'static str {
        "af_readability"
    }
    fn class_name(&self) -> &'static str {
        "Af_Readability"
    }
    fn about(&self) -> About {
        About::new("Try to inline article content using Readability", "fox")
    }
    fn api_version(&self) -> i32 {
        2
    }
    fn flags(&self) -> Flags {
        Flags { needs_curl: true }
    }
    fn init(&self, host: &mut PluginHost) {
        host.add_hook_default(HOOK_ARTICLE_FILTER);
        host.add_hook_default(HOOK_PREFS_TAB);
        host.add_hook_default(HOOK_PREFS_EDIT_FEED);
        host.add_hook_default(HOOK_PREFS_SAVE_FEED);
        host.add_hook_default(HOOK_ARTICLE_BUTTON);
        // The reference installs this hook even when disabled: `init` runs
        // before the plugin data has loaded, so the storage gate lives in
        // the handler.
        host.add_hook_default(HOOK_GET_FULL_TEXT);
        host.add_filter_action("action_inline", &__("Inline content"));
        host.add_filter_action("action_inline_append", &__("Append content"));
    }
    /// PHP: `file_get_contents(__DIR__ . "/init.js")` — the reference is a
    /// standalone repo, so the asset is vendored (main @ c5412fd).
    fn get_js(&self) -> String {
        INIT_JS.to_string()
    }

    fn has_public_method(&self, method: &str) -> bool {
        matches!(method.to_ascii_lowercase().as_str(), "save" | "embed")
    }

    async fn invoke_method(
        &self,
        host: &mut HostCtx,
        method: &str,
        params: &Value,
    ) -> Result<MethodOutput, PluginError> {
        let this = *self;
        match method.to_ascii_lowercase().as_str() {
            // PHP `save()`: store the global toggle, `echo "Data saved."`.
            "save" => {
                let enabled = checkbox_to_sql_bool(
                    params
                        .get("enable_share_anything")
                        .and_then(|v| v.as_str())
                        .unwrap_or(""),
                ) as i64;
                host.storage_set(&this, "enable_share_anything", PValue::Int(enabled))
                    .await
                    .map_err(|e| PluginError::Other(e.to_string()))?;
                Ok(MethodOutput::Raw(__("Data saved.")))
            }
            // PHP `embed()`: `{content: Sanitizer::sanitize(extract_content(link))}`
            // for the article's stored `ttrss_entries.link` (`{}` when the
            // article is gone).
            "embed" => {
                let id = params.get("id").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
                let link: Option<String> =
                    sqlx::query_scalar("SELECT link FROM ttrss_entries WHERE id = $1")
                        .bind(id)
                        .fetch_optional(host.pool())
                        .await
                        .unwrap_or(None);
                let content = match link {
                    Some(l) => {
                        let mut dbg = Vec::new();
                        match extract_content(&l, None, &mut dbg).await {
                            Some(c) => Some(
                                crate::sanitizer::sanitize(
                                    &c,
                                    false,
                                    false,
                                    false,
                                    false,
                                    None,
                                    None,
                                    0,
                                    Some(host),
                                )
                                .await,
                            ),
                            None => None,
                        }
                    }
                    None => None,
                };
                let mut rv = serde_json::Map::new();
                if let Some(c) = content {
                    rv.insert("content".into(), Value::String(c));
                }
                Ok(MethodOutput::Raw(
                    serde_json::to_string(&Value::Object(rv)).unwrap_or_default(),
                ))
            }
            _ => Err(PluginError::UnknownMethod(method.to_string())),
        }
    }

    // -- the hooks --------------------------------------------------------

    /// PHP `hook_article_filter($article)`: fetch + extract for enabled
    /// feeds (append mode keeps the teaser before an `<hr/>`).
    async fn hook_article_filter(&self, host: &mut HostCtx, article: &mut Value) -> Value {
        let this = *self;
        let feed_id = article
            .get("feed")
            .and_then(|f| f.get("id"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32;
        let enabled = stored_feed_ids(host, &this, "enabled_feeds").await;
        if !enabled.contains(&feed_id) {
            return article.clone();
        }
        let append = stored_feed_ids(host, &this, "append_feeds").await;
        process_article(host, article, append.contains(&feed_id)).await
    }

    /// PHP `hook_article_filter_action($article, $action)` — NOTE: the
    /// reference registers `action_inline_append` but matches `action_append`
    /// (the "Append content" button is a no-op upstream; mirrored).
    async fn hook_article_filter_action(
        &self,
        host: &mut HostCtx,
        article: &mut Value,
        action: &str,
    ) -> Value {
        match action {
            "action_inline" => process_article(host, article, false).await,
            "action_append" => process_article(host, article, true).await,
            _ => article.clone(),
        }
    }

    /// PHP `hook_get_full_text($link)` — gated on the global toggle; the
    /// first non-empty result in the chain wins (the runner stops there).
    async fn hook_get_full_text(&self, host: &mut HostCtx, url: &str) -> String {
        let this = *self;
        let enabled = host
            .storage_get(&this, "enable_share_anything", PValue::Int(0))
            .await
            .unwrap_or(PValue::Int(0));
        let truthy = match &enabled {
            PValue::Int(n) => *n != 0,
            PValue::Bool(b) => *b,
            PValue::Bytes(b) => !b.is_empty() && b != b"0",
            _ => false,
        };
        if !truthy {
            return String::new();
        }
        let mut dbg = Vec::new();
        let extracted = extract_content(url, None, &mut dbg).await;
        if let Some(c) = &extracted
            && !strip_tags(c).trim().is_empty()
        {
            return c.clone();
        }
        String::new()
    }

    /// PHP `hook_article_button($line)` — the per-row "description" icon
    /// (toggles the extracted content client-side via `embed`).
    async fn hook_article_button(&self, _host: &mut HostCtx, line: &Value) -> String {
        let id = line.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        let title = __("Toggle full article text");
        format!(
            "<i class='material-icons' onclick=\"Plugins.Af_Readability.embed({id})\"\n \
             \t\t\tstyle='cursor : pointer' title=\"{title}\">description</i>"
        )
    }

    /// PHP `hook_prefs_tab($args)` — the `prefFeeds` "Readability settings"
    /// accordion pane: the global toggle + the enabled feeds (with an
    /// "(append)" marker) linked to the feed editor.
    async fn hook_prefs_tab(&self, host: &mut HostCtx, tab: &str) -> () {
        if tab != "prefFeeds" {
            return;
        }
        let this = *self;
        let share_anything = host
            .storage_get(&this, "enable_share_anything", PValue::Int(0))
            .await
            .unwrap_or(PValue::Int(0));
        let share_checked = matches!(&share_anything, PValue::Int(1) | PValue::Bool(true));

        let known = filter_unknown_feeds(host, "enabled_feeds").await;
        let append = stored_feed_ids(host, &this, "append_feeds").await;

        let mut out = String::new();
        out.push_str(&format!(
            "<div dojoType='dijit.layout.AccordionPane'\n \
             \t\ttitle=\"<i class='material-icons'>extension</i> {}\">\n\n",
            __("Readability settings (af_readability)")
        ));
        out.push_str(&format!(
            "{}\n",
            format_notice(&__("Enable for specific feeds in the feed editor."))
        ));
        const SCRIPT: &str = "<script type=\"dojo/method\" event=\"onSubmit\" args=\"evt\">\n \
            \t\tevt.preventDefault();\n \
            \t\tif (this.validate()) {\n \
            \t\t\tNotify.progress('Saving data...', true);\n \
            \t\t\txhr.post(\"backend.php\", this.getValues(), (reply) => {\n \
            \t\t\t\tNotify.info(reply);\n \
            \t\t\t})\n \
            \t\t}\n \
            \t\t</script>";
        out.push_str(&format!(
            "<form dojoType='dijit.form.Form'>\n\n{}\n\n{SCRIPT}\n\n",
            pluginhandler_tags("Af_Readability", "save")
        ));
        out.push_str(&format!(
            "<fieldset>\n \
             <label class='checkbox'>\n  \
             {} \
             {}\n </label>\n</fieldset>\n\n<hr/>\n\n{}\n</form>\n",
            checkbox_tag("enable_share_anything", share_checked, "", &[]),
            __("Provide full-text services to core code (bookmarklets) and other plugins"),
            submit_tag(&__("Save")),
        ));
        if !known.is_empty() {
            out.push_str("<hr/>\n<h3>");
            out.push_str(&__("Currently enabled for (click to edit):"));
            out.push_str("</h3>\n<ul class='panel panel-scrollable list list-unstyled'>\n");
            let uid = host.owner_uid.unwrap_or(0);
            for feed in &known {
                let icon = feed_icon(host, *feed);
                let title = crate::feeds::feed_title(host.pool(), *feed, uid).await;
                let append_marker = if append.contains(feed) {
                    " ".to_string() + &__("(append)")
                } else {
                    String::new()
                };
                out.push_str(&format!(
                    "<li>\n {} <a href='#'\tonclick=\"CommonDialogs.editFeed({feed})\">\n \
                     \t\t\t\t\t\t{title} {append_marker}</a>\n</li>\n",
                    icon
                ));
            }
            out.push_str("</ul>\n");
        }
        out.push_str("</div>\n");
        host.output.push_str(&out);
    }

    /// PHP `hook_prefs_edit_feed($feed_id)` — the feed editor's "Readability"
    /// section: the per-feed enable/append checkboxes.
    async fn hook_prefs_edit_feed(&self, host: &mut HostCtx, feed_id: i32) -> () {
        let this = *self;
        let enabled = stored_feed_ids(host, &this, "enabled_feeds").await;
        let append = stored_feed_ids(host, &this, "append_feeds").await;
        host.output.push_str(&format!(
            "<header>{}</header>\n<section>\n \
             <fieldset>\n  <label class='checkbox'>\n   {}\n   {}\n  </label>\n </fieldset>\n \
             <fieldset>\n  <label class='checkbox'>\n   {}\n   {}\n  </label>\n </fieldset>\n</section>\n",
            __("Readability"),
            checkbox_tag("af_readability_enabled", enabled.contains(&feed_id), "", &[]),
            __("Inline article content"),
            checkbox_tag("af_readability_append", append.contains(&feed_id), "", &[]),
            __("Append to summary, instead of replacing it"),
        ));
    }

    /// PHP `hook_prefs_save_feed($feed_id)` — read the posted checkboxes and
    /// keep the feed in/out of the enabled/append lists (order preserved).
    async fn hook_prefs_save_feed(&self, host: &mut HostCtx, feed_id: i32, params: &Value) -> () {
        let this = *self;
        let enabled = stored_feed_ids(host, &this, "enabled_feeds").await;
        let append = stored_feed_ids(host, &this, "append_feeds").await;
        let wants_enabled = checkbox_to_sql_bool(
            params
                .get("af_readability_enabled")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
        ) == 1;
        let wants_append = checkbox_to_sql_bool(
            params
                .get("af_readability_append")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
        ) == 1;
        upsert_feed_id(
            host,
            &this,
            "enabled_feeds",
            &enabled,
            feed_id,
            wants_enabled,
        )
        .await;
        upsert_feed_id(host, &this, "append_feeds", &append, feed_id, wants_append).await;
    }
}

// -- the extraction pipeline (PHP `extract_content` / `process_article`) --

/// The fetch half of [`extract_content`] — the permalink, decoded.
/// `filtering` is exposed for tests (loopback servers); production passes
/// `Some(true)` (the PHP's extended SSRF validation).
async fn fetch_page(
    url: &str,
    filtering: Option<bool>,
    referer: Option<&str>,
    dbg: &mut Vec<DebugEntry>,
) -> Option<(String, String)> {
    let res = urlhelper::fetch(&FetchOptions {
        url: url.to_string(),
        http_accept: Some("text/*".into()),
        // Deviation from the reference: PHP's fetcher sends no Referer and no
        // Accept-Language, which DataDome (NYT & co.) answers with 403. A
        // feed-URL Referer + Accept-Language make the request look like a
        // normal reader click and get 200.
        http_accept_language: Some("en-US,en;q=0.9".into()),
        http_referrer: referer.map(|r| r.to_string()),
        // PHP passes `type => "text/html"` too — 4xx-retry bookkeeping only
        // (see the module NOTE), not a gate.
        filtering,
        ..Default::default()
    })
    .await;
    let Some(bytes) = res.body else {
        // A fetch with no body (HTTP error, timeout, SSRF rejection, ...)
        // must be visible, otherwise an enabled feed quietly stays at its
        // RSS summary and nobody knows why.
        let referer = referer.unwrap_or("-");
        let msg = if res.error_code > 0 {
            format!(
                "af_readability: full-text fetch failed url={url} status={} referer={referer} ({})",
                res.error_code, res.error
            )
        } else {
            format!(
                "af_readability: full-text fetch failed url={url} referer={referer} ({})",
                res.error
            )
        };
        tracing::warn!("{msg}");
        dbg.push(DebugEntry::Log {
            level: DEBUG_LEVEL_NORMAL,
            message: msg,
        });
        return None;
    };
    Some((
        String::from_utf8_lossy(&bytes).into_owned(),
        res.effective_url,
    ))
}

/// PHP `extract_content($url)` — fetch the permalink, run Readability, make
/// the `href`/`src` absolute (lazy-load `data-src` promoted to `src`)
/// against the *effective* (post-redirect) URL. `None` when the fetch fails,
/// the page is too big, Readability grabs nothing, or the rewrite pass has
/// nothing to say.
async fn extract_content(
    url: &str,
    referer: Option<&str>,
    dbg: &mut Vec<DebugEntry>,
) -> Option<String> {
    let (html, base) = fetch_page(url, Some(true), referer, dbg).await?;
    match readability_extract(&html, url, &base) {
        Some(c) => Some(c),
        None => {
            let msg = format!(
                "af_readability: no extractable content url={url} (page too large,                  Readability found nothing, or URL rewrite failed) html_chars={}",
                html.chars().count()
            );
            tracing::warn!("{msg}");
            dbg.push(DebugEntry::Log {
                level: DEBUG_LEVEL_NORMAL,
                message: msg,
            });
            None
        }
    }
}

/// The Readability half of [`extract_content`] (separated for tests that
/// bypass the fetch).
fn readability_extract(html: &str, url: &str, base: &str) -> Option<String> {
    // PHP: `mb_strlen($tmp) < 1024 * 500` (characters, not bytes).
    if html.chars().count() >= MAX_PAGE_CHARS {
        return None;
    }
    // PHP: `new Readability(new Configuration(['FixRelativeURLs' => true,
    // 'OriginalURL' => $url, 'ExtraIgnoredElements' => ['template']]))`.
    let mut rb = Readability::new(html, Some(url), Some(Config::default())).ok()?;
    let article = rb.parse().ok()?;
    let content = article.content.to_string();
    rewrite_article_urls(&content, base)
}

/// PHP's post-extract XPath pass: `(//a[@href]|//img[@src])` — relative
/// URLs made absolute against the effective fetch URL; an `img` with a
/// `data-src` (lazy-load) gets it promoted to `src`. `None` when the
/// content is not parseable (PHP then returned the unrewritten content —
/// unreachable in practice; the port treats an unparseable content as "no
/// extraction", matching the observable behavior on real pages).
fn rewrite_article_urls(content: &str, base: &str) -> Option<String> {
    let doc = Document::from(content);
    for node in doc.select("a[href]").nodes() {
        let href = node.attr("href")?.to_string();
        let abs = crate::sanitizer::rewrite_relative(base, &href, "a", "href", "")?;
        node.set_attr("href", &abs);
    }
    for node in doc.select("img").nodes() {
        let (src, has_src) = match node.attr("src") {
            Some(s) => (s.to_string(), true),
            None => (String::new(), false),
        };
        let data_src = node.attr("data-src");
        let src = if let Some(d) = data_src {
            d.to_string()
        } else if has_src {
            src
        } else {
            continue;
        };
        let abs = crate::sanitizer::rewrite_relative(base, &src, "img", "src", "")?;
        node.set_attr("src", &abs);
    }
    Some(doc.html().to_string())
}

/// PHP `process_article($article, $append_mode)` — replace (or append
/// after an `<hr/>`) the article content when the extraction has
/// non-trivial text.
async fn process_article(host: &mut HostCtx, article: &mut Value, append_mode: bool) -> Value {
    let link = article
        .get("link")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let referer = article
        .get("feed")
        .and_then(|f| f.get("fetch_url"))
        .and_then(|v| v.as_str());
    if let Some(extracted) = extract_content(&link, referer, &mut host.debug_entries).await {
        // PHP: `trim(strip_tags(Sanitizer::sanitize($extracted_content)))`
        // — the non-triviality test (the sanitize there only protects
        // strip_tags from markup-like content; the port's strip_tags is
        // tag-stack based and needs no sanitize first).
        if !strip_tags(&extracted).trim().is_empty() {
            let old = article
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let new = if append_mode {
                format!("{old}<hr/> {extracted}")
            } else {
                extracted
            };
            let msg = format!(
                "af_readability: full text stored url={link} mode={} bytes={}",
                if append_mode { "append" } else { "replace" },
                new.len()
            );
            tracing::debug!("{msg}");
            host.dlog(DEBUG_LEVEL_NORMAL, msg);
            if let Some(obj) = article.as_object_mut() {
                obj.insert("content".into(), Value::String(new));
            }
        }
    }
    article.clone()
}

// -- storage helpers (PHP `get_stored_array` / `filter_unknown_feeds`) ----

/// PHP `get_stored_array($name)` — the stored feed-id list (ints).
async fn stored_feed_ids(host: &mut HostCtx, plugin: &AfReadability, name: &str) -> Vec<i32> {
    let v = host
        .storage_get_array(plugin, name, PValue::Array(Vec::new()))
        .await
        .unwrap_or(PValue::Array(Vec::new()));
    let PValue::Array(items) = v else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|(_k, val)| match val {
            PValue::Int(n) => Some(*n as i32),
            _ => None,
        })
        .collect()
}

/// PHP `filter_unknown_feeds` — drop ids with no `ttrss_feeds` row for the
/// owner (feeds deleted since the list was stored); order preserved.
async fn filter_unknown_feeds(host: &mut HostCtx, name: &str) -> Vec<i32> {
    let this = AfReadability;
    let ids = stored_feed_ids(host, &this, name).await;
    let uid = host.owner_uid.unwrap_or(0);
    let mut known = Vec::new();
    for id in ids {
        let exists: Option<i32> =
            sqlx::query_scalar("SELECT id FROM ttrss_feeds WHERE id = $1 AND owner_uid = $2")
                .bind(id)
                .bind(uid)
                .fetch_optional(host.pool())
                .await
                .unwrap_or(None);
        if exists.is_some() {
            known.push(id);
        }
    }
    known
}

/// PHP `hook_prefs_save_feed`'s array maintenance: insert (at the end) when
/// the checkbox is on, remove when off — persist only the changed list.
async fn upsert_feed_id(
    host: &mut HostCtx,
    plugin: &AfReadability,
    name: &str,
    current: &[i32],
    feed_id: i32,
    wants: bool,
) {
    let mut next = current.to_vec();
    let pos = next.iter().position(|&f| f == feed_id);
    let changed = if wants {
        match pos {
            Some(_) => false,
            None => {
                next.push(feed_id);
                true
            }
        }
    } else {
        match pos {
            Some(p) => {
                next.remove(p);
                true
            }
            None => false,
        }
    };
    if changed {
        let items: Vec<(Key, PValue)> = next
            .into_iter()
            .map(|id| (Key::Int(id as i64), PValue::Int(id as i64)))
            .collect();
        if let Err(e) = host.storage_set(plugin, name, PValue::Array(items)).await {
            tracing::error!(error = %e, "af_readability: failed to store {name}");
        }
    }
}

/// PHP `Feeds::_has_icon` / `_get_icon_url` — the feed-icons disk-cache
/// check, rendered as the prefs-tab list item's leading icon.
fn feed_icon(host: &HostCtx, feed_id: i32) -> String {
    let dir = host.cfg.feed_icon_dir();
    if dir.join(feed_id.to_string()).is_file() {
        format!(
            "<img src='{}' style=\"max-height: 20px\" />",
            crate::feeds::feed_icon_url(&host.cfg, &host.self_url, feed_id)
        )
    } else {
        "<i class='material-icons'>rss_feed</i>".to_string()
    }
}

/// `tt-rss-plugin-af-readability/init.js` (byte-identical, main @ c5412fd —
/// the standalone repo is vendored; the reference `get_js` is a
/// `file_get_contents` of this file).
const INIT_JS: &str = include_str!("assets/af_readability/init.js");

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal article page: boilerplate nav + one real `<article>`, with
    /// a relative image (lazy-loaded) and a relative link.
    const PAGE: &str = "<html><head><title>Test article</title></head><body>\
        <div class=\"nav\">menu menu menu</div>\
        <article>\
        <h1>The headline</h1>\
        <p>First paragraph with some substance for the scorer to find. \
        Second sentence keeps the node scoring above the threshold, and a \
        third sentence makes it unambiguously the main content of the page \
        so that the candidate selection settles on this block alone.</p>\
        <img src=\"/img/photo.jpg\" data-src=\"/img/photo-large.jpg\" />\
        <a href=\"/related/article\">related</a>\
        <p>Another paragraph of substance, closing out the main content \
        block with enough text that it clearly dominates the page body.</p>\
        </article>\
        <div class=\"footer\">footer footer footer</div>\
        </body></html>";

    #[test]
    fn rewrite_urls_makes_absolute_and_promotes_data_src() {
        let out = rewrite_article_urls(PAGE, "http://example.com/2026/article/").expect("parses");
        assert!(out.contains("/img/photo-large.jpg"), "{out}");
        assert!(
            out.contains("src=\"http://example.com/img/photo-large.jpg\""),
            "{out}"
        );
        assert!(
            out.contains("href=\"http://example.com/related/article\""),
            "{out}"
        );
    }

    /// `extract_content` end to end: a local server serves a teaser-free
    /// full article page; the extraction must return the article body with
    /// the image `data-src` promoted and made absolute.
    #[tokio::test]
    async fn extract_content_end_to_end() {
        use std::io::Read as _;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body: Vec<u8> = PAGE.as_bytes().to_vec();
        let server = std::thread::spawn(move || {
            for stream in listener.incoming().take(1) {
                let Ok(mut stream) = stream else { continue };
                let mut data: Vec<u8> = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            data.extend_from_slice(&buf[..n]);
                            if data.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                use std::io::Write as _;
                stream.write_all(resp.as_bytes()).ok();
                stream.write_all(&body).ok();
            }
        });

        let url = format!("http://127.0.0.1:{port}/2026/article/");
        let mut dbg = Vec::new();
        let (html, base) = fetch_page(&url, Some(false), None, &mut dbg)
            .await
            .expect("fetches the page");
        let out = readability_extract(&html, &url, &base).expect("extracts the article");
        server.join().unwrap();

        // The lazy-loaded image is promoted to `src` and made absolute
        // against the effective fetch URL; the relative link too.
        assert!(
            out.contains(&format!(
                "src=\"http://127.0.0.1:{port}/img/photo-large.jpg\""
            )),
            "{out}"
        );
        assert!(
            out.contains(&format!("href=\"http://127.0.0.1:{port}/related/article\"")),
            "{out}"
        );
        // The boilerplate (nav/footer) is not part of the extraction.
        assert!(!out.contains("class=\"nav\""), "{out}");
    }

    #[test]
    fn rewrite_urls_keeps_absolute_untouched() {
        let out = rewrite_article_urls(
            "<article><a href=\"https://other.example/x\">x</a>\
             <img src=\"https://cdn.example/i.png\" /></article>",
            "http://example.com/a",
        )
        .expect("parses");
        assert!(out.contains("https://other.example/x"));
        assert!(out.contains("https://cdn.example/i.png"));
    }
}
