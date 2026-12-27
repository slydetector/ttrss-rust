//! The `share` plugin (`tt-rss/plugins/share/init.php`, M7.13) — share an
//! article by a unique URL. The key is a short uuid in the
//! **`ttrss_user_entries.uuid` column** (keyed `ref_id` + `owner_uid`; the
//! PHP's `int_id` is the port's `ref_id`), *not* plugin storage.
//!
//! PHP's `init` registers `HOOK_ARTICLE_BUTTON` (the per-row share icon) +
//! `HOOK_PREFS_TAB_SECTION` (the "Unshare all" section on the published
//! prefs tab). The `PluginHandler` methods are `newkey` (generate/refresh the
//! uuid → `{"link": …}`), `unshare` (clear one), `clearArticleKeys` (clear
//! all of the owner's), `shareDialog` (the read-side dialog), and `get` (the
//! no-account public route serving one article by key — the only public
//! method; `api_version` 2).
//!
//! The frontend (`share.js` / `share_prefs.js`, already in the shell) POSTs
//! `share/newkey`, `share/unshare`, `share/shareDialog`,
//! `share/clearArticleKeys` (raw HTML / JSON replies); the public route
//! `?op=share--get&key=…` serves the article HTML (or a 404).
//!
//! The PHP has no unit tests for this plugin; the port's DB tests are new
//! behavior coverage (key lifecycle, profile scoping, public route).
//!
//! Deliberate deltas: the 404 body is translated (PHP prints the literal),
//! the article page's `Content-Type` carries `; charset=utf-8` (PHP omits
//! it), the `<title>` is escaped (PHP's is an unescaped echo), the asset
//! tags carry no `?mtime` cache-buster, and `Config::get_override_links()`
//! (theme-override assets) is omitted — the port has no LOCAL_OVERRIDE_*
//! config.

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::Row;

use crate::controls::{button_tag, format_error, format_notice, icon, submit_tag};
use crate::i18n::__;
use crate::pluginhost::host::{HostCtx, PluginHost, public_method_url};
use crate::pluginhost::plugin::{About, MethodOutput, Plugin, PluginError};
use crate::pluginhost::{HOOK_ARTICLE_BUTTON, HOOK_PREFS_TAB_SECTION};
use crate::util::{clean_str, uniqid_short};

/// A `format_article` row: the entry's own columns + its feed's derived ones.
type ArticleRow = (
    i32,
    String,
    String,
    String,
    i32,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<bool>,
    Option<bool>,
);

/// PHP's `class Share extends Plugin` (stateless → `Copy`, so the async
/// dispatch can copy it across the `Box::pin` boundary).
#[derive(Clone, Copy)]
pub struct Share;

