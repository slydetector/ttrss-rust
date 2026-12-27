//! Feed date parsing — a permissive port of PHP `strtotime()` (which PHP's
//! `FeedItem_RSS::get_date` / `FeedItem_Atom::get_date` apply to
//! `pubDate`/`dc:date`/`updated`/`published`) via the `dateparser` crate:
//! RFC 2822, RFC 3339, ISO 8601 variants (space-separated, date-only,
//! partial), `dd Mon yyyy`, `Mon dd, yyyy`, `mm/dd/yyyy`, `yyyy/mm/dd`,
//! unix timestamps, and more.

use chrono::{NaiveDate, NaiveDateTime, NaiveTime, Utc};

/// Parse a feed date string into a Unix timestamp (UTC seconds).
///
/// `None` on failure, matching `strtotime`'s `false` for unparseable input.
///
/// Zoneless dates resolve to **UTC** — the frozen reference hardcodes
/// `date_default_timezone_set('UTC')` (`include/functions.php:13`), and
/// `dateparser`'s `parse()` default (`chrono::Local`) would not.
///
/// Layered: a deterministic pre-pass handles the date-only / partial forms
/// (PHP gives midnight), then `dateparser` covers the rest (RFC 2822/3339,
/// ISO with time, `dd Mon yyyy`, `Mon dd, yyyy`, `mm/dd/yyyy`, unix
/// timestamps, …). `dateparser` alone is not enough: it anchors date-only
/// input to the *current* time of day (nondeterministic; PHP gives midnight)
/// and lacks the hyphenated/compact forms below.
///
/// Documented deviations from `strtotime()` (no feed sends these in a date
/// field; PHP's own handling is inconsistent there — e.g. `20240115` is a
/// YYYYMMDD date, `1234` a today-anchored time, `1704110400` false, while
/// `dateparser` reads all-digit strings as unix timestamps):
/// - a bare epoch string like `"1704110400"` parses here, `false` in PHP;
/// - time-only strings (`"12:30:45"`) anchor to *today* in both;
/// - date-only + named zone (`"2021-02-21 PST"`) — `dateparser` ignores the
///   zone and anchors the time to now; PHP gives midnight PST;
/// - two-digit year `69` in `mm/dd/yy`: chrono's `%y` pivots 69–99 to 19xx
///   while PHP pivots 70–99, so `1/1/69` is 1969 here, 2069 in PHP.
pub fn parse_date(s: &str) -> Option<i64> {
    let t = normalize_feed_date(s.trim());
    let t = t.as_ref();
    if t.is_empty() {
        return None;
    }
    // `24:00:00` is next-day midnight (PHP `strtotime` rolls over).
    let (t, rolled) = if t.contains(" 24:00:00") {
        (t.replace(" 24:00:00", " 00:00:00"), true)
    } else {
        (t.to_string(), false)
    };
    parse_date_impl(&t).map(|ts| ts + rolled as i64 * 86_400)
}

/// PHP `FeedItem_Common::parse_date` (4397945): drop a leading day-of-week
/// token (a mismatch would shift the date) and read a trailing `UT` zone
/// as UTC (RFC 822 allows it; `strtotime` does not know it).
fn normalize_feed_date(t: &str) -> std::borrow::Cow<'_, str> {
    // `^(mon|tue|wed|thu|fri|sat|sun)[a-z]*\.?[ ,]\s*` (case-insensitive) —
    // `dateparser` validates the weekday, so a mismatch would shift the date.
    let token_end = t
        .char_indices()
        .find(|&(_, c)| c == ',' || c.is_whitespace())
        .map(|(i, _)| i)
        .unwrap_or(t.len());
    let token = t[..token_end].strip_suffix('.').unwrap_or(&t[..token_end]);
    let lower = token.to_ascii_lowercase();
    let is_weekday = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]
        .iter()
        .any(|p| lower.starts_with(p));
    let mut rest = t;
    if is_weekday && token_end < t.len() {
        let mut i = token_end;
        if t.as_bytes()[i] == b',' {
            i += 1;
        }
        while i < t.len() && t.as_bytes()[i].is_ascii_whitespace() {
            i += 1;
        }
        rest = &t[i..];
    }
    // `Mon dd HH:mm:ss ZONE yyyy` -> `dd Mon yyyy HH:mm:ss ZONE` (the shape
    // `dateparser` accepts; `UT`/US zones are already known to it).
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() == 5
        && parts[2].contains(':')
        && parts[3].chars().all(|c| c.is_ascii_alphabetic())
        && parts[4].len() == 4
        && parts[4].chars().all(|c| c.is_ascii_digit())
    {
        return std::borrow::Cow::Owned(format!(
            "{} {} {} {} {}",
            parts[1], parts[0], parts[4], parts[2], parts[3]
        ));
    }
    // `dateparser`'s `dd Mon yyyy HH:mm:ss ZONE` arm accepts GMT/UT but not UTC.
    if rest.ends_with(" UTC") {
        let mut s = rest[..rest.len() - 3].to_string();
        s.push_str(" GMT");
        return std::borrow::Cow::Owned(s);
    }
    std::borrow::Cow::Borrowed(rest)
}

