//! Fuzz the HTML sanitizer core (kuchikiki fragment parse + element/attr
//! allow-lists + URL rewriting). Input comes from feed content — arbitrary,
//! hostile, non-UTF-8-ish. The core must never panic; it must return a
//! sanitized string for any `&str`.

#![no_main]

use libfuzzer_sys::fuzz_target;
use ttrss::sanitizer::sanitize_core;

fuzz_target!(|data: &str| {
    // Exercise every flag combination that is cheap to enumerate.
    for flags in 0u8..8 {
        let _ = sanitize_core(
            data,
            flags & 1 != 0, // force_remove_images
            flags & 2 != 0, // strip_images
            flags & 4 != 0, // has_sandbox
            false,          // bw_limit
            None,
            None,
            None,
        );
    }
});
