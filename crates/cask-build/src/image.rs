//! Reading a stored image back into a rootfs (whitepaper section 4.8).
//!
//! A `FROM` of a tag materializes the tag's layers, in order, into a directory. Each layer
//! is decompressed according to its media type, and its whiteouts delete what they name.

use std::fs;
use std::io::Read;
use std::path::Path;

use cask_content::layers::{Compression, compression_of};
use cask_content::{BlobStore, manifest::parse_manifest};
use cask_core::Sha256Digest;

use crate::cache::apply_layer;
use crate::executor::BuildError;

/// Writes the rootfs of the image with this manifest into `dest`. `dest` is created if it
/// does not exist, and its layers are applied over whatever it holds.
pub fn materialize(
    store: &BlobStore,
    manifest_digest: &Sha256Digest,
    dest: &Path,
) -> Result<(), BuildError> {
    let mut bytes = Vec::new();
    let mut manifest_file = store
        .open_blob(manifest_digest)
        .map_err(|e| BuildError::Image(format!("manifest {manifest_digest}: {e}")))?;
    manifest_file
        .read_to_end(&mut bytes)
        .map_err(|e| BuildError::Image(format!("manifest {manifest_digest}: {e}")))?;
    let manifest = parse_manifest(&bytes).map_err(|e| BuildError::Image(e.to_string()))?;
    fs::create_dir_all(dest)
        .map_err(|e| BuildError::Image(format!("create {}: {e}", dest.display())))?;

    for layer in manifest.layers() {
        let digest: Sha256Digest = layer
            .digest()
            .to_string()
            .parse()
            .map_err(|_| BuildError::Image(format!("bad layer digest {}", layer.digest())))?;
        let file = store
            .open_blob(&digest)
            .map_err(|e| BuildError::Image(format!("layer {digest}: {e}")))?;
        let media = layer.media_type().to_string();
        let result = match compression_of(&media) {
            Compression::None => apply_layer(file, dest),
            Compression::Gzip => apply_layer(flate2::read::GzDecoder::new(file), dest),
            Compression::Zstd => apply_layer(
                zstd::stream::read::Decoder::new(file)
                    .map_err(|e| BuildError::Image(format!("layer {digest}: {e}")))?,
                dest,
            ),
        };
        result.map_err(|e| BuildError::Image(format!("layer {digest}: {e}")))?;
    }
    Ok(())
}
