//! Fuzz the pure URL handling: scheme/authority validation (`validate`,
//! `filter_validate_url` — PHP `parse_url` + `filter_var` semantics) and
//! relative-URL rewriting. Subscription URLs and feed links are
//! attacker-controlled; these must never panic, including on bracketed
//! IPv6, port canonicalization, and `@`-auth corner cases.

#![no_main]

use libfuzzer_sys::fuzz_target;
use ttrss::urlhelper::{filter_validate_url, rewrite_relative, validate};

fuzz_target!(|pair: (&str, &str)| {
    let (a, b) = pair;
    for extended in [true, false] {
        let _ = validate(a, extended);
    }
    let _ = filter_validate_url(a);
    // Both directions: fuzzed base + fuzzed relative.
    let _ = rewrite_relative(a, b);
    let _ = rewrite_relative(b, a);
});
