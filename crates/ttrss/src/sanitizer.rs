//! Port of `tt-rss/classes/Sanitizer.php::sanitize`.
//!
//! Security-critical: parse the raw article HTML fragment, rewrite links/images
//! (URL validation, `rel`/`target`, `referrerpolicy`/`loading`, `srcset`),
//! sandbox iframes, strip disallowed elements/attributes, and re-serialize.
//!
//! Parsing uses the canonical `html5ever` tree (the same family the harness uses
//! for semantic HTML comparison), so entity spelling and inter-tag whitespace
//! need not match libxml byte-for-byte — only the *structure* does.
//!
//! Robustness: every traversal and the serializer are **iterative** (heap
//! stacks), not recursive, so a malicious/deeply-nested feed cannot overflow
//! the call stack.

use ego_tree::{NodeId, Tree};
use html5ever::{Attribute, LocalName, Namespace, QualName};
use regex::Regex;
use scraper::node::{Element, Node, Text};
use scraper::{Html, StrTendril};
use std::collections::BTreeSet;

use crate::pluginhost::host::HostCtx;
use crate::pluginhost::{HOOK_IFRAME_WHITELISTED, HOOK_SANITIZE};
use crate::with_trailing_slash;

type NodeRef<'a> = ego_tree::NodeRef<'a, Node>;

// The sanitizer's traversal stacks carry node ids (no borrows of the tree
// outlive a read), so `&mut Tree` mutations interleave freely.

const HTML_NS: &str = "http://www.w3.org/1999/xhtml";

fn html_ns() -> Namespace {
    Namespace::from(HTML_NS)
}

/// Element names: HTML namespace (the parser assigns this to HTML elements).
fn qualname(name: &str) -> QualName {
    QualName::new(None, html_ns(), LocalName::from(name.to_string()))
}

/// Attribute names: html5ever stores HTML attribute names namespaceless
/// (`ns: None`) — lookups/inserts must match that, or the map misses.
fn attr_name(name: &str) -> QualName {
    QualName::new(None, Namespace::from(""), LocalName::from(name.to_string()))
}

/// The element's local name as a String (Atom doesn't compare to &str directly).
fn el_name(el: &Element) -> String {
    el.name.local.to_string()
}

/// A fresh orphan text node in the tree (attach it with `append_id`/
/// `insert_id_before`, which move it).
fn new_text_id(tree: &mut Tree<Node>, s: impl Into<StrTendril>) -> NodeId {
    tree.orphan(Node::Text(Text { text: s.into() })).id()
}

/// A fresh orphan element with the given attributes (document order
/// preserved).
fn new_element_id(tree: &mut Tree<Node>, name: &str, attrs: &[(String, String)]) -> NodeId {
    let attrs = attrs
        .iter()
        .map(|(k, v)| Attribute {
            name: attr_name(k),
            value: v.clone().into(),
        })
        .collect::<Vec<_>>();
    tree.orphan(Node::Element(Element::new(qualname(name), attrs)))
        .id()
}

/// Set an attribute on an element node (indexmap insert: an existing key
/// keeps its position — the same semantics the old RefCell map had).
fn set_attr(tree: &mut Tree<Node>, id: NodeId, k: &str, v: impl Into<StrTendril>) {
    if let Some(mut n) = tree.get_mut(id)
        && let Node::Element(el) = n.value()
    {
        el.attrs.insert(attr_name(k), v.into());
    }
}

/// Remove an attribute from an element node (indexmap `remove` is a
/// swap-remove; fine for the sanitizer — the surviving *order* that libxml
/// parity cares about is preserved by the dedicated `shift_remove` path in
/// `drop_disallowed_attrs`).
fn remove_attr(tree: &mut Tree<Node>, id: NodeId, k: &str) {
    if let Some(mut n) = tree.get_mut(id)
        && let Node::Element(el) = n.value()
    {
        el.attrs.swap_remove(&attr_name(k));
    }
}

/// `Sanitizer::$allowed_elements` (Sanitizer.php). `iframe` is added when the
/// client has a sandbox (see `sanitize`).
const ALLOWED_ELEMENTS: &[&str] = &[
    "a",
    "abbr",
    "address",
    "acronym",
    "audio",
    "article",
    "aside",
    "b",
    "bdi",
    "bdo",
    "big",
    "blockquote",
    "body",
    "br",
    "caption",
    "cite",
    "center",
    "code",
    "col",
    "colgroup",
    "data",
    "dd",
    "del",
    "details",
    "description",
    "dfn",
    "div",
    "dl",
    "font",
    "dt",
    "em",
    "footer",
    "figure",
    "figcaption",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "html",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "main",
    "mark",
    "nav",
    "ol",
    "p",
    "picture",
    "pre",
    "q",
    "ruby",
    "rp",
    "rt",
    "s",
    "samp",
    "section",
    "small",
    "source",
    "span",
    "strike",
    "strong",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "time",
    "tr",
    "track",
    "tt",
    "u",
    "ul",
    "var",
    "wbr",
    "video",
    "xml:namespace",
];

/// `Sanitizer::$disallowed_attributes` (Sanitizer.php).
const DISALLOWED_ATTRIBUTES: &[&str] =
    &["id", "style", "class", "width", "height", "allow", "srcdoc"];

/// HTML void elements (no closing tag) — for the serializer.
const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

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

/// Leading-`auto` strip for the `sizes` attribute (PHP `preg_replace`,
/// case-insensitive): `^\s*auto\s*(,|$)`.
static SIZES_AUTO_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

fn sizes_auto_re() -> &'static Regex {
    SIZES_AUTO_RE.get_or_init(|| Regex::new(r"(?i)^\s*auto\s*(,|$)").unwrap())
}

/// The allowed-elements set (lowercased), optionally including `iframe`.
fn allowed_elements(has_sandbox: bool) -> BTreeSet<String> {
    let mut s: BTreeSet<String> = ALLOWED_ELEMENTS.iter().map(|s| s.to_string()).collect();
    if has_sandbox {
        s.insert("iframe".to_string());
    }
    s
}

/// Find the `<body>` element of a full-document parse (the fragment is placed
/// there, mirroring PHP's `DOMDocument::loadHTML`). Exposed for
/// `diskcache::rewrite_urls`.
pub(crate) fn find_body<'a>(doc: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    for html in doc.children() {
        if let Some(el) = html.value().as_element()
            && el_name(el) == "html"
        {
            for c in html.children() {
                if let Some(b) = c.value().as_element()
                    && el_name(b) == "body"
                {
                    return Some(c);
                }
            }
        }
    }
    None
}

fn lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

/// Elements that close libxml2's implicit `<p>` (block-level, i.e. not
/// phrasing content in the HTML DTD).
const IMPLICIT_P_BLOCK_ELEMENTS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "center",
    "details",
    "div",
    "dd",
    "dl",
    "dt",
    "fieldset",
    "figure",
    "figcaption",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "ul",
];

/// Emulate libxml2 (PHP `DOMDocument::loadHTML`) implicit markup handling,
/// which the spec-compliant html5ever parser does not reproduce:
///
/// 1. Leading whitespace-only text nodes and comments before the first
///    significant child of `<body>` are dropped.
/// 2. If the first significant child is text containing a non-whitespace
///    character (an entity counts as text), libxml2 opens an implicit `<p>`
///    (leading whitespace of that text node is trimmed) which absorbs all
///    following children until a block-level element starts.
pub fn apply_libxml_implicit_p(tree: &mut Tree<Node>, body_id: NodeId) {
    // 1. Collect leading droppable nodes.
    let mut lead: Vec<NodeId> = Vec::new();
    let mut first_id: Option<NodeId> = None;
    {
        let mut cur = tree.get(body_id).and_then(|b| b.first_child());
        while let Some(n) = cur {
            let drop = n
                .value()
                .as_text()
                .map(|t| t.text.trim().is_empty())
                .unwrap_or(false)
                || n.value().is_comment();
            if !drop {
                first_id = Some(n.id());
                break;
            }
            let next = n.next_sibling();
            lead.push(n.id());
            cur = next;
        }
    }
    for id in lead {
        if let Some(mut n) = tree.get_mut(id) {
            n.detach();
        }
    }

    // 2. Implicit `<p>` when the first significant node is non-blank text.
    let first_id = match first_id {
        Some(id) => id,
        None => return,
    };
    let text_id = {
        let original = match tree.get(first_id).and_then(|n| n.value().as_text()) {
            Some(t) => t.text.to_string(),
            None => return,
        };
        let trimmed_start = original.trim_start_matches(char::is_whitespace);
        if trimmed_start.is_empty() {
            if let Some(mut n) = tree.get_mut(first_id) {
                n.detach();
            }
            return;
        }
        if trimmed_start != original {
            // Drop leading whitespace only (trailing is kept).
            if let Some(mut n) = tree.get_mut(first_id)
                && let Node::Text(t) = n.value()
            {
                t.text = trimmed_start.into();
            }
        }
        first_id
    };

    let p_id = new_element_id(tree, "p", &[]);
    if let Some(mut b) = tree.get_mut(body_id) {
        b.prepend_id(p_id);
    }
    let mut cur_id: Option<NodeId> = Some(text_id);
    while let Some(id) = cur_id {
        let (is_block, next_id) = match tree.get(id) {
            Some(n) => (
                n.value()
                    .as_element()
                    .map(|el| IMPLICIT_P_BLOCK_ELEMENTS.contains(&lower(&el_name(el)).as_str()))
                    .unwrap_or(false),
                n.next_sibling().map(|c| c.id()),
            ),
            None => break,
        };
        if is_block {
            break;
        }
        if let Some(mut p) = tree.get_mut(p_id) {
            p.append_id(id);
        }
        cur_id = next_id;
    }
}

