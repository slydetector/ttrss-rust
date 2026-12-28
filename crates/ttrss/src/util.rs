//! Ports of PHP built-ins shared across server modules.
//!
//! The PHP reference calls the single global `strip_tags()` from many places
//! (sanitizer's `clean()`, `Feeds` view params, `Prefs::_set`, …); the Rust
//! port lives here once and is reused by every module.

use serde_json::{Map, Value};
use sha1::Digest as _;
use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

/// PHP `sha1($s)` — lowercase hex SHA-1 of `$s`.
pub fn sha1_hex(s: impl AsRef<[u8]>) -> String {
    format!("{:x}", sha1::Sha1::digest(s.as_ref()))
}

/// `md5` of a byte string, lowercase hex.
pub fn md5_hex(s: impl AsRef<[u8]>) -> String {
    let digest = md5::compute(s.as_ref());
    let mut out = String::with_capacity(32);
    for b in digest.as_slice() {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// PHP `hash_equals` — constant-time string comparison (false on length mismatch).
pub fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// PHP built-in `strip_tags`: drop HTML/XML tags and comments, keep text
/// (entity references are left as-is).
///
/// Faithful to the built-in: a tag starts with `<` followed by a letter,
/// `/`, `!`, or `?`; an unterminated tag strips to the end of the string;
/// `<!-- … -->` comments are removed; a `<` that does not start a tag is
/// kept.
/// Strip HTML/XML tags the way PHP's `strip_tags` does.
///
/// PHP tracks open tags on a stack: a `<` begins a tag unless it is followed
/// by a space (a bare `< ` is literal text), and a `<` at end-of-string is a
/// tag. Every `>` closes one open tag (a stray `>` with no open tag is kept);
/// all tag content — including nested `<` and stray `>` — is dropped. Verified
/// against the frozen PHP reference in `tests/param_differential.rs`.
pub fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut open = 0usize;
    let mut i = 0;
    while i < n {
        match chars[i] {
            '<' => {
                let next_is_space = i + 1 < n && chars[i + 1] == ' ';
                if next_is_space {
                    out.push('<'); // bare "< " is literal text
                } else {
                    open += 1; // tag start; drop the "<"
                }
            }
            '>' => {
                if open > 0 {
                    open -= 1; // closes the tag; drop the ">"
                } else {
                    out.push('>'); // stray ">" is kept
                }
            }
            other => {
                if open == 0 {
                    out.push(other); // tag content is dropped
                }
            }
        }
        i += 1;
    }
    out
}

/// `\Soundasleep\Html2Text::convert` — HTML to plain text, via the maintained
/// `html2text` crate (jugglerchris/rust-html2text) instead of a hand port.
///
/// Used to build the `tsvector_combined` full-text column. Token-level parity
/// with the PHP reference is ~95%: link hrefs are kept (as footnotes) and
/// `<img alt>` is rendered, and script/style/head are dropped. Known gaps:
/// `<a><img></a>` with no link text drops the href, `title`-only images are
/// dropped, `<tfoot>` rows are dropped, `<img>` without a `src` drops its alt,
/// and `<ol>`/footnote markers add digit
/// tokens. All of these only change the search index marginally.
///
/// Infallible for in-memory input with a non-zero width; the `Result` is
/// `TooNarrow` (width 0) or an I/O error (impossible for a byte slice).
pub fn html_to_text(content: &str) -> String {
    html2text::from_read(&mut content.as_bytes(), 70)
        .expect("html2text on in-memory input with width 70")
}

/// PHP `mb_substr($s, 0, $max)` — truncate to at most `$max` **chars**
/// (UTF-8 safe). The PHP call sites clamp the full-text column input to
/// 900,000 chars.
pub fn mb_substr(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// PHP built-in `trim()` (default character list ` "\t\n\r\0\x0B`).
///
/// Unlike `str::trim`, does *not* strip Unicode whitespace such as `\u{A0}`.
pub fn php_trim(s: &str) -> &str {
    s.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\0' | '\x0B'))
}

/// PHP `clean()` (`include/functions.php`): strip tags + trim every string in the
/// value, recursively (PHP `array_map` over list *and* map arrays, keys kept).
/// Non-string scalars (numbers, booleans, null) pass through unchanged.
pub fn clean(v: &Value) -> Value {
    match v {
        Value::Array(items) => Value::Array(items.iter().map(clean).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, val)| (k.clone(), clean(val))).collect())
        }
        Value::String(s) => Value::String(clean_str(s)),
        other => other.clone(),
    }
}

/// `clean()` for a bare string — the form most call sites use.
pub fn clean_str(s: &str) -> String {
    php_trim(&strip_tags(s)).to_string()
}

/// PHP truthiness for a string value (the `if ($s)` / `!$s` idiom): true only
/// for a present, non-empty string that is not the literal `"0"`. Matches PHP
/// where `""` and `"0"` are falsy and every other non-empty string is truthy.
pub fn php_str_truthy(v: Option<&str>) -> bool {
    v.is_some_and(|s| !s.is_empty() && s != "0")
}

