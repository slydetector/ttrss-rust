//! The `mailer_smtp` plugin (M7.3) — port of
//! `tt-rss-plugin-mailer-smtp` (`init.php`). Sends mail over SMTP via
//! `lettre` when `TTRSS_SMTP_SERVER` is set; the transport construction is
//! in [`crate::mailer::smtp_send`] (the `PHPMailer` → `lettre` mapping).
//!
//! The reference's `about()` is `array(null, desc, "fox", 1, url)` —
//! `about[3] = 1` makes it a **system** plugin (`TTRSS_PLUGINS`-gated, like
//! the other system plugins), which is what lets the daemon's headline
//! digests reach it.
//!
//! `hook_send_mail` mirrors the reference exactly: inactive (return `0` =
//! "no opinion", the MTA fall-through) when `SMTP_SERVER` is empty;
//! otherwise send, returning `1` on success and `-1` after `set_error`
//! (the reference's `$rc ? $rc : -1`, with the `ErrorInfo` surfaced).
//!
//! NOTE: the reference's `about()` description reads "…using PHPMailer";
//! the port shortens it to "Sends mail via SMTP." (the transport is `lettre`,
//! not PHPMailer) — deliberate, per review.

use async_trait::async_trait;
use serde_json::Value;

use crate::mailer::{Mailer, smtp_send};
use crate::pluginhost::HOOK_SEND_MAIL;
use crate::pluginhost::host::{HostCtx, PluginHost};
use crate::pluginhost::plugin::{About, Plugin};

/// PHP `class mailer_smtp extends Plugin`.
pub struct MailerSmtp;

#[async_trait]
impl Plugin for MailerSmtp {
    fn name(&self) -> &'static str {
        "mailer_smtp"
    }
    fn class_name(&self) -> &'static str {
        "mailer_smtp"
    }
    fn about(&self) -> About {
        About {
            version: None,
            description: "Sends mail via SMTP.".to_string(),
            author: "fox".to_string(),
            system: true,
            more_info: "https://dev.tt-rss.org/fox/ttrss-mailer-smtp".to_string(),
        }
    }
    fn api_version(&self) -> i32 {
        2
    }
    fn init(&self, host: &mut PluginHost) {
        host.add_hook_default(HOOK_SEND_MAIL);
    }

    /// `mailer_smtp::hook_send_mail($mailer, $params)` — the SMTP send.
    async fn hook_send_mail(&self, host: &mut HostCtx, params: &Value, mailer: &mut Mailer) -> i32 {
        // The reference only acts when `SMTP_SERVER` is non-empty; otherwise
        // it returns `0` (the MTA fall-through decides).
        if host.cfg.smtp_server.is_empty() {
            return 0;
        }
        match smtp_send(&host.cfg, params).await {
            Ok(()) => 1,
            Err(err) => {
                // The reference: `$mailer->set_error($rc . " " . $ErrorInfo)`
                // then `-1`.
                mailer.set_error(&err);
                -1
            }
        }
    }
    // The reference plugin defines no public `PluginHandler` methods — the
    // default `has_public_method` (false) covers it.
}