/// The sanitized fragment HTML — the sync **core** (M7.6): parse, rewrite
/// links/images, sandbox + wrap iframes, strip disallowed elements/attributes,
/// highlight words. `admitted` is the M7.11 `HOOK_IFRAME_WHITELISTED` host set —
/// an iframe whose src host is in it keeps the loose PHP sandbox value, the rest
/// get the restrictive one. Production read paths call [`sanitize`] (which
/// computes the set by firing the hook, runs this core, then the `HOOK_SANITIZE`
/// stage); the parity/unit tests drive this core directly (no runtime) with
/// `admitted: None`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sanitize_core(
    input: &str,
    force_remove_images: bool,
    strip_images: bool,
    has_sandbox: bool,
    bw_limit: bool,
    site_url: Option<&str>,
    highlight_words_opt: Option<&[String]>,
    admitted: Option<&BTreeSet<String>>,
    article_url: Option<&str>,
) -> String {
    let res = input.trim();
    if res.is_empty() {
        return String::new();
    }

    let html = Html::parse_document(res);
    let mut tree = html.tree;
    let Some(body) = find_body(&tree.root()) else {
        return String::new();
    };
    let body_id = body.id();

    // html5ever routes "head" elements into `<head>` even in fragment
    // parses, while libxml's `loadHTML` puts the whole fragment in `<body>`.
    // Move head children to the front of body to match — head elements are
    // all stripped later, so only bare text (lost if it stays in head)
    // can matter.
    let html_ids: Vec<NodeId> = tree.root().children().map(|c| c.id()).collect();
    for html_id in html_ids {
        let Some(html_el) = tree.get(html_id).and_then(|n| n.value().as_element()) else {
            continue;
        };
        if el_name(html_el) != "html" {
            continue;
        }
        let child_ids: Vec<NodeId> = tree
            .get(html_id)
            .map(|n| n.children().map(|c| c.id()).collect())
            .unwrap_or_default();
        for c in child_ids {
            let Some(h) = tree.get(c).and_then(|n| n.value().as_element()) else {
                continue;
            };
            if el_name(h) == "head" {
                let kids: Vec<NodeId> = tree
                    .get(c)
                    .map(|n| n.children().map(|k| k.id()).collect())
                    .unwrap_or_default();
                for k in kids.into_iter().rev() {
                    if let Some(mut b) = tree.get_mut(body_id) {
                        b.prepend_id(k);
                    }
                }
            }
        }
    }

    // Comments are stripped up front — a payload can hide inside
    // `<!-- … -->` and survive to a downstream re-parse.
    let root_id = tree.root().id();
    strip_comment_nodes(&mut tree, root_id);

    // 0. Emulate libxml2 (PHP `DOMDocument::loadHTML`) implicit markup:
    // drop leading whitespace/comments, open an implicit `<p>` for leading
    // bare text.
    apply_libxml_implicit_p(&mut tree, body_id);

    let rewrite_base = site_url.unwrap_or("http://domain.invalid/");

    // 1. Rewrite links/images (a[@href], img/source[src|srcset], video[poster]).
    rewrite_url_elements(
        &mut tree,
        body_id,
        rewrite_base,
        article_url,
        force_remove_images,
        strip_images,
        bw_limit,
    );

    // 2. iframes: sandbox.
    process_iframes(&mut tree, body_id, admitted);

    // 3. Strip disallowed elements (whole subtree) + disallowed attributes.
    strip_harmful_tags(&mut tree, body_id, &allowed_elements(has_sandbox));

    // 4. Wrap surviving iframes in <div class="embed-responsive">
    // (Sanitizer.php: the second `//iframe` pass, after strip_harmful_tags).
    wrap_iframes_in_div(&mut tree, body_id);

    // 5. Highlight words (if the feed has any).
    if let Some(words) = highlight_words_opt
        && !words.is_empty()
    {
        highlight_words(&mut tree, body_id, words);
    }

    // Serialize the body's children (the fragment), iteratively.
    let mut out = String::new();
    if let Some(body) = tree.get(body_id) {
        for child in body.children() {
            serialize_node(&child, &mut out);
        }
    }
    out
}

/// Pass 1: rewrite `href`/`src`/`srcset`/`poster`, decorate `<a>`/`<img>`,
/// replace elements whose source is invalid, and strip images on request.
fn rewrite_url_elements(
    tree: &mut Tree<Node>,
    root_id: NodeId,
    base: &str,
    article_url: Option<&str>,
    force_remove_images: bool,
    strip_images: bool,
    bw_limit: bool,
) {
    let mut stack = vec![root_id];
    while let Some(node_id) = stack.pop() {
        // The PHP xpath: (//a[@href]|//img[@src|@srcset]|//source[@src|@srcset]
        // |//video[@poster]).
        let needs_rewrite = if let Some(el) = tree.get(node_id).and_then(|n| n.value().as_element())
        {
            let name = lower(&el_name(el));
            let has = |k: &str| el.attrs.get(&attr_name(k)).is_some();
            match name.as_str() {
                "a" => has("href"),
                "img" | "source" => has("src") || has("srcset"),
                "video" => has("poster"),
                _ => false,
            }
        } else {
            false
        };
        if needs_rewrite {
            rewrite_single_element(
                tree,
                node_id,
                base,
                article_url,
                force_remove_images,
                strip_images,
                bw_limit,
            );
        }
        if let Some(n) = tree.get(node_id) {
            for c in n.children() {
                stack.push(c.id());
            }
        }
    }
}

/// Rewrite a single link/image element in place (or replace it).
fn rewrite_single_element(
    tree: &mut Tree<Node>,
    node_id: NodeId,
    base: &str,
    article_url: Option<&str>,
    force_remove_images: bool,
    strip_images: bool,
    bw_limit: bool,
) {
    let Some(el) = tree.get(node_id).and_then(|n| n.value().as_element()) else {
        return;
    };
    let name = lower(&el_name(el));

    // Read all URL-bearing attributes up front (as owned Strings).
    let get = |k: &str| -> Option<String> { el.attrs.get(&attr_name(k)).map(|s| s.to_string()) };
    let href = get("href");
    let src = get("src");
    let srcset = get("srcset");
    let poster = get("poster");
    let sizes = get("sizes");

    // href (a)
    if let Some(href) = href {
        // Links to a part of the article (e.g. footnotes) open the article
        // instead of the site.
        let href_base = if href.starts_with('#') {
            article_url.unwrap_or(base)
        } else {
            base
        };
        // PHP: `setAttribute('href', rewrite_relative(...))` — a failed
        // rewrite coerces `false` to the empty string (href="").
        match rewrite_relative(href_base, &href, &name, "href", "") {
            Some(u) => set_attr(tree, node_id, "href", libxml_space_encode(&u)),
            None => set_attr(tree, node_id, "href", String::new()),
        }
        set_attr(tree, node_id, "rel", "noopener noreferrer".to_string());
        set_attr(tree, node_id, "target", "_blank".to_string());
    }

    let mut should_replace_element = false;
    let mut src_valid = true;

    if let Some(src) = src {
        match rewrite_relative(base, &src, &name, "src", "") {
            Some(u) if u.to_lowercase().starts_with("data:") => {
                set_attr(tree, node_id, "src", libxml_space_encode(&u));
            }
            Some(u) if !has_disallowed_ip(&u) => {
                set_attr(tree, node_id, "src", libxml_space_encode(&u));
            }
            _ => {
                should_replace_element = true;
                src_valid = false;
            }
        }
    }

    if let Some(srcset) = srcset {
        let mut validated: Vec<(String, String)> = Vec::new();
        for (url, size) in decode_srcset(&srcset) {
            if let Some(u) = rewrite_relative(base, &url, &name, "srcset", "")
                && !has_disallowed_ip(&u)
            {
                validated.push((u, size));
            }
        }
        if !validated.is_empty() {
            set_attr(tree, node_id, "srcset", encode_srcset(&validated));
            should_replace_element = false;
        } else {
            remove_attr(tree, node_id, "srcset");
        }
    }

    // Replace with escaped text if 'src' and 'srcset' are both invalid.
    if should_replace_element {
        let mut html = String::new();
        if let Some(n) = tree.get(node_id) {
            serialize_node(&n, &mut html);
        }
        if tree.get(node_id).is_some_and(|n| n.parent().is_some()) {
            let text_id = new_text_id(tree, html);
            if let Some(mut n) = tree.get_mut(node_id) {
                n.insert_id_before(text_id);
                n.detach();
            }
        }
        return;
    }

    // Drop 'src' if invalid and the element wasn't replaced.
    if !src_valid {
        remove_attr(tree, node_id, "src");
    }

    // A `source` can load images via srcset alone; when images are stripped,
    // hoist any nested children out, then remove the element.
    let has_src_attr = tree
        .get(node_id)
        .and_then(|n| n.value().as_element())
        .is_some_and(|e| e.attrs.get(&attr_name("src")).is_some());
    if name == "source"
        && !has_src_attr
        && (strip_images || force_remove_images || bw_limit)
        && tree.get(node_id).is_some_and(|n| n.parent().is_some())
    {
        if let Some(mut n) = tree.get_mut(node_id) {
            while let Some(first) = n.first_child() {
                let first_id = first.id();
                n.insert_id_before(first_id);
            }
            n.detach();
        }
        return;
    }

    if name == "img" {
        set_attr(tree, node_id, "referrerpolicy", "no-referrer".to_string());
        set_attr(tree, node_id, "loading", "lazy".to_string());
    }

    // 'sizes="auto"' lays the image out at a 300x150 placeholder unless width
    // and height survive; both are stripped, so drop a leading 'auto' token.
    if let Some(sizes) = sizes {
        let stripped = sizes_auto_re().replace(&sizes, "");
        let trimmed = crate::util::php_trim(&stripped);
        if trimmed.is_empty() {
            remove_attr(tree, node_id, "sizes");
        } else {
            set_attr(tree, node_id, "sizes", trimmed.to_string());
        }
    }

    if let Some(poster) = poster {
        match rewrite_relative(base, &poster, &name, "poster", "") {
            Some(u) if !has_disallowed_ip(&u) => set_attr(tree, node_id, "poster", u),
            _ => remove_attr(tree, node_id, "poster"),
        }
    }

    // STRIP_IMAGES / bw_limit / force_remove_images: replace the image with a
    // <p><a href=src>src</a></p>.
    let has_src = tree
        .get(node_id)
        .and_then(|n| n.value().as_element())
        .is_some_and(|e| e.attrs.get(&attr_name("src")).is_some());
    if has_src && (strip_images || force_remove_images || bw_limit) {
        let src = tree
            .get(node_id)
            .and_then(|n| n.value().as_element())
            .and_then(|e| e.attrs.get(&attr_name("src")))
            .map(|s| s.to_string())
            .unwrap_or_default();
        let a_id = new_element_id(
            tree,
            "a",
            &[
                ("href".into(), src.clone()),
                ("target".into(), "_blank".into()),
                ("rel".into(), "noopener noreferrer".into()),
            ],
        );
        let text_id = new_text_id(tree, src);
        if let Some(mut a) = tree.get_mut(a_id) {
            a.append_id(text_id);
        }
        let p_id = new_element_id(tree, "p", &[]);
        if let Some(mut p) = tree.get_mut(p_id) {
            p.append_id(a_id);
        }
        if name == "source" {
            // replace the parent (picture) with the <p>
            let picture_id = tree.get(node_id).and_then(|n| n.parent()).map(|p| p.id());
            if let Some(picture_id) = picture_id
                && let Some(mut picture) = tree.get_mut(picture_id)
            {
                picture.insert_id_before(p_id);
                picture.detach();
            }
        } else {
            if let Some(mut n) = tree.get_mut(node_id) {
                n.insert_id_before(p_id);
                n.detach();
            }
        }
    }
}