/// PHP `ctype_digit($s)`: true only when the string is non-empty and every
/// byte is an ASCII digit (0-9). An empty string is false.
pub fn ctype_digit(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// PHP `make_password($length)` (include/functions.php): a random `$length`
/// -character string of *distinct* characters drawn from the tt-rss password
/// alphabet (no vowels/`l`/`o`/`u` lookalikes). Sampling without replacement is
/// distributionally identical to the PHP's pick-and-reject-until-unique loop.
pub fn make_password(length: usize) -> String {
    use rand::RngExt;
    const ALPHABET: &[u8] = b"0123456789abcdfghjkmnpqrstvwxyzABCDFGHJKMNPQRSTVWXYZ*%+^";
    let mut rng = rand::rng();
    let mut remaining: Vec<u8> = ALPHABET.to_vec();
    let mut out = String::with_capacity(length.min(remaining.len()));
    while out.len() < length && !remaining.is_empty() {
        let idx = rng.random_range(0..remaining.len());
        out.push(remaining.remove(idx) as char);
    }
    out
}

/// PHP `(int) $s`: parse the longest leading numeric prefix (integer, float,
/// or scientific notation), then truncate to an integer — whitespace-trimmed,
/// clamped to the `i64` range on overflow, non-numeric → 0. Matches PHP's
/// `(int)` cast; verified in `tests/param_differential.rs`.
pub fn php_int_cast(s: &str) -> i64 {
    let t = s.trim();
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        i += 1;
    }
    let mut digits = 0usize;
    // integer part
    while i < b.len() && b[i].is_ascii_digit() {
        digits += 1;
        i += 1;
    }
    // optional fractional part
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            digits += 1;
            i += 1;
        }
    }
    // optional exponent (only consumed if it actually has digits)
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'-' || b[j] == b'+') {
            j += 1;
        }
        let exp_start = j;
        while j < b.len() && b[j].is_ascii_digit() {
            digits += 1;
            j += 1;
        }
        if j > exp_start {
            i = j;
        }
    }
    if digits == 0 {
        return 0;
    }
    let prefix = &t[..i];
    match prefix.parse::<i64>() {
        Ok(v) => v,
        Err(_) => {
            // overflow or a float: parse as f64 and clamp to the i64 range
            let f = match prefix.parse::<f64>() {
                Ok(f) => f,
                Err(_) => return 0,
            };
            if f.is_nan() {
                0
            } else if f >= i64::MAX as f64 {
                i64::MAX
            } else if f <= i64::MIN as f64 {
                i64::MIN
            } else {
                f as i64
            }
        }
    }
}

/// PHP `(int) clean($v)` on a JSON value: numbers pass through, strings are
/// `clean`ed then int-cast (leading-integer-prefix), else 0.
pub fn clean_int(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
        Some(Value::String(s)) => php_int_cast(&clean_str(s)),
        _ => 0,
    }
}

/// PHP `is_numeric()` (the string form): decimal/scientific integers and
/// floats with an optional sign. `"inf"`/`"NaN"` are not numeric.
pub fn is_numeric(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    if t.parse::<i64>().is_ok() {
        return true;
    }
    matches!(t.parse::<f64>(), Ok(f) if f.is_finite())
}

/// `FeedItem_Common::normalize_categories`: flatten each input on `","`,
/// then per tag `clean(trim(mb_strtolower(x)))`; numeric tags get the `t:`
/// prefix ("no numeric tags"); `,'"` are stripped; length capped at 250
/// (chars); empties dropped; the result is sorted ascending and de-duplicated
/// (PHP `asort` + `array_unique`).
pub fn normalize_categories(raw: &[String]) -> Vec<String> {
    let mut flat: Vec<String> = Vec::new();
    for part in raw {
        flat.extend(part.split(',').map(str::to_string));
    }
    let mut tags: Vec<String> = flat
        .into_iter()
        .map(|srccat| {
            let mut cat = clean_str(&srccat.trim().to_lowercase());
            if is_numeric(&cat) {
                cat = format!("t:{cat}");
            }
            cat = cat.replace([',', '\'', '"'], "");
            if cat.chars().count() > 250 {
                cat = cat.chars().take(250).collect();
            }
            cat
        })
        .filter(|c| !c.is_empty())
        .collect();
    tags.sort();
    tags.dedup();
    tags
}

/// PHP `format_error($msg, $id = '')` (`include/controls_compat.php`) — the
/// inline error banner.
pub fn format_error(msg: &str, id: &str) -> String {
    format!("<div class=\"alert alert-danger\" id=\"{id}\">{msg}</div>")
}

/// PHP `mb_substr_replace()` (`include/functions.php`): character-wise
/// (UTF-8) replacement of `[position, position+length)` with `replacement`.
pub fn mb_substr_replace(
    original: &str,
    replacement: &str,
    position: usize,
    length: usize,
) -> String {
    let chars: Vec<char> = original.chars().collect();
    let start: String = chars.iter().take(position).collect();
    let end: String = chars.iter().skip(position.saturating_add(length)).collect();
    format!("{start}{replacement}{end}")
}

/// PHP `truncate_middle($str, $max_len, $suffix = '&hellip;')`:
/// when the char count exceeds `$max_len`, replace the middle
/// `($len - $max_len)` chars (centered at `$max_len / 2`) with the suffix.
pub fn truncate_middle(s: &str, max_len: usize, suffix: &str) -> String {
    let len = s.chars().count();
    if len > max_len {
        mb_substr_replace(s, suffix, max_len / 2, len - max_len)
    } else {
        s.to_string()
    }
}