#[async_trait]
impl Plugin for Share {
    fn name(&self) -> &'static str {
        "share"
    }
    fn class_name(&self) -> &'static str {
        "Share"
    }
    fn about(&self) -> About {
        About::new("Share article by unique URL", "fox")
    }
    fn api_version(&self) -> i32 {
        2
    }
    fn init(&self, host: &mut PluginHost) {
        host.add_hook_default(HOOK_ARTICLE_BUTTON);
        host.add_hook_default(HOOK_PREFS_TAB_SECTION);
    }
    fn is_public_method(&self, method: &str) -> bool {
        method.eq_ignore_ascii_case("get")
    }
    fn has_public_method(&self, method: &str) -> bool {
        matches!(
            method.to_ascii_lowercase().as_str(),
            "newkey" | "unshare" | "cleararticlekeys" | "sharedialog" | "get"
        )
    }
    fn get_js(&self) -> String {
        include_str!("../../../../tt-rss/plugins/share/share.js").to_string()
    }
    fn get_css(&self) -> String {
        include_str!("../../../../tt-rss/plugins/share/share.css").to_string()
    }
    fn get_prefs_js(&self) -> String {
        include_str!("../../../../tt-rss/plugins/share/share_prefs.js").to_string()
    }

    async fn hook_article_button(&self, _host: &mut HostCtx, line: &Value) -> String {
        // PHP uses `int_id` (not `id`) for the icon suffix and the onclick
        // argument, and keeps the space before an empty `$icon_class`.
        let int_id = line["int_id"].as_i64().unwrap_or(0);
        let is_shared = line["uuid"].as_str().is_some_and(|u| !u.is_empty());
        let icon_class = if is_shared { "is-shared" } else { "" };
        let share_title = __("Share by URL");
        format!(
            "<i class='material-icons icon-share share-icon-{int_id} {icon_class}' \
             style='cursor : pointer' onclick=\"Plugins.Share.shareArticle({int_id})\" \
             title=\"{share_title}\">link</i>"
        )
    }

    async fn hook_prefs_tab_section(&self, host: &mut HostCtx, section: &str) -> () {
        let this = *self;
        if section != "prefFeedsPublishedGenerated" {
            return;
        }
        this.hook_prefs_tab_section_output(host).await;
    }

    /// `Share::newkey` / `unshare` / `clearArticleKeys` / `shareDialog` /
    /// `get` — the dynamic method dispatch.
    async fn invoke_method(
        &self,
        host: &mut HostCtx,
        method: &str,
        params: &Value,
    ) -> Result<MethodOutput, PluginError> {
        let this = *self;
        match method.to_ascii_lowercase().as_str() {
            "newkey" => Ok(MethodOutput::Json(new_key(host, params).await?)),
            "unshare" => Ok(MethodOutput::Raw(unshare(host, params).await?)),
            "cleararticlekeys" => Ok(MethodOutput::Raw(clear_article_keys(host).await?)),
            "sharedialog" => Ok(MethodOutput::Raw(this.share_dialog(host, params).await?)),
            "get" => get(host, params).await,
            _ => Err(PluginError::UnknownMethod(method.to_string())),
        }
    }
}

impl Share {
    /// `Share::hook_prefs_tab_section` (printed) — the "Unshare all articles"
    /// section on the published prefs tab.
    async fn hook_prefs_tab_section_output(&self, host: &mut HostCtx) {
        let unshare_all = __("Unshare all articles");
        host.output.push_str(&format!(
            "<hr/>\n{}\n \
             <button class='alt-danger' dojoType='dijit.form.Button' \
             onclick=\"return Plugins.Share.clearKeys()\">\n    {}\n    \
             {unshare_all}</button>\n",
            format_notice("You can disable all articles shared by unique URLs here."),
            icon("delete")
        ));
    }

    /// `Share::shareDialog` — the read-side dialog. Looks up the article's
    /// uuid (by `int_id` + `owner_uid`); when the row exists but the uuid is
    /// empty, a fresh one is generated + stored. The footer always prints
    /// (Unshare / Generate-new-URL / Close).
    async fn share_dialog(
        &self,
        host: &mut HostCtx,
        params: &Value,
    ) -> Result<String, PluginError> {
        let id = php_int_cast(&clean_str(
            params.get("id").and_then(|v| v.as_str()).unwrap_or("0"),
        ));
        let owner = host.owner_uid.unwrap_or(0);

        let mut out = String::new();
        let row: Option<String> = sqlx::query(
            "SELECT uuid FROM ttrss_user_entries \
             WHERE int_id = $1 AND owner_uid = $2",
        )
        .bind(id)
        .bind(owner)
        .fetch_optional(host.pool())
        .await
        .map_err(|e| PluginError::Other(e.to_string()))?
        .map(|r| r.try_get::<String, _>(0).unwrap_or_default());

        match row {
            Some(uuid) if !uuid.is_empty() => {
                out.push_str(&dialog_body(&public_url(host, self, &uuid)?));
            }
            Some(_) => {
                // The row exists but the article is not yet shared: mint a key.
                let uuid = uniqid_short();
                sqlx::query(
                    "UPDATE ttrss_user_entries SET uuid = $1 \
                     WHERE int_id = $2 AND owner_uid = $3",
                )
                .bind(&uuid)
                .bind(id)
                .bind(owner)
                .execute(host.pool())
                .await
                .map_err(|e| PluginError::Other(e.to_string()))?;
                out.push_str(&dialog_body(&public_url(host, self, &uuid)?));
            }
            None => out.push_str(&format_error(&__("Article not found."))),
        }

        out.push_str(&footer());
        Ok(out)
    }
}