/// Pass 2: sandbox iframes.
fn process_iframes(tree: &mut Tree<Node>, root_id: NodeId, admitted: Option<&BTreeSet<String>>) {
    let mut stack = vec![root_id];
    while let Some(node_id) = stack.pop() {
        if let Some(el) = tree.get(node_id).and_then(|n| n.value().as_element())
            && el_name(el) == "iframe"
        {
            // M7.11 — an iframe whose src host a plugin admitted via
            // `HOOK_IFRAME_WHITELISTED` (in `admitted`) keeps the loose
            // PHP sandbox value (the M5a.3 residual); the rest get the
            // restrictive one (Sanitizer.php). The `allow` attribute the
            // reference also sets is stripped later (a disallowed attr).
            let src = el
                .attrs
                .get(&attr_name("src"))
                .map(|v| v.to_string())
                .unwrap_or_default();
            let sandbox = if admitted.is_some_and(|s| s.contains(&url_host(&src))) {
                "allow-scripts allow-same-origin allow-popups allow-popups-to-escape-sandbox"
            } else {
                "allow-scripts"
            };
            set_attr(tree, node_id, "sandbox", sandbox.to_string());
        }
        if let Some(n) = tree.get(node_id) {
            for c in n.children() {
                stack.push(c.id());
            }
        }
    }
}

/// `Sanitizer::iframe_whitelisted` — true when a plugin hooks
/// `HOOK_IFRAME_WHITELISTED` for the iframe's `src` host (the PHP passes
/// `parse_url($src, PHP_URL_HOST)` — the host, which `af_youtube_embed` matches
/// against its `YOUTUBE_HOSTS` list). A `src` with no host can't be a
/// whitelisted iframe, so it short-circuits to false.
pub async fn iframe_whitelisted(plugins: &mut HostCtx, src: &str) -> bool {
    let Some(parts) = parse_url(src) else {
        return false;
    };
    // Only http(s) frames can be whitelisted (`javascript://www.youtube.com/`
    // has a whitelisted host too); protocol-relative (no scheme) still counts.
    if let Some(scheme) = &parts.scheme
        && !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https")
    {
        return false;
    }
    // No userinfo: `https://evil.example\\@www.youtube.com/` reads as
    // youtube here but loads evil.example in the frame.
    if parts.has_userinfo {
        return false;
    }
    let host = parts
        .host
        .map(|h| h.trim_matches(|c| c == '[' || c == ']').to_string())
        .unwrap_or_default();
    if host.is_empty() {
        return false;
    }
    let plugin_host = plugins.host_arc();
    for idx in plugins.hook_order(HOOK_IFRAME_WHITELISTED) {
        if plugin_host
            .plugin(idx)
            .hook_iframe_whitelisted(plugins, &host)
            .await
        {
            return true;
        }
    }
    false
}

/// The iframe `src` attributes of a fragment (sync — the parse `Document` is
/// dropped before return, so no [`NodeRef`] escapes into the async context).
/// M7.11 uses this to compute the `HOOK_IFRAME_WHITELISTED` decisions without
/// holding a (non-`Send`) parse tree across an `await`.
fn collect_iframe_srcs(input: &str) -> Vec<String> {
    let html = Html::parse_document(input.trim());
    let doc = html.tree.root();
    let Some(body) = find_body(&doc) else {
        return Vec::new();
    };
    let mut stack = vec![body];
    let mut out = Vec::new();
    while let Some(node) = stack.pop() {
        if let Some(el) = node.value().as_element()
            && el_name(el) == "iframe"
            && let Some(src) = el.attrs.get(&attr_name("src"))
        {
            out.push(src.to_string());
        }
        for c in node.children() {
            stack.push(c);
        }
    }
    out
}

/// `parse_url($src, PHP_URL_HOST)` — the iframe src's host (IPv6 brackets
/// stripped, `""` when absent). Split out so the plugin system (M7.6/M7.11)
/// can feed it to `HOOK_IFRAME_WHITELISTED`.
pub(crate) fn url_host(src: &str) -> String {
    parse_url(src)
        .and_then(|p| p.host)
        .map(|h| h.trim_matches(|c| c == '[' || c == ']').to_string())
        .unwrap_or_default()
}

/// The `HOOK_SANITIZE` stage (M7.6): every active plugin that registered
/// the hook gets the sanitized fragment (`std::mem::take` — no clone),
/// mutates it, and the result is written back in hook order. PHP mutates
/// the shared `DOMDocument` in place; the composition is the same (each
/// hook sees the previous hooks' output). `site_url`/`allowed_elements`/
/// `disallowed_attributes`/`article_id` are the fixed hook contract
/// (M7.1); a `None` site URL is passed as `""` (PHP's `null` → `''` in the
/// hook arguments is not reachable here — the call sites pass the feed
/// site URL or `None` → PHP's sanitize defaults to the base URL; the hook
/// receives what PHP's `HOOK_SANITIZE` receives, i.e. the `$site_url`
/// argument as-is).
/// The full read-side sanitize pipeline (M7.6): [`sanitize_core`] followed
/// by the `HOOK_SANITIZE` stage — every active plugin that registered the
/// hook gets the fragment (`std::mem::take` hand-off, no clone) and mutates
/// it in hook order (PHP mutates the shared `DOMDocument`; the composition
/// is the same — each hook sees the previous hooks' output). Production read
/// paths call this, not [`sanitize_core`], so the hook stage cannot be
/// skipped. `site_url: None` → `""` in the hook contract (the core uses its
/// own base-URL default for `rewrite_base`).
#[allow(clippy::too_many_arguments)] // mirrors the core's 7 + article_id + plugin ctx
pub async fn sanitize(
    input: &str,
    force_remove_images: bool,
    strip_images: bool,
    has_sandbox: bool,
    bw_limit: bool,
    site_url: Option<&str>,
    highlight_words_opt: Option<&[String]>,
    article_id: i32,
    mut plugins: Option<&mut HostCtx>,
    article_url: Option<&str>,
) -> String {
    // M7.11 — compute the `HOOK_IFRAME_WHITELISTED` decisions (the admitted
    // host set) before the core runs. The srcs are plain `String`s, so no
    // (non-`Send`) parse tree is held across the await that fires the hook.
    let mut admitted: BTreeSet<String> = BTreeSet::new();
    if has_sandbox && let Some(plugins) = plugins.as_mut() {
        for src in collect_iframe_srcs(input) {
            if iframe_whitelisted(plugins, &src).await {
                admitted.insert(url_host(&src));
            }
        }
    }
    let mut out = sanitize_core(
        input,
        force_remove_images,
        strip_images,
        has_sandbox,
        bw_limit,
        site_url,
        highlight_words_opt,
        Some(&admitted),
        article_url,
    );
    if let Some(plugins) = plugins {
        let order = plugins.hook_order(HOOK_SANITIZE);
        if !order.is_empty() {
            let site = site_url.unwrap_or("").to_string();
            let allowed: Vec<String> = ALLOWED_ELEMENTS.iter().map(|s| s.to_string()).collect();
            let disallowed: Vec<String> = DISALLOWED_ATTRIBUTES
                .iter()
                .map(|s| s.to_string())
                .collect();
            let host = plugins.host_arc();
            for idx in order {
                let mut d = std::mem::take(&mut out);
                host.plugin(idx)
                    .hook_sanitize(plugins, &mut d, &site, &allowed, &disallowed, article_id)
                    .await;
                out = d;
            }
        }
    }
    out
}

/// Wrap surviving iframes in `<div class="embed-responsive">` (Sanitizer.php:
/// the second `//iframe` pass, runs after strip_harmful_tags).
fn wrap_iframes_in_div(tree: &mut Tree<Node>, root_id: NodeId) {
    let mut stack = vec![root_id];
    let mut iframes: Vec<NodeId> = Vec::new();
    while let Some(id) = stack.pop() {
        if tree
            .get(id)
            .and_then(|n| n.value().as_element())
            .map(|e| el_name(e) == "iframe")
            .unwrap_or(false)
        {
            iframes.push(id);
        }
        if let Some(n) = tree.get(id) {
            for c in n.children() {
                stack.push(c.id());
            }
        }
    }
    for iframe in iframes {
        let div_id = new_element_id(tree, "div", &[("class".into(), "embed-responsive".into())]);
        if let Some(mut n) = tree.get_mut(iframe) {
            n.insert_id_before(div_id);
        }
        if let Some(mut div) = tree.get_mut(div_id) {
            div.append_id(iframe);
        }
    }
}

/// Pass 3: drop disallowed elements (whole subtree) and disallowed attributes.
/// Strip every comment node (the tree walk of [`strip_harmful_tags`]).
fn strip_comment_nodes(tree: &mut Tree<Node>, root_id: NodeId) {
    let mut stack = vec![root_id];
    while let Some(node_id) = stack.pop() {
        let Some(n) = tree.get(node_id) else {
            continue;
        };
        let kids: Vec<NodeId> = n.children().map(|c| c.id()).collect();
        for k in kids {
            let is_comment = tree
                .get(k)
                .is_some_and(|c| matches!(c.value(), Node::Comment(_)));
            if is_comment {
                if let Some(mut c) = tree.get_mut(k) {
                    c.detach();
                }
            } else {
                stack.push(k);
            }
        }
    }
}

/// Raw-text elements: browsers read their content as raw text, libxml2
/// (iframe: before 2.14) as markup, so anything left inside could close the
/// element early. Children are emptied before the allowed/disallowed walk.
const RAW_TEXT_ELEMENTS: &[&str] = &[
    "iframe",
    "noembed",
    "noframes",
    "noscript",
    "plaintext",
    "script",
    "style",
    "template",
    "textarea",
    "title",
    "xmp",
];

