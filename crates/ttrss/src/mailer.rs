//! Outgoing mail (M7.3) — port of `tt-rss/classes/Mailer.php` + the
//! `tt-rss-plugin-mailer-smtp` SMTP handler.
//!
//! `Mailer::mail($params)` iterates the registered `HOOK_SEND_MAIL` plugins
//! (priority order, active set): `1`/`true` = handled (stop), `-1` = fatal
//! (stop, no further action), anything else = next handler. If no handler
//! claims the mail, the PHP falls through to the `mail()` MTA; the port has
//! no MTA — the unhandled case is an explicit "no mailer configured" error
//! (the same message the `sendtestemail` no-op returned before M7.3).
//!
//! The one shipped handler is [`crate::plugins::mailer_smtp`] — SMTP via
//! `lettre`, a 1:1 port of the reference plugin (its `PHPMailer` calls map
//! onto `lettre`: `SMTPSecure ''|tls|ssl` → `Tls::None|Required|Wrapper`,
//! `SMTPAutoTLS = false` (no `SMTP_SECURE`) → `Tls::None`, `SMTPOptions`
//! `verify_peer`/`verify_peer_name`/`allow_self_signed` →
//! `dangerous_accept_invalid_certs`/`_hostnames`, `cafile` → the root
//! certificate store, `msgHTML` + `AltBody` → a `multipart/alternative`
//! body).
//!
//! Config is server-level (the PHP's `Config::add` keys, env-driven in the
//! port): `TTRSS_SMTP_SERVER` (`host:port`), `TTRSS_SMTP_LOGIN`,
//! `TTRSS_SMTP_PASSWORD`, `TTRSS_SMTP_SECURE`, `TTRSS_SMTP_SKIP_CERT_CHECKS`,
//! `TTRSS_SMTP_CA_FILE`, `TTRSS_SMTP_FROM_NAME`, `TTRSS_SMTP_FROM_ADDRESS`,
//! `TTRSS_DIGEST_SUBJECT`, `TTRSS_LOG_SENT_MAIL`.