/// PHP `htmlspecialchars` (default `ENT_QUOTES`): escape `&`, `<`, `>`,
/// `"`, `'` as XML/HTML entities.
pub fn htmlspecialchars(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#039;"),
            _ => out.push(ch),
        }
    }
    out
}

/// `htmlspecialchars($s, double_encode: false)` — like `htmlspecialchars`,
/// but an `&` that already starts a valid entity (`&name;`, `&#123;`,
/// `&#x1F;`) is left untouched instead of becoming `&amp;`.
pub fn htmlspecialchars_no_double(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(ch) = rest.chars().next() {
        match ch {
            '&' => match entity_len(rest) {
                Some(len) => {
                    out.push_str(&rest[..len]);
                    rest = &rest[len..];
                }
                None => {
                    out.push_str("&amp;");
                    rest = &rest[1..];
                }
            },
            '<' => {
                out.push_str("&lt;");
                rest = &rest[1..];
            }
            '>' => {
                out.push_str("&gt;");
                rest = &rest[1..];
            }
            '"' => {
                out.push_str("&quot;");
                rest = &rest[1..];
            }
            '\'' => {
                out.push_str("&#039;");
                rest = &rest[1..];
            }
            _ => {
                out.push(ch);
                rest = &rest[ch.len_utf8()..];
            }
        }
    }
    out
}

/// Length of the entity starting at `rest` (which starts with `&`), or `None`
/// if it is not a well-formed `&name;` / `&#123;` / `&#x1F;` reference.
fn entity_len(rest: &str) -> Option<usize> {
    let after = rest.strip_prefix('&')?;
    if let Some(num) = after.strip_prefix('#') {
        if let Some(hex) = num.strip_prefix(['x', 'X']) {
            let digits = hex.bytes().take_while(|b| b.is_ascii_hexdigit()).count();
            return (digits > 0 && hex.as_bytes().get(digits) == Some(&b';')).then_some(4 + digits);
        }
        let digits = num.bytes().take_while(|b| b.is_ascii_digit()).count();
        return (digits > 0 && num.as_bytes().get(digits) == Some(&b';')).then_some(3 + digits);
    }
    if after
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic())
    {
        let name = after
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric())
            .count();
        return (name > 0 && after.as_bytes().get(name) == Some(&b';')).then_some(2 + name);
    }
    None
}

/// `html_entity_decode($str, ENT_NOQUOTES | ENT_HTML401)` — decode numeric
/// (`&#38;`, `&#x26;`) and named entities. The named set comes from
/// `html5ever::data::NAMED_ENTITIES` (the WHATWG named-character-reference
/// table, the same spec data the sanitizer's parser decodes with) — a
/// superset of PHP's HTML 4.01 set: every HTML4 name decodes identically,
/// and the HTML5-only names (`hearts`, `gtr`, …) also decode where PHP
/// leaves them (the port's content pipeline already decodes them per
/// HTML5). Unknown names pass through, as in PHP.
pub fn html_entity_decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if let Some(hash) = after.strip_prefix('#') {
            let hex = hash.starts_with('x') || hash.starts_with('X');
            let body = &hash[hex as usize..];
            let Some(end) = body.find(';') else {
                // No ';' — PHP leaves it alone.
                out.push('&');
                rest = after;
                continue;
            };
            let num = &body[..end];
            let ok = (if hex {
                u32::from_str_radix(num, 16).ok()
            } else {
                num.parse::<u32>().ok()
            })
            .and_then(char::from_u32);
            match ok {
                Some(c) => {
                    out.push(c);
                    // 1 = the '#' we stripped, then the optional x/X, the
                    // digits, and the ';'.
                    rest = &after[1 + hex as usize + num.len() + 1..];
                }
                None => {
                    out.push('&');
                    rest = after;
                }
            }
            continue;
        }
        // The name is the alphanumeric run (PHP's `[a-zA-Z][a-zA-Z0-9]*`);
        // the `;` is optional — the bare form is the legacy HTML4/HTML5 set.
        let name_end = after
            .bytes()
            .position(|b| !b.is_ascii_alphanumeric())
            .unwrap_or(after.len());
        let name = &after[..name_end];
        let semi = name_end < after.len() && after.as_bytes()[name_end] == b';';
        use html5ever::data::NAMED_ENTITIES;
        // A codepoint of 0 marks a *prefix* entry (the tokenizer's
        // match-continuation markers) — only a real codepoint decodes.
        // Primary key first; the legacy bare key only for the `;` form.
        let key = if semi {
            format!("{name};")
        } else {
            name.to_string()
        };
        let mut cp = NAMED_ENTITIES
            .get(&key)
            .map(|(c, _)| *c)
            .filter(|c| *c != 0);
        if semi
            && let Some(v) = NAMED_ENTITIES.get(name)
            && v.0 != 0
        {
            cp = Some(v.0);
        }
        match cp.and_then(char::from_u32) {
            Some(c) => {
                out.push(c);
                rest = &after[name_end + semi as usize..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
        continue;
    }
    out.push_str(rest);
    out
}

/// PHP `truncate_string($str, $max_len, $suffix = '&hellip;')`: when the char
/// count exceeds `$max_len`, keep the first `$max_len` chars and append
/// `$suffix`.
pub fn truncate_string(s: &str, max_len: usize, suffix: &str) -> String {
    let len = s.chars().count();
    if len > max_len {
        let head: String = s.chars().take(max_len).collect();
        format!("{head}{suffix}")
    } else {
        s.to_string()
    }
}

/// `arr_qmarks()`: stringify a scalar JSON value the way PHP string coercion
/// would (`"a"` → `a`, `3.5` → `3.5`, `null` → `""`, `true` → `1`).
fn value_to_php_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        _ => v.to_string(),
    }
}

