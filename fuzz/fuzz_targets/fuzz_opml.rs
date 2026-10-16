//! Fuzz the OPML import parser (quick-xml driven). Import files are
//! user-supplied XML of unknown provenance; the parse must return a `Result`,
//! never panic, including on entity soup, deep nesting, and broken utf-8.

#![no_main]

use libfuzzer_sys::fuzz_target;
use ttrss::opml::parse_opml;

fuzz_target!(|data: &str| {
    let _ = parse_opml(data);
});
