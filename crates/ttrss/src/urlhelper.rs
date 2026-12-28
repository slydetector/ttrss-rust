//! Port of the tt-rss `UrlHelper` URL-validation helpers (`UrlHelper::validate`
//! + its collaborators). PHP source: `tt-rss/classes/UrlHelper.php`.
//!
//! `validate` normalizes a URL (protocol-relative fix, IDNA host) and validates
//! it (scheme, host, port). `extended_filtering` adds the SSRF guard
//! (standard-ports-only + disallowed-IP check), which the feed-update path uses
//! to refuse requests to loopback/private/reserved addresses.

use crate::core::config::VERSION;
use crate::util::clean_str;
use crate::with_trailing_slash;
use regex::Regex;
use std::net::ToSocketAddrs;

/// `UrlHelper::EXTRA_HREF_SCHEMES`.
const EXTRA_HREF_SCHEMES: &[&str] = &["magnet", "mailto", "tel"];

/// `UrlHelper::EXTRA_SCHEMES_BY_CONTENT_TYPE`.
const EXTRA_SCHEMES_BY_CONTENT_TYPE: &[(&str, &[&str])] =
    &[("application/x-bittorrent", &["magnet"])];

/// Data-URI allowlist for `<img src>` (PHP regex on the URL *path*):
/// `^image/(webp|gif|jpg|png|svg);base64,`.
static DATA_URI_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

fn data_uri_re() -> &'static Regex {
    DATA_URI_RE.get_or_init(|| Regex::new(r"^image/(webp|gif|jpg|png|svg);base64,").unwrap())
}

/// The components `parse_url` returns (the subset `build_url`/`validate` use).
#[derive(Clone, Debug, Default)]
pub(crate) struct ParsedUrl {
    pub(crate) scheme: String,
    pub(crate) host: String,
    /// The authority carried `user[:pass]@` (PHP `parse_url` sets `user`/`pass`).
    pub(crate) has_userinfo: bool,
    pub(crate) port: Option<String>,
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) fragment: String,
}

/// PHP `UrlHelper::validate($url, $extended_filtering)`. Returns the rebuilt,
/// normalized URL, or `None` if it is invalid.
pub fn validate(url: &str, extended: bool) -> Option<String> {
    validate_with_reason(url, extended).0
}

/// `UrlHelper::validate` with the rejection reason (PHP's by-ref `$error`):
/// `(rebuilt URL, reason)` — the reason is `None` on success.
pub fn validate_with_reason(url: &str, extended: bool) -> (Option<String>, Option<&'static str>) {
    let url = clean_str(url);

    // fix protocol-relative URLs
    let url = if url.starts_with("//") {
        format!("https:{}", url)
    } else {
        url
    };

    let mut tokens = match parse_url(&url) {
        Some(t) => t,
        None => return (None, Some("malformed URL")),
    };

    // `empty($tokens['host'])` — PHP's `parse_url` returns `false` for an
    // empty authority (`http:///…`), which PHP reports as malformed.
    if tokens.host.is_empty() {
        let empty_authority = url
            .split_once("://")
            .is_some_and(|(_, after)| after.starts_with(['/', '?', '#']) || after.is_empty());
        return (
            None,
            Some(if empty_authority {
                "malformed URL"
            } else {
                "no host name in URL"
            }),
        );
    }

    // scheme must be http/https
    let scheme = tokens.scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return (None, Some("scheme is not http or https"));
    }

    // convert an IDNA (non-ASCII) hostname to punycode, if possible
    if !tokens.host.is_ascii() {
        match domain_to_ascii(&tokens.host) {
            Ok(puny) => tokens.host = puny,
            Err(_) => return (None, Some("invalid internationalized host name")),
        }
    }

    // separate set of tokens with a urlencoded path (for filter_var only — the
    // original URL is what we return / request).
    let mut tokens_fv = tokens.clone();
    if !tokens_fv.path.is_empty() {
        tokens_fv.path = tokens_fv
            .path
            .split('/')
            .map(|seg| urlencoding::encode(seg).into_owned())
            .collect::<Vec<_>>()
            .join("/");
    }

    let out = build_url(&tokens);
    let out_fv = build_url(&tokens_fv);

    if !filter_validate_url(&out_fv) {
        return (None, Some("malformed URL"));
    }

    if std::env::var("IS_INTEGRATION_TESTING").is_err() && extended {
        let port = tokens.port.as_deref().unwrap_or("");
        if !(port == "80" || port == "443" || port.is_empty()) {
            return (None, Some("port is not 80 or 443"));
        }
        if has_disallowed_ip(&tokens, true) {
            return (
                None,
                Some("host could not be resolved or resolves to a disallowed IP address"),
            );
        }
    }

    (Some(out), None)
}

/// PHP `parse_url` (the lenient form). Returns `None` only if the URL is so
/// malformed PHP returns `false`; otherwise the components it can find.
pub(crate) fn parse_url(url: &str) -> Option<ParsedUrl> {
    if url
        .chars()
        .take_while(|&c| !matches!(c, '/' | '?' | '#'))
        .any(|c| (c as u32) < 0x20 || c == '\u{7f}')
    {
        return None;
    }
    let scheme_end = scheme_colon(url);
    let (scheme, after) = match scheme_end {
        Some(idx) => (url[..idx].to_string(), &url[idx + 1..]),
        None => (String::new(), url),
    };

    if !after.starts_with("//") {
        // scheme:path (e.g. mailto:a@b) or a bare path — no host.
        let (path, query, fragment) = split_path_query_fragment(after);
        return Some(ParsedUrl {
            scheme,
            host: String::new(),
            has_userinfo: false,
            port: None,
            path,
            query,
            fragment,
        });
    }

    let after = &after[2..];
    let auth_end = after
        .find(|c| ['/', '?', '#'].contains(&c))
        .unwrap_or(after.len());
    let authority = &after[..auth_end];
    let rest = &after[auth_end..];

    let has_userinfo = authority.contains('@');
    // drop an optional `user:pass@`
    let hostport = match authority.rfind('@') {
        Some(at) => &authority[at + 1..],
        None => authority,
    };

    let (host, port) = split_host_port(hostport);
    let (path, query, fragment) = split_path_query_fragment(rest);

    Some(ParsedUrl {
        scheme,
        host,
        has_userinfo,
        port,
        path,
        query,
        fragment,
    })
}

/// `build_url($parts)` — reassemble `scheme://host[:port][path][?query][#frag]`.
fn build_url(t: &ParsedUrl) -> String {
    let mut s = format!("{}://{}", t.scheme, t.host);
    if let Some(p) = &t.port {
        s.push(':');
        s.push_str(p);
    }
    s.push_str(&t.path);
    if !t.query.is_empty() {
        s.push('?');
        s.push_str(&t.query);
    }
    if !t.fragment.is_empty() {
        s.push('#');
        s.push_str(&t.fragment);
    }
    s
}

/// `filter_var($url, FILTER_VALIDATE_URL)` (the parts that can still fail after
/// `validate`'s own scheme/host checks): a well-formed `scheme://authority`, a
/// valid host (domain, dotted IPv4, or bracketed IPv6), and a numeric port in
/// 0..=65535.
pub(crate) fn filter_validate_url(url: &str) -> bool {
    let idx = match scheme_colon(url) {
        Some(i) => i,
        None => return false,
    };
    if !url[idx..].starts_with("://") {
        return false;
    }
    let rest = &url[idx + 3..];
    let auth_end = rest
        .find(|c| ['/', '?', '#'].contains(&c))
        .unwrap_or(rest.len());
    let authority = &rest[..auth_end];
    if authority.is_empty() {
        return false;
    }
    let hostport = match authority.rfind('@') {
        Some(at) => &authority[at + 1..],
        None => authority,
    };
    let (host, port) = split_host_port(hostport);
    if host.is_empty() || !valid_host(&host) {
        return false;
    }
    if let Some(p) = port {
        if !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        match p.parse::<u32>() {
            Ok(n) if n <= 65535 => {}
            _ => return false,
        }
    }
    true
}

/// A host that `filter_var` accepts: an ASCII domain / dotted-IPv4 literal
/// (alnum, `.`, `-`), or a bracketed IPv6 address. Spaces and other bytes fail.
fn valid_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if host.starts_with('[') {
        if !host.ends_with(']') {
            return false;
        }
        let inner = &host[1..host.len() - 1];
        return !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_hexdigit() || b == b':');
    }
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

/// Index of the `:` that terminates the URL scheme, or `None` if there is no
/// valid leading `scheme:` (PHP `parse_url` scheme = `[a-zA-Z][a-zA-Z0-9+.-]*:`).
fn scheme_colon(url: &str) -> Option<usize> {
    let b = url.as_bytes();
    if b.is_empty() || !b[0].is_ascii_alphabetic() {
        return None;
    }
    let mut i = 1;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_alphanumeric() || c == b'+' || c == b'-' || c == b'.' {
            i += 1;
        } else if c == b':' {
            return Some(i);
        } else {
            return None;
        }
    }
    None
}

/// Split the host[:port] part (after any `user@`) into (host, port). A leading
/// `[` denotes a bracketed IPv6 host; an empty port (trailing `:`) is dropped,
/// and an all-digit port is canonicalized to its integer form (PHP `parse_url`
/// casts numeric ports to int).
fn split_host_port(hostport: &str) -> (String, Option<String>) {
    if hostport.starts_with('[') {
        match hostport.find(']') {
            Some(close) => {
                let host = hostport[..=close].to_string();
                let after = &hostport[close + 1..];
                let port = after.strip_prefix(':').and_then(normalize_port);
                return (host, port);
            }
            None => return (hostport.to_string(), None),
        }
    }
    match hostport.rfind(':') {
        Some(colon) => {
            let host = hostport[..colon].to_string();
            let port = hostport[colon + 1..].to_string();
            (host, normalize_port(&port))
        }
        None => (hostport.to_string(), None),
    }
}

/// A numeric port is reduced to its canonical integer string; a non-numeric
/// port is returned unchanged; an empty port becomes `None`.
fn normalize_port(port: &str) -> Option<String> {
    if port.is_empty() {
        return None;
    }
    if port.bytes().all(|b| b.is_ascii_digit()) {
        // strip leading zeros (keep a single `0`)
        let trimmed = port.trim_start_matches('0');
        return Some(if trimmed.is_empty() {
            "0".into()
        } else {
            trimmed.to_string()
        });
    }
    Some(port.to_string())
}

