//! Fuzz the feed parser (RSS/Atom/RDF over roxmltree). A feed body is
//! attacker-controlled XML from the internet; parse + every item accessor
//! (dates, enclosures, categories, GUIDs) must never panic — a bad feed is
//! an `init() == false`, not a server crash.

#![no_main]

use libfuzzer_sys::fuzz_target;
use ttrss::core::feed::FeedParser;

fuzz_target!(|data: &str| {
    let mut p = FeedParser::new(data);
    p.init();
    let _ = p.get_type();
    let _ = p.get_title();
    let _ = p.get_link();
    let _ = p.get_links("alternate");
    let _ = p.get_links("self");
    for item in p.get_items() {
        let _ = item.get_id();
        let _ = item.get_date();
        let _ = item.get_link();
        let _ = item.get_title();
        let _ = item.get_content();
        let _ = item.get_categories();
        let _ = item.get_enclosures();
        let _ = item.get_language();
        let _ = item.get_description();
        let _ = item.get_author();
        let _ = item.get_comments_url();
        let _ = item.get_comments_count();
    }
});
