//! Fuzz the PHP-serialize deserializer (plugin-storage interop). The bytes
//! come from DB rows that PHP plugins wrote — arbitrary in shape. The parser
//! must return `Result<Value, ParseError>`, never panic; the accessors run
//! over whatever it produced. `parse_value_at` is also driven at random
//! offsets (truncated-tail inputs).

#![no_main]

use libfuzzer_sys::fuzz_target;
use ttrss::core::phpser;

fuzz_target!(|data: &[u8]| {
    if let Ok(v) = phpser::deserialize(data) {
        let _ = v.as_int();
        let _ = v.as_str();
        let _ = v.as_bool();
        let _ = v.as_array();
        let _ = v.to_string_lossy();
    }
    for pos in 0..data.len().min(4) {
        let _ = phpser::parse_value_at(data, pos);
    }
});