fn strip_harmful_tags(tree: &mut Tree<Node>, root_id: NodeId, allowed: &BTreeSet<String>) {
    // Empty raw-text elements first (PHP's pre-pass in `strip_harmful_tags`).
    let mut stack = vec![root_id];
    while let Some(node_id) = stack.pop() {
        if let Some(el) = tree.get(node_id).and_then(|n| n.value().as_element())
            && RAW_TEXT_ELEMENTS.contains(&lower(&el_name(el)).as_str())
        {
            let kids: Vec<NodeId> = tree
                .get(node_id)
                .map(|n| n.children().map(|c| c.id()).collect())
                .unwrap_or_default();
            for k in kids {
                if let Some(mut n) = tree.get_mut(k) {
                    n.detach();
                }
            }
        }
        if let Some(n) = tree.get(node_id) {
            for c in n.children() {
                stack.push(c.id());
            }
        }
    }

    let mut stack = vec![root_id];
    while let Some(node_id) = stack.pop() {
        let is_disallowed = if let Some(el) = tree.get(node_id).and_then(|n| n.value().as_element())
        {
            let name = lower(&el_name(el));
            let disallowed = !allowed.contains(&name);
            if !disallowed {
                drop_disallowed_attrs(tree, node_id);
            }
            disallowed
        } else {
            false
        };
        if is_disallowed {
            if let Some(mut n) = tree.get_mut(node_id) {
                n.detach();
            }
            continue; // do not descend into the removed subtree
        }
        if let Some(n) = tree.get(node_id) {
            for c in n.children() {
                stack.push(c.id());
            }
        }
    }
}

fn drop_disallowed_attrs(tree: &mut Tree<Node>, node_id: NodeId) {
    let to_remove: Vec<QualName> = {
        let el = match tree.get(node_id).and_then(|n| n.value().as_element()) {
            Some(e) => e,
            None => return,
        };
        let mut names = Vec::new();
        for (exp_name, value) in el.attrs.iter() {
            let lname = exp_name.local.to_string().to_ascii_lowercase();
            let is_on = lname.starts_with("on");
            let is_data = lname.starts_with("data-");
            // dojo.parser creates widgets from these and compiles their other
            // attributes into functions.
            let is_dojo = lname.contains("dojo") || lname == "jsid" || lname == "widgetid";
            let is_js_href = lname == "href" && value_starts_with_js(value);
            let in_list = DISALLOWED_ATTRIBUTES.contains(&lname.as_str());
            if is_on || is_data || is_dojo || is_js_href || in_list {
                names.push(exp_name.clone());
            }
        }
        names
    };
    // IndexMap::remove is a swap-remove (it moves the last entry into the
    // vacated slot); shift_remove keeps the surviving attribute order, which
    // the PHP DOM output (and the tests) depends on.
    if let Some(mut n) = tree.get_mut(node_id)
        && let Node::Element(el) = n.value()
    {
        for name in &to_remove {
            el.attrs.shift_remove(name);
        }
    }
}

fn value_starts_with_js(value: &str) -> bool {
    let v = value.trim_start().to_ascii_lowercase();
    v.starts_with("javascript:")
}

/// `Sanitizer::highlight_words_str` — highlight words in an HTML *string*
/// (PHP wraps the input in `<span>…</span>`, highlights, and returns the
/// body content; if no text node was replaced the input is returned
/// unchanged).
pub fn highlight_words_str(input: &str, words: &[String]) -> String {
    let html = Html::parse_document(&format!("<span>{input}</span>"));
    let mut tree = html.tree;
    let Some(body) = find_body(&tree.root()) else {
        return input.to_string();
    };
    let body_id = body.id();
    if highlight_words(&mut tree, body_id, words) {
        let mut out = String::new();
        if let Some(body) = tree.get(body_id) {
            for c in body.children() {
                serialize_node(&c, &mut out);
            }
        }
        out
    } else {
        input.to_string()
    }
}

/// Case-insensitive find (PHP `mb_stripos`): `(byte_pos, byte_len)` of the
/// first occurrence of `needle` in `hay` under Unicode case folding.
fn ci_find(hay: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    let lower = hay.to_lowercase();
    if lower.len() == hay.len() {
        return lower.find(needle).map(|pos| (pos, needle.len()));
    }
    // Fallback for non-length-preserving folds: char-level, 1-to-1 folding.
    let h: Vec<char> = hay.chars().collect();
    let n: Vec<char> = needle.chars().collect();
    let hl: Vec<char> = h.iter().map(|c| c.to_lowercase().next().unwrap()).collect();
    for i in 0..=h.len().saturating_sub(n.len()) {
        if hl[i..i + n.len()] == n[..] {
            let byte_pos: usize = h[..i].iter().map(|c| c.len_utf8()).sum();
            let byte_len: usize = h[i..i + n.len()].iter().map(|c| c.len_utf8()).sum();
            return Some((byte_pos, byte_len));
        }
    }
    None
}

/// Pass 4: `Sanitizer::highlight_words` — wrap *all* case-insensitive
/// occurrences of each word in each text node in `<span class="highlight">`
/// (original case of the matched text preserved). Returns `true` if any text
/// node was replaced (the PHP `rv`). Iterative.
pub fn highlight_words(tree: &mut Tree<Node>, root_id: NodeId, words: &[String]) -> bool {
    let mut rv = false;
    for word in words {
        if word.is_empty() {
            continue; // PHP would loop forever on an empty word
        }
        let w = word.to_lowercase();
        // Snapshot the text nodes (PHP's `//*/text()`, re-evaluated per word
        // so splits from earlier words are visible).
        let mut stack = vec![root_id];
        let mut nodes: Vec<NodeId> = Vec::new();
        while let Some(id) = stack.pop() {
            if tree.get(id).and_then(|n| n.value().as_text()).is_some() {
                nodes.push(id);
            }
            if let Some(n) = tree.get(id) {
                for c in n.children() {
                    stack.push(c.id());
                }
            }
        }
        for node_id in nodes {
            let text: String = tree
                .get(node_id)
                .and_then(|n| n.value().as_text())
                .map(|t| t.text.to_string())
                .unwrap_or_default();
            let mut frag: Vec<NodeId> = Vec::new();
            let mut rest = text;
            while let Some((pos, len)) = ci_find(&rest, &w) {
                frag.push(new_text_id(tree, rest[..pos].to_string()));
                let matched = &rest[pos..pos + len];
                let highlight =
                    new_element_id(tree, "span", &[("class".into(), "highlight".into())]);
                let text_id = new_text_id(tree, matched.to_string());
                if let Some(mut h) = tree.get_mut(highlight) {
                    h.append_id(text_id);
                }
                frag.push(highlight);
                rest = rest[pos + len..].to_string();
            }
            if !rest.is_empty() {
                frag.push(new_text_id(tree, rest));
            }
            // replace the node with the fragment's children (in order)
            for id in &frag {
                if let Some(mut n) = tree.get_mut(node_id) {
                    n.insert_id_before(*id);
                }
            }
            if let Some(mut n) = tree.get_mut(node_id) {
                n.detach();
            }
            rv = true;
        }
    }
    rv
}

// ---------------------------------------------------------------------------
// URL validation (UrlHelper)
// ---------------------------------------------------------------------------

/// URL components, mirroring PHP `parse_url()`. Absent fields are `None`; the
/// `port` field is `Some("")` when the caller explicitly set an empty port
/// (`rewrite_relative` does), which `build_url` renders as a bare `:`.
#[derive(Debug, Clone, Default)]
struct UrlParts {
    scheme: Option<String>,
    host: Option<String>,
    /// The authority carried `user[:pass]@` (PHP `parse_url` sets `user`/`pass`).
    has_userinfo: bool,
    port: Option<String>,
    path: Option<String>,
    query: Option<String>,
    fragment: Option<String>,
}