/// Split a (post-authority) string into (path, query, fragment).
fn split_path_query_fragment(s: &str) -> (String, String, String) {
    let (before_frag, fragment) = match s.find('#') {
        Some(h) => (&s[..h], s[h + 1..].to_string()),
        None => (s, String::new()),
    };
    let (path, query) = match before_frag.find('?') {
        Some(q) => (
            before_frag[..q].to_string(),
            before_frag[q + 1..].to_string(),
        ),
        None => (before_frag.to_string(), String::new()),
    };
    (path, query, fragment)
}

/// PHP `idn_to_ascii($host, IDNA_NONTRANSITIONAL_TO_ASCII, INTL_IDNA_VARIANT_UTS46)`.
fn domain_to_ascii(host: &str) -> Result<String, idna::Errors> {
    idna::domain_to_ascii(host)
}

/// `UrlHelper::has_disallowed_ip($url, false)` for callers outside this module
/// (e.g. `sanitizer.rs`) that only check IP literals and localhost names without
/// doing DNS resolution.
pub(crate) fn has_disallowed_ip_url(url: &str) -> bool {
    match parse_url(url) {
        Some(tokens) => has_disallowed_ip(&tokens, false),
        None => false,
    }
}

/// PHP `UrlHelper::has_disallowed_ip($tokens, $validate_resolved_ip)` — true if
/// the URL targets localhost / a loopback / link-local / reserved address.
/// (Reached via `validate` only with a standard port, so the non-standard-port
/// private/ULA branches never fire there, but they are ported for reuse.)
fn has_disallowed_ip(tokens: &ParsedUrl, validate_resolved_ip: bool) -> bool {
    if tokens.host.is_empty() {
        return false;
    }
    let host_lower = tokens.host.to_ascii_lowercase();
    let host = host_lower.trim_matches(|c| c == '[' || c == ']' || c == '.');
    let port = tokens.port.as_deref();
    let is_standard_port = port.is_none() || port == Some("80") || port == Some("443");

    // RFC 6761: *.localhost names are loopback; resolvers may map them locally.
    if host.is_empty() || host == "localhost" || host.ends_with(".localhost") {
        return true;
    }

    let mut ips: Vec<String> = Vec::new();
    if is_ipv4(host) || is_ipv6(host) {
        ips.push(host.to_string());
    } else if let Some(canon) = canonicalize_ipv4_literal(host) {
        ips.push(canon);
    } else if validate_resolved_ip {
        let addr = (host, 0u16);
        if let Ok(addrs) = std::net::ToSocketAddrs::to_socket_addrs(&addr) {
            for a in addrs {
                ips.push(a.ip().to_string());
            }
        }
    }

    if ips.is_empty() {
        return validate_resolved_ip;
    }

    for ip in &ips {
        if is_disallowed_ip_str(ip, is_standard_port) {
            return true;
        }
    }

    false
}

/// Check a single IP string against loopback / link-local / reserved ranges
/// (any port) and RFC1918 / IPv6 ULA ranges (non-standard ports).
fn is_disallowed_ip_str(ip: &str, is_standard_port: bool) -> bool {
    let mut bin = ip_to_bytes(ip);
    // Unwrap IPv4-mapped IPv6 (`::ffff:127.0.0.1` → `127.0.0.1`) before
    // the range checks — without this, a mapped public IP trips the
    // 0000::/8 reserved rule.
    if let Some(b) = &bin
        && b.len() == 16
        && let Ok(arr) = <[u8; 16]>::try_from(b.as_slice())
        && let Some(v4) = std::net::Ipv6Addr::from(arr).to_ipv4_mapped()
    {
        bin = Some(v4.octets().to_vec());
    }
    // Reject the deprecated IPv4-compatible range (::/96), which also contains
    // `::` and `::1`, then unwrap NAT64 (64:ff9b::/96) and 6to4 (2002::/16).
    if let Some(b) = &bin
        && b.len() == 16
    {
        if b.starts_with(&[0; 12]) {
            return true;
        }
        let embedded = if b.starts_with(&[0x00, 0x64, 0xff, 0x9b, 0, 0, 0, 0, 0, 0, 0, 0]) {
            Some(b[12..16].to_vec())
        } else if b.starts_with(&[0x20, 0x02]) {
            Some(b[2..6].to_vec())
        } else {
            None
        };
        if let Some(v4) = embedded {
            bin = Some(v4);
        }
    }
    // Reject cloud metadata services outside of the link-local ranges.
    if let Some(b) = &bin {
        const ALIBABA_META: [u8; 4] = [100, 100, 100, 200];
        const V6_METADATA: [[u8; 16]; 4] = [
            std::net::Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254).octets(), // AWS
            std::net::Ipv6Addr::new(0xfd00, 0x00c1, 0, 0, 0, 0, 0xa9fe, 0xa9fe).octets(), // Oracle Cloud
            std::net::Ipv6Addr::new(0xfd20, 0x00ce, 0, 0, 0, 0, 0, 0x0254).octets(), // Google Cloud
            std::net::Ipv6Addr::new(0xfd00, 0x0042, 0, 0, 0, 0, 0, 0x0042).octets(), // Scaleway
        ];
        if b.as_slice() == ALIBABA_META || V6_METADATA.iter().any(|m| b.as_slice() == m) {
            return true;
        }
    }
    if !valid_ip_no_res_range(&bin) {
        return true;
    }
    if !is_standard_port
        && bin
            .as_ref()
            .is_some_and(|b| b.len() == 16 && b[0] & 0xfe == 0xfc)
    {
        return true;
    }
    if !is_standard_port && !valid_ip_no_priv_range(&bin) {
        return true;
    }
    false
}

/// Check a parsed `IpAddr` against the disallowed ranges for `port`.
fn is_disallowed_ip_addr(ip: std::net::IpAddr, port: u16) -> bool {
    let is_standard_port = port == 80 || port == 443;
    is_disallowed_ip_str(&ip.to_string(), is_standard_port)
}

/// PHP `UrlHelper::canonicalize_ipv4_literal($host)` — a dotted IPv4 literal
/// using octal/hex/decimal octets (e.g. `0177.0.0.1`, `0x7f.0.0.1`, `0x`) → a
/// canonical dotted-quad, or `None` if it is not such a literal.
fn canonicalize_ipv4_literal(host: &str) -> Option<String> {
    let parts: Vec<&str> = host.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let n = parts.len();
    let mut val: u64 = 0;
    for (i, part) in parts.iter().enumerate() {
        let is_last = i == n - 1;
        let octet = parse_int_any_base(part)? as u64;
        let shift = 8 * (5 - n);
        let max = (1u64 << shift) - 1;
        let limit = if is_last { max } else { 255 };
        if octet > limit {
            return None;
        }
        if is_last {
            val = if n == 1 {
                octet
            } else {
                (val << shift) | octet
            };
        } else {
            val = (val << 8) | octet;
        }
    }
    Some(format!(
        "{}.{}.{}.{}",
        (val >> 24) & 0xff,
        (val >> 16) & 0xff,
        (val >> 8) & 0xff,
        val & 0xff
    ))
}

/// Base-0 integer parser for IPv4 octets: `0x`/`0X` hex (bare `0x` is 0, as
/// browsers read it), leading `0` octal, otherwise decimal.
fn parse_int_any_base(part: &str) -> Option<u32> {
    if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        if hex.is_empty() {
            return Some(0);
        }
        return u32::from_str_radix(hex, 16).ok();
    }
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if part.starts_with('0') && part.len() > 1 {
        u32::from_str_radix(part, 8).ok()
    } else {
        part.parse::<u32>().ok()
    }
}

/// `inet_pton($ip)` — the IP's binary form (4 bytes IPv4 / 16 bytes IPv6).
fn ip_to_bytes(ip: &str) -> Option<Vec<u8>> {
    let inner = ip.trim_start_matches('[').trim_end_matches(']');
    let is_v6 = inner.contains(':');
    if is_v6 {
        inner
            .parse::<std::net::Ipv6Addr>()
            .ok()
            .map(|a| a.octets().to_vec())
    } else {
        inner
            .parse::<std::net::Ipv4Addr>()
            .ok()
            .map(|a| a.octets().to_vec())
    }
}

/// `filter_var($ip, FILTER_VALIDATE_IP, FILTER_FLAG_NO_RES_RANGE)` — false for
/// loopback / link-local / reserved / unspecified ranges (any port).
fn valid_ip_no_res_range(bin: &Option<Vec<u8>>) -> bool {
    match bin.as_ref() {
        None => true,
        Some(b) if b.len() == 4 => {
            let a = b[0];
            !(a == 0 || a == 127 || (a == 169 && b[1] == 254) || a >= 240)
        }
        Some(b) if b.len() == 16 => {
            // 0000::/8 (unspecified/loopback) and fe80::/10 (link-local)
            let zero8 = b[0] == 0;
            let fe80 = b[0] == 0xfe && b[1] & 0xc0 == 0x80;
            !(zero8 || fe80)
        }
        _ => true,
    }
}

/// `filter_var($ip, FILTER_VALIDATE_IP, FILTER_FLAG_NO_PRIV_RANGE)` — false for
/// RFC1918 private (IPv4) and ULA fc00::/7 (IPv6).
fn valid_ip_no_priv_range(bin: &Option<Vec<u8>>) -> bool {
    match bin.as_ref() {
        None => true,
        Some(b) if b.len() == 4 => {
            !(b[0] == 10
                || (b[0] == 172 && (16..=31).contains(&b[1]))
                || (b[0] == 192 && b[1] == 168))
        }
        Some(b) if b.len() == 16 => {
            let g0 = u16::from_be_bytes([b[0], b[1]]);
            !(0xfc00..=0xfdff).contains(&g0)
        }
        _ => true,
    }
}

/// `filter_var($host, FILTER_VALIDATE_IP)` — a well-formed IPv4 or IPv6 literal.
fn is_ipv4(host: &str) -> bool {
    host.parse::<std::net::Ipv4Addr>().is_ok()
}
fn is_ipv6(host: &str) -> bool {
    host.parse::<std::net::Ipv6Addr>().is_ok()
}

/// PHP `UrlHelper::rewrite_relative($base_url, $rel_url)` — resolve a relative
/// URL against a base (RFC 3986 §5.2.2) with no element/content-type exceptions.
pub(crate) fn rewrite_relative(base_url: &str, rel_url: &str) -> Option<String> {
    rewrite_relative_for(base_url, rel_url, "", "", "")
}