/// The public method URL for the `get` method (PHP
/// `$this->host->get_public_method_url($this, "get", ["key" => $uuid])`).
fn public_url(host: &HostCtx, share: &Share, uuid: &str) -> Result<String, PluginError> {
    public_method_url(
        &host.self_url,
        share,
        "get",
        &[("key".into(), uuid.to_string())],
    )
    .ok_or_else(|| PluginError::Other("get is not a public method".to_string()))
}

/// The dialog body (header + the share URL) — PHP's `<header>…<section>…`.
fn dialog_body(url: &str) -> String {
    let href = crate::util::htmlspecialchars(url);
    let header_text = __("You can share this article by the following unique URL:");
    format!(
        "<header>{header_text}</header>\n \
         <section>\n    <div class='panel text-center'>\n        \
         <a class='target-url' href=\"{href}\" target='_blank' rel='noopener \
         noreferrer'>{href}</a>\n    </div>\n</section>\n"
    )
}

/// The dialog footer (always printed): Unshare / Generate-new-URL / Close.
fn footer() -> String {
    format!(
        "<footer class='text-center'>{unshare}{newurl}{close}</footer>",
        unshare = button_tag(
            &__("Unshare article"),
            "",
            &[
                ("class", "alt-danger".to_string()),
                ("onclick", "App.dialogOf(this).unshare()".to_string()),
            ],
        ),
        newurl = button_tag(
            &__("Generate new URL"),
            "",
            &[("onclick", "App.dialogOf(this).newurl()".to_string())],
        ),
        close = submit_tag(&__("Close this window")),
    )
}

/// `Share::newkey` — mint a fresh uuid for the article, echo `{"link": …}`.
async fn new_key(host: &mut HostCtx, params: &Value) -> Result<Value, PluginError> {
    let id: i32 = clean_str(params.get("id").and_then(|v| v.as_str()).unwrap_or(""))
        .parse()
        .map_err(|_| PluginError::Other("invalid article id".to_string()))?;
    let owner = host.owner_uid.unwrap_or(0);
    let uuid = uniqid_short();

    sqlx::query("UPDATE ttrss_user_entries SET uuid = $1 WHERE int_id = $2 AND owner_uid = $3")
        .bind(&uuid)
        .bind(id)
        .bind(owner)
        .execute(host.pool())
        .await
        .map_err(|e| PluginError::Other(e.to_string()))?;

    Ok(json!({ "link": uuid }))
}

/// `Share::unshare` — clear the article's uuid, echo "Article unshared".
async fn unshare(host: &mut HostCtx, params: &Value) -> Result<String, PluginError> {
    let id: i32 = clean_str(params.get("id").and_then(|v| v.as_str()).unwrap_or(""))
        .parse()
        .map_err(|_| PluginError::Other("invalid article id".to_string()))?;
    let owner = host.owner_uid.unwrap_or(0);

    sqlx::query("UPDATE ttrss_user_entries SET uuid = '' WHERE int_id = $1 AND owner_uid = $2")
        .bind(id)
        .bind(owner)
        .execute(host.pool())
        .await
        .map_err(|e| PluginError::Other(e.to_string()))?;

    Ok(__("Article unshared"))
}

/// `Share::clearArticleKeys` — clear all of the owner's article uuids.
async fn clear_article_keys(host: &mut HostCtx) -> Result<String, PluginError> {
    let owner = host.owner_uid.unwrap_or(0);

    sqlx::query("UPDATE ttrss_user_entries SET uuid = '' WHERE owner_uid = $1")
        .bind(owner)
        .execute(host.pool())
        .await
        .map_err(|e| PluginError::Other(e.to_string()))?;

    Ok(__("Shared URLs cleared."))
}

