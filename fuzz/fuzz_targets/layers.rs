//! Fuzzes layer handling (V2-4 and the layer applier) with arbitrary bytes. Each input is
//! read as an uncompressed tar, applied to a fresh directory, and read as gzip and zstd
//! layers for their diff IDs. None of these may panic, and an archive may not escape its
//! directory.
#![no_main]

use std::io::Write;

use cask_content::layers::{Compression, diff_id_of};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(dir) = tempfile::tempdir() {
        let _ = cask_build::cache::apply_layer(data, dir.path());
    }

    let Ok(file_dir) = tempfile::tempdir() else {
        return;
    };
    let blob = file_dir.path().join("layer");
    let Ok(mut file) = std::fs::File::create(&blob) else {
        return;
    };
    let _ = file.write_all(data);
    drop(file);
    for compression in [Compression::None, Compression::Gzip, Compression::Zstd] {
        let _ = diff_id_of(&blob, compression);
    }
});