/// Lenient port of PHP `parse_url()` for the URL shapes the sanitizer sees.
/// Returns `None` where PHP returns `false`: empty authority after
/// `scheme://`, a non-numeric port, or a control character in the
/// scheme/authority. (PHP is otherwise lenient: spaces in hosts and relative
/// paths parse fine; the strictness lives in `validate`'s `filter_var` gate.)
fn parse_url(url: &str) -> Option<UrlParts> {
    if url.is_empty() {
        return Some(UrlParts {
            path: Some(String::new()),
            ..Default::default()
        });
    }
    let bad = url
        .chars()
        .take_while(|&c| !matches!(c, '/' | '?' | '#'))
        .any(|c| (c as u32) < 0x20 || c == '\u{7f}');
    if bad {
        return None;
    }

    // Fragment: first '#' (not inside an IPv6 bracket).
    let mut rest = url;
    let mut fragment: Option<String> = None;
    let mut in_brackets = false;
    let mut hash_pos = None;
    for (i, c) in url.char_indices() {
        match c {
            '[' => in_brackets = true,
            ']' => in_brackets = false,
            '#' if !in_brackets => {
                hash_pos = Some(i);
                break;
            }
            _ => {}
        }
    }
    if let Some(i) = hash_pos {
        fragment = Some(url[i + 1..].to_string());
        rest = &url[..i];
    }

    // Authority present: `scheme://...` or `//...`.
    let scheme_end = rest.find(':').filter(|&i| {
        let pre = &rest[..i];
        !pre.is_empty()
            && pre.bytes().next().unwrap().is_ascii_alphabetic()
            && pre[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
    });
    let has_authority = match scheme_end {
        Some(i) => rest[i + 1..].starts_with("//"),
        None => rest.starts_with("//"),
    };

    // Query: first '?' after the authority start (or in the relative part).
    let auth_start = if has_authority {
        scheme_end.map(|i| i + 3).unwrap_or(2)
    } else {
        0
    };
    let mut query: Option<String> = None;
    if let Some(i) = rest[auth_start..].find('?') {
        let qi = auth_start + i;
        query = Some(rest[qi + 1..].to_string());
        rest = &rest[..qi];
    }

    let mut parts = UrlParts::default();
    if let Some(i) = scheme_end {
        parts.scheme = Some(rest[..i].to_string());
    }

    if has_authority {
        let auth = &rest[auth_start..];
        if auth.is_empty() {
            return None; // PHP: parse_url("http://") === false
        }
        // host[:port][/path]
        let (hostport, path) = match auth.find('/') {
            Some(i) => (&auth[..i], Some(auth[i..].to_string())),
            None => (auth, None),
        };
        parts.has_userinfo = hostport.contains('@');
        let (host, port) = if hostport.starts_with('[') {
            // IPv6 literal: host keeps the brackets, as PHP does.
            match hostport.find(']') {
                Some(j) => {
                    let after = &hostport[j + 1..];
                    let port = after.strip_prefix(':').map(|p| p.to_string());
                    (hostport[..=j].to_string(), port)
                }
                // PHP parses "[::1/" leniently (host "[:", port "1"): treat
                // the first ':' after '[' as the port separator.
                None => match hostport.find(':') {
                    Some(i) => (
                        hostport[..i].to_string(),
                        Some(hostport[i + 1..].to_string()),
                    ),
                    None => (hostport.to_string(), None),
                },
            }
        } else {
            match hostport.find(':') {
                Some(i) => (
                    hostport[..i].to_string(),
                    Some(hostport[i + 1..].to_string()),
                ),
                None => (hostport.to_string(), None),
            }
        };
        if let Some(port) = &port
            && !port.is_empty()
            && !port.bytes().all(|b| b.is_ascii_digit())
        {
            return None; // PHP: parse_url("http://x:abc/") === false
        }
        parts.host = Some(host);
        parts.port = port.filter(|p| !p.is_empty());
        parts.path = path;
    } else if let Some(i) = scheme_end {
        // scheme without authority: rest after ':' is the (opaque) path.
        parts.path = Some(rest[i + 1..].to_string());
    } else if !rest.is_empty() {
        parts.path = Some(rest.to_string());
    }
    parts.query = query;
    parts.fragment = fragment;
    Some(parts)
}

/// `UrlHelper::build_url` (scheme://host[:port][path][?query][#fragment]); the
/// presence of the `port` key — even empty — emits a bare `:`.
fn build_url(p: &UrlParts) -> String {
    let mut out = format!(
        "{}://{}",
        p.scheme.as_deref().unwrap_or(""),
        p.host.as_deref().unwrap_or("")
    );
    if let Some(port) = &p.port {
        out.push(':');
        out.push_str(port);
    }
    if let Some(path) = &p.path {
        out.push_str(path);
    }
    if let Some(query) = &p.query {
        out.push('?');
        out.push_str(query);
    }
    if let Some(fragment) = &p.fragment {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

/// Port of `UrlHelper::validate` (non-extended). Returns the validated URL —
/// rebuilt from `parse_url` tokens, so the original scheme/host case and raw
/// (non-encoded) path characters are preserved — or `None`.
pub(crate) fn validate(url: &str) -> Option<String> {
    let url = crate::util::clean_str(url);
    let url = if url.starts_with("//") {
        format!("https:{url}")
    } else {
        url
    };
    let mut parts = parse_url(&url)?;
    let host = parts.host.as_deref().filter(|h| !h.is_empty())?;
    let scheme = parts.scheme.as_deref().unwrap_or("").to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    // IDN host -> punycode (PHP: idn_to_ascii, UTS46 non-transitional).
    let host_out = if !host.is_ascii() {
        match url::Url::parse(&format!("http://{host}/")) {
            Ok(u) => u.host_str()?.to_string(),
            Err(_) => return None,
        }
    } else {
        host.to_string()
    };
    // filter_var(FILTER_VALIDATE_URL) host charset (after punycode).
    if !host_out
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    {
        return None;
    }
    // The filter_var gate runs on the path-encoded variant
    // (rawurldecode+rawurlencode per segment); a failed parse rejects.
    let mut filter_parts = parts.clone();
    if let Some(path) = &parts.path {
        filter_parts.path = Some(
            path.split('/')
                .map(|seg| rawurlencode(&rawurldecode(seg)))
                .collect::<Vec<_>>()
                .join("/"),
        );
    }
    let filter_url = build_url(&filter_parts);
    // (url::Url::parse also rejects out-of-range ports, like filter_var.)
    if url::Url::parse(&filter_url).is_err() {
        return None;
    }
    parts.host = Some(host_out);
    Some(build_url(&parts))
}

/// `rawurldecode` (PHP): decode %XX byte sequences, keep the rest.
fn rawurldecode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && b[i + 1].is_ascii_hexdigit()
            && b[i + 2].is_ascii_hexdigit()
        {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// libxml serialization quirk we must reproduce for byte-parity with PHP.
///
/// The reference sanitizer sets `href`/`src` to the value returned by
/// `rewrite_relative` — which keeps a literal space intact (verified against the
/// oracle: `rewrite_relative("…/en/", " https://…")` returns the space, not
/// `%20`). The `%20` only appears when libxml serializes the DOM: its
/// `saveHTML()` percent-encodes literal spaces in **URI attributes (`href` and
/// `src`) only** — `class`/`title`/`alt`/`data-*` and even `poster` keep literal
/// spaces. Our html5ever serializer keeps the space literal everywhere, so on a
/// feed whose href carries a stray space (WordPress emits `href=" https://…"`)
/// the output would diverge. Encode the space at the point the URL is finalized
/// so the serialized HTML matches PHP byte-for-byte. Only the space (0x20) is
/// affected; well-formed URLs have none, so this is a no-op in practice except
/// for such malformed inputs.
fn libxml_space_encode(url: &str) -> String {
    url.replace(' ', "%20")
}

/// Port of `UrlHelper::rewrite_relative`: convert a (possibly) relative URL
/// to an absolute one against `base_url`, with scheme/element exceptions, and
/// validate it. Returns `None` on failure. Mirrors the PHP algorithm —
/// including its deliberate *absence* of RFC 3986 dot-segment resolution.
pub(crate) fn rewrite_relative(
    base_url: &str,
    rel_url: &str,
    owner_element: &str,
    owner_attribute: &str,
    content_type: &str,
) -> Option<String> {
    if rel_url.is_empty() {
        return Some(base_url.to_string());
    }
    let mut rel = parse_url(rel_url)?;

    if rel.host.as_deref().filter(|h| !h.is_empty()).is_some()
        && rel.scheme.as_deref().filter(|s| !s.is_empty()).is_some()
    {
        return validate(rel_url);
    }
    if rel_url.starts_with("//") {
        return validate(&format!("https:{rel_url}"));
    }
    let scheme = rel.scheme.as_deref().unwrap_or("");
    // Extra schemes for <a href>.
    if EXTRA_HREF_SCHEMES.contains(&scheme) && owner_element == "a" && owner_attribute == "href" {
        return Some(rel_url.to_string());
    }
    // Extra schemes for links with a feed-specified content type (enclosures).
    if !content_type.is_empty()
        && EXTRA_SCHEMES_BY_CONTENT_TYPE
            .iter()
            .any(|(ct, ss)| *ct == content_type && ss.iter().any(|s| s == &scheme))
    {
        return Some(rel_url.to_string());
    }
    // Limited subset of inline base64-encoded images for <img src>.
    if scheme == "data"
        && rel
            .path
            .as_deref()
            .is_some_and(|p| data_uri_re().is_match(p))
        && owner_element == "img"
        && owner_attribute == "src"
    {
        return Some(rel_url.to_string());
    }

    // Relative: borrow scheme/host/port from the base, resolve the path as
    // PHP does (dirname() of the base path, "./" stripping, no dot-segments).
    let base = parse_url(base_url).unwrap_or_default();
    rel.scheme = Some(base.scheme.clone().unwrap_or_default());
    rel.host = Some(base.host.clone().unwrap_or_default());
    rel.port = Some(base.port.clone().unwrap_or_default());
    if let Some(path) = rel.path.as_deref().filter(|p| !p.is_empty()) {
        let mut base_path = base.path.clone().unwrap_or_default();
        if !base_path.ends_with('/') {
            base_path = with_trailing_slash(&php_dirname(&base_path));
        }
        if let Some(stripped) = path.strip_prefix("./") {
            rel.path = Some(format!("{base_path}{stripped}"));
        } else if !path.starts_with('/') {
            rel.path = Some(format!("{base_path}{path}"));
        }
    } else {
        // No path of its own ("#footnote" or "?page=2"): refers to the base
        // document (RFC 3986 section 5.2.2); keep the base query only if
        // the relative URL has none of its own.
        rel.path = base.path.clone();
        if rel.query.is_none() && base.query.is_some() {
            rel.query = base.query.clone();
        }
    }
    validate(&build_url(&rel))
}

/// PHP `dirname()` for URL paths: "/feed" -> "/", "/feed/" -> "/",
/// "feed" -> ".", "" -> "", "/" -> "/".
fn php_dirname(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) => "/".to_string(),
        Some(i) => trimmed[..i].to_string(),
        None => {
            if path.starts_with('/') {
                "/".to_string()
            } else if path.is_empty() {
                String::new()
            } else {
                ".".to_string()
            }
        }
    }
}

/// `rawurlencode` (PHP): encode everything except `A-Za-z0-9_.~-`.
fn rawurlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Port of `UrlHelper::has_disallowed_ip` (no DNS resolution). Returns true
/// if the URL's host is a disallowed IP: localhost; reserved ranges
/// (0/8, 127/8, 169.254/16, 224/4, broadcast — any port); private ranges
/// (10/8, 172.16/12, 192.168/16 — non-standard ports only); IPv6 loopback /
/// unspecified / fe80::/10 (any port) and fc00::/7 ULA (non-standard ports).
/// IP literals are canonicalized the way PHP does (`filter_var(
/// FILTER_VALIDATE_IP)` first, then octal/hex/decimal `canonicalize_ipv4_
/// literal`) so `0177.0.0.1` / `0x7f.0.0.1` / `2130706433` all mean 127.0.0.1.
fn has_disallowed_ip(url: &str) -> bool {
    let parts = match parse_url(url) {
        Some(p) => p,
        None => return false, // PHP: parse_url false -> empty host -> false
    };
    let host = match parts.host {
        Some(h) if !h.is_empty() => h,
        _ => return false,
    };
    let host = host
        .to_ascii_lowercase()
        .trim_matches(|c| c == '[' || c == ']' || c == '.')
        .to_string();
    let port = parts.port.as_deref();
    let is_standard_port = port.map(|p| p == "80" || p == "443").unwrap_or(true);

    if host.is_empty() || host == "localhost" {
        return true;
    }

    let mut ips: Vec<std::net::IpAddr> = Vec::new();
    if let Some(ip) = strict_ip_literal(&host) {
        ips.push(ip);
    } else if let Some(ip) = canonicalize_ipv4_literal(&host) {
        ips.push(std::net::IpAddr::V4(ip));
    }
    // No DNS resolution in the sanitizer context (validate_resolved_ip=false);
    // with no IPs found PHP returns !$validate_resolved_ip == false.
    if ips.is_empty() {
        return false;
    }

    for ip in ips {
        match ip {
            std::net::IpAddr::V4(v4) => {
                if v4_disallowed(&v4, is_standard_port) {
                    return true;
                }
            }
            std::net::IpAddr::V6(v6) => {
                let o = v6.octets();
                // ::1 (loopback), :: (unspecified), fe80::/10 (link-local)
                if v6.is_loopback()
                    || v6.is_unspecified()
                    || (o[0] == 0xfe && (o[1] & 0xc0) == 0x80)
                {
                    return true;
                }
                // Unwrap IPv4-mapped IPv6 (::ffff:a.b.c.d) and re-check as v4
                // (PHP: inet_pton/inet_ntop + "::ffff:" prefix).
                if o[0..10] == [0u8; 10] && o[10] == 0xff && o[11] == 0xff {
                    let v4 = std::net::Ipv4Addr::new(o[12], o[13], o[14], o[15]);
                    if v4_disallowed(&v4, is_standard_port) {
                        return true;
                    }
                    continue;
                }
                // IPv6 Unique Local Addresses (fc00::/7), non-standard ports.
                if !is_standard_port && (o[0] & 0xfe) == 0xfc {
                    return true;
                }
            }
        }
    }
    false
}

/// PHP `filter_var($host, FILTER_VALIDATE_IP)`: strict dotted-quad (no
/// leading zeros) or an IPv6 literal.
fn strict_ip_literal(host: &str) -> Option<std::net::IpAddr> {
    if host.contains('.') && !host.contains(':') {
        let parts: Vec<&str> = host.split('.').collect();
        if parts.len() == 4
            && parts.iter().all(|p| {
                !p.is_empty()
                    && p.len() <= 3
                    && p.bytes().all(|b| b.is_ascii_digit())
                    && (p.len() == 1 || !p.starts_with('0'))
                    && p.parse::<u8>().is_ok()
            })
        {
            let v4: [u8; 4] = parts
                .iter()
                .map(|p| p.parse::<u8>().unwrap())
                .collect::<Vec<_>>()
                .try_into()
                .ok()?;
            return Some(std::net::IpAddr::V4(std::net::Ipv4Addr::from(v4)));
        }
        return None;
    }
    host.parse::<std::net::Ipv6Addr>()
        .map(std::net::IpAddr::V6)
        .ok()
}

/// `UrlHelper::canonicalize_ipv4_literal`: dotted IPv4 literals that may use
/// octal/hex/decimal syntax ("0177.0.0.1", "0x7f.0.0.1", "2130706433").
fn canonicalize_ipv4_literal(host: &str) -> Option<std::net::Ipv4Addr> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^(0x[0-9a-fA-F]+|\d+)(\.(0x[0-9a-fA-F]+|\d+)){0,3}$").unwrap()
    });
    if !re.is_match(host) {
        return None;
    }
    let parts: Vec<&str> = host.split('.').collect();
    let n = parts.len();
    let mut val: u64 = 0;
    for (i, part) in parts.iter().enumerate() {
        let octet: u64 =
            if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
                u64::from_str_radix(hex, 16).ok()?
            } else {
                part.parse::<u64>().ok()?
            };
        let max = if i == n - 1 {
            (1 << (8 * (5 - n))) - 1
        } else {
            255
        };
        if octet > max {
            return None;
        }
        if i == n - 1 {
            val = (val << (8 * (5 - n))) | octet;
        } else {
            val = (val << 8) | octet;
        }
    }
    Some(std::net::Ipv4Addr::from(val as u32))
}

