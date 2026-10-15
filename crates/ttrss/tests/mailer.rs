//! M7.3 — outgoing mail: `classes/Mailer.php` (the `HOOK_SEND_MAIL` loop +
//! MTA fall-through) and the `mailer_smtp` plugin (SMTP via `lettre`).
//!
//! The SMTP sink is hand-rolled (a bare tokio TCP server speaking enough
//! plain, unauthenticated SMTP to capture a send): no external service, no
//! new dependency. The TLS/STARTTLS/SMTPS parameter paths are covered by
//! the unit tests (the `Tls` mapping + transport construction); the sink
//! covers the wire format of a plain send.
//!
//! NOTE: the alternative `smtp-server` crate (a lettre-maintainer's
//! library, dormant 0.1.0) was evaluated — it needs a futures-io adapter
//! on this toolchain and the embeddable-crate space is thin (see
//! `docs/18-php-port-gap-scan.md` notes / session research); the hand-
//! rolled sink stays.

mod common;

use std::sync::Arc;

use serde_json::json;
use test_db::template::with_test_db;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use ttrss::core::config::Config;
use ttrss::core::db::Db;
use ttrss::mailer::{Mailer, NO_MAILER, smtp_send};
use ttrss::pluginhost::PluginHost;
use ttrss::pluginhost::host::HostCtx;

/// One captured send (envelope + `DATA` payload, CRLF-normalized to `\n`).
#[derive(Debug)]
struct Captured {
    from: String,
    to: String,
    data: String,
}

/// Start a one-shot SMTP sink on an ephemeral `127.0.0.1` port. The
/// `Receiver` yields the captured mail when the client finishes (after the
/// `DATA` terminator; `None` if the connection closed first without data).
async fn start_sink() -> (u16, tokio::sync::oneshot::Receiver<Option<Captured>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let cap = async {
            let (mut sock, _) = listener.accept().await?;
            sock.write_all(b"220 sink ESMTP\r\n").await?;

            let mut from = String::new();
            let mut to = String::new();
            let mut data = String::new();
            let mut in_data = false;
            let mut buf: Vec<u8> = Vec::new();
            let mut rd = [0u8; 8192];
            loop {
                let n = sock.read(&mut rd).await?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&rd[..n]);
                while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    let line = String::from_utf8_lossy(&buf[..pos])
                        .trim_end_matches('\r')
                        .to_string();
                    buf.drain(..=pos);
                    if in_data {
                        if line == "." {
                            in_data = false;
                            sock.write_all(b"250 OK\r\n").await?;
                        } else {
                            data.push_str(&line);
                            data.push('\n');
                        }
                        continue;
                    }
                    let u = line.to_uppercase();
                    if u.starts_with("EHLO") || u.starts_with("HELO") {
                        sock.write_all(b"250-sink\r\n250 8BITMIME\r\n").await?;
                    } else if u.starts_with("MAIL FROM:") {
                        from = line["MAIL FROM:".len()..]
                            .trim()
                            .trim_matches(['<', '>'])
                            .trim()
                            .to_string();
                        sock.write_all(b"250 OK\r\n").await?;
                    } else if u.starts_with("RCPT TO:") {
                        to = line["RCPT TO:".len()..]
                            .trim()
                            .trim_matches(['<', '>'])
                            .trim()
                            .to_string();
                        sock.write_all(b"250 OK\r\n").await?;
                    } else if u.starts_with("DATA") {
                        in_data = true;
                        sock.write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                            .await?;
                    } else if u.starts_with("QUIT") {
                        sock.write_all(b"221 Bye\r\n").await?;
                        break;
                    } else {
                        sock.write_all(b"250 OK\r\n").await?;
                    }
                }
            }
            let mail = (!data.is_empty()).then_some(Captured { from, to, data });
            Ok::<_, std::io::Error>(mail)
        };
        let _ = tx.send(cap.await.ok().flatten());
    });
    (port, rx)
}

fn smtp_config(port: u16) -> Config {
    let mut cfg = Config::for_test();
    cfg.smtp_server = format!("127.0.0.1:{port}");
    cfg
}

