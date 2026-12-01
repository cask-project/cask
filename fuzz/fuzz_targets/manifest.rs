//! Fuzzes the OCI index and manifest parsers (V2-2) with arbitrary bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = cask_content::manifest::parse_index(data);
    let _ = cask_content::manifest::parse_manifest(data);
});