/// PHP `UrlHelper::rewrite_relative($base_url, $rel_url, $owner_element,
/// $owner_attribute, $content_type)` — resolve a relative URL against a base
/// with the scheme/element/content-type exceptions (`mailto`/`magnet`/`tel`,
/// inline base64 `<img src>` data URIs, bittorrent enclosures).
pub(crate) fn rewrite_relative_for(
    base_url: &str,
    rel_url: &str,
    owner_element: &str,
    owner_attribute: &str,
    content_type: &str,
) -> Option<String> {
    // PHP: `if (!$rel_url) return $base_url;` — an empty relative URL is the
    // base itself (not the base's origin).
    if rel_url.is_empty() {
        return Some(base_url.to_string());
    }
    let mut rel_parts = parse_url(rel_url)?;

    // Absolute URL (has both a scheme and a host) → validate and return as-is.
    if !rel_parts.host.is_empty() && !rel_parts.scheme.is_empty() {
        return validate(rel_url, false);
    }
    if rel_url.starts_with("//") {
        return validate(&format!("https:{rel_url}"), false);
    }

    let scheme = rel_parts.scheme.as_str();
    // Extra schemes for <a href>.
    if EXTRA_HREF_SCHEMES.contains(&scheme) && owner_element == "a" && owner_attribute == "href" {
        return Some(rel_url.to_string());
    }
    // Extra schemes for links with a feed-specified content type (enclosures).
    if !content_type.is_empty()
        && EXTRA_SCHEMES_BY_CONTENT_TYPE
            .iter()
            .any(|(ct, ss)| *ct == content_type && ss.contains(&scheme))
    {
        return Some(rel_url.to_string());
    }
    // Limited subset of inline base64-encoded images for <img src>.
    if scheme == "data"
        && data_uri_re().is_match(&rel_parts.path)
        && owner_element == "img"
        && owner_attribute == "src"
    {
        return Some(rel_url.to_string());
    }

    let base_parts = parse_url(base_url).unwrap_or_default();

    // Inherit the base's scheme / host / port (a relative URL has none).
    rel_parts.scheme = base_parts.scheme;
    rel_parts.host = base_parts.host;
    rel_parts.port = base_parts.port;

    // Resolve the relative path against the base directory (§5.2.2): if the base
    // path does not end in `/`, use the `dirname` of it.
    if !rel_parts.path.is_empty() {
        let mut base_path = base_parts.path.clone();
        if !base_path.ends_with('/') {
            base_path = with_trailing_slash(&php_dirname(&base_path));
        }
        if rel_parts.path.starts_with("./") {
            rel_parts.path = format!("{}{}", base_path, &rel_parts.path[2..]);
        } else if !rel_parts.path.starts_with('/') {
            rel_parts.path = format!("{}{}", base_path, rel_parts.path);
        }
        // An absolute-relative path (leading `/`) is already document-rooted.
    } else {
        // No path of its own ("#footnote" or "?page=2"): refers to the base
        // document (RFC 3986 section 5.2.2); keep the base query only if
        // the relative URL has none of its own.
        rel_parts.path = base_parts.path.clone();
        if rel_parts.query.is_empty() {
            rel_parts.query = base_parts.query.clone();
        }
    }

    validate(&build_url(&rel_parts), false)
}

/// PHP `dirname($path)` — the directory component (the path up to, excluding, the
/// final `/`), matching PHP's `dirname()` edge cases:
/// `dirname("/base") == ""`, `dirname("base") == "."`, `dirname("/") == "/"`,
/// `dirname("") == ""`.
fn php_dirname(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_string(); // the path was all slashes (e.g. "/")
    }
    match trimmed.rfind('/') {
        Some(0) => String::new(),                // "/base" → ""
        Some(idx) => trimmed[..idx].to_string(), // "/base/dir" → "/base"
        None => ".".to_string(),                 // "base" → "."
    }
}

// =========================================================================
// UrlHelper::fetch — the HTTP fetch layer (M6c.1)
// =========================================================================
//
// Rust port of `classes/UrlHelper.php::fetch()` + `get_user_agent()`. This is
// the shared HTTP primitive the feed updater (M6c.2), the favicon fetcher, and
// the OPML import all call. It mirrors the PHP's option set and its
// `fetch_last_*` state (returned as [`FetchResult`]): the extended-URL
// validation gate (via [`validate`]), per-hop redirect validation, the 403
// auth retry, the conditional `If-Modified-Since` request, the gzip response
// (reqwest's `gzip` feature), the `Content-Length`/size-limit guard, and the
// `effective_url` / `effective_ip` resolution.
//
// Faithful-by-default notes:
//   * The PHP uses Guzzle (PSR-7); the port uses `reqwest`. Both follow
//     redirects, honor conditional requests, and decompress gzip.
//   * Auth: `auth_type` ("basic" (default) | "digest" | "any") drives the
//     attempt (see [`AuthScheme`]). reqwest has no native digest, so a digest
//     401 challenge gets one computed `Authorization: Digest` resend for the
//     digest-capable schemes (RFC 2617 `qop=auth` + legacy no-qop; an
//     `auth-int`-only challenge is skipped). The 403 retry (the PHP retries
//     once with `CURLAUTH_ANY`) re-sends with "any" = preemptive basic + the
//     digest challenge handling — a strict superset of the first attempt.
//   * Per-request timeouts default to the PHP's FILE_FETCH_TIMEOUT (45 s) and
//     FILE_FETCH_CONNECT_TIMEOUT (15 s); M6c.7 wires the `Config` surface.

/// `UrlHelper::get_user_agent()` — the User-Agent sent on fetches:
/// `Tiny Tiny RSS/{version} (https://github.com/tt-rss/tt-rss)`. The
/// `TTRSS_HTTP_USER_AGENT` env var overrides the default (the PHP
/// `Config::HTTP_USER_AGENT` key is settable only in test envs with no UI;
/// this env is the port's settable surface for it — gap-scan §F).
fn default_user_agent() -> String {
    ua_for(std::env::var("TTRSS_HTTP_USER_AGENT").ok().as_deref())
}

fn ua_for(override_: Option<&str>) -> String {
    match override_ {
        Some(ua) if !ua.trim().is_empty() => ua.to_string(),
        _ => format!("Tiny Tiny RSS/{VERSION} (https://github.com/tt-rss/tt-rss)"),
    }
}

/// The error string for a transport-level failure: the top-level message
/// plus the `source()` chain — the levels that carry the actual cause (a
/// TLS `invalid peer certificate: UnknownIssuer`, a DNS lookup failure,
/// `Connection refused`, a timeout).  Walked with bounded hops; a level that
/// repeats the text already present is skipped (some wrappers just restate
/// the inner message).
fn error_chain(e: &dyn std::error::Error) -> String {
    let mut msg = e.to_string();
    let mut src = e.source();
    for _ in 0..6 {
        let Some(s) = src else {
            break;
        };
        let text = s.to_string();
        if !msg.ends_with(&text) {
            msg.push_str(": ");
            msg.push_str(&text);
        }
        src = s.source();
    }
    msg
}

/// The first 100,000 bytes of a response body as lossy UTF-8, for 4xx/5xx
/// error messages — `None` for an (effectively) empty body.
fn body_snippet(body: &[u8]) -> Option<String> {
    const MAX: usize = 100_000;
    let head = &body[..body.len().min(MAX)];
    let lossy = String::from_utf8_lossy(head);
    let text = lossy.trim();
    if text.is_empty() {
        return None;
    }
    let mut out = text.to_string();
    if body.len() > MAX {
        out.push_str(" (truncated...)");
    }
    Some(out)
}

/// `UrlHelper::fetch()`'s options (the PHP's `$options` array). Unset fields
/// fall back to the PHP defaults.
#[derive(Debug, Clone, Default)]
pub struct FetchOptions {
    pub url: String,
    pub login: Option<String>,
    pub pass: Option<String>,
    /// `"basic"` (default) | `"digest"` | `"any"`.
    pub auth_type: Option<String>,
    /// Total request timeout (default 45 s — FILE_FETCH_TIMEOUT).
    pub timeout: Option<std::time::Duration>,
    /// Connect timeout (default 15 s — FILE_FETCH_CONNECT_TIMEOUT).
    pub connect_timeout: Option<std::time::Duration>,
    /// `If-Modified-Since` value (a conditional request; skipped for POST).
    pub last_modified: Option<String>,
    /// `If-None-Match` value (an ETag; a conditional request, skipped for POST).
    pub etag: Option<String>,
    /// `User-Agent` override (default the tt-rss agent).
    pub useragent: Option<String>,
    /// Follow redirects (default `true`, up to 20 hops, each extended-validated).
    pub followlocation: Option<bool>,
    /// Max response size in bytes (default 16 MiB — MAX_DOWNLOAD_FILE_SIZE).
    pub max_size: Option<u64>,
    /// `Accept` header.
    pub http_accept: Option<String>,
    /// `Referer` header.
    pub http_referrer: Option<String>,
    /// `Accept-Encoding` header override.
    pub encoding: Option<String>,
    /// POST form params (makes this a `POST` instead of a `GET`).
    pub post_query: Option<Vec<(String, String)>>,
    /// HTTP proxy URL (e.g. `http://host:port`).
    pub proxy: Option<String>,
    /// Whether to apply the extended URL validation (the SSRF guard). Default
    /// `true` (the `Extended` filtering); `None` (the derived default) means
    /// `true`.
    pub filtering: Option<bool>,
}

/// The result of [`fetch`] — mirrors the PHP's `fetch_last_*` globals plus the
/// returned body (`None` when the fetch failed or had no content).
#[derive(Debug, Clone, Default)]
pub struct FetchResult {
    /// The response body, or `None` if the fetch failed / had no content.
    pub body: Option<Vec<u8>>,
    /// Status line / error message. On a received response this is
    /// `"HTTP/1.1 <status> <reason>"` (even for 2xx); on a transport error it
    /// is the error text; on the empty-body case the no-content message.
    pub error: String,
    /// `-1` until a response is received; then the HTTP status code (or `-1`
    /// for a rejected redirect).
    pub error_code: i64,
    /// Final URL after redirects.
    pub effective_url: String,
    /// Resolved IP of `effective_url`'s host (the host itself on failure).
    pub effective_ip: String,
    /// `Last-Modified` response header ("" if absent).
    pub last_modified: String,
    /// `Content-Type` response header ("" if absent).
    pub content_type: String,
}

