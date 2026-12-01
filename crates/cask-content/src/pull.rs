//! Pulling an image into the content store (whitepaper sections 4.4 and 4.6).
//!
//! A pull fetches the manifest, resolves an index to the manifest for this host's platform,
//! and fetches the config and every layer into the store. Blobs are verified against their
//! digests as they arrive. The returned digest names the platform manifest, so it can be
//! tagged and later materialized.

use oci_spec::image::{Arch, Os};

use crate::blob::{BlobError, BlobStore};
use crate::layers::{LayerError, compression_of, fetch_layer};
use crate::manifest::{ManifestError, parse_index, parse_manifest, select_platform};
use crate::registry::{Reference, RegistryClient, RegistryError};
use cask_core::Sha256Digest;

/// Errors from a pull.
#[derive(Debug, thiserror::Error)]
pub enum PullError {
    /// The registry request failed.
    #[error(transparent)]
    Registry(#[from] RegistryError),
    /// The manifest or index is not a valid image document.
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    /// A layer could not be fetched or verified.
    #[error(transparent)]
    Layer(#[from] LayerError),
    /// A blob could not be stored.
    #[error(transparent)]
    Blob(#[from] BlobError),
    /// A digest in the image document is malformed.
    #[error("bad digest {0} in the image document")]
    BadDigest(String),
    /// The image has no build for this platform.
    #[error(transparent)]
    NoPlatform(#[from] NoPlatform),
}

/// The image index has no manifest for the host's platform.
#[derive(Debug, thiserror::Error)]
#[error("the image has no linux/{arch} build")]
pub struct NoPlatform {
    arch: String,
}

/// The OCI platform for this host: Linux, with the architecture named as OCI names it.
pub fn host_platform() -> (Os, Arch) {
    let arch = match std::env::consts::ARCH {
        "aarch64" => Arch::ARM64,
        _ => Arch::Amd64,
    };
    (Os::Linux, arch)
}

fn digest_of(text: &str) -> Result<Sha256Digest, PullError> {
    text.parse()
        .map_err(|_| PullError::BadDigest(text.to_owned()))
}

/// Pulls `reference` into `store` and returns the digest of the platform manifest. The
/// manifest, its config and every layer are in the store when this returns.
pub fn pull_image(
    client: &mut RegistryClient,
    reference: &Reference,
    store: &BlobStore,
) -> Result<Sha256Digest, PullError> {
    let (os, arch) = host_platform();
    let mut pulled = client.pull_manifest(reference)?;
    let manifest = match parse_manifest(&pulled.bytes) {
        Ok(manifest) => manifest,
        Err(_) => {
            // Not an image manifest, so it should be an index: pick this host's build.
            let index = parse_index(&pulled.bytes)?;
            let descriptor = select_platform(&index, &os, &arch).map_err(|_| NoPlatform {
                arch: arch.to_string(),
            })?;
            let per_platform = Reference {
                reference: descriptor.digest().to_string(),
                ..reference.clone()
            };
            pulled = client.pull_manifest(&per_platform)?;
            parse_manifest(&pulled.bytes)?
        }
    };
    store.write_verified(&pulled.bytes[..], Some(&pulled.digest))?;

    let config = digest_of(manifest.config().digest().as_ref())?;
    if !store.contains(&config) {
        client.fetch_blob(&reference.repository, &config, store)?;
    }
    for layer in manifest.layers() {
        let digest = digest_of(layer.digest().as_ref())?;
        if !store.contains(&digest) {
            let compression = compression_of(layer.media_type().as_ref());
            fetch_layer(
                std::slice::from_mut(client),
                &reference.repository,
                &digest,
                compression,
                store,
            )?;
        }
    }
    Ok(pulled.digest)
}