/// v4 reserved/private checks (PHP FILTER_FLAG_NO_RES_RANGE / NO_PRIV_RANGE).
fn v4_disallowed(v4: &std::net::Ipv4Addr, is_standard_port: bool) -> bool {
    let o = v4.octets();
    // Reserved (any port): 0.0.0.0/8, 127/8, 169.254.0.0/16, 224.0.0.0/4,
    // 255.255.255.255.
    if o[0] == 0 || o[0] == 127 || (o[0] == 169 && o[1] == 254) || o[0] >= 224 {
        return true;
    }
    // Private (non-standard ports only): 10/8, 172.16/12, 192.168/16.
    if !is_standard_port
        && (o[0] == 10 || (o[0] == 172 && (8..=15).contains(&o[1])) || (o[0] == 192 && o[1] == 168))
    {
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// srcset (RSSUtils::decode_srcset / encode_srcset)
// ---------------------------------------------------------------------------

/// Decode a `srcset` into `(url, size)` pairs.
fn decode_srcset(srcset: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for part in srcset.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (url, size) = match part.rfind(' ') {
            Some(i) => {
                let (u, s) = part.split_at(i);
                (u.trim(), s.trim())
            }
            None => (part, ""),
        };
        out.push((url.to_string(), size.to_string()));
    }
    out
}

/// Encode `(url, size)` pairs back to a `srcset` string: `trim(url) + ' ' +
/// trim(size)` joined by `,`.
fn encode_srcset(items: &[(String, String)]) -> String {
    items
        .iter()
        .map(|(u, s)| format!("{} {}", u.trim(), s.trim()))
        .collect::<Vec<_>>()
        .join(",")
}

// ---------------------------------------------------------------------------
// Iterative serializer
// ---------------------------------------------------------------------------

enum SerItem<'a> {
    Visit(NodeRef<'a>),
    Close(String),
}

/// Test-only accessor for the iterative serializer.
#[cfg(test)]
pub(crate) fn serialize_for_tests(node: &NodeRef<'_>, out: &mut String) {
    serialize_node(node, out)
}

/// Serialize a node (and descendants) to HTML, iteratively (heap stack).
/// Exposed for `diskcache::rewrite_urls` (same re-serialization path).
pub(crate) fn serialize_node(node: &NodeRef<'_>, out: &mut String) {
    let mut stack: Vec<SerItem<'_>> = vec![SerItem::Visit(*node)];
    while let Some(item) = stack.pop() {
        match item {
            SerItem::Close(name) => {
                out.push_str("</");
                out.push_str(&name);
                out.push('>');
            }
            SerItem::Visit(n) => match n.value() {
                Node::Element(el) => {
                    let name = el.name.local.to_string();
                    write_start_tag(el, &name, out);
                    if !VOID_ELEMENTS.contains(&name.as_str()) {
                        stack.push(SerItem::Close(name));
                        let children: Vec<NodeRef<'_>> = n.children().collect();
                        for c in children.into_iter().rev() {
                            stack.push(SerItem::Visit(c));
                        }
                    }
                }
                Node::Text(t) => escape_text(&t.text, out),
                Node::Comment(c) => {
                    out.push_str("<!--");
                    out.push_str(&c.comment);
                    out.push_str("-->");
                }
                _ => {}
            },
        }
    }
}

fn write_start_tag(el: &Element, name: &str, out: &mut String) {
    out.push('<');
    out.push_str(name);
    for (exp_name, value) in el.attrs.iter() {
        out.push(' ');
        if let Some(prefix) = &exp_name.prefix {
            out.push_str(prefix);
            out.push(':');
        }
        out.push_str(&exp_name.local);
        out.push('=');
        // libxml quote selection: a value containing `"` but not `'`
        // is single-quoted (with `"` raw); otherwise double-quoted with
        // `"` escaped as `&quot;` (`'` is never escaped).
        let single = value.contains('"') && !value.contains('\'');
        out.push(if single { '\'' } else { '"' });
        escape_attr(value, out, !single);
        out.push(if single { '\'' } else { '"' });
    }
    out.push('>');
}

// libxml2's HTML named-entity table, as used by PHP `DOMDocument::saveHTML()`
// (the oracle's serializer), derived from the frozen PHP reference (243 entries:
// ISO-8859-1 + Latin-1 Supplement + Latin Ext-A + Greek + HTML4 "special" entities).
const HTML_NAMED_ENTITIES: &[(u32, &str)] = &[
    (160, "nbsp"),
    (161, "iexcl"),
    (162, "cent"),
    (163, "pound"),
    (164, "curren"),
    (165, "yen"),
    (166, "brvbar"),
    (167, "sect"),
    (168, "uml"),
    (169, "copy"),
    (170, "ordf"),
    (171, "laquo"),
    (172, "not"),
    (173, "shy"),
    (174, "reg"),
    (175, "macr"),
    (176, "deg"),
    (177, "plusmn"),
    (178, "sup2"),
    (179, "sup3"),
    (180, "acute"),
    (181, "micro"),
    (182, "para"),
    (183, "middot"),
    (184, "cedil"),
    (185, "sup1"),
    (186, "ordm"),
    (187, "raquo"),
    (188, "frac14"),
    (189, "frac12"),
    (190, "frac34"),
    (191, "iquest"),
    (192, "Agrave"),
    (193, "Aacute"),
    (194, "Acirc"),
    (195, "Atilde"),
    (196, "Auml"),
    (197, "Aring"),
    (198, "AElig"),
    (199, "Ccedil"),
    (200, "Egrave"),
    (201, "Eacute"),
    (202, "Ecirc"),
    (203, "Euml"),
    (204, "Igrave"),
    (205, "Iacute"),
    (206, "Icirc"),
    (207, "Iuml"),
    (208, "ETH"),
    (209, "Ntilde"),
    (210, "Ograve"),
    (211, "Oacute"),
    (212, "Ocirc"),
    (213, "Otilde"),
    (214, "Ouml"),
    (215, "times"),
    (216, "Oslash"),
    (217, "Ugrave"),
    (218, "Uacute"),
    (219, "Ucirc"),
    (220, "Uuml"),
    (221, "Yacute"),
    (222, "THORN"),
    (223, "szlig"),
    (224, "agrave"),
    (225, "aacute"),
    (226, "acirc"),
    (227, "atilde"),
    (228, "auml"),
    (229, "aring"),
    (230, "aelig"),
    (231, "ccedil"),
    (232, "egrave"),
    (233, "eacute"),
    (234, "ecirc"),
    (235, "euml"),
    (236, "igrave"),
    (237, "iacute"),
    (238, "icirc"),
    (239, "iuml"),
    (240, "eth"),
    (241, "ntilde"),
    (242, "ograve"),
    (243, "oacute"),
    (244, "ocirc"),
    (245, "otilde"),
    (246, "ouml"),
    (247, "divide"),
    (248, "oslash"),
    (249, "ugrave"),
    (250, "uacute"),
    (251, "ucirc"),
    (252, "uuml"),
    (253, "yacute"),
    (254, "thorn"),
    (255, "yuml"),
    (338, "OElig"),
    (339, "oelig"),
    (352, "Scaron"),
    (353, "scaron"),
    (376, "Yuml"),
    (402, "fnof"),
    (710, "circ"),
    (732, "tilde"),
    (913, "Alpha"),
    (914, "Beta"),
    (915, "Gamma"),
    (916, "Delta"),
    (917, "Epsilon"),
    (918, "Zeta"),
    (919, "Eta"),
    (920, "Theta"),
    (921, "Iota"),
    (922, "Kappa"),
    (923, "Lambda"),
    (924, "Mu"),
    (925, "Nu"),
    (926, "Xi"),
    (927, "Omicron"),
    (928, "Pi"),
    (929, "Rho"),
    (931, "Sigma"),
    (932, "Tau"),
    (933, "Upsilon"),
    (934, "Phi"),
    (935, "Chi"),
    (936, "Psi"),
    (937, "Omega"),
    (945, "alpha"),
    (946, "beta"),
    (947, "gamma"),
    (948, "delta"),
    (949, "epsilon"),
    (950, "zeta"),
    (951, "eta"),
    (952, "theta"),
    (953, "iota"),
    (954, "kappa"),
    (955, "lambda"),
    (956, "mu"),
    (957, "nu"),
    (958, "xi"),
    (959, "omicron"),
    (960, "pi"),
    (961, "rho"),
    (962, "sigmaf"),
    (963, "sigma"),
    (964, "tau"),
    (965, "upsilon"),
    (966, "phi"),
    (967, "chi"),
    (968, "psi"),
    (969, "omega"),
    (977, "thetasym"),
    (978, "upsih"),
    (982, "piv"),
    (8194, "ensp"),
    (8195, "emsp"),
    (8201, "thinsp"),
    (8204, "zwnj"),
    (8205, "zwj"),
    (8206, "lrm"),
    (8207, "rlm"),
    (8211, "ndash"),
    (8212, "mdash"),
    (8216, "lsquo"),
    (8217, "rsquo"),
    (8218, "sbquo"),
    (8220, "ldquo"),
    (8221, "rdquo"),
    (8222, "bdquo"),
    (8224, "dagger"),
    (8225, "Dagger"),
    (8226, "bull"),
    (8230, "hellip"),
    (8240, "permil"),
    (8242, "prime"),
    (8243, "Prime"),
    (8249, "lsaquo"),
    (8250, "rsaquo"),
    (8254, "oline"),
    (8260, "frasl"),
    (8364, "euro"),
    (8465, "image"),
    (8472, "weierp"),
    (8476, "real"),
    (8482, "trade"),
    (8501, "alefsym"),
    (8592, "larr"),
    (8593, "uarr"),
    (8594, "rarr"),
    (8595, "darr"),
    (8596, "harr"),
    (8629, "crarr"),
    (8656, "lArr"),
    (8657, "uArr"),
    (8658, "rArr"),
    (8659, "dArr"),
    (8660, "hArr"),
    (8704, "forall"),
    (8706, "part"),
    (8707, "exist"),
    (8709, "empty"),
    (8711, "nabla"),
    (8712, "isin"),
    (8713, "notin"),
    (8715, "ni"),
    (8719, "prod"),
    (8721, "sum"),
    (8722, "minus"),
    (8727, "lowast"),
    (8730, "radic"),
    (8733, "prop"),
    (8734, "infin"),
    (8736, "ang"),
    (8743, "and"),
    (8744, "or"),
    (8745, "cap"),
    (8746, "cup"),
    (8747, "int"),
    (8756, "there4"),
    (8764, "sim"),
    (8773, "cong"),
    (8776, "asymp"),
    (8800, "ne"),
    (8801, "equiv"),
    (8804, "le"),
    (8805, "ge"),
    (8834, "sub"),
    (8835, "sup"),
    (8836, "nsub"),
    (8838, "sube"),
    (8839, "supe"),
    (8853, "oplus"),
    (8855, "otimes"),
    (8869, "perp"),
    (8901, "sdot"),
    (8968, "lceil"),
    (8969, "rceil"),
    (8970, "lfloor"),
    (8971, "rfloor"),
    (9001, "lang"),
    (9002, "rang"),
];

/// `DOMDocument::saveHTML()` text-node serialization: `&`, `<`, `>` are
/// entity-escaped; non-ASCII characters become the HTML named entity (when
/// one exists in the table above) or a decimal numeric reference; `NUL`
/// becomes a space and other C0 controls are dropped (libxml behavior).
fn escape_text(s: &str, out: &mut String) {
    for c in s.chars() {
        let cp = c as u32;
        if cp < 0x80 {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '\0' => out.push(' '),
                '\t' | '\n' | '\r' => out.push(c),
                _ if cp < 0x20 => {}
                _ => out.push(c),
            }
        } else {
            push_html_char(c, out);
        }
    }
}