fn parse_date_impl(t: &str) -> Option<i64> {
    // Date-only / partial forms → midnight UTC (the PHP `strtotime` value).
    // 4-digit-year layouts first. The 2-digit-year `mm/dd/yy` precedes
    // `mm/dd/yyyy` because chrono's `%Y` greedily accepts 2 digits (so
    // `8/1/71` would match as year 71 AD); `2024/01/15` never reaches it
    // (%y requires exactly 2 trailing digits).
    let date_only = NaiveDate::parse_from_str(t, "%Y-%m-%d")
        .or_else(|_| NaiveDate::parse_from_str(t, "%Y/%m/%d"))
        .or_else(|_| NaiveDate::parse_from_str(t, "%d-%b-%Y"))
        .or_else(|_| NaiveDate::parse_from_str(t, "%b %d %Y"))
        .or_else(|_| NaiveDate::parse_from_str(t, "%m/%d/%y"))
        .or_else(|_| NaiveDate::parse_from_str(t, "%m/%d/%Y"))
        .or_else(|_| NaiveDate::parse_from_str(t, "%m.%d.%Y"));
    if let Ok(d) = date_only {
        return Some(NaiveDateTime::new(d, NaiveTime::MIN).and_utc().timestamp());
    }
    // ctime (`Jan 15 12:00:00 2024`, weekday dropped by `normalize_feed_date`).
    if let Ok(dt) = NaiveDateTime::parse_from_str(t, "%b %d %H:%M:%S %Y") {
        return Some(dt.and_utc().timestamp());
    }
    // `YYYY-MM` partial → the 1st (PHP `strtotime`'s day default).
    if t.len() == 7
        && t.as_bytes()[4] == b'-'
        && let (Ok(y), Ok(m)) = (t[..4].parse::<i32>(), t[5..].parse::<u32>())
        && let Some(d) = NaiveDate::from_ymd_opt(y, m, 1)
    {
        return Some(NaiveDateTime::new(d, NaiveTime::MIN).and_utc().timestamp());
    }

    // Long month names (`09 December 2026 11:01:49 +0000`) — `dateparser`
    // only knows abbreviated months.
    if let Ok(dt) = chrono::DateTime::parse_from_str(t, "%d %B %Y %H:%M:%S %z") {
        return Some(dt.timestamp());
    }

    // Everything else: `dateparser` (zoneless → UTC).
    if let Ok(dt) = dateparser::parse_with_timezone(t, &Utc) {
        return Some(dt.timestamp());
    }
    // dateparser's RFC 3339 arm requires a zone; an ISO `T` separator without
    // one is not in its format list, but `strtotime()` accepts it. Retry with
    // a space separator (a documented dateparser format) — only when the `T`
    // sits between digits (an ISO position), so month names are untouched.
    if let Some(i) = t.find('T')
        && t[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_digit())
        && t[i + 1..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit())
        && let Ok(dt) = dateparser::parse_with_timezone(&t.replacen('T', " ", 1), &Utc)
    {
        return Some(dt.timestamp());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::parse_date;

    #[test]
    fn parses_rfc2822_pubdate() {
        assert_eq!(
            parse_date("Mon, 01 Jan 2024 12:00:00 GMT"),
            Some(1704110400)
        );
    }

    #[test]
    fn parses_rfc3339_atom_date() {
        assert_eq!(parse_date("2024-01-01T12:00:00Z"), Some(1704110400));
        assert_eq!(parse_date("2024-01-01T10:00:00Z"), Some(1704103200));
    }

    #[test]
    fn fails_on_empty_or_garbage() {
        assert_eq!(parse_date(""), None);
        assert_eq!(parse_date("   "), None);
        assert_eq!(parse_date("not a date"), None);
    }

    /// Permissive formats — expected values are a verbatim oracle of PHP
    /// `strtotime()` (frozen host, default tz UTC), B1. The two today-anchored
    /// PHP quirks (time-only, year-only) are excluded: nondeterministic.
    #[test]
    fn php_strtotime_oracle() {
        let cases: &[(&str, Option<i64>)] = &[
            ("Wed, 02 Jun 2021 06:31:39 GMT", Some(1622615499)),
            ("2024-01-01T10:00:00+02:00", Some(1704096000)),
            ("2024-01-01T12:00:00.123Z", Some(1704110400)),
            ("2024-01-01T12:00:00", Some(1704110400)),
            ("2024-01-01T12:00:00.123", Some(1704110400)),
            ("2024-01-15", Some(1705276800)),
            ("2024-01", Some(1704067200)),
            ("2024-01-15 12:00:00", Some(1705320000)),
            ("2024-01-15 12:30:45", Some(1705321845)),
            ("2024/01/15", Some(1705276800)),
            ("2024/01/15 12:30:45", Some(1705321845)),
            ("15-Jan-2024", Some(1705276800)),
            ("Jan 15 2024", Some(1705276800)),
            ("Mon Jan 15 12:00:00 2024", Some(1705320000)),
            ("01/15/2024", Some(1705276800)),
            ("8/1/71", Some(49852800)),
            ("03.31.2014", Some(1396224000)),
            ("15/01/2024", None), // slash = MM/DD; 15 is not a month
            ("2024-13-45", None),
            ("2021-02-21", Some(1613865600)),
        ];
        for (s, want) in cases {
            assert_eq!(parse_date(s), *want, "strtotime oracle: {s:?}");
        }
    }

    /// Port of the PHP `test_rss_get_date_wrong_day_of_week`,
    /// `test_rss_get_date_ut_time_zone`, `test_atom_get_date_wrong_day_of_week`
    /// (4397945): the day of the week is dropped before parsing (a mismatch
    /// must not shift the date) and a trailing `UT` zone is read as UTC.
    #[test]
    fn wrong_day_of_week_and_ut_zone() {
        // Expected: UTC `Y-m-d H:i:s` of the parsed timestamp.
        let cases: &[(&str, &str)] = &[
            (
                "Wed, 09 December 2026 11:01:49 +0000",
                "2026-12-09 11:01:49",
            ),
            (
                "Fri, 09 December 2026 11:01:49 +0000",
                "2026-12-09 11:01:49",
            ),
            ("Mon,21 Dec 2026 10:00:00 GMT", "2026-12-21 10:00:00"),
            ("Fri,21 Dec 2026 10:00:00 GMT", "2026-12-21 10:00:00"),
            ("Thurs, 10 Feb 2024 04:38:38 -0400", "2024-02-10 08:38:38"),
            ("Thu Jun 09 23:40:09 MDT 2023", "2023-06-10 05:40:09"),
            ("Mon, 13 Oct 2025 24:00:00 GMT", "2025-10-14 00:00:00"),
            ("2026-12-09T11:01:49Z", "2026-12-09 11:01:49"),
            ("Fri, 09 Dec 2026 11:01:49 GMT", "2026-12-09 11:01:49"),
            ("Tue, 21 Jul 2026 00:00:00 UT", "2026-07-21 00:00:00"),
            ("Tue, 21 Jul 2026 00:00:00 UTC", "2026-07-21 00:00:00"),
        ];
        for (input, want) in cases {
            let ts = parse_date(input).unwrap_or_else(|| panic!("unparseable: {input}"));
            let got = chrono::DateTime::from_timestamp(ts, 0)
                .unwrap()
                .format("%Y-%m-%d %H:%M:%S")
                .to_string();
            assert_eq!(&got, want, "input: {input}");
        }
    }

    /// Documented deviations from `strtotime()` (see the fn doc).
    #[test]
    fn documented_php_deviations() {
        assert_eq!(
            parse_date("1704110400"),
            Some(1704110400),
            "bare epoch: dateparser accepts, PHP returns false"
        );
        // Date-only + named zone: `dateparser` anchors the time to now and
        // ignores the zone (PHP: midnight PST, 1613894400). Non-deterministic
        // → assert presence only.
        assert!(parse_date("2021-02-21 PST").is_some());
    }
}