/// `UrlHelper::fetch($url, $options)` — fetch `$url` over HTTP(S) and return
/// [`FetchResult`]. See the module note above for the faithful-by-default
/// notes.
pub async fn fetch(opts: &FetchOptions) -> FetchResult {
    let mut res = FetchResult {
        error_code: -1,
        ..Default::default()
    };

    let extended = opts.filtering.unwrap_or(true);

    // Normalize the URL: ltrim whitespace, encode spaces (the PHP's
    // `ltrim($url, ' \n')` + `str_replace(' ', '%20', $url)`).
    let url = opts.url.trim_start().replace(' ', "%20");

    // Validate (extended) before fetching.
    let url = match validate_with_reason(&url, extended) {
        (Some(u), _) => u,
        (None, reason) => {
            res.error = format!(
                "Requested URL failed extended validation: {}.",
                reason.unwrap_or("unknown reason")
            );
            return res;
        }
    };

    let scheme = AuthScheme::resolve(opts.auth_type.as_deref());
    let followlocation = opts.followlocation.unwrap_or(true);
    let timeout = opts
        .timeout
        .unwrap_or_else(|| std::time::Duration::from_secs(45));
    let connect_timeout = opts
        .connect_timeout
        .unwrap_or_else(|| std::time::Duration::from_secs(15));
    let max_size = opts.max_size.unwrap_or(16 * 1024 * 1024);
    let useragent = opts.useragent.clone().unwrap_or_else(default_user_agent);

    // Redirect-validation state (shared with the redirect-policy closure).
    type InvalidRedirect = std::sync::Arc<std::sync::Mutex<Option<(String, Option<&'static str>)>>>;
    let invalid_redirect: InvalidRedirect = std::sync::Arc::new(std::sync::Mutex::new(None));

    let redirect_policy = if followlocation {
        reqwest::redirect::Policy::custom({
            let invalid = invalid_redirect.clone();
            move |attempt| {
                let target: String = attempt.url().to_string();
                // Cap the redirect chain (the PHP's `max: 20`).
                if attempt.previous().len() >= 20 {
                    return attempt.stop();
                }
                match validate_with_reason(&target, extended) {
                    (Some(_), _) => attempt.follow(),
                    (None, reason) => {
                        *invalid.lock().unwrap() = Some((target, reason));
                        attempt.stop()
                    }
                }
            }
        })
    } else {
        reqwest::redirect::Policy::none()
    };

    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(connect_timeout)
        .redirect(redirect_policy);
    let check_ssrf = extended && std::env::var("IS_INTEGRATION_TESTING").is_err();
    if check_ssrf && !proxy_configured(opts) {
        builder = builder.dns_resolver(std::sync::Arc::new(SafeDnsResolver::system()));
    }
    if let Some(proxy) = &opts.proxy
        && let Ok(p) = reqwest::Proxy::all(proxy)
    {
        builder = builder.proxy(p);
    }
    let Ok(client) = builder.build() else {
        res.error = "Failed to build HTTP client.".into();
        return res;
    };

    // Send (with the 403 auth retry — the PHP retries once with CURLAUTH_ANY).
    let resp = match send_with_auth(&client, &url, opts, scheme, &useragent).await {
        Ok(r) => {
            let needs_retry = r.status() == reqwest::StatusCode::FORBIDDEN
                && opts
                    .login
                    .as_deref()
                    .map(|l| !l.is_empty())
                    .unwrap_or(false)
                && opts.pass.as_deref().map(|p| !p.is_empty()).unwrap_or(false)
                && scheme != AuthScheme::Any;
            if needs_retry {
                // The PHP sets `auth_type = 'any'` and re-fetches: preemptive
                // basic plus the digest challenge handling — strictly more
                // capable than the first attempt.
                match send_with_auth(&client, &url, opts, AuthScheme::Any, &useragent).await {
                    Ok(r2) => r2,
                    Err(e) => {
                        res.error = error_chain(&e);
                        return res;
                    }
                }
            } else {
                r
            }
        }
        Err(e) => {
            // Transport error (connection failure, DNS, timeout, proxy). The
            // PHP's GuzzleException path leaves error_code at -1.
            res.error = error_chain(&e);
            return res;
        }
    };

    // A redirect was rejected by the policy: the final URL is the invalid
    // target, and the PHP's on_redirect exception path leaves error_code -1.
    if let Some((invalid_target, reason)) = invalid_redirect.lock().unwrap().take() {
        res.error = format!(
            "URL received during redirection failed extended validation: {}.",
            reason.unwrap_or("unknown reason")
        );
        res.effective_url = invalid_target;
        return res;
    }

    let status = resp.status();
    let status_code = status.as_u16() as i64;
    res.error_code = status_code;
    let reason = status.canonical_reason().unwrap_or_default().to_string();
    let proto = match resp.version() {
        reqwest::Version::HTTP_11 => "HTTP/1.1".to_string(),
        reqwest::Version::HTTP_2 => "HTTP/2".to_string(),
        v => format!("{v:?}"),
    };
    res.error = format!("{proto} {status_code} {reason}");
    res.last_modified = resp
        .headers()
        .get("last-modified")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    res.content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    res.effective_url = resp.url().to_string();

    // Content-Length guard (before reading the body).
    if resp.content_length().is_some_and(|cl| cl > max_size) {
        res.error = "Server sent 'Content-Length' exceeding download limit".into();
        return res;
    }

    let bytes = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => {
            res.error = error_chain(&e);
            return res;
        }
    };
    if bytes.len() as u64 > max_size {
        res.error = "Download exceeded size limit".into();
        return res;
    }

    // A 4xx/5xx response: append a snippet of the body (the PHP's Guzzle
    // error message embeds it — e.g. Cloudflare's "Just a moment..." page on
    // a 403, the most useful part of the message) and return without a body
    // (the PHP returns false).
    if status_code >= 400 {
        if let Some(snippet) = body_snippet(&bytes) {
            let status = res.error.clone();
            res.error = format!("{status}: {snippet}");
        }
        return res;
    }

    if bytes.is_empty() {
        res.error = "Successful response, but no content was received.".into();
        return res;
    }

    // Validate the final effective URL (extended) — the PHP's "after
    // redirection" safety check.
    if let (None, reason) = validate_with_reason(&res.effective_url, extended) {
        res.error = format!(
            "URL received after redirection failed extended validation: {}.",
            reason.unwrap_or("unknown reason")
        );
        return res;
    }

    res.effective_ip = resolve_host_ip(&res.effective_url).await;
    res.body = Some(bytes.to_vec());
    res
}