use lettre::address::Address;
use lettre::message::header::{HeaderName, HeaderValue};
use lettre::message::{Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::AsyncSmtpTransport;
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{Certificate, Tls, TlsParameters};
use lettre::{AsyncTransport, Message, Tokio1Executor};
use serde_json::Value;

use crate::core::config::Config;
use crate::pluginhost::HOOK_SEND_MAIL;
use crate::pluginhost::host::HostCtx;

/// The MTA fall-through error (the port has no `mail()`; the message is the
/// one the pre-M7.3 `sendtestemail` no-op returned).
pub const NO_MAILER: &str =
    "Outgoing mail is not supported by the Rust server (the system MTA is not wired up).";

/// PHP `class Mailer` — the `HOOK_SEND_MAIL` dispatch loop + the error state
/// (`set_error`/`error`).
pub struct Mailer {
    last_error: String,
}

impl Mailer {
    pub fn new() -> Self {
        Self {
            last_error: String::new(),
        }
    }

    /// `Mailer::set_error` (the plugin hooks call it to surface failures to
    /// the caller — e.g. the `sendtestemail` dialog).
    pub fn set_error(&mut self, message: &str) {
        self.last_error = message.to_string();
    }

    /// `Mailer::error`.
    pub fn error(&self) -> &str {
        &self.last_error
    }

    /// `Mailer::mail($params)` — dispatches `HOOK_SEND_MAIL` (the PHP's
    /// `1`/`-1`/other loop) and, when unhandled, the MTA fall-through
    /// (here: an explicit error). Returns the PHP's `$rc` (`1` when a plugin
    /// handled the mail, `0` otherwise).
    pub async fn mail(&mut self, host: &mut HostCtx, params: &Value) -> i32 {
        if host.cfg.log_sent_mail {
            let to = params
                .get("to_address")
                .and_then(Value::as_str)
                .unwrap_or("");
            let subject = params.get("subject").and_then(Value::as_str).unwrap_or("");
            tracing::info!("Sending email to {to} [{subject}]");
        }

        let params = params.clone();
        let mut rc: i32 = 0;
        let mut last_err: String = String::new();
        // The handler's `Mailer` handle is per-call (the closure can't
        // reborrow `self`); the handler's `last_error` text is carried back
        // in the result and copied onto `self` below (PHP: the one shared
        // `Mailer` instance).
        host.run_hooks_callback::<(i32, String), _, _>(
            HOOK_SEND_MAIL,
            |plugin, host_ctx| {
                let params = params.clone();
                Box::pin(async move {
                    let mut mailer = Mailer::new();
                    let rc = plugin.hook_send_mail(host_ctx, &params, &mut mailer).await;
                    (rc, mailer.error().to_string())
                })
            },
            |res, _| {
                rc = res.0;
                last_err = res.1.clone();
                // PHP: `1` = handled (stop), `-1` = fatal (stop).
                res.0 == 1 || res.0 == -1
            },
        )
        .await;

        if rc == 1 {
            return 1;
        }
        // `-1` = a handler failed with a fatal error (it set its `last_error`).
        if rc == -1 && !last_err.is_empty() {
            self.set_error(&last_err);
        }
        // `0` = nothing handled it: the MTA fall-through.
        if rc == 0 {
            self.set_error(NO_MAILER);
        }
        0
    }
}

impl Default for Mailer {
    fn default() -> Self {
        Self::new()
    }
}

/// `tt-rss-plugin-mailer-smtp::hook_send_mail` — the SMTP send. Returns
/// `Ok(())` when the mail went out (the plugin reports `1`), or the
/// `PHPMailer::ErrorInfo` text (the plugin reports `-1` after
/// `set_error`).
pub async fn smtp_send(cfg: &Config, params: &Value) -> Result<(), String> {
    let (host, port) = parse_server(&cfg.smtp_server)?;
    let tls = build_tls(cfg, &host)?;

    let mut transport =
        AsyncSmtpTransport::<Tokio1Executor>::relay(&host).map_err(|e| e.to_string())?;
    transport = transport.port(port).tls(tls);
    // PHPMailer: `SMTPAuth = true` only when `SMTP_LOGIN` is set.
    if !cfg.smtp_login.is_empty() {
        transport = transport
            .credentials(Credentials::new(
                cfg.smtp_login.clone(),
                cfg.smtp_password.clone(),
            ))
            // The reference doesn't restrict the mechanism (PHPMailer's
            // default preference order leads with PLAIN for these setups);
            // pin PLAIN so the behavior is deterministic.
            .authentication(vec![Mechanism::Plain]);
    }
    let transport = transport.build();

    let message = build_message(cfg, params)?;
    transport
        .send(message)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `explode(":", SMTP_SERVER, 2)` — `host:port`, port defaulting to `25`.
fn parse_server(server: &str) -> Result<(String, u16), String> {
    let mut pair = server.splitn(2, ':');
    let host = pair.next().unwrap_or("").trim().to_string();
    if host.is_empty() {
        return Err("SMTP_SERVER: empty host".to_string());
    }
    let port = match pair.next() {
        // `(int)""` = 0 → PHPMailer defaults to 25.
        Some(p) if !p.trim().is_empty() => p
            .trim()
            .parse()
            .map_err(|_| format!("SMTP_SERVER: invalid port {p:?}"))?,
        _ => 25,
    };
    Ok((host, port))
}

/// `SMTP_SECURE` → the `lettre` `Tls` mode (the `SMTPAutoTLS = false`
/// default: no TLS at all when the key is empty).
fn build_tls(cfg: &Config, domain: &str) -> Result<Tls, String> {
    match cfg.smtp_secure.as_str() {
        "" => Ok(Tls::None),
        "tls" => Ok(Tls::Required(tls_parameters(cfg, domain)?)),
        "ssl" => Ok(Tls::Wrapper(tls_parameters(cfg, domain)?)),
        other => Err(format!(
            "SMTP_SECURE: unknown mode {other:?} (expected '', 'tls' or 'ssl')"
        )),
    }
}

/// The `TlsParameters`: system CAs (PHP's OpenSSL default verify paths),
/// replaced by `TTRSS_SMTP_CA_FILE` when set (PHP `ssl.cafile` overrides the
/// default bundle), plus the skip-cert-checks switches
/// (`verify_peer`/`verify_peer_name`/`allow_self_signed` → the `dangerous`
/// flags).
fn tls_parameters(cfg: &Config, domain: &str) -> Result<TlsParameters, String> {
    let mut builder = TlsParameters::builder(domain.to_string());
    if cfg.smtp_ca_file.is_empty() {
        let result = rustls_native_certs::load_native_certs();
        for der in result.certs {
            if let Ok(cert) = Certificate::from_der(der.to_vec()) {
                builder = builder.add_root_certificate(cert);
            }
        }
    } else {
        let data = std::fs::read(&cfg.smtp_ca_file)
            .map_err(|e| format!("SMTP_CA_FILE: cannot read {}: {e}", cfg.smtp_ca_file))?;
        for block in pem_certificate_blocks(&data) {
            let cert = Certificate::from_pem(&block)
                .map_err(|e| format!("SMTP_CA_FILE: invalid PEM in {}: {e}", cfg.smtp_ca_file))?;
            builder = builder.add_root_certificate(cert);
        }
    }
    if cfg.smtp_skip_cert_checks {
        builder = builder
            .dangerous_accept_invalid_certs(true)
            .dangerous_accept_invalid_hostnames(true);
    }
    builder.build_rustls().map_err(|e| e.to_string())
}

/// The `-----BEGIN/END CERTIFICATE-----` blocks of a PEM bundle.
fn pem_certificate_blocks(data: &[u8]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut in_block = false;
    let mut current = Vec::new();
    for raw in data.split(|&b| b == b'\n') {
        // Strip a trailing `\r` (CRLF bundles).
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        if line == b"-----BEGIN CERTIFICATE-----" {
            in_block = true;
            current.clear();
            current.extend_from_slice(line);
            current.push(b'\n');
        } else if line == b"-----END CERTIFICATE-----" {
            if in_block {
                current.extend_from_slice(line);
                current.push(b'\n');
                out.push(current.clone());
            }
            in_block = false;
        } else if in_block {
            current.extend_from_slice(line);
            current.push(b'\n');
        }
    }
    out
}

/// `setFrom`/`addAddress`/`Subject`/`msgHTML`+`AltBody` (or plain `Body`) —
/// the `Message` the SMTP transport sends.
fn build_message(cfg: &Config, params: &Value) -> Result<Message, String> {
    let to_address = params["to_address"].as_str().unwrap_or("").to_string();
    let to_name = params["to_name"].as_str().unwrap_or("").to_string();
    let subject = params["subject"].as_str().unwrap_or("").to_string();
    let message = params["message"].as_str().unwrap_or("").to_string();
    let message_html = params["message_html"].as_str().unwrap_or("").to_string();
    let from_name = params
        .get("from_name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&cfg.smtp_from_name)
        .to_string();
    let from_address = params
        .get("from_address")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&cfg.smtp_from_address)
        .to_string();

    let (from_user, from_domain) = split_addr(&from_address)?;
    let from = Mailbox::new(
        non_empty(from_name),
        Address::new(from_user, from_domain).map_err(|e| e.to_string())?,
    );
    let (to_user, to_domain) = split_addr(&to_address)?;
    let to = Mailbox::new(
        non_empty(to_name),
        Address::new(to_user, to_domain).map_err(|e| e.to_string())?,
    );

    let mut builder = Message::builder().from(from).to(to).subject(subject);

    // `addCustomHeader` per raw `Name: value` string (skipped when it has no
    // `:` — PHPMailer's `addCustomHeader` would just add an unparseable one).
    if let Some(headers) = params.get("headers").and_then(Value::as_array) {
        for header in headers {
            let raw = header.as_str().unwrap_or("");
            let Some((name, value)) = raw.split_once(':') else {
                continue;
            };
            let Ok(name) = HeaderName::new_from_ascii(name.trim().to_string()) else {
                continue;
            };
            builder = builder.raw_header(HeaderValue::new(name, value.trim().to_string()));
        }
    }

    // PHPMailer: `msgHTML($html)` + `AltBody = $message` → multipart/alternative;
    // a plain single-part `Body` when there is no HTML.
    if !message_html.is_empty() {
        builder
            .multipart(MultiPart::alternative_plain_html(message, message_html))
            .map_err(|e| e.to_string())
    } else {
        builder
            .singlepart(SinglePart::plain(message))
            .map_err(|e| e.to_string())
    }
}

fn non_empty(name: String) -> Option<String> {
    (!name.is_empty()).then_some(name)
}

/// `user@domain` → `(user, domain)` (the `Address` constructor takes the
/// two parts separately).
fn split_addr(addr: &str) -> Result<(&str, &str), String> {
    addr.rsplit_once('@')
        .ok_or_else(|| format!("invalid e-mail address {addr:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cfg() -> Config {
        let mut cfg = Config::for_test();
        cfg.smtp_server = "smtp.example.com:587".into();
        cfg
    }

    #[test]
    fn test_parse_server_with_port() {
        let mut cfg = cfg();
        cfg.smtp_server = "smtp.example.com:587".into();
        assert_eq!(
            parse_server(&cfg.smtp_server).unwrap(),
            ("smtp.example.com".to_string(), 587)
        );
    }

    #[test]
    fn test_parse_server_default_port() {
        // `explode` with no `:` → `Port = 0` → 25.
        let mut cfg = cfg();
        cfg.smtp_server = "mail.local".into();
        assert_eq!(
            parse_server(&cfg.smtp_server).unwrap(),
            ("mail.local".to_string(), 25)
        );
        // Trailing `:` (empty port) → `(int)"" = 0` → 25.
        cfg.smtp_server = "mail.local:".into();
        assert_eq!(
            parse_server(&cfg.smtp_server).unwrap(),
            ("mail.local".to_string(), 25)
        );
    }

    #[test]
    fn test_parse_server_empty_host() {
        let mut cfg = cfg();
        cfg.smtp_server = "".into();
        assert!(parse_server(&cfg.smtp_server).is_err());
    }

    #[test]
    fn test_parse_server_bad_port() {
        let mut cfg = cfg();
        cfg.smtp_server = "mail.local:abc".into();
        assert!(parse_server(&cfg.smtp_server).is_err());
    }

    #[test]
    fn test_tls_mapping() {
        let mut cfg = cfg();

        // `''` → no TLS (the `SMTPAutoTLS = false` branch).
        cfg.smtp_secure = "".into();
        assert!(matches!(build_tls(&cfg, "x").unwrap(), Tls::None));

        // `'tls'` → required STARTTLS.
        cfg.smtp_secure = "tls".into();
        assert!(matches!(build_tls(&cfg, "x").unwrap(), Tls::Required(_)));

        // `'ssl'` → implicit TLS (the SMTPS wrapper).
        cfg.smtp_secure = "ssl".into();
        assert!(matches!(build_tls(&cfg, "x").unwrap(), Tls::Wrapper(_)));

        // Unknown mode → error.
        cfg.smtp_secure = "quic".into();
        assert!(build_tls(&cfg, "x").is_err());
    }

    #[test]
    fn test_pem_certificate_blocks() {
        let pem = concat!(
            "-----BEGIN CERTIFICATE-----\n",
            "MIIB\n",
            "-----END CERTIFICATE-----\n",
            "junk between certs\n",
            "-----BEGIN CERTIFICATE-----\n",
            "MIIC\n",
            "-----END CERTIFICATE-----\n",
        );
        let blocks = pem_certificate_blocks(pem.as_bytes());
        assert_eq!(blocks.len(), 2);
        assert!(blocks[0].starts_with(b"-----BEGIN CERTIFICATE-----"));
        assert!(blocks[0].windows(4).any(|w| w == b"MIIB"));
        assert!(blocks[1].windows(4).any(|w| w == b"MIIC"));

        // No blocks → empty (the store stays empty → the handshake fails).
        assert!(pem_certificate_blocks(b"no certs here").is_empty());
    }

    #[test]
    fn test_tls_parameters_ca_file() {
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("ca.pem");
        std::fs::write(
            &ca,
            concat!(
                "-----BEGIN CERTIFICATE-----\n",
                "MIIB\n",
                "-----END CERTIFICATE-----\n",
            ),
        )
        .unwrap();

        let mut c = cfg();
        c.smtp_ca_file = ca.to_string_lossy().to_string();
        // The file's single (invalid) cert is read, PEM-extracted, and
        // rejected by rustls at `build_rustls` time (not a read error).
        let err = tls_parameters(&c, "x").err().expect("an error");
        assert!(
            !err.contains("cannot read"),
            "the file was read; the failure is deeper: {err}"
        );

        // A missing file is a read diagnostic.
        let mut c2 = cfg();
        c2.smtp_ca_file = "/nonexistent/ca.pem".into();
        let err = tls_parameters(&c2, "x").err().expect("an error");
        assert!(
            err.contains("cannot read"),
            "expected the read diagnostic, got {err}"
        );
    }

    #[test]
    fn test_build_message_plain() {
        let cfg = cfg();
        let params = json!({
            "to_name": "Login",
            "to_address": "login@example.com",
            "subject": "Hi",
            "message": "Plain body",
        });
        let msg = build_message(&cfg, &params).unwrap();
        // `To:`/`From:` as rendered (name + address).
        let to = msg.headers().get_raw("to").unwrap();
        assert!(to.contains("login@example.com"), "got {to}");
        assert!(to.contains("Login"), "got {to}");
        let from = msg.headers().get_raw("from").unwrap();
        // The defaults: `Tiny Tiny RSS <noreply@localhost>`.
        assert!(from.contains("noreply@localhost"), "got {from}");
        assert!(from.contains("Tiny Tiny RSS"), "got {from}");
        let subj = msg.headers().get_raw("subject").unwrap();
        assert_eq!(subj, "Hi");
    }

    #[test]
    fn test_build_message_multipart_when_html() {
        let cfg = cfg();
        let params = json!({
            "to_address": "login@example.com",
            "subject": "Hi",
            "message": "Plain",
            "message_html": "<p>HTML</p>",
        });
        let msg = build_message(&cfg, &params).unwrap();
        // The multipart/alternative body is present: the rendered bytes
        // carry the `Content-Type: multipart/alternative` header + both
        // parts (the message-level `headers()` don't include the body's).
        let bytes = msg.formatted();
        let rendered = String::from_utf8_lossy(&bytes);
        assert!(rendered.contains("multipart/alternative"), "got {rendered}");
        assert!(rendered.contains("<p>HTML</p>"));
        assert!(rendered.contains("Plain"));
    }

    #[test]
    fn test_build_message_custom_header() {
        let cfg = cfg();
        let params = json!({
            "to_address": "login@example.com",
            "subject": "Hi",
            "message": "m",
            "headers": ["X-Custom: yes", "no colon here"],
        });
        let msg = build_message(&cfg, &params).unwrap();
        assert_eq!(msg.headers().get_raw("x-custom"), Some("yes"));
        // The malformed entry is skipped.
        let bytes = msg.formatted();
        let formatted = String::from_utf8_lossy(&bytes);
        assert!(!formatted.contains("no colon here"));
    }

    #[test]
    fn test_split_addr() {
        assert_eq!(split_addr("a@x.test").unwrap(), ("a", "x.test"));
        assert_eq!(split_addr("a+b@x.test").unwrap(), ("a+b", "x.test"));
        assert!(split_addr("no-at-sign").is_err());
    }

    #[tokio::test]
    async fn test_mailer_fallthrough_sets_error() {
        // No `HOOK_SEND_MAIL` handler active → the MTA fall-through error.
        let mut mailer = Mailer::new();
        let params = json!({
            "to_address": "a@x.test",
            "subject": "s",
            "message": "m",
        });
        let host = crate::pluginhost::host::PluginHost::startup(&crate::pluginhost::all_plugins());
        let host = std::sync::Arc::new(host);
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://x")
            .unwrap();
        let mut ctx = crate::pluginhost::host::HostCtx::empty(host, pool, cfg());
        assert_eq!(mailer.mail(&mut ctx, &params).await, 0);
        assert_eq!(mailer.error(), NO_MAILER);
    }
}