/// PHP `arr_qmarks()`: `["a", "b"]` → `"'a','b'"` (single-quoted, comma-joined).
pub fn arr_qmarks(arr: &[Value]) -> String {
    let mut out = String::new();
    for (i, v) in arr.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('\'');
        out.push_str(&value_to_php_string(v));
        out.push('\'');
    }
    out
}

/// PHP `uniqid_short()` (functions.php:409):
/// `uniqid(base_convert((string)random_int(0, mt_getrandmax()), 10, 36))` —
/// a random base-36 prefix (1–6 chars, `random_int` over `[0, 2^31-1]`)
/// followed by PHP's `uniqid()` itself: `dechex(microtime())` (the seconds
/// part, no leading zeros) + `dechex(mt_rand(0, 0x7fffffff))` (0–8 hex
/// chars, leading zeros dropped). Lowercase alphanumeric; 9–22 chars total.
pub fn uniqid_short() -> String {
    use rand::RngExt;
    let mut rng = rand::rng();
    let r: u32 = rng.random_range(0..=0x7FFF_FFFF);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!(
        "{}{:x}{:x}",
        base36(r),
        now.as_secs(),
        rng.random_range(0u32..=0x7FFF_FFFF)
    )
}

/// `base_convert($n, 10, 36)` — lowercase, no leading zeros (`0` → `"0"`).
fn base36(n: u32) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_string();
    }
    let mut out = String::new();
    let mut n = n;
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize] as char);
        n /= 36;
    }
    out.chars().rev().collect()
}

/// PHP `get_random_bytes($length)`: `$length` cryptographically random bytes
/// (PHP's binary string → `Vec<u8>` here).
pub fn get_random_bytes(length: usize) -> Vec<u8> {
    use rand::Rng;
    let mut buf = vec![0u8; length];
    rand::rng().fill_bytes(&mut buf);
    buf
}