/// A host ctx with the `mailer_smtp` system plugin active (or none).
fn ctx_with_mailer(cfg: Config, db: &Db, mailer_active: bool) -> HostCtx {
    let host = Arc::new(PluginHost::startup(&ttrss::pluginhost::all_plugins()));
    let system: &[&str] = if mailer_active { &["mailer_smtp"] } else { &[] };
    HostCtx::for_user(host, db.pool().clone(), cfg, Some(1), None, 10, system, &[])
}

/// `smtp_send` — a plain (no-TLS, no-auth) send lands at the sink with the
/// PHP param mapping intact: the `From`/`To` names + addresses, the
/// `Subject`, and a `multipart/alternative` body when `message_html` is set.
#[tokio::test]
async fn test_smtp_send_plain() {
    let (port, rx) = start_sink().await;
    let cfg = smtp_config(port);
    let params = json!({
        "to_name": "Admin",
        "to_address": "admin@example.com",
        "subject": "Digest test",
        "message": "plain body",
        "message_html": "<p>html body</p>",
    });
    smtp_send(&cfg, &params).await.expect("send");
    let cap = rx.await.unwrap().expect("a mail was captured");

    assert_eq!(cap.from, "noreply@localhost", "envelope From (MAIL FROM)");
    assert_eq!(cap.to, "admin@example.com", "envelope To (RCPT TO)");
    let from_hdr = cap.data.lines().find(|l| l.starts_with("From:")).unwrap();
    assert!(from_hdr.contains("Tiny Tiny RSS"), "got {from_hdr}");
    assert!(from_hdr.contains("noreply@localhost"), "got {from_hdr}");
    let to_hdr = cap.data.lines().find(|l| l.starts_with("To:")).unwrap();
    assert!(to_hdr.contains("Admin"), "got {to_hdr}");
    assert!(to_hdr.contains("admin@example.com"), "got {to_hdr}");
    let subj = cap
        .data
        .lines()
        .find(|l| l.starts_with("Subject:"))
        .unwrap();
    assert!(subj.contains("Digest test"), "got {subj}");
    assert!(
        cap.data.contains("multipart/alternative"),
        "the digest is a multipart/alternative send"
    );
    assert!(cap.data.contains("html body"));
    assert!(cap.data.contains("plain body"));
}

/// `Mailer::mail` with the `mailer_smtp` plugin active → `1` (handled); the
/// mail reaches the sink.
#[tokio::test]
async fn test_mailer_plugin_handled() {
    with_test_db(|url| {
        Box::pin(async move {
            let db = common::make_db_from_url(&url).await.expect("test db");
            let (port, rx) = start_sink().await;
            let cfg = smtp_config(port);
            let mut ctx = ctx_with_mailer(cfg, &db, true);
            let mut mailer = Mailer::new();
            let rc = mailer
                .mail(
                    &mut ctx,
                    &json!({
                        "to_address": "admin@example.com",
                        "subject": "hi",
                        "message": "m",
                    }),
                )
                .await;
            assert_eq!(rc, 1, "the plugin handled the mail");
            assert_eq!(mailer.error(), "");
            let cap = rx.await.unwrap().expect("a mail was captured");
            assert_eq!(cap.to, "admin@example.com");
            Ok(())
        })
    })
    .await
    .unwrap();
}

/// `Mailer::mail` with no active handler → `0` + the MTA fall-through error
/// (the port has no `mail()`).
#[tokio::test]
async fn test_mailer_fallthrough() {
    with_test_db(|url| {
        Box::pin(async move {
            let db = common::make_db_from_url(&url).await.expect("test db");
            let cfg = smtp_config(25);
            let mut ctx = ctx_with_mailer(cfg, &db, false);
            let mut mailer = Mailer::new();
            let rc = mailer
                .mail(
                    &mut ctx,
                    &json!({
                        "to_address": "a@x.test",
                        "subject": "s",
                        "message": "m",
                    }),
                )
                .await;
            assert_eq!(rc, 0);
            assert_eq!(mailer.error(), NO_MAILER);
            Ok(())
        })
    })
    .await
    .unwrap();
}