/// `Share::get` — the no-account public route: serve one article by key (or a
/// 404).
async fn get(host: &mut HostCtx, params: &Value) -> Result<MethodOutput, PluginError> {
    let uuid = clean_str(params.get("key").and_then(|v| v.as_str()).unwrap_or(""));
    if !uuid.is_empty() {
        let row: Option<(i32, i32)> =
            sqlx::query_as("SELECT ref_id, owner_uid FROM ttrss_user_entries WHERE uuid = $1")
                .bind(&uuid)
                .fetch_optional(host.pool())
                .await
                .map_err(|e| PluginError::Other(e.to_string()))?;
        if let Some((ref_id, owner_uid)) = row {
            let body = format_article(host, ref_id, owner_uid).await?;
            return Ok(MethodOutput::Response {
                status: 200,
                content_type: "text/html; charset=utf-8",
                body,
                headers: Vec::new(),
            });
        }
    }
    Ok(MethodOutput::Response {
        status: 404,
        content_type: "text/plain; charset=utf-8",
        body: __("Article not found."),
        headers: Vec::new(),
    })
}

/// `Share::format_article` — the article page (PHP's private `format_article`).
async fn format_article(
    host: &mut HostCtx,
    id: i32,
    owner_uid: i32,
) -> Result<String, PluginError> {
    let row: Option<ArticleRow> = sqlx::query_as(
        "SELECT id, title, link, content, feed_id, lang,\n\
         (SELECT site_url FROM ttrss_feeds WHERE id = feed_id) as site_url,\n\
         (SELECT title FROM ttrss_feeds WHERE id = feed_id) as feed_title,\n\
         (SELECT hide_images FROM ttrss_feeds WHERE id = feed_id) as hide_images,\n\
         (SELECT always_display_enclosures FROM ttrss_feeds WHERE id = feed_id) as always_display_enclosures\n\
         FROM ttrss_entries, ttrss_user_entries\n\
         WHERE id = $1 AND ref_id = id AND owner_uid = $2",
    )
    .bind(id)
    .bind(owner_uid)
    .fetch_optional(host.pool())
    .await
    .map_err(|e| PluginError::Other(e.to_string()))?;

    let Some((
        id,
        title,
        link,
        content,
        _feed_id,
        lang,
        site_url,
        _feed_title,
        hide_images,
        _always_display_enclosures,
    )) = row
    else {
        return Err(PluginError::Other("article not found".to_string()));
    };

    // `Sanitizer::sanitize($content, $hide_images, $owner_uid, $site_url, …)`:
    // PHP's 3rd arg is the *owner* — the sanitizer resolves the owner's
    // `STRIP_IMAGES` pref from it (Sanitizer.php:222). No session here, so
    // the pref resolves on the default profile.
    let pref_rows = crate::prefs::load_rows_pool(host.pool(), owner_uid, None).await;
    let strip_images = matches!(
        crate::prefs::resolve(crate::prefs::STRIP_IMAGES, &pref_rows, None),
        crate::prefs::Pref::Bool(true)
    );
    let sanitized = crate::sanitizer::sanitize(
        &content,
        hide_images.unwrap_or(false),
        strip_images,
        true,
        false,
        site_url.as_deref(),
        None,
        id,
        Some(host),
        Some(&link),
    )
    .await;

    // M7.22 item 3 — the `HOOK_RENDER_ARTICLE` chain (PHP `share/init.php:149`):
    // the public shared-article page runs the per-article render hooks (nsfw
    // wraps the content in a toggle). The article map is the row the PHP
    // `$line` carries for this route: the selected fields + `tags`.
    let tags = crate::article::get_tags(host.pool(), owner_uid, id, Some(owner_uid), None).await;
    let mut article = serde_json::Map::new();
    article.insert("id".into(), serde_json::json!(id));
    article.insert("title".into(), serde_json::json!(title.clone()));
    article.insert("link".into(), serde_json::json!(link.clone()));
    article.insert("lang".into(), serde_json::json!(lang.clone()));
    article.insert("site_url".into(), serde_json::json!(site_url.clone()));
    article.insert(
        "content".into(),
        serde_json::Value::String(sanitized.clone()),
    );
    article.insert(
        "tags".into(),
        serde_json::Value::Array(tags.into_iter().map(serde_json::Value::String).collect()),
    );
    let mut article_val = serde_json::Value::Object(article);
    host.chain_hooks_callback(
        crate::pluginhost::HOOK_RENDER_ARTICLE,
        &mut article_val,
        |plugin, host, art| {
            Box::pin(async move {
                let result = plugin.hook_render_article(host, art).await;
                // The PHP callback rebinds `$line = $result`.
                *art = result.clone();
                result
            })
        },
        |_r, _p| false,
    )
    .await;
    // `$line['content'] = DiskCache::rewrite_urls($line['content'])`
    // (share/init.php:161) — cached media URLs rewrite to the local
    // `op=cached` serve path.
    let content_out = {
        let raw = article_val
            .get("content")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        let rewritten =
            crate::diskcache::rewrite_urls(&raw, &host.cache_dir.join("images"), &host.self_url);
        if let Some(slot) = article_val.get_mut("content") {
            *slot = serde_json::Value::from(rewritten.clone());
        }
        rewritten
    };

    let enclosures =
        crate::article::get_enclosures(host.pool(), id, &host.cache_dir, &host.self_url).await;
    let (og_image, _og_stream, _og_kind) = crate::article::get_image(
        host,
        &enclosures,
        &content_out,
        site_url.as_deref().unwrap_or(""),
        &article_val,
    )
    .await;
    let og_image = if og_image.is_empty() {
        format!("{}/images/favicon-512px.png", host.self_url)
    } else {
        og_image
    };

    // `TimeHelper::make_local_datetime($line["updated"], true, $owner_uid,
    // true)` — the *owner's* timezone and LONG_DATE_FORMAT (no session on
    // the public route, so `Automatic` resolves to a zero offset, as in
    // PHP's `$_SESSION["clientTzOffset"] ?? 0`).
    let (author, updated_raw): (String, String) =
        sqlx::query(
            "SELECT COALESCE(author, ''), TO_CHAR(updated AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI') FROM ttrss_entries WHERE id = $1",
        )
        .bind(id)
        .fetch_one(host.pool())
        .await
        .map_err(|e| PluginError::Other(e.to_string()))?
        .try_get::<(String, String), _>(0)
        .unwrap_or((String::new(), String::new()));
    let updated = {
        let ctx = crate::time::TzCtx {
            user_tz: crate::prefs::resolve(crate::prefs::USER_TIMEZONE, &pref_rows, None)
                .as_str()
                .to_string(),
            client_tz_offset: 0,
            short_date_format: crate::prefs::resolve(
                crate::prefs::SHORT_DATE_FORMAT,
                &pref_rows,
                None,
            )
            .as_str()
            .to_string(),
            long_date_format: crate::prefs::resolve(
                crate::prefs::LONG_DATE_FORMAT,
                &pref_rows,
                None,
            )
            .as_str()
            .to_string(),
        };
        crate::time::make_local_datetime_fixed(Some(&updated_raw), true, &ctx)
    };

    // PHP's `$content_decoded` — the title with entities decoded
    // (`ENT_NOQUOTES | ENT_HTML401`), used for BOTH og: meta values;
    // the description additionally drops tags and collapses whitespace.
    // The `<title>`/`<h1>` render the RAW title (PHP escapes only the h1
    // text; the `<title>` is an unescaped echo — a reference flaw the port
    // keeps for the h1 and escapes for the `<title>`).
    let title_decoded = crate::util::html_entity_decode(&title);
    let og_desc = {
        let stripped = collapse_ws(&crate::util::strip_tags(&title_decoded));
        crate::util::truncate_string(&stripped, 500, "...")
    };
    let title_esc = crate::util::htmlspecialchars(&title);
    let og_title_esc = crate::util::htmlspecialchars(&title_decoded);
    let link_esc = crate::util::htmlspecialchars(&link);
    let og_image_esc = crate::util::htmlspecialchars(&og_image);
    let og_desc_esc = crate::util::htmlspecialchars(&og_desc);

    let header = if !link.is_empty() {
        format!(
            "<h1><a rel='noopener noreferrer' href=\"{}\">{}</a></h1>",
            link_esc, title_esc
        )
    } else {
        format!("<h1>{}</h1>", title_esc)
    };

    // The head mirrors PHP's (share/init.php:201-221): the two app scripts
    // (`utility.js` sets up the night-mode theme and removes `css_loading`),
    // the dark-mode/`css_loading` style block, and the favicon links. PHP
    // appends a `?mtime` cache-buster when the file exists (deployment
    // detail; omitted) and `Config::get_override_links()` (theme-override
    // assets — the port has no LOCAL_OVERRIDE_* config, consistently
    // omitted).
    let mut rv = format!(
        "<!DOCTYPE html>\n<html>\n<head>\n\
         <meta http-equiv='Content-Type' content='text/html; charset=utf-8'/>\n\
         <title>{title_esc}</title>\n\
         <script src=\"js/common.js\" type=\"text/javascript\" charset=\"utf-8\"></script>\n\
         <script src=\"js/utility.js\" type=\"text/javascript\" charset=\"utf-8\"></script>\n\
         <style type='text/css'>\n\
         @media (prefers-color-scheme: dark) {{\n\
         body {{\n\
         background : #222;\n\
         }}\n\
         }}\n\
         body.css_loading * {{\n\
         display : none;\n\
         }}\n\
         </style>\n\
         <link rel='shortcut icon' type='image/png' href='images/favicon.png'>\n\
         <link rel='icon' type='image/png' sizes='72x72' href='images/favicon-72px.png'>\n\
         <meta property='og:title' content=\"{og_title_esc}\">\n\
         <meta property='og:description' content=\"{og_desc_esc}\">\n\
         <meta property='og:image' content=\"{og_image_esc}\">\n\
         </head>\n\
         <body class='flat ttrss_utility ttrss_zoom css_loading'>\n\
         <div class='container'>\n\
         <div class='content post'>\n\
         <div class='header'>\n\
         <div class='row'>\n{header}\n</div>\n\
         <div class='row'>\n<div>{author}</div>\n<div>{updated}</div>\n</div>\n\
         </div>\n\
         <div class='content' lang=\"{lang}\">{content_out}</div>\n\
         </div>\n</div>\n</body>\n</html>",
        lang = lang.unwrap_or_else(|| String::from("en")),
        author = author,
        updated = updated,
    );

    // `HOOK_FORMAT_ARTICLE` (share/init.php:233): the finished page goes
    // through the chain (`$rv, $line`); the result replaces it.
    if !host
        .hook_order(crate::pluginhost::HOOK_FORMAT_ARTICLE)
        .is_empty()
    {
        host.chain_hooks_callback(
            crate::pluginhost::HOOK_FORMAT_ARTICLE,
            &mut rv,
            |plugin, host, page| {
                let line = article_val.clone();
                Box::pin(async move {
                    let result = plugin.hook_format_article(host, page, &line).await;
                    *page = result.clone();
                    result
                })
            },
            |_r, _p| false,
        )
        .await;
    }

    Ok(rv)
}

/// PHP's `preg_replace("/[\r\n\t]/", "", preg_replace("/ {1,}/", " ", …))`
/// — drop CR/LF/TAB, then collapse space runs.
fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for c in s.chars() {
        match c {
            '\r' | '\n' | '\t' => {}
            ' ' => {
                if !prev_space {
                    out.push(' ');
                }
                prev_space = true;
            }
            _ => {
                out.push(c);
                prev_space = false;
            }
        }
    }
    out
}

/// PHP's `(int)` cast: the leading numeric run (sign + digits), else 0.
fn php_int_cast(s: &str) -> i32 {
    let b = s.as_bytes();
    let mut end = 0;
    if b.first().is_some_and(|c| *c == b'-' || *c == b'+') {
        end = 1;
    }
    while end < b.len() && b[end].is_ascii_digit() {
        end += 1;
    }
    s.get(..end)
        .and_then(|p| p.parse::<i32>().ok())
        .unwrap_or(0)
}