type LookupFn = std::sync::Arc<
    dyn Fn(
            &str,
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<std::net::IpAddr>> + Send>>
        + Send
        + Sync,
>;

/// Custom `reqwest::dns::Resolve` that validates every resolved address before
/// handing the `SocketAddr`s to hyper, preventing DNS rebinding between
/// `validate()` and the TCP connect (initial request and every redirect hop).
struct SafeDnsResolver {
    lookup: LookupFn,
}

impl SafeDnsResolver {
    fn system() -> Self {
        Self {
            lookup: std::sync::Arc::new(|host: &str| {
                let host = host.to_string();
                Box::pin(async move {
                    tokio::net::lookup_host((host.as_str(), 0))
                        .await
                        .map(|addrs| addrs.map(|a| a.ip()).collect())
                        .unwrap_or_default()
                })
            }),
        }
    }

    #[cfg(test)]
    fn with_lookup<F>(f: F) -> Self
    where
        F: Fn(&str) -> Vec<std::net::IpAddr> + Send + Sync + 'static,
    {
        let f = std::sync::Arc::new(f);
        Self {
            lookup: std::sync::Arc::new(move |host: &str| {
                let f = f.clone();
                let host = host.to_string();
                Box::pin(async move { f(&host) })
            }),
        }
    }
}

impl reqwest::dns::Resolve for SafeDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host_raw = name.as_str().to_string();
        let lookup = self.lookup.clone();
        Box::pin(async move {
            let reason = if host_raw.is_empty() {
                Some("no host name in URL")
            } else if host_raw.starts_with(['-', '+']) {
                Some("host name starts with - or +")
            } else {
                None
            };
            if let Some(reason) = reason {
                return Err(Box::new(std::io::Error::other(format!(
                    "URL failed extended validation: {reason}."
                )))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let host_lower = host_raw.to_ascii_lowercase();
            let host = host_lower.trim_matches(|c| c == '[' || c == ']' || c == '.');
            if host.is_empty() || host == "localhost" || host.ends_with(".localhost") {
                return Err(Box::new(std::io::Error::other(
                    "URL failed extended validation: host could not be resolved or resolves to a disallowed IP address.",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let ips = (lookup)(host).await;
            if ips.is_empty() || ips.iter().any(|ip| is_disallowed_ip_addr(*ip, 80)) {
                return Err(Box::new(std::io::Error::other(
                    "URL failed extended validation: host could not be resolved or resolves to a disallowed IP address.",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: Vec<std::net::SocketAddr> = ips
                .into_iter()
                .map(|ip| std::net::SocketAddr::new(ip, 0))
                .collect();
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Whether `reqwest` will route through a proxy (which resolves target host
/// names itself, so `SafeDnsResolver` must not reject a local proxy's address).
fn proxy_configured(opts: &FetchOptions) -> bool {
    if opts.proxy.as_deref().is_some_and(|p| !p.is_empty()) {
        return true;
    }
    [
        "http_proxy",
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
        "ALL_PROXY",
    ]
    .iter()
    .any(|k| std::env::var(k).is_ok_and(|v| !v.is_empty()))
}

/// The `auth_type` option ("basic" (default) | "digest" | "any") resolved to
/// the attempt's auth behavior.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AuthScheme {
    /// Absent or `"basic"` — the preemptive `Authorization: Basic` header.
    Basic,
    /// `"digest"` — no preemptive header; answers a digest 401 challenge.
    Digest,
    /// `"any"` (PHP `CURLAUTH_ANY`) — preemptive basic + digest challenge.
    Any,
    /// An unrecognized value — the PHP's `in_array`/`===` checks match
    /// nothing, so the request goes out unauthenticated.
    Off,
}

impl AuthScheme {
    fn resolve(opt: Option<&str>) -> Self {
        match opt {
            None | Some("basic") => Self::Basic,
            Some("digest") => Self::Digest,
            Some("any") => Self::Any,
            Some(_) => Self::Off,
        }
    }

    /// Send the preemptive `Authorization: Basic` header (basic and any).
    fn preemptive_basic(self) -> bool {
        matches!(self, Self::Basic | Self::Any)
    }

    /// Take part in the one-shot digest challenge round-trip.
    fn digest_capable(self) -> bool {
        matches!(self, Self::Digest | Self::Any)
    }
}

/// Send one attempt of [`fetch`] with the given [`AuthScheme`]. For the
/// digest-capable schemes, a `401` answered with `WWW-Authenticate: Digest`
/// triggers exactly one computed `Authorization: Digest` resend (RFC 2617
/// `qop=auth` and the legacy no-qop form).
async fn send_with_auth(
    client: &reqwest::Client,
    url: &str,
    opts: &FetchOptions,
    scheme: AuthScheme,
    useragent: &str,
) -> Result<reqwest::Response, reqwest::Error> {
    let resp = build_and_send(client, url, opts, scheme, useragent, None).await?;

    if resp.status() == reqwest::StatusCode::UNAUTHORIZED
        && scheme.digest_capable()
        && let (Some(login), Some(pass)) = (&opts.login, &opts.pass)
        && !login.is_empty()
        && !pass.is_empty()
        && let Some(header) = resp
            .headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_digest_challenge)
            .and_then(|ch| {
                // The entity body `auth-int`'s HA2 covers (the same
                // x-www-form-urlencoded string `build_and_send` sends).
                let body = opts.post_query.as_ref().map(|post| {
                    post.iter()
                        .map(|(k, v)| {
                            format!("{}={}", urlencoding::encode(k), urlencoding::encode(v))
                        })
                        .collect::<Vec<_>>()
                        .join("&")
                });
                digest_authorization(
                    url,
                    opts.post_query.is_some(),
                    body.as_deref(),
                    login,
                    pass,
                    &ch,
                )
            })
    {
        return build_and_send(client, url, opts, scheme, useragent, Some(&header)).await;
    }

    Ok(resp)
}

/// Build and send a single request for [`fetch`].
async fn build_and_send(
    client: &reqwest::Client,
    url: &str,
    opts: &FetchOptions,
    scheme: AuthScheme,
    useragent: &str,
    digest_header: Option<&str>,
) -> Result<reqwest::Response, reqwest::Error> {
    let is_post = opts.post_query.is_some();

    let mut req = if is_post {
        client.post(url)
    } else {
        client.get(url)
    };
    req = req.header("User-Agent", useragent);

    // Conditional request (skipped for POST, matching the PHP).
    if let Some(lm) = &opts.last_modified
        && !is_post
    {
        req = req.header("If-Modified-Since", lm);
    }
    if let Some(etag) = &opts.etag
        && !is_post
    {
        req = req.header("If-None-Match", etag);
    }
    if let Some(acc) = &opts.http_accept {
        req = req.header("Accept", acc);
    }
    if let Some(enc) = &opts.encoding {
        req = req.header("Accept-Encoding", enc);
    }
    if let Some(ref_) = &opts.http_referrer {
        req = req.header("Referer", ref_);
    }

    if let Some(digest) = digest_header {
        req = req.header(reqwest::header::AUTHORIZATION, digest);
    } else if scheme.preemptive_basic()
        && let (Some(login), Some(pass)) = (&opts.login, &opts.pass)
        && !login.is_empty()
        && !pass.is_empty()
    {
        req = req.basic_auth(login, Some(pass));
    }

    // reqwest 0.13 dropped `RequestBuilder::form`; the same
    // x-www-form-urlencoded body, built by hand.
    if let Some(post) = &opts.post_query {
        let body = post
            .iter()
            .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        req = req
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(body);
    }

    req.send().await
}

/// The parameters of a `WWW-Authenticate: Digest …` challenge.
struct DigestChallenge {
    realm: String,
    nonce: String,
    opaque: Option<String>,
    /// The `qop` value list (e.g. `"auth"` / `"auth, auth-int"`); `None` =
    /// the legacy (RFC 2069) form without `qop`.
    qop: Option<String>,
}

/// Parse a `WWW-Authenticate: Digest realm="…", nonce="…", …` header (quoted
/// and bare values alike). `None` for a non-Digest scheme or a challenge
/// without `realm`/`nonce`.
fn parse_digest_challenge(header: &str) -> Option<DigestChallenge> {
    let header = header.trim();
    let rest = header
        .strip_prefix("Digest")
        .or_else(|| header.strip_prefix("digest"))?
        .trim();
    let re = regex::Regex::new(r#"([a-zA-Z]+)=(?:"([^"]*)"|(\S+))"#).ok()?;
    let mut realm = None;
    let mut nonce = None;
    let mut opaque = None;
    let mut qop = None;
    for caps in re.captures_iter(rest) {
        let value = caps.get(2).or(caps.get(3))?.as_str().to_string();
        match caps.get(1).unwrap().as_str() {
            "realm" => realm = Some(value),
            "nonce" => nonce = Some(value),
            "opaque" => opaque = Some(value),
            "qop" => qop = Some(value),
            _ => {}
        }
    }
    Some(DigestChallenge {
        realm: realm?,
        nonce: nonce?,
        opaque,
        qop,
    })
}

/// The request-target (path + query, rooted at `/`) of an absolute URL — the
/// digest `uri=` parameter and the server's `H(A2)` both use it.
fn request_uri(url: &str) -> String {
    let after = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let idx = after.find(['/', '?', '#']).unwrap_or(after.len());
    let uri = &after[idx..];
    if uri.is_empty() {
        "/".to_string()
    } else {
        uri.to_string()
    }
}

/// Build the `Authorization: Digest …` header answering a challenge (RFC 2617
/// `qop=auth`, or the legacy no-qop form when the challenge offers none).
fn digest_authorization(
    url: &str,
    is_post: bool,
    post_body: Option<&str>,
    login: &str,
    pass: &str,
    ch: &DigestChallenge,
) -> Option<String> {
    let method = if is_post { "POST" } else { "GET" };
    let uri = request_uri(url);

    let ha1 = crate::util::md5_hex(format!("{}:{}:{}", login, ch.realm, pass));

    let (qop, nc, cnonce) = match ch.qop.as_deref() {
        None => (None, None, None),
        Some(q) if q.split(',').any(|x| x.trim() == "auth") => (
            Some("auth".to_string()),
            Some("00000001".to_string()),
            Some(crate::util::random_hex(8)),
        ),
        // RFC 2617 integrity variant: HA2 covers the entity body.
        Some(q) if q.split(',').any(|x| x.trim() == "auth-int") => (
            Some("auth-int".to_string()),
            Some("00000001".to_string()),
            Some(crate::util::random_hex(8)),
        ),
        Some(_) => return None,
    };

    // `auth-int`: HA2 = H(Method:H(uri:H(entity-body))) (RFC 2617 §3.3.3).
    let ha2 = match qop.as_deref() {
        Some("auth-int") => {
            let body = post_body.unwrap_or("");
            crate::util::md5_hex(format!("{method}:{uri}:{}", crate::util::md5_hex(body)))
        }
        _ => crate::util::md5_hex(format!("{method}:{uri}")),
    };

    let response = match (&qop, &nc, &cnonce) {
        (Some(q), Some(nc), Some(cn)) => {
            crate::util::md5_hex(format!("{ha1}:{}:{nc}:{cn}:{q}:{ha2}", ch.nonce))
        }
        _ => crate::util::md5_hex(format!("{ha1}:{}:{ha2}", ch.nonce)),
    };

    let mut header = format!(
        "Digest username=\"{}\", realm=\"{}\", nonce=\"{}\", uri=\"{}\", response=\"{}\"",
        login, ch.realm, ch.nonce, uri, response
    );
    if let (Some(q), Some(nc), Some(cn)) = (qop, nc, cnonce) {
        header.push_str(&format!(", qop={q}, nc={nc}, cnonce=\"{cn}\""));
    }
    if let Some(op) = &ch.opaque {
        header.push_str(&format!(", opaque=\"{op}\""));
    }
    Some(header)
}

/// Resolve the IP of a URL's host (the PHP's `gethostbyname` equivalent). An
/// IP-literal host is returned as-is; otherwise the first resolved address is
/// used, falling back to the host on failure. Runs the blocking lookup off the
/// async runtime.
async fn resolve_host_ip(url: &str) -> String {
    let parsed = match parse_url(url) {
        Some(p) => p,
        None => return String::new(),
    };
    let host = parsed.host.to_string();
    if host.is_empty() {
        return String::new();
    }
    let port: u16 = if parsed.scheme == "https" { 443 } else { 80 };

    tokio::task::spawn_blocking(move || {
        if host.parse::<std::net::Ipv4Addr>().is_ok() || host.parse::<std::net::Ipv6Addr>().is_ok()
        {
            return host;
        }
        (host.as_str(), port)
            .to_socket_addrs()
            .ok()
            .and_then(|mut it| it.next())
            .map(|a| a.ip().to_string())
            .unwrap_or(host)
    })
    .await
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// IPv4-mapped IPv6 (`::ffff:a.b.c.d`) must be unwrapped to plain IPv4
    /// before the range checks (PHP `inet_pton`/`inet_ntop` + `substr`).
    #[test]
    fn mapped_ipv4_unwrap() {
        let check = |url: &str| has_disallowed_ip(parse_url(url).as_ref().unwrap(), false);
        // Mapped PUBLIC → allowed (was the bug: 0000::/8 "zero bytes" rule).
        assert!(!check("http://[::ffff:8.8.8.8]/feed"));
        // Mapped loopback → rejected on any port.
        assert!(check("http://[::ffff:127.0.0.1]:8080/feed"));
        // Mapped RFC1918 → rejected on a non-standard port.
        assert!(check("http://[::ffff:192.168.1.1]:8080/feed"));
        // Plain forms unchanged.
        assert!(!check("http://8.8.8.8/feed"));
        assert!(check("http://192.168.1.1:8080/feed"));
        // Plain IPv6 unchanged.
        assert!(!check("http://[2001:db8::1]/feed"));
        assert!(check("http://[fe80::1]/feed"));
        assert!(check("http://[::1]/feed"));
    }

    #[test]
    fn canonicalize_ipv4_literal_cases() {
        assert_eq!(
            canonicalize_ipv4_literal("0177.0.0.1").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(
            canonicalize_ipv4_literal("0x7f.0.0.1").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(
            canonicalize_ipv4_literal("127.0x.0X.1").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(canonicalize_ipv4_literal("0x").as_deref(), Some("0.0.0.0"));
        assert_eq!(
            canonicalize_ipv4_literal("127.0.0.1").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(canonicalize_ipv4_literal("0xgg.0.0.1"), None);
        assert_eq!(canonicalize_ipv4_literal("1.2.3.4.5"), None);
    }

    #[test]
    fn disallowed_ip_detects_localhost_subdomains() {
        let check = |url: &str| has_disallowed_ip(parse_url(url).as_ref().unwrap(), false);
        assert!(check("http://foo.localhost/"));
        assert!(check("https://a.b.LOCALHOST.:443/"));
        assert!(!check("http://mylocalhost/"));
        assert!(!check("http://localhost.example.com/"));
    }

    #[test]
    fn disallowed_ip_blocks_cloud_metadata_outside_link_local() {
        let check = |url: &str| has_disallowed_ip(parse_url(url).as_ref().unwrap(), false);
        assert!(check("http://100.100.100.200/latest/meta-data/"));
        assert!(check("http://[fd00:ec2::254]/latest/meta-data/"));
        assert!(check("http://[fd00:0ec2:0:0:0:0:0:0254]/"));
        assert!(check("http://[fd00:c1::a9fe:a9fe]/opc/v1/instance/"));
        assert!(check("http://[fd20:ce::254]/computeMetadata/v1/"));
        assert!(check("http://[fd00:42::42]/conf"));

        // surrounding ranges are in legitimate use (e.g. by VPNs)
        assert!(!check("http://100.100.100.201/"));
        assert!(!check("http://[fd00:ec2::253]/"));
    }

    #[test]
    fn disallowed_ip_checks_ipv4_embedded_in_ipv6() {
        let check = |url: &str| has_disallowed_ip(parse_url(url).as_ref().unwrap(), false);
        // NAT64
        assert!(check("http://[64:ff9b::169.254.169.254]/"));
        assert!(check("http://[64:ff9b::7f00:1]/"));
        assert!(check("http://[64:ff9b::6464:64c8]/"));
        // 6to4
        assert!(check("http://[2002:7f00:1::]/"));
        assert!(check("http://[2002:a9fe:a9fe::1]/"));

        // embedded private addresses get the same treatment as plain ones
        assert!(!check("http://[64:ff9b::10.0.0.1]/"));
        assert!(check("http://[64:ff9b::10.0.0.1]:8080/"));

        // IPv6-only hosts reach public IPv4 addresses via NAT64
        assert!(!check("http://[64:ff9b::8.8.8.8]/"));
        assert!(!check("http://[2002:808:808::1]/"));
        assert!(!check("http://[2606:4700::1111]/"));
    }

    #[test]
    fn disallowed_ip_rejects_ipv4_compatible_ipv6() {
        let check = |url: &str| has_disallowed_ip(parse_url(url).as_ref().unwrap(), false);
        // deprecated, so refused regardless of the embedded address
        for ip in [
            "::127.0.0.1",
            "::7f00:1",
            "::10.0.0.1",
            "::8.8.8.8",
            "::808:808",
        ] {
            assert!(check(&format!("http://[{ip}]/")), "{ip}");
        }
    }

    #[tokio::test]
    async fn safe_dns_resolver_pins_and_refuses() {
        use reqwest::dns::{Name, Resolve};
        use std::net::IpAddr;
        use std::str::FromStr;

        let resolver = SafeDnsResolver::with_lookup(|host| match host {
            "a.test" => vec!["93.184.216.34".parse().unwrap()],
            "b.test" => vec![
                "1.1.1.1".parse().unwrap(),
                "2606:4700::1111".parse().unwrap(),
            ],
            "mixed.test" => vec!["8.8.8.8".parse().unwrap(), "127.0.0.1".parse().unwrap()],
            "meta.test" => vec!["169.254.169.254".parse().unwrap()],
            "-a.test" | "+a.test" => vec!["93.184.216.34".parse().unwrap()],
            _ => vec![],
        });

        // Allowed hosts (including trailing dot and dual-stack).
        let ips_a: Vec<IpAddr> = resolver
            .resolve(Name::from_str("a.test").unwrap())
            .await
            .unwrap()
            .map(|a| a.ip())
            .collect();
        assert_eq!(ips_a, vec!["93.184.216.34".parse::<IpAddr>().unwrap()]);

        let ips_dot: Vec<IpAddr> = resolver
            .resolve(Name::from_str("a.test.").unwrap())
            .await
            .unwrap()
            .map(|a| a.ip())
            .collect();
        assert_eq!(ips_dot, vec!["93.184.216.34".parse::<IpAddr>().unwrap()]);

        let ips_b: Vec<IpAddr> = resolver
            .resolve(Name::from_str("b.test").unwrap())
            .await
            .unwrap()
            .map(|a| a.ip())
            .collect();
        assert_eq!(
            ips_b,
            vec![
                "1.1.1.1".parse::<IpAddr>().unwrap(),
                "2606:4700::1111".parse::<IpAddr>().unwrap(),
            ]
        );

        // Refused targets: mixed public+loopback, metadata, *.localhost,
        // unresolvable, and leading -/+.
        const DISALLOWED_HOST: &str = "URL failed extended validation: host could not be resolved or resolves to a disallowed IP address.";
        for host in ["mixed.test", "meta.test", "x.localhost", "missing.test"] {
            let err = resolver
                .resolve(Name::from_str(host).unwrap())
                .await
                .err()
                .unwrap_or_else(|| panic!("expected refusal for {host}"));
            assert_eq!(err.to_string(), DISALLOWED_HOST, "{host}");
        }
        for host in ["-a.test", "+a.test"] {
            let err = resolver
                .resolve(Name::from_str(host).unwrap())
                .await
                .err()
                .unwrap_or_else(|| panic!("expected refusal for {host}"));
            assert_eq!(
                err.to_string(),
                "URL failed extended validation: host name starts with - or +.",
                "{host}"
            );
        }
    }

    #[tokio::test]
    async fn safe_dns_resolver_blocks_rebinding_on_second_lookup() {
        use reqwest::dns::{Name, Resolve};
        use std::str::FromStr;

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_cl = calls.clone();
        let resolver = SafeDnsResolver::with_lookup(move |_| {
            if calls_cl.fetch_add(1, Ordering::SeqCst) == 0 {
                vec!["93.184.216.34".parse().unwrap()]
            } else {
                vec!["127.0.0.1".parse().unwrap()]
            }
        });

        assert!(
            resolver
                .resolve(Name::from_str("rebind.test").unwrap())
                .await
                .is_ok()
        );
        let err = resolver
            .resolve(Name::from_str("rebind.test").unwrap())
            .await
            .err()
            .expect("second lookup to loopback must be refused");
        assert_eq!(
            err.to_string(),
            "URL failed extended validation: host could not be resolved or resolves to a disallowed IP address."
        );
    }

    #[test]
    fn check_connected_address_cases() {
        for ip in [
            "127.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "169.254.169.254",
            "fe80::1",
        ] {
            let addr: std::net::IpAddr = ip.parse().unwrap();
            assert!(is_disallowed_ip_addr(addr, 80), "{ip}");
        }
        assert!(!is_disallowed_ip_addr("1.1.1.1".parse().unwrap(), 443));
        assert!(!is_disallowed_ip_addr("10.0.0.1".parse().unwrap(), 80));
        assert!(is_disallowed_ip_addr("10.0.0.1".parse().unwrap(), 8080));
    }

    #[test]
    fn user_agent_override() {
        // `TTRSS_HTTP_USER_AGENT` surface (gap-scan §F): unset/blank → the
        // PHP default; set → verbatim.
        let default = format!("Tiny Tiny RSS/{VERSION} (https://github.com/tt-rss/tt-rss)");
        assert_eq!(ua_for(None), default);
        assert_eq!(ua_for(Some("")), default);
        assert_eq!(ua_for(Some("   ")), default);
        assert_eq!(
            ua_for(Some("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")),
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64)"
        );
    }

    #[test]
    fn rewrite_relative_path() {
        assert_eq!(
            rewrite_relative("https://example.com/base/", "relative/path").as_deref(),
            Some("https://example.com/base/relative/path")
        );
        assert_eq!(
            rewrite_relative("https://cdn.example.com/", "images/photo.jpg").as_deref(),
            Some("https://cdn.example.com/images/photo.jpg")
        );
        assert_eq!(
            rewrite_relative("https://cdn.example.com/", "relative/audio.mp3").as_deref(),
            Some("https://cdn.example.com/relative/audio.mp3")
        );
    }

    #[test]
    fn rewrite_relative_without_path() {
        // the path of the base URL is kept (RFC 3986 section 5.2.2), its query
        // only if there is no other one
        let base = "https://example.com/blog/post.html?lang=en#top";
        assert_eq!(
            rewrite_relative(base, "#fn:1").as_deref(),
            Some("https://example.com/blog/post.html?lang=en#fn:1")
        );
        assert_eq!(
            rewrite_relative(base, "?page=2").as_deref(),
            Some("https://example.com/blog/post.html?page=2")
        );
        assert_eq!(
            rewrite_relative(base, "?page=2#end").as_deref(),
            Some("https://example.com/blog/post.html?page=2#end")
        );
        assert_eq!(
            rewrite_relative("https://example.com:8080/blog/", "#fn:1").as_deref(),
            Some("https://example.com:8080/blog/#fn:1")
        );
        assert_eq!(
            rewrite_relative("https://example.com", "#fn:1").as_deref(),
            Some("https://example.com#fn:1")
        );
    }

    #[test]
    fn rewrite_relative_absolute_passthrough() {
        assert_eq!(
            rewrite_relative("https://example.com/", "https://other.com/x").as_deref(),
            Some("https://other.com/x")
        );
    }

    #[test]
    fn php_dirname_cases() {
        assert_eq!(php_dirname("/base"), "");
        assert_eq!(php_dirname("/base/dir"), "/base");
        assert_eq!(php_dirname("base"), ".");
        assert_eq!(php_dirname("/"), "/");
        assert_eq!(php_dirname(""), "");
    }

    // -- M6c.1 fetch tests -------------------------------------------------
    //
    // The fetch target URLs are non-loopback public IPs (8.8.8.8, 1.1.1.1), so
    // they pass the extended-URL validation gate without any DNS lookup and are
    // never actually contacted: reqwest routes them through a local `MockProxy`
    // (a loopback HTTP server standing in for the network). This mirrors the
    // PHP's `UrlHelperTest` mock-handler approach without needing a test double
    // wired into reqwest.

    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// A canned HTTP response served by [`MockProxy`].
    #[derive(Clone)]
    struct Canned {
        status: u16,
        reason: &'static str,
        headers: Vec<(&'static str, String)>,
        body: Vec<u8>,
    }

    /// A minimal mock HTTP server used as a proxy (see the note above). It
    /// serves canned responses in order, repeating the last when exhausted.
    struct MockProxy {
        port: u16,
        /// The raw request bytes, one entry per connection (in order).
        requests: Arc<Mutex<Vec<Vec<u8>>>>,
        _thread: std::thread::JoinHandle<()>,
    }

    impl MockProxy {
        fn new(responses: Vec<Canned>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let responses = Arc::new(Mutex::new(responses));
            let count = Arc::new(AtomicUsize::new(0));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let r = responses.clone();
            let c = count.clone();
            let reqs = requests.clone();
            let thread = std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(mut stream) = stream else { continue };
                    // Read the request (its contents are irrelevant).
                    let mut data: Vec<u8> = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                data.extend_from_slice(&buf[..n]);
                                if data.windows(4).any(|w| w == b"\r\n\r\n") || data.len() > 65536 {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    reqs.lock().unwrap().push(data);
                    let idx = c.fetch_add(1, Ordering::Relaxed);
                    let resp = {
                        let resps = r.lock().unwrap();
                        resps[idx.min(resps.len().saturating_sub(1))].clone()
                    };
                    let mut have_cl = false;
                    let mut s = format!("HTTP/1.1 {} {}\r\n", resp.status, resp.reason);
                    for (k, v) in &resp.headers {
                        s.push_str(&format!("{k}: {v}\r\n"));
                        if k.eq_ignore_ascii_case("content-length") {
                            have_cl = true;
                        }
                    }
                    if !have_cl {
                        s.push_str(&format!("Content-Length: {}\r\n", resp.body.len()));
                    }
                    s.push_str("Connection: close\r\n\r\n");
                    let mut out = s.into_bytes();
                    out.extend_from_slice(&resp.body);
                    let _ = stream.write_all(&out);
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
            });
            Self {
                port,
                requests,
                _thread: thread,
            }
        }

        fn proxy(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        /// The i-th recorded raw request, as lossy text ("" if absent).
        fn request(&self, i: usize) -> String {
            self.requests
                .lock()
                .unwrap()
                .get(i)
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default()
        }
    }

    fn target() -> String {
        "http://8.8.8.8/feed".into()
    }

    fn opts(url: &str, proxy: String) -> FetchOptions {
        FetchOptions {
            url: url.into(),
            proxy: Some(proxy),
            followlocation: Some(false),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn fetch_returns_200_body() {
        let mock = MockProxy::new(vec![Canned {
            status: 200,
            reason: "OK",
            headers: vec![],
            body: b"the feed body".to_vec(),
        }]);
        let res = fetch(&opts(&target(), mock.proxy())).await;
        assert_eq!(res.body.as_deref(), Some(b"the feed body".as_slice()));
        assert_eq!(res.error_code, 200);
        assert_eq!(res.error, "HTTP/1.1 200 OK");
        assert_eq!(res.effective_url, "http://8.8.8.8/feed");
        assert_eq!(res.effective_ip, "8.8.8.8");
    }

    #[tokio::test]
    async fn fetch_empty_body_is_error() {
        let mock = MockProxy::new(vec![Canned {
            status: 200,
            reason: "OK",
            headers: vec![],
            body: Vec::new(),
        }]);
        let res = fetch(&opts(&target(), mock.proxy())).await;
        assert_eq!(res.body, None);
        assert_eq!(
            res.error,
            "Successful response, but no content was received."
        );
        assert_eq!(res.error_code, 200);
    }

    #[tokio::test]
    async fn fetch_403_retries_with_any_auth() {
        let mock = MockProxy::new(vec![
            Canned {
                status: 403,
                reason: "Forbidden",
                headers: vec![],
                body: Vec::new(),
            },
            Canned {
                status: 200,
                reason: "OK",
                headers: vec![],
                body: b"Retried OK".to_vec(),
            },
        ]);
        let mut o = opts(&target(), mock.proxy());
        o.login = Some("user".into());
        o.pass = Some("pass".into());
        o.auth_type = Some("basic".into());
        let res = fetch(&o).await;
        assert_eq!(res.body.as_deref(), Some(b"Retried OK".as_slice()));
        assert_eq!(res.error_code, 200);
    }

    #[tokio::test]
    async fn fetch_403_without_auth_does_not_retry() {
        let mock = MockProxy::new(vec![Canned {
            status: 403,
            reason: "Forbidden",
            headers: vec![],
            body: Vec::new(),
        }]);
        let res = fetch(&opts(&target(), mock.proxy())).await;
        assert_eq!(res.body, None);
        assert_eq!(res.error_code, 403);
    }

    /// 4xx/5xx: the error string includes a snippet of the response body.
    #[tokio::test]
    async fn fetch_404_message_includes_body_snippet() {
        let mock = MockProxy::new(vec![Canned {
            status: 404,
            reason: "Not Found",
            headers: vec![],
            body: vec![b'x'; 100_001],
        }]);
        let res = fetch(&opts(&target(), mock.proxy())).await;
        assert_eq!(res.body, None);
        assert_eq!(
            res.error,
            format!(
                "HTTP/1.1 404 Not Found: {} (truncated...)",
                "x".repeat(100_000)
            )
        );
    }

    /// An empty 4xx body: no snippet appended.
    #[tokio::test]
    async fn fetch_404_empty_body_no_snippet() {
        let mock = MockProxy::new(vec![Canned {
            status: 404,
            reason: "Not Found",
            headers: vec![],
            body: Vec::new(),
        }]);
        let res = fetch(&opts(&target(), mock.proxy())).await;
        assert_eq!(res.error, "HTTP/1.1 404 Not Found");
    }

    #[tokio::test]
    async fn fetch_502_message_includes_body() {
        let mock = MockProxy::new(vec![Canned {
            status: 502,
            reason: "Bad Gateway",
            headers: vec![],
            body: b"<html>gateway timeout</html>".to_vec(),
        }]);
        let res = fetch(&opts(&target(), mock.proxy())).await;
        assert_eq!(
            res.error,
            "HTTP/1.1 502 Bad Gateway: <html>gateway timeout</html>"
        );
    }

    #[test]
    fn body_snippet_truncates_at_100k() {
        let body = vec![b'a'; 100_001];
        assert_eq!(
            body_snippet(&body).as_deref(),
            Some(("a".repeat(100_000) + " (truncated...)").as_str())
        );
        let short = b"small body";
        assert_eq!(body_snippet(short).as_deref(), Some("small body"));
        assert_eq!(body_snippet(b"   "), None);
        assert_eq!(body_snippet(b""), None);
        // Invalid UTF-8 becomes U+FFFD, not a panic.
        assert!(body_snippet(b"\xff\xfe").unwrap().contains('\u{FFFD}'));
    }

    /// A transport failure through a closed proxy port: the cause
    /// (`Connection refused`) must surface in the message, not just the
    /// top-level wrapper.
    #[tokio::test]
    async fn fetch_transport_error_includes_cause() {
        let res = fetch(&opts(&target(), "http://127.0.0.1:1".into())).await;
        assert_eq!(res.error_code, -1);
        assert!(
            res.error.starts_with("error sending request"),
            "error: {}",
            res.error
        );
        assert!(
            res.error.contains("Connection refused"),
            "error: {}",
            res.error
        );
    }

    #[derive(Debug)]
    struct LeafError(String);
    impl std::fmt::Display for LeafError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.0)
        }
    }
    impl std::error::Error for LeafError {}

    #[derive(Debug)]
    struct MidPlain {
        leaf: LeafError,
    }
    impl std::fmt::Display for MidPlain {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("mid failure")
        }
    }
    impl std::error::Error for MidPlain {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.leaf)
        }
    }

    #[derive(Debug)]
    struct MidRepeat {
        leaf: LeafError,
    }
    impl std::fmt::Display for MidRepeat {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "prefix: {}", self.leaf)
        }
    }
    impl std::error::Error for MidRepeat {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.leaf)
        }
    }

    #[test]
    fn error_chain_walks_sources_and_skips_repeats() {
        // A level that doesn't restate the inner message: both appear.
        let plain = MidPlain {
            leaf: LeafError("leaf detail".into()),
        };
        assert_eq!(error_chain(&plain), "mid failure: leaf detail");
        // A level whose text already ends the message is not repeated.
        let repeat = MidRepeat {
            leaf: LeafError("leaf detail".into()),
        };
        assert_eq!(error_chain(&repeat), "prefix: leaf detail");
    }

    /// A `401 + WWW-Authenticate: Digest` challenge with `auth_type = "digest"`
    ///: the first request carries no auth header; the resend carries the
    /// computed `Authorization: Digest` (verified against an independent MD5).
    #[tokio::test]
    async fn fetch_digest_challenge_round_trip() {
        let mock = MockProxy::new(vec![
            Canned {
                status: 401,
                reason: "Unauthorized",
                headers: vec![(
                    "WWW-Authenticate",
                    "Digest realm=\"ttrss\", nonce=\"abc123\", qop=\"auth\"".into(),
                )],
                body: Vec::new(),
            },
            Canned {
                status: 200,
                reason: "OK",
                headers: vec![],
                body: b"digest ok".to_vec(),
            },
        ]);
        let mut o = opts(&target(), mock.proxy());
        o.login = Some("user".into());
        o.pass = Some("pass".into());
        o.auth_type = Some("digest".into());
        let res = fetch(&o).await;
        assert_eq!(res.body.as_deref(), Some(b"digest ok".as_slice()));
        assert_eq!(res.error_code, 200);

        // First attempt: unauthenticated (digest is challenge-driven).
        assert!(
            !mock
                .request(0)
                .to_ascii_lowercase()
                .contains("authorization:")
        );
        // Resend: the computed digest header.
        // reqwest writes header names lowercase on the wire.
        let req1 = mock.request(1);
        let auth = req1
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("authorization: "))
            .unwrap();
        let header = auth.split_once(": ").unwrap().1;
        assert!(
            header.starts_with(
                "Digest username=\"user\", realm=\"ttrss\", nonce=\"abc123\", uri=\"/feed\", "
            ),
            "header: {header}"
        );
        let field = |name: &str| -> String {
            let quoted = matches!(name, "response" | "cnonce");
            let marker = if quoted {
                format!("{name}=\"")
            } else {
                format!("{name}=")
            };
            let Some(i) = header.find(&marker) else {
                panic!("missing {name} in: {header}")
            };
            let rest = &header[i + marker.len()..];
            if quoted {
                rest.split('"').next().unwrap().to_string()
            } else {
                rest.split(',').next().unwrap().trim().to_string()
            }
        };
        let response = field("response");
        let cnonce = field("cnonce");
        assert_eq!(field("qop"), "auth");
        assert_eq!(field("nc"), "00000001");
        let ha1 = crate::util::md5_hex("user:ttrss:pass");
        let ha2 = crate::util::md5_hex("GET:/feed");
        let expected = crate::util::md5_hex(format!("{ha1}:abc123:00000001:{cnonce}:auth:{ha2}"));
        assert_eq!(response, expected);
    }

    /// `qop="auth-int"` (integrity variant): HA2 covers the entity body —
    /// a POST form's HA2 is `H(POST:uri:H(body))`.
    #[tokio::test]
    async fn fetch_digest_auth_int_round_trip() {
        let mock = MockProxy::new(vec![
            Canned {
                status: 401,
                reason: "Unauthorized",
                headers: vec![(
                    "WWW-Authenticate",
                    "Digest realm=\"ttrss\", nonce=\"abc123\", qop=\"auth-int\"".into(),
                )],
                body: Vec::new(),
            },
            Canned {
                status: 200,
                reason: "OK",
                headers: vec![],
                body: b"auth-int ok".to_vec(),
            },
        ]);
        let mut o = opts(&target(), mock.proxy());
        o.login = Some("user".into());
        o.pass = Some("pass".into());
        o.auth_type = Some("digest".into());
        o.post_query = Some(vec![("a".to_string(), "b c".to_string())]);
        let res = fetch(&o).await;
        assert_eq!(res.body.as_deref(), Some(b"auth-int ok".as_slice()));
        assert_eq!(res.error_code, 200);

        let req1 = mock.request(1);
        let auth = req1
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("authorization: "))
            .unwrap();
        let header = auth.split_once(": ").unwrap().1;
        let field = |name: &str| -> String {
            let quoted = matches!(name, "response" | "cnonce");
            let marker = if quoted {
                format!("{name}=\"")
            } else {
                format!("{name}=")
            };
            let Some(i) = header.find(&marker) else {
                panic!("missing {name} in: {header}")
            };
            let rest = &header[i + marker.len()..];
            if quoted {
                rest.split('"').next().unwrap().to_string()
            } else {
                rest.split(',').next().unwrap().trim().to_string()
            }
        };
        let response = field("response");
        let cnonce = field("cnonce");
        assert_eq!(field("qop"), "auth-int");
        let ha1 = crate::util::md5_hex("user:ttrss:pass");
        // The entity body is the x-www-form-urlencoded form string.
        let ha2 = crate::util::md5_hex(format!("POST:/feed:{}", crate::util::md5_hex("a=b%20c")));
        let expected =
            crate::util::md5_hex(format!("{ha1}:abc123:00000001:{cnonce}:auth-int:{ha2}"));
        assert_eq!(response, expected);
    }

    /// `auth_type = "basic"` + 403: the retry runs as "any" (preemptive basic)
    /// and its digest challenge round-trip completes the login.
    #[tokio::test]
    async fn fetch_403_retry_any_answers_digest_challenge() {
        let mock = MockProxy::new(vec![
            Canned {
                status: 403,
                reason: "Forbidden",
                headers: vec![],
                body: Vec::new(),
            },
            Canned {
                status: 401,
                reason: "Unauthorized",
                headers: vec![(
                    "WWW-Authenticate",
                    "Digest realm=\"ttrss\", nonce=\"n2\"".into(),
                )],
                body: Vec::new(),
            },
            Canned {
                status: 200,
                reason: "OK",
                headers: vec![],
                body: b"any ok".to_vec(),
            },
        ]);
        let mut o = opts(&target(), mock.proxy());
        o.login = Some("user".into());
        o.pass = Some("pass".into());
        o.auth_type = Some("basic".into());
        let res = fetch(&o).await;
        assert_eq!(res.body.as_deref(), Some(b"any ok".as_slice()));
        assert_eq!(res.error_code, 200);

        let b64 =
            base64::engine::Engine::encode(&base64::engine::general_purpose::STANDARD, "user:pass");
        // reqwest writes header names lowercase on the wire.
        // Attempt 1 (basic) and the "any" retry both send preemptive basic.
        assert!(
            mock.request(0)
                .contains(&format!("authorization: Basic {b64}"))
        );
        assert!(
            mock.request(1)
                .contains(&format!("authorization: Basic {b64}"))
        );
        // The retry's challenge round-trip answers with legacy (no-qop) digest.
        let req2 = mock.request(2);
        let auth = req2
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("authorization: "))
            .unwrap();
        assert!(auth.contains("Digest username=\"user\""));
        let ha1 = crate::util::md5_hex("user:ttrss:pass");
        let ha2 = crate::util::md5_hex("GET:/feed");
        let expected = crate::util::md5_hex(format!("{ha1}:n2:{ha2}"));
        assert!(auth.contains(&format!("response=\"{expected}\"")));
        assert!(!auth.contains("qop="));
    }

    /// `auth_type = "basic"` does NOT answer a digest challenge (PHP: only
    /// `CURLAUTH_ANY`/digest do) — the 401 is returned as-is.
    #[tokio::test]
    async fn fetch_basic_scheme_ignores_digest_challenge() {
        let mock = MockProxy::new(vec![Canned {
            status: 401,
            reason: "Unauthorized",
            headers: vec![(
                "WWW-Authenticate",
                "Digest realm=\"ttrss\", nonce=\"abc123\", qop=\"auth\"".into(),
            )],
            body: Vec::new(),
        }]);
        let mut o = opts(&target(), mock.proxy());
        o.login = Some("user".into());
        o.pass = Some("pass".into());
        o.auth_type = Some("basic".into());
        let res = fetch(&o).await;
        assert_eq!(res.body, None);
        assert_eq!(res.error_code, 401);
        assert_eq!(
            mock.requests.lock().unwrap().len(),
            1,
            "no challenge resend"
        );
    }

    #[tokio::test]
    async fn fetch_redirect_to_loopback_rejected() {
        let mock = MockProxy::new(vec![Canned {
            status: 301,
            reason: "Moved Permanently",
            headers: vec![("Location", "http://127.0.0.1".into())],
            body: Vec::new(),
        }]);
        let mut o = opts(&target(), mock.proxy());
        o.followlocation = Some(true);
        let res = fetch(&o).await;
        assert_eq!(res.body, None);
        // reqwest normalizes the host-only Location to add a trailing slash
        // (the PHP records the raw Location header), so match by prefix.
        assert!(
            res.effective_url.starts_with("http://127.0.0.1"),
            "effective_url: {}",
            res.effective_url
        );
        assert!(
            res.error.contains(
                "failed extended validation: host could not be resolved or resolves to a disallowed IP address."
            ),
            "error: {}",
            res.error
        );
    }

    #[test]
    fn test_validate_sets_error() {
        for (url, expected) in [
            ("http:///example.com", "malformed URL"),
            ("http://ex ample.com", "malformed URL"),
            ("not a url", "no host name in URL"),
            ("ftp://example.com/feed", "scheme is not http or https"),
            ("https://example.com:8080/feed", "port is not 80 or 443"),
            (
                "https://127.0.0.1/feed",
                "host could not be resolved or resolves to a disallowed IP address",
            ),
            (
                "https://does-not-resolve.invalid/feed",
                "host could not be resolved or resolves to a disallowed IP address",
            ),
        ] {
            let (out, reason) = validate_with_reason(url, true);
            assert_eq!(out, None, "{url}");
            assert_eq!(reason, Some(expected), "{url}");
        }
        let (out, reason) = validate_with_reason("https://example.com", true);
        assert_eq!(out.as_deref(), Some("https://example.com"));
        assert_eq!(reason, None);
    }

    #[tokio::test]
    async fn test_fetch_reports_why_validation_failed() {
        let o = FetchOptions {
            url: "https://example.com:8080/feed".into(),
            ..Default::default()
        };
        let res = fetch(&o).await;
        assert_eq!(res.body, None);
        assert_eq!(
            res.error,
            "Requested URL failed extended validation: port is not 80 or 443."
        );

        let o = FetchOptions {
            url: "ftp://example.com/feed".into(),
            ..Default::default()
        };
        let res = fetch(&o).await;
        assert_eq!(res.body, None);
        assert_eq!(
            res.error,
            "Requested URL failed extended validation: scheme is not http or https."
        );
    }

    #[tokio::test]
    async fn fetch_follows_valid_redirect() {
        let mock = MockProxy::new(vec![
            Canned {
                status: 301,
                reason: "Moved Permanently",
                headers: vec![("Location", "http://1.1.1.1/final".into())],
                body: Vec::new(),
            },
            Canned {
                status: 200,
                reason: "OK",
                headers: vec![],
                body: b"final body".to_vec(),
            },
        ]);
        let mut o = opts(&target(), mock.proxy());
        o.followlocation = Some(true);
        let res = fetch(&o).await;
        assert_eq!(res.body.as_deref(), Some(b"final body".as_slice()));
        assert_eq!(res.effective_url, "http://1.1.1.1/final");
        assert_eq!(res.error_code, 200);
    }

    #[tokio::test]
    async fn fetch_gzip_response_decompressed() {
        let original = b"gzip feed body";
        let mut gz = Vec::new();
        {
            let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::default());
            enc.write_all(original).unwrap();
            enc.finish().unwrap();
        }
        let mock = MockProxy::new(vec![Canned {
            status: 200,
            reason: "OK",
            headers: vec![("Content-Encoding", "gzip".into())],
            body: gz,
        }]);
        let res = fetch(&opts(&target(), mock.proxy())).await;
        assert_eq!(res.body.as_deref(), Some(original.as_slice()));
        assert_eq!(res.error_code, 200);
    }

    #[tokio::test]
    async fn fetch_304_not_modified_has_no_body() {
        let mock = MockProxy::new(vec![Canned {
            status: 304,
            reason: "Not Modified",
            headers: vec![("Last-Modified", "Mon, 01 Jan 2024 00:00:00 GMT".into())],
            body: Vec::new(),
        }]);
        let mut o = opts(&target(), mock.proxy());
        o.last_modified = Some("Sun, 01 Jan 2024 00:00:00 GMT".into());
        let res = fetch(&o).await;
        assert_eq!(res.body, None);
        assert_eq!(res.error_code, 304);
    }
}