/// `Mailer::mail` with the plugin active but a dead SMTP port → the plugin
/// reports fatal (`-1`): `mail` returns `0` and surfaces the error text.
#[tokio::test]
async fn test_mailer_fatal_on_dead_port() {
    with_test_db(|url| {
        Box::pin(async move {
            let db = common::make_db_from_url(&url).await.expect("test db");
            // A port nothing listens on (ephemeral, closed immediately).
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let dead_port = listener.local_addr().unwrap().port();
            drop(listener);
            let mut cfg = smtp_config(dead_port);
            cfg.smtp_server = format!("127.0.0.1:{dead_port}");
            let mut ctx = ctx_with_mailer(cfg, &db, true);
            let mut mailer = Mailer::new();
            let rc = mailer
                .mail(
                    &mut ctx,
                    &json!({
                        "to_address": "a@x.test",
                        "subject": "s",
                        "message": "m",
                    }),
                )
                .await;
            assert_eq!(rc, 0, "fatal = not handled");
            assert!(!mailer.error().is_empty(), "the error is surfaced");
            Ok(())
        })
    })
    .await
    .unwrap();
}

/// `Digest::send_headlines_digests` end-to-end: the daemon task renders the
/// digest for a due user (email set, `DIGEST_ENABLE`, preferred time now),
/// sends it over the sink, stamps `last_digest_sent`, and catches up the
/// affected articles (`DIGEST_CATCHUP`).
#[tokio::test]
async fn test_send_headlines_digests_e2e() {
    with_test_db(|url| {
        Box::pin(async move {
            let db = common::make_db_from_url(&url).await.expect("test db");
            let pool = db.pool();

            // The admin user (uid 1) becomes digest-eligible.
            sqlx::query("UPDATE ttrss_users SET email = 'admin@example.com' WHERE id = 1")
                .execute(pool)
                .await
                .unwrap();
            let preferred = chrono::Local::now().format("%H:%M").to_string();
            for (name, value) in [
                ("DIGEST_ENABLE", "true"),
                ("DIGEST_CATCHUP", "true"),
                ("DIGEST_PREFERRED_TIME", &preferred),
            ] {
                sqlx::query(
                    "INSERT INTO ttrss_user_prefs2 (owner_uid, pref_name, profile, value)
                     VALUES (1, $1, NULL, $2)",
                )
                .bind(name)
                .bind(value)
                .execute(pool)
                .await
                .unwrap();
            }
            // Two articles (feeds 1 and 2) into the 1-day digest window.
            sqlx::query("UPDATE ttrss_entries SET date_updated = NOW() WHERE id IN (1, 2)")
                .execute(pool)
                .await
                .unwrap();
            sqlx::query("UPDATE ttrss_feeds SET last_updated = NOW() WHERE id IN (1, 2)")
                .execute(pool)
                .await
                .unwrap();

            let (port, rx) = start_sink().await;
            let mut cfg = smtp_config(port);
            // The daemon's global host picks up the system plugins from
            // `TTRSS_PLUGINS` — `mailer_smtp` must be in it.
            cfg.plugins = "mailer_smtp".into();

            let plugins = Arc::new(PluginHost::startup(&ttrss::pluginhost::all_plugins()));
            ttrss::digest::send_headlines_digests(pool, &cfg, &plugins).await;

            let cap = rx.await.unwrap().expect("the digest was sent");
            assert_eq!(cap.to, "admin@example.com");
            let subj = cap
                .data
                .lines()
                .find(|l| l.starts_with("Subject:"))
                .unwrap();
            assert!(
                subj.contains("[tt-rss] New headlines for last 24 hours"),
                "the DIGEST_SUBJECT, got {subj}"
            );
            assert!(
                cap.data.contains("distributed task queue"),
                "article 1's title in the digest"
            );
            assert!(
                cap.data.contains("PostgreSQL 18"),
                "article 2's title in the digest"
            );

            // `last_digest_sent` stamped.
            let stamped: Option<chrono::NaiveDateTime> =
                sqlx::query_scalar("SELECT last_digest_sent FROM ttrss_users WHERE id = 1")
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert!(stamped.is_some(), "last_digest_sent is stamped");

            // `DIGEST_CATCHUP`: the affected articles are marked read.
            let unread: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM ttrss_user_entries
                 WHERE owner_uid = 1 AND ref_id IN (1, 2) AND unread",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(unread, 0, "the digest catch-up marked them read");
            Ok(())
        })
    })
    .await
    .unwrap();
}
