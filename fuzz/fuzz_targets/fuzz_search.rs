//! Fuzz the search-string parsing chain: the quote-grouping preprocessor,
//! the `php_fgetcsv`-style space tokenizer, and the `@date` keyword parser
//! (relative dates, epochs, an arbitrary user timezone string). The search
//! box takes free user text; all of this must never panic.

#![no_main]

use libfuzzer_sys::fuzz_target;
use ttrss::search::{preprocess, str_getcsv_space};
use ttrss::search_date::{day_range_utc, php_date_day};

fuzz_target!(|pair: (&str, &str)| {
    let (search, tz) = pair;
    let grouped = preprocess(search);
    for kw in str_getcsv_space(&grouped) {
        // The keyword loop lowercases + left-trims before dispatch.
        let k = kw.trim_start().to_lowercase();
        if let Some(day) = php_date_day(&k.trim_start_matches('@'), tz) {
            let (first, last) = day_range_utc(day, tz);
            let _ = (first, last);
        }
    }
    // The raw input too (the `@date` path gets whatever the user typed).
    let _ = php_date_day(search, tz);
});