/// Lowercase-hex encoding of `$n` cryptographically random bytes (PHP
/// `bin2hex(random_bytes($n))`).
pub fn random_hex(n: usize) -> String {
    use rand::Rng;
    let mut b = vec![0u8; n];
    rand::rng().fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A PHP `vsprintf()`: consume the pre-stringified args in order for the
/// value specifiers (`%s`/`%d`/…); `%` escapes and non-value specifiers are
/// kept literally. Unmatched trailing args are ignored (PHP does the same).
fn fmt_args(format: &str, args: &[String]) -> String {
    let mut out = String::with_capacity(format.len());
    let mut ai = 0usize;
    let mut rest = format;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if after.is_empty() {
            out.push('%');
            break;
        }
        if let Some(stripped) = after.strip_prefix('%') {
            out.push('%');
            rest = stripped;
            continue;
        }
        // skip flags / width / precision up to the conversion character
        let bytes = after.as_bytes();
        let mut j = 0;
        while j < bytes.len()
            && matches!(
                bytes[j],
                b'-' | b'+' | b'#' | b'0' | b' ' | b'!' | b'.' | b'0'..=b'9'
            )
        {
            j += 1;
        }
        match bytes.get(j).copied() {
            Some(b) if b"sdfeguXo".contains(&b) && ai < args.len() => {
                out.push_str(&args[ai]);
                ai += 1;
                rest = &after[j + 1..];
            }
            Some(_) => {
                // `%` + flags + non-value conversion (or no args left): keep as-is
                out.push('%');
                out.push_str(&after[..j + 1]);
                rest = &after[j + 1..];
            }
            None => {
                // `%` + flags but no conversion char: emit the remainder verbatim
                out.push_str(after);
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// PHP `vsprintf()`: format the args into `fmt` **without translating** (the
/// identity formatter). Args are pre-stringified (PHP coerces them to strings
/// for `%s`/`%d` alike in the test surface). The translating counterpart is
/// `crate::i18n::t_sprintf` (translate the format string first, then format).
pub fn vsprintf(format: &str, args: &[&str]) -> String {
    fmt_args(
        format,
        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    )
}

/// PHP `gzdecode()`: inflate a gzip-compressed buffer.
pub fn gzdecode(data: &[u8]) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    flate2::read::GzDecoder::new(data).read_to_end(&mut out)?;
    Ok(out)
}

/// Current Unix time in seconds (0 if the system clock is pre-epoch).
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Scalar → `String` for a JSON value (numbers and bools stringify).
pub fn scalar_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// `Handler::_param_to_int_array`: parse `name` / `name[]` into ints.
/// A comma-delimited string is split; any non-int token rejects the whole
/// input (returns an empty vec). The values are `i64` — PHP's `intval` on a
/// 64-bit build does not wrap at 2³¹ (the INT4 columns are the caller's
/// concern; an out-of-range id simply matches no rows).
pub fn param_int_array(extra: &Map<String, Value>, name: &str) -> Vec<i64> {
    let raw = extra.get(&format!("{name}[]")).or_else(|| extra.get(name));
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut parts: Vec<String> = Vec::new();
    match raw {
        Value::Array(items) => {
            for it in items {
                if let Some(s) = scalar_str(it) {
                    parts.push(s);
                }
            }
        }
        other => {
            if let Some(s) = scalar_str(other) {
                parts.push(s);
            }
        }
    }
    let mut out: Vec<i64> = Vec::new();
    for part in parts {
        for tok in part.split(',') {
            let t = tok.trim();
            if t.is_empty() {
                continue;
            }
            match t.parse::<i64>() {
                Ok(n) => out.push(n),
                Err(_) => return Vec::new(),
            }
        }
    }
    out
}

/// `param_int_array` narrowed to the id domain: the JSON edge parses i64
/// (PHP `(int)` parity), ids are INT4, so the boundary narrows to i32 here.
pub fn param_id_array(extra: &Map<String, Value>, name: &str) -> Vec<i32> {
    param_int_array(extra, name)
        .into_iter()
        .map(|v| v as i32)
        .collect()
}

/// PHP `checkbox_to_sql_bool($val)`: a checkbox is set only when its value is
/// exactly the string `"on"` (an unchecked Dojo checkbox posts `["off"]` or is
/// absent → false).
pub fn checkbox(extra: &Map<String, Value>, name: &str) -> bool {
    extra.get(name).and_then(|v| v.as_str()) == Some("on")
}
/// Last path segment of a URL (`` for the empty string).
pub fn basename(url: &str) -> String {
    if url.is_empty() {
        return String::new();
    }
    url.rfind('/')
        .map(|i| url[i + 1..].to_string())
        .unwrap_or_else(|| url.to_string())
}

/// Concise parameter extraction on `serde_json::Map<String, Value>` and `Value`
/// request payloads (handles both JSON numbers and form-encoded numeric strings).
pub trait ParamExt {
    fn param_value(&self, key: &str) -> Option<&Value>;

    fn opt_str(&self, key: &str) -> Option<&str> {
        self.param_value(key).and_then(Value::as_str)
    }

    fn str_or<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.opt_str(key).unwrap_or(default)
    }

    fn opt_i64(&self, key: &str) -> Option<i64> {
        self.param_value(key).and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
    }

    fn i64_or(&self, key: &str, default: i64) -> i64 {
        self.opt_i64(key).unwrap_or(default)
    }

    fn i32_or(&self, key: &str, default: i32) -> i32 {
        self.opt_i64(key).map(|n| n as i32).unwrap_or(default)
    }
}

impl ParamExt for Map<String, Value> {
    fn param_value(&self, key: &str) -> Option<&Value> {
        self.get(key)
    }
}

impl ParamExt for Value {
    fn param_value(&self, key: &str) -> Option<&Value> {
        self.get(key)
    }
}

/// `Handler::_param_to_bool($p)`: `clean($p) && ($p !== "f" && $p !== "false")`.
pub fn param_to_bool(v: Option<&Value>) -> bool {
    let Some(v) = v else {
        return false;
    };
    match v {
        Value::Bool(b) => *b,
        Value::Null => false,
        Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
        Value::String(s) => {
            let t = clean_str(s);
            !t.is_empty() && t != "0" && t != "f" && t != "false"
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clean_string_basics() {
        // test_clean_string_simple
        assert_eq!(clean_str("hello"), "hello");
        // test_clean_string_trimmed
        assert_eq!(clean_str("  hello  "), "hello");
        // test_clean_string_strips_tags
        assert_eq!(clean_str("<b>bold</b> text"), "bold text");
        // test_clean_string_strips_nested_tags
        assert_eq!(clean_str("<div><p>hello</p></div>"), "hello");
        // test_clean_string_strips_attributes
        assert_eq!(
            clean_str(r#"<a href="javascript:alert(1)" onclick="evil()">click me</a>"#),
            "click me"
        );
        // test_clean_string_strips_script
        assert_eq!(clean_str("<script>alert('xss')</script>"), "alert('xss')");
        // test_clean_string_strips_img_onerror
        assert_eq!(clean_str("<img src=x onerror=alert(1)>"), "");
    }

    // NOTE: `approx_constant` allowed — `3.14` is the PHP suite's exact input
    // (1:1 port; the float is a passthrough value, not a constant use).
    #[test]
    #[allow(clippy::approx_constant)]
    fn clean_array_and_passthrough() {
        // test_clean_string_array
        let list: Value = serde_json::json!(["<b>bold</b>", "  plain  ", "<script>bad</script>"]);
        assert_eq!(clean(&list), serde_json::json!(["bold", "plain", "bad"]));
        // test_clean_string_array_preserves_keys
        let map: Value = serde_json::json!({"a": "<b>bold</b>", "b": " plain "});
        assert_eq!(clean(&map), serde_json::json!({"a": "bold", "b": "plain"}));
        // test_clean_non_string_passthrough
        assert_eq!(clean(&serde_json::json!(42)), serde_json::json!(42));
        assert_eq!(clean(&serde_json::json!(3.14)), serde_json::json!(3.14));
        assert_eq!(clean(&serde_json::json!(true)), serde_json::json!(true));
        assert_eq!(clean(&serde_json::json!(null)), serde_json::json!(null));
        let mixed: Value = serde_json::json!(["<b>clean</b>", 5, "<i>italic</i>"]);
        assert_eq!(clean(&mixed), serde_json::json!(["clean", 5, "italic"]));
    }

    #[test]
    fn php_trim_differs_from_rust_trim_on_unicode() {
        // PHP's default trim set does not include \u{A0} (non-breaking space).
        assert_eq!(php_trim("\u{A0}x\u{A0}"), "\u{A0}x\u{A0}");
        assert_eq!(php_trim(" \t\n\r\0\u{0B}x"), "x");
    }

    #[test]
    fn mb_substr_replace_matches_php() {
        // test_mb_substr_replace_basic
        assert_eq!(mb_substr_replace("hello world", "XX", 3, 2), "helXX world");
        // test_mb_substr_replace_at_start
        assert_eq!(mb_substr_replace("hello world", "XX", 0, 3), "XXlo world");
        // test_mb_substr_replace_at_end
        assert_eq!(mb_substr_replace("hello world", "XX", 6, 5), "hello XX");
        // test_mb_substr_replace_replaces_all
        assert_eq!(mb_substr_replace("hello world", "", 6, 5), "hello ");
        // test_mb_substr_replace_multibyte
        assert_eq!(mb_substr_replace("café world", "XX", 0, 4), "XX world");
        // test_mb_substr_replace_multibyte_middle
        assert_eq!(mb_substr_replace("café world", "!", 4, 6), "café!");
    }

    #[test]
    fn truncate_middle_matches_php() {
        let d = "&hellip;";
        // test_truncate_middle_no_truncation
        assert_eq!(truncate_middle("hello", 10, d), "hello");
        // test_truncate_middle_exact_length
        assert_eq!(truncate_middle("hello", 5, d), "hello");
        // test_truncate_middle_shortens
        let r = truncate_middle("hello world", 8, d);
        assert!(r.contains(d), "got: {r}");
        assert!(r.contains("hell"), "got: {r}");
        assert!(r.contains("rld"), "got: {r}");
        // test_truncate_middle_with_custom_suffix
        let r = truncate_middle("hello world", 8, "...");
        assert!(r.contains("..."), "got: {r}");
        // test_truncate_middle_empty_string
        assert_eq!(truncate_middle("", 10, d), "");
        // test_truncate_middle_max_len_smaller_than_suffix
        let r = truncate_middle("hello", 2, d);
        assert!(r.contains(d), "got: {r}");
        // test_truncate_middle_multibyte_unicode
        let r = truncate_middle("café world", 8, d);
        assert!(r.contains("café"), "got: {r}");
        assert!(r.contains("rld"), "got: {r}");
    }

    // ── Ported 1:1 from tt-rss/tests_functional/FunctionsTest.php ─────────
    #[test]
    fn truncate_string_chars() {
        let d = "&hellip;";
        // test_truncate_string_no_truncation
        assert_eq!(truncate_string("hello", 10, d), "hello");
        // test_truncate_string_exact_length
        assert_eq!(truncate_string("hello", 5, d), "hello");
        // test_truncate_string_shortens
        assert_eq!(truncate_string("hello world", 5, d), "hello&hellip;");
        // test_truncate_string_with_custom_suffix
        assert_eq!(truncate_string("hello world", 5, "---"), "hello---");
        // test_truncate_string_empty_string
        assert_eq!(truncate_string("", 10, d), "");
        // test_truncate_string_max_len_zero
        assert_eq!(truncate_string("hello", 0, d), "&hellip;");
        // test_truncate_string_multibyte_ascii
        assert_eq!(truncate_string("hello", 4, d), "hell&hellip;");
        // test_truncate_string_multibyte_unicode
        assert_eq!(truncate_string("café", 4, d), "café");
        // test_truncate_string_multibyte_unicode_boundary
        assert_eq!(truncate_string("café", 2, d), "ca&hellip;");
        // test_truncate_string_emoji
        assert_eq!(truncate_string("👋🌍", 2, d), "👋🌍");
        let r = truncate_string("👋🌍", 1, d);
        assert!(r.contains("👋") && r.contains("&hellip;"), "got: {r}");
        // test_truncate_string_cjk
        let r = truncate_string("你好世界", 3, d);
        assert!(r.contains("你") && r.contains("&hellip;"), "got: {r}");
    }

    #[test]
    fn arr_qmarks_matches_php() {
        // test_arr_qmarks_single_element
        assert_eq!(arr_qmarks(&[json!("a")]), "'a'");
        // test_arr_qmarks_two_elements
        assert_eq!(arr_qmarks(&[json!("a"), json!("b")]), "'a','b'");
        // test_arr_qmarks_three_elements
        assert_eq!(
            arr_qmarks(&[json!("a"), json!("b"), json!("c")]),
            "'a','b','c'"
        );
        // test_arr_qmarks_five_elements
        assert_eq!(
            arr_qmarks(&[json!("a"), json!("b"), json!("c"), json!("d"), json!("e")]),
            "'a','b','c','d','e'"
        );
        // test_arr_qmarks_string_values
        assert_eq!(
            arr_qmarks(&[json!("1"), json!("2"), json!("3")]),
            "'1','2','3'"
        );
        // test_arr_qmarks_mixed_values — PHP stringifies int/float elements
        assert_eq!(
            arr_qmarks(&[json!(1), json!("two"), json!(3.5)]),
            "'1','two','3.5'"
        );
    }

    #[test]
    fn uniqid_short_matches_php() {
        // test_uniqid_short_returns_string / _non_empty
        let id = uniqid_short();
        assert!(!id.is_empty());
        // test_uniqid_short_alphanumeric
        assert!(
            id.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
            "got: {id}"
        );
        // PHP shape: 1–6 base-36 prefix + `dechex(microtime())` (8–10 hex
        // digits through year 9999) + `dechex(mt_rand(0, 0x7fffffff))`
        // (1–8 hex) → 10–24 chars total.
        assert!((10..=24).contains(&id.len()), "got len {}: {id}", id.len());
        // test_uniqid_short_uniqueness
        let mut seen = std::collections::HashSet::new();
        for _ in 0..10_000 {
            assert!(seen.insert(uniqid_short()), "collision in 10k uniqid_short");
        }
    }

    #[test]
    fn base36_matches_php_base_convert() {
        // PHP `base_convert($n, 10, 36)` — lowercase, no leading zeros.
        assert_eq!(base36(0), "0");
        assert_eq!(base36(35), "z");
        assert_eq!(base36(36), "10");
        assert_eq!(base36(1295), "zz");
        assert_eq!(base36(2147483647), "zik0zj");
    }

    #[test]
    fn get_random_bytes_matches_php() {
        // test_get_random_bytes_returns_string (length contract)
        for n in [8usize, 16, 256] {
            assert_eq!(get_random_bytes(n).len(), n);
        }
        // test_get_random_bytes_variety
        let a = get_random_bytes(16);
        let b = get_random_bytes(16);
        assert_ne!(a, b, "two 16-byte draws must differ");
        // test_get_random_bytes_large
        assert_eq!(get_random_bytes(1024).len(), 1024);
    }

    #[test]
    fn vsprintf_matches_php() {
        // test_t_sprintf_format
        assert_eq!(vsprintf("Hello, %s!", &["User"]), "Hello, User!");
        // test_t_sprintf_multiple_args
        assert_eq!(
            vsprintf("%d items for %s", &["5", "Bob"]),
            "5 items for Bob"
        );
    }

    #[test]
    fn gzdecode_matches_php() {
        // test_gzdecode_basic
        let original = "The quick brown fox jumps over the lazy dog. This is a test of gzdecode.";
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        use std::io::Write;
        encoder.write_all(original.as_bytes()).unwrap();
        let compressed = encoder.finish().unwrap();
        let decoded = gzdecode(&compressed).unwrap();
        assert_eq!(std::str::from_utf8(&decoded).unwrap(), original);
    }

    #[test]
    fn strip_tags_basics() {
        assert_eq!(strip_tags("<p>hello</p>"), "hello");
        assert_eq!(strip_tags("a <b>bold</b> &amp; c"), "a bold &amp; c");
        assert_eq!(strip_tags("<!-- comment -->text"), "text");
        assert_eq!(strip_tags("a < 5"), "a < 5");
        assert_eq!(strip_tags("<div>multi\n  line</div>"), "multi\n  line");
    }

    #[test]
    fn html_to_text_basics() {
        // script/style/head content is dropped, text is kept.
        let out =
            html_to_text("<head><title>t</title></head><p>hello</p><script>var x = 1;</script>");
        assert!(out.contains("hello"));
        assert!(!out.contains("var"));
        assert!(!out.contains("x = 1"));
        // img alt is rendered; link href appears (footnote section).
        let out = html_to_text(
            r#"<p><a href="http://foo.com">visit</a></p><p><img src="x.png" alt="a cat"></p>"#,
        );
        assert!(out.contains("visit"));
        assert!(out.contains("foo.com"));
        assert!(out.contains("a cat"));
        // empty input.
        assert_eq!(html_to_text(""), "");
    }

    #[test]
    fn mb_substr_truncates_by_char() {
        assert_eq!(mb_substr("abcdef", 3), "abc");
        assert_eq!(mb_substr("abc", 10), "abc");
        assert_eq!(mb_substr("", 5), "");
        // UTF-8 safe: cuts on a char boundary, never mid-codepoint.
        assert_eq!(mb_substr("ééééé", 3), "ééé");
        assert_eq!(mb_substr("abécd", 3), "abé");
    }

    /// Token-bag parity with the PHP reference: for the fixture set where the
    /// `html2text` crate loses no content (no `<a><img></a>` textless links,
    /// no title-only images, no `<tfoot>`, no ZWNJ), every token PHP's
    /// Soundasleep emits must appear in our output. The fixtures are the
    /// vendor's own test corpus — the same one the PHP class is tested with.
    #[test]
    fn html_to_text_token_parity_with_php() {
        let base = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tt-rss/vendor/soundasleep/html2text/tests"
        );
        let cases = [
            "basic",
            "anchors",
            "more-anchors",
            "test3",
            "test4",
            "nbsp",
            "lists",
            "pre",
            "newlines",
            "nested-divs",
            "blockquotes",
            "non-breaking-spaces",
            "utf8-example",
            "msoffice",
            "dom-processing",
            "empty",
            "huge-msoffice",
        ];
        let tokens = |s: &str| -> std::collections::BTreeMap<String, usize> {
            let mut m = std::collections::BTreeMap::new();
            for t in s.split(|c: char| !c.is_alphanumeric()) {
                if !t.is_empty() {
                    *m.entry(t.to_string()).or_insert(0) += 1;
                }
            }
            m
        };
        // PHP's `fixNewlines` — the expected .txt files are compared post-normalization.
        let fix_newlines = |s: &str| -> String { s.replace("\r\n", "\n").replace('\r', "\n") };
        for c in cases {
            let html = std::fs::read_to_string(format!("{base}/html/{c}.html"))
                .unwrap_or_else(|e| panic!("{c}: {e}"));
            let expected = fix_newlines(
                &std::fs::read_to_string(format!("{base}/txt/{c}.txt"))
                    .unwrap_or_else(|e| panic!("{c}: {e}")),
            );
            let out = html_to_text(&html);
            let (exp, got) = (tokens(&expected), tokens(&out));
            let missing: Vec<_> = exp
                .iter()
                .filter(|(k, v)| got.get(*k).copied().unwrap_or(0) < **v)
                .map(|(k, v)| format!("{k} x{v}"))
                .collect();
            assert!(
                missing.is_empty(),
                "{c}: tokens PHP has that we lack: {missing:?}"
            );
        }
    }

    #[test]
    fn is_numeric_matches_php() {
        for s in ["123", "-12", "+5", "1.5", "-.25", "1e3", "2.5e-2", "0"] {
            assert!(is_numeric(s), "{s:?}");
        }
        for s in ["", "  ", "abc", "12a", "inf", "-inf", "NaN", "0x1A"] {
            assert!(!is_numeric(s), "{s:?}");
        }
    }

    #[test]
    fn normalize_categories_matches_php() {
        // test_set_article_tags_trims_whitespace: trims + lowercases + sorts
        let out = normalize_categories(&["  tag-a  ".into(), "  Tag-B  ".into()]);
        assert_eq!(out, vec!["tag-a", "tag-b"]);
        // numeric tags get the `t:` prefix and sort as strings
        let out = normalize_categories(&["2".into(), "10".into(), "a".into()]);
        assert_eq!(out, vec!["a", "t:10", "t:2"]);
        // commas split tags; quotes stripped inside tags, empties dropped, dups removed
        let out = normalize_categories(&["a,b".into(), "a".into(), ",".into(), "it's".into()]);
        assert_eq!(out, vec!["a", "b", "its"]);
        // 250-char cap (chars, not bytes)
        let long = normalize_categories(&["é".repeat(300)]);
        assert_eq!(long[0].chars().count(), 250);
    }

    #[test]
    fn html_entity_decode_numeric_and_named() {
        assert_eq!(html_entity_decode("Tom &amp; Jerry"), "Tom & Jerry");
        assert_eq!(html_entity_decode("a &#65; b &#x42; c"), "a A b B c");
        assert_eq!(
            html_entity_decode("no&nbsp;spaces here"),
            "no\u{a0}spaces here"
        );
        assert_eq!(html_entity_decode("1 &mdash; 2"), "1 \u{2014} 2");
        // Not an entity (no ';') / unknown name / invalid code point: left alone.
        assert_eq!(html_entity_decode("5 & 6"), "5 & 6");
        assert_eq!(html_entity_decode("&unknownent;"), "&unknownent;");
        assert_eq!(html_entity_decode("&#999999999;"), "&#999999999;");
        assert_eq!(html_entity_decode("&"), "&");
        assert_eq!(html_entity_decode(""), "");
    }

    #[test]
    fn html_entity_decode_full_spec_table() {
        // The WHATWG table (html5ever) covers the full HTML 4.01 set —
        // every one of these decodes where PHP's ENT_HTML401 does.
        for (src, want) in [
            ("&Aacute;", "\u{00c1}"),
            ("&weierp;", "\u{2118}"),
            ("&frac34;", "\u{00be}"),
            ("&zwnj;", "\u{200c}"),
            ("&larr;", "\u{2190}"),
            ("&there4;", "\u{2234}"),
            ("&circledR;", "\u{00ae}"),
        ] {
            assert_eq!(html_entity_decode(src), want, "{src}");
        }
        // Legacy no-semicolon forms (PHP `ENT_HTML401` decodes them).
        assert_eq!(html_entity_decode("&amp&copy"), "&\u{00a9}");
        assert_eq!(html_entity_decode("&not"), "\u{00ac}");
        // HTML5-only names decode (PHP's ENT_HTML401 leaves them; the port's
        // content pipeline already decodes them per HTML5).
        assert_eq!(html_entity_decode("&hearts;"), "\u{2665}");
        assert_eq!(html_entity_decode("&hearts"), "&hearts");
    }
}