/// A single character >= 0x80 in libxml's HTML serializer form: the named
/// HTML entity when the table has one, else a decimal numeric reference.
fn push_html_char(c: char, out: &mut String) {
    let cp = c as u32;
    match HTML_NAMED_ENTITIES.binary_search_by(|&(p, _)| p.cmp(&cp)) {
        Ok(i) => {
            out.push('&');
            out.push_str(HTML_NAMED_ENTITIES[i].1);
            out.push(';');
        }
        Err(_) => out.push_str(&format!("&#{cp};")),
    }
}
fn escape_attr(s: &str, out: &mut String, escape_quote: bool) {
    for c in s.chars() {
        let cp = c as u32;
        if cp < 0x80 {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' if escape_quote => out.push_str("&quot;"),
                '\0' => out.push(' '),
                '\t' | '\n' | '\r' => out.push(c),
                _ if cp < 0x20 => {}
                _ => out.push(c),
            }
        } else {
            push_html_char(c, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn san(html: &str) -> String {
        sanitize_core(html, false, false, true, false, None, None, None, None)
    }

    #[test]
    fn libxml_implicit_p() {
        // Bare text → wrapped in `<p>` (libxml2 behavior; input is
        // trimmed first, like PHP's `trim($str)`).
        assert_eq!(san("plain text article"), "<p>plain text article</p>");
        assert_eq!(san("line one\nline two"), "<p>line one\nline two</p>");
        assert_eq!(san("  text  "), "<p>text</p>");
        // Leading comments dropped; text still opens `<p>`.
        assert_eq!(san("<!-- c -->text"), "<p>text</p>");
        assert_eq!(san("   <div>x</div>"), "<div>x</div>");
        // Inline elements first → no implicit `<p>`.
        assert_eq!(san("<b>a</b>text<b>c</b>"), "<b>a</b>text<b>c</b>");
        // Text first → `<p>` absorbs inline nodes until a block starts.
        assert_eq!(
            san("text <b>x</b> <div>d</div> tail"),
            "<p>text <b>x</b> </p><div>d</div> tail"
        );
        assert_eq!(
            san("text <i>i</i> <p>p2</p>"),
            "<p>text <i>i</i> </p><p>p2</p>"
        );
        // `<br>` does not close the implicit `<p>`.
        assert_eq!(san("text<br>more"), "<p>text<br>more</p>");
        // Already-blocked content is untouched.
        assert_eq!(san("<p>already</p>"), "<p>already</p>");
        assert_eq!(
            san("<div>a</div>  <div>b</div>"),
            "<div>a</div>  <div>b</div>"
        );
        assert_eq!(san("  <p>leading p</p>  "), "<p>leading p</p>");
    }

    #[test]
    fn rewrites_links_and_strips_attrs() {
        let out = san("<p><a href=\"https://a.com/x\" class=\"foo\">link</a></p>");
        assert!(out.contains("rel=\"noopener noreferrer\""), "got: {out}");
        assert!(out.contains("target=\"_blank\""), "got: {out}");
        assert!(!out.contains("class="), "class should be stripped: {out}");
    }

    #[test]
    fn decorates_images() {
        let out = san("<img src=\"https://a.com/x.jpg\" width=\"100\">");
        assert!(out.contains("referrerpolicy=\"no-referrer\""), "got: {out}");
        assert!(out.contains("loading=\"lazy\""), "got: {out}");
        assert!(!out.contains("width="), "width should be stripped: {out}");
    }

    #[test]
    fn drops_disallowed_elements_whole_subtree() {
        let out = san("<p>keep</p><script>alert(1)</script>");
        assert!(out.contains("<p>keep</p>"), "got: {out}");
        assert!(!out.contains("script"), "got: {out}");
    }

    #[test]
    fn strips_javascript_href() {
        let out = san("<a href=\"javascript:alert(1)\">x</a>");
        assert!(!out.contains("javascript:"), "got: {out}");
        assert!(out.contains("rel=\"noopener noreferrer\""), "got: {out}");
    }

    /// NOTE(port): the serializer re-encodes characters to HTML entities
    /// exactly like PHP `DOMDocument::saveHTML()` (libxml), so an entity in
    /// the input comes out as the *same* entity in the output (the earlier
    /// port decoded to a literal `’`, which the syndication feed diff caught).
    #[test]
    fn entity_roundtrip_matches_php() {
        let out = san("<p>a&rsquo;b &amp; c</p>");
        assert!(out.contains("a&rsquo;b &amp; c"), "got: {out}");
        assert!(!out.contains('’'), "got: {out}");
        // Non-entity-encodable non-ASCII → decimal numeric reference.
        let out2 = san("<p>中</p>");
        assert!(out2.contains("&#20013;"), "got: {out2}");
    }
    #[test]
    fn deep_nesting_does_not_recurse() {
        // 2k nested <div>s — must not blow the call stack. Far deeper than
        // any real HTML; pins the sanitizer's iterative (heap-stack)
        // traversal. Kept well below the point where html5ever's tree
        // builder degrades to ~O(depth²) (20k nesting takes ~17 s to
        // *parse*); our own passes over the tree are linear.
        let deep = format!("{}<div></div>", "<div>".repeat(2_000));
        let out = san(&deep);
        assert!(out.starts_with("<div>"), "got: {out}");
        assert!(out.ends_with("</div>"), "got: {out}");
    }
    #[test]
    fn has_disallowed_ip_checks() {
        assert!(has_disallowed_ip("http://127.0.0.1/x"));
        assert!(has_disallowed_ip("http://localhost/x"));
        assert!(has_disallowed_ip("http://10.0.0.1:8080/x"));
        assert!(!has_disallowed_ip("http://10.0.0.1/x"));
        assert!(!has_disallowed_ip("https://arstechnica.com/x"));
    }

    #[test]
    fn srcset_roundtrip() {
        let decoded = decode_srcset("a.jpg 1x, b.jpg 2x, c.jpg");
        assert_eq!(
            decoded,
            vec![
                ("a.jpg".into(), "1x".into()),
                ("b.jpg".into(), "2x".into()),
                ("c.jpg".into(), "".into())
            ]
        );
    }

    /// `UrlHelper::validate` — the `test_validate_*` cases from
    /// tt-rss/tests_functional/UrlHelperTest.php, ported 1:1.
    #[test]
    fn validate_cases() {
        // Ported from the PHP UrlHelper::validate expectations (no trailing
        // slash is added; scheme/host case is preserved, as in PHP).
        assert_eq!(
            validate("http://example.com"),
            Some("http://example.com".into())
        );
        assert_eq!(
            validate("https://example.com"),
            Some("https://example.com".into())
        );
        // protocol-relative is normalized to https:// (PHP `validate` fixes it).
        assert_eq!(
            validate("//example.com"),
            Some("https://example.com".into())
        );
        // Empty port is dropped on rebuild (PHP parse_url drops it).
        assert_eq!(
            validate("http://domain.invalid:/img.png"),
            Some("http://domain.invalid/img.png".into())
        );
        // Scheme/host case is preserved.
        assert_eq!(
            validate("HTTP://EXAMPLE.COM"),
            Some("HTTP://EXAMPLE.COM".into())
        );
        // Raw (non-encoded) path chars are preserved (filter gate uses the
        // encoded variant only).
        assert_eq!(
            validate("https://example.com/hello world"),
            Some("https://example.com/hello world".into())
        );
        // IDN host -> punycode.
        assert_eq!(
            validate("http://m\u{fc}nchen.example.com/"),
            Some("http://xn--mnchen-3ya.example.com/".into())
        );
        // test_validate_rejects_ftp / _mailto / _javascript / _empty / _no_host / _malformed
        assert_eq!(validate("ftp://ftp.example.com"), None);
        assert_eq!(validate("mailto:test@example.com"), None);
        assert_eq!(validate("javascript:void(0)"), None);
        assert_eq!(validate(""), None);
        assert_eq!(validate("about:blank"), None);
        assert_eq!(validate("not a url"), None);
        // Underscores in the host are rejected by the filter_var gate.
        assert_eq!(validate("http://ex_ample.com/"), None);
        // Non-numeric / out-of-range ports are rejected.
        assert_eq!(validate("http://x:abc/"), None);
        assert_eq!(validate("http://example.com:99999/"), None);
        // Port 0 is accepted (PHP filter_var allows it).
        assert_eq!(
            validate("http://example.com:0/"),
            Some("http://example.com:0/".into())
        );
    }

    #[test]
    fn value_starts_with_js_trims_unicode_whitespace() {
        // PHP `strip_harmful_tags` check (7095c33): leading whitespace of any
        // kind must not hide a `javascript:` href.
        for ws in [" ", "\t\n ", "\u{00A0}", "\u{3000}"] {
            assert!(
                value_starts_with_js(&format!("{ws}JavaScript:alert(1)")),
                "whitespace {ws:?} should not hide javascript:"
            );
        }
        assert!(!value_starts_with_js("https://example.com"));
    }

    #[test]
    fn rewrite_relative_cases() {
        // Ground-truth values from the PHP oracle (base http://domain.invalid/).
        let base = "http://domain.invalid/";
        assert_eq!(
            rewrite_relative(base, "img.png", "img", "src", ""),
            Some("http://domain.invalid/img.png".into())
        );
        // No path of its own: the base path is inherited (f3cafa7).
        assert_eq!(
            rewrite_relative(base, "#section", "a", "href", ""),
            Some("http://domain.invalid/#section".into())
        );
        assert_eq!(
            rewrite_relative(base, "?q=1", "a", "href", ""),
            Some("http://domain.invalid/?q=1".into())
        );
        assert_eq!(
            rewrite_relative(
                base,
                "data:text/html,<script>alert(1)</script>",
                "img",
                "src",
                ""
            ),
            Some("http://domain.invalid/text/html,alert(1)".into())
        );
        assert_eq!(
            rewrite_relative(base, "javascript :alert(1)", "a", "href", ""),
            Some("http://domain.invalid/javascript :alert(1)".into())
        );
        assert_eq!(
            rewrite_relative(base, "HTTP://EXAMPLE.COM", "a", "href", ""),
            Some("HTTP://EXAMPLE.COM".into())
        );
        assert_eq!(
            rewrite_relative(base, "vbscript:msgbox(1)", "a", "href", ""),
            Some("http://domain.invalid/msgbox(1)".into())
        );
        assert_eq!(
            rewrite_relative(base, "//example.com/page", "a", "href", ""),
            Some("https://example.com/page".into())
        );
        assert_eq!(
            rewrite_relative(base, "", "a", "href", ""),
            Some(base.to_string())
        );
        // mailto: on an img src is NOT an extra scheme (owner a/href only).
        assert_eq!(
            rewrite_relative(base, "mailto:x@y.z", "img", "src", ""),
            Some("http://domain.invalid/x@y.z".into())
        );
        // magnet: on an a href is preserved.
        assert_eq!(
            rewrite_relative(base, "magnet:?xt=1", "a", "href", ""),
            Some("magnet:?xt=1".into())
        );
        // data: image URI on an img src is preserved verbatim.
        assert_eq!(
            rewrite_relative(base, "data:image/png;base64,AAA", "img", "src", ""),
            Some("data:image/png;base64,AAA".into())
        );

        // Base with a port and a non-trailing-slash path: RFC 3986 dirname()
        // of the base path is appended (no dot-segment resolution).
        assert_eq!(
            rewrite_relative(
                "http://domain.invalid:8080/feed/",
                "article.html",
                "a",
                "href",
                ""
            ),
            Some("http://domain.invalid:8080/feed/article.html".into())
        );
        assert_eq!(
            rewrite_relative(
                "http://domain.invalid:8080/feed",
                "article.html",
                "a",
                "href",
                ""
            ),
            Some("http://domain.invalid:8080/article.html".into())
        );
        assert_eq!(
            rewrite_relative(base, "./x.html", "a", "href", ""),
            Some("http://domain.invalid/x.html".into())
        );
        // ../ is NOT resolved (PHP leaves dot-segments as-is).

        assert_eq!(
            rewrite_relative("http://domain.invalid/feed/", "../x.html", "a", "href", ""),
            Some("http://domain.invalid/feed/../x.html".into())
        );
    }

    // Port of the PHP `test_sanitize_removes_dojo_attributes` (e2d3f15).
    #[test]
    fn removes_dojo_attributes() {
        assert_eq!(
            san(
                r#"<div dojoType="dijit.form.Button" data-dojo-type="dijit/form/Button" data-dojo-props="a: 1" jsId="x" widgetId="y" dojoAttachEvent="onclick: z" ondojo="1" title="kept">text</div>"#
            ),
            r#"<div title="kept">text</div>"#
        );
    }

    // Port of the PHP `test_strip_harmful_tags_empties_raw_text_elements`
    // (e2d3f15): as if a plugin had allowed noscript/textarea.
    #[test]
    fn strip_harmful_tags_empties_raw_text_elements() {
        let run = |input: &str| -> String {
            let html = Html::parse_document(input);
            let mut tree = html.tree;
            let Some(body_id) = find_body(&tree.root()).map(|b| b.id()) else {
                panic!("no body");
            };
            let allowed: BTreeSet<String> =
                ["html", "body", "head", "div", "p", "noscript", "textarea"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
            strip_harmful_tags(&mut tree, body_id, &allowed);
            let mut out = String::new();
            if let Some(b) = tree.get(body_id) {
                for c in b.children() {
                    serialize_node(&c, &mut out);
                }
            }
            out
        };
        assert_eq!(
            run(r#"<div><noscript><p>x</p></noscript><textarea>y</textarea></div>"#),
            "<div><noscript></noscript><textarea></textarea></div>"
        );
        // NOTE: the PHP payload puts `</noscript>` inside an attribute value;
        // libxml keeps it in the attribute, html5ever closes the element
        // there instead. The security outcome is the same (no onerror/img
        // survives), so assert that rather than the exact structure.
        let payload = run(
            r#"<div><noscript><p title="</noscript><img src=x onerror=alert(1)>">x</p></noscript><textarea>y</textarea></div>"#,
        );
        assert!(!payload.contains("onerror"), "got: {payload}");
        assert!(!payload.contains("<img"), "got: {payload}");
        assert!(payload.contains("<noscript></noscript>"), "got: {payload}");
        assert!(payload.contains("<textarea></textarea>"), "got: {payload}");
    }

    // Port of the PHP `test_sanitize_empties_iframes` (e2d3f15): has_sandbox on.
    #[test]
    fn empties_iframes() {
        let empty_iframe = regex::Regex::new(r"<iframe[^>]*></iframe>").unwrap();
        let out = san(
            r#"<iframe src="https://example.com/"><p title="<!--</iframe><img src=x onerror=alert(1)>-->">x</p></iframe>"#,
        );
        assert!(empty_iframe.is_match(&out), "got: {out}");
        assert!(!out.contains("onerror"), "got: {out}");
        let nested = san(
            r#"<iframe src="https://example.com/a"><iframe src="https://example.com/b">x</iframe></iframe>"#,
        );
        assert!(empty_iframe.is_match(&nested), "got: {nested}");
    }
}
