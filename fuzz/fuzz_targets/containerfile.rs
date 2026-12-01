//! Fuzzes the Containerfile parser (V2-8) with arbitrary text.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = cask_build::parse(text);
    }
});
