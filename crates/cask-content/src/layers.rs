//! Layer download with mirror retry, and layer metadata (whitepaper section 4.4 and 9).
//!
//! A layer is fetched through the blob store, so it is verified against its digest
//! before it is visible. If one mirror serves bad content, the next one is tried. If all
//! mirrors fail, nothing is stored. Each layer also gets its uncompressed digest (the
//! diff ID) and its size, which the snapshotter needs.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use cask_core::Sha256Digest;
use sha2::{Digest, Sha256};

use crate::blob::BlobStore;
use crate::registry::RegistryClient;

/// How a layer blob is compressed, from its media type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    /// An uncompressed tar.
    None,
    /// gzip.
    Gzip,
    /// zstd.
    Zstd,
}

/// The compression of a layer, from its OCI or Docker media type.
pub fn compression_of(media_type: &str) -> Compression {
    if media_type.ends_with("+gzip") || media_type.ends_with(".gzip") {
        Compression::Gzip
    } else if media_type.ends_with("+zstd") || media_type.ends_with(".zstd") {
        Compression::Zstd
    } else {
        Compression::None
    }
}

/// Metadata for one stored layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerRecord {
    /// Digest of the stored (compressed) blob.
    pub digest: Sha256Digest,
    /// Size of the stored blob in bytes.
    pub size: u64,
    /// Digest of the uncompressed tar: the diff ID that the image config lists.
    pub diff_id: Sha256Digest,
}

/// Errors from fetching or reading layers.
#[derive(Debug, thiserror::Error)]
pub enum LayerError {
    /// Every mirror failed, so nothing was stored.
    #[error("layer {digest}: all mirrors failed: {}", .errors.join("; "))]
    AllMirrorsFailed {
        /// The layer digest that was requested.
        digest: Sha256Digest,
        /// Each mirror's error, in order.
        errors: Vec<String>,
    },
    /// The stored layer could not be read or decompressed.
    #[error("cannot read layer {digest}: {source}")]
    Read {
        /// The layer digest.
        digest: Sha256Digest,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
}

/// Fetches a layer, trying each mirror in turn until one serves content that matches
/// `digest`. Returns the layer's metadata, including its diff ID.
pub fn fetch_layer(
    mirrors: &mut [RegistryClient],
    repository: &str,
    digest: &Sha256Digest,
    compression: Compression,
    store: &BlobStore,
) -> Result<LayerRecord, LayerError> {
    let mut errors = Vec::new();
    for mirror in mirrors.iter_mut() {
        match mirror.fetch_blob(repository, digest, store) {
            Ok(_) => return record_of(store, digest, compression),
            Err(e) => errors.push(e.to_string()),
        }
    }
    Err(LayerError::AllMirrorsFailed {
        digest: *digest,
        errors,
    })
}

/// Reads a stored layer's size and diff ID. The layer must already be in the store.
pub fn record_of(
    store: &BlobStore,
    digest: &Sha256Digest,
    compression: Compression,
) -> Result<LayerRecord, LayerError> {
    let path = store.blob_path(digest);
    let size = std::fs::metadata(&path)
        .map_err(|source| LayerError::Read {
            digest: *digest,
            source,
        })?
        .len();
    let diff_id = diff_id_of(&path, compression).map_err(|source| LayerError::Read {
        digest: *digest,
        source,
    })?;
    Ok(LayerRecord {
        digest: *digest,
        size,
        diff_id,
    })
}

/// Hashes the uncompressed content of a layer file.
pub fn diff_id_of(path: &Path, compression: Compression) -> io::Result<Sha256Digest> {
    let file = File::open(path)?;
    let mut reader: Box<dyn Read> = match compression {
        Compression::None => Box::new(file),
        Compression::Gzip => Box::new(flate2::read::GzDecoder::new(file)),
        Compression::Zstd => Box::new(zstd::stream::read::Decoder::new(file)?),
    };
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(Sha256Digest::from_bytes(hasher.finalize().into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_types_map_to_compression() {
        assert_eq!(
            compression_of("application/vnd.oci.image.layer.v1.tar+gzip"),
            Compression::Gzip
        );
        assert_eq!(
            compression_of("application/vnd.oci.image.layer.v1.tar+zstd"),
            Compression::Zstd
        );
        assert_eq!(
            compression_of("application/vnd.oci.image.layer.v1.tar"),
            Compression::None
        );
        assert_eq!(
            compression_of("application/vnd.docker.image.rootfs.diff.tar.gzip"),
            Compression::Gzip
        );
    }

    #[test]
    fn diff_id_is_the_digest_of_the_uncompressed_content() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let plain = b"uncompressed tar bytes".repeat(100);
        let want = Sha256Digest::from_bytes(Sha256::digest(&plain).into());

        let gz_path = dir.path().join("layer.gz");
        let mut enc = flate2::write::GzEncoder::new(
            File::create(&gz_path).unwrap(),
            flate2::Compression::default(),
        );
        enc.write_all(&plain).unwrap();
        enc.finish().unwrap();
        assert_eq!(diff_id_of(&gz_path, Compression::Gzip).unwrap(), want);

        let zst_path = dir.path().join("layer.zst");
        let zst = zstd::stream::encode_all(&plain[..], 0).unwrap();
        std::fs::write(&zst_path, zst).unwrap();
        assert_eq!(diff_id_of(&zst_path, Compression::Zstd).unwrap(), want);

        let raw_path = dir.path().join("layer.tar");
        std::fs::write(&raw_path, &plain).unwrap();
        assert_eq!(diff_id_of(&raw_path, Compression::None).unwrap(), want);
    }
}
