//! OCI image index and image manifest parsing (whitepaper section 4.4).
//!
//! The types and required-field checks come from `oci-spec`. This module adds platform
//! selection from an index, and a rejection of manifests that do not describe an image.

use oci_spec::image::{Arch, Descriptor, ImageIndex, ImageManifest, Os};

/// Errors from parsing an index or manifest.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    /// The document is not valid JSON, or does not match the OCI schema.
    #[error("cannot parse {kind}: {reason}")]
    Parse {
        /// Which document failed: "index" or "manifest".
        kind: &'static str,
        /// The parser's message.
        reason: String,
    },
    /// The manifest has no config, so it does not describe an image.
    #[error("manifest has no config descriptor")]
    MissingConfig,
    /// The index has no entry for the requested platform.
    #[error("index has no manifest for {os}/{arch}")]
    NoPlatform {
        /// The requested operating system.
        os: String,
        /// The requested architecture.
        arch: String,
    },
}

/// The kind of artifact a manifest describes. Only Linux images exist for now. WASI
/// components are parked (whitepaper section 4.11), so WIT-only rejection is not needed yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactKind {
    /// A Linux container image.
    LinuxImage,
}

/// Parses an OCI image index from JSON bytes.
pub fn parse_index(bytes: &[u8]) -> Result<ImageIndex, ManifestError> {
    serde_json::from_slice(bytes).map_err(|e| ManifestError::Parse {
        kind: "index",
        reason: e.to_string(),
    })
}

/// Parses an OCI image manifest from JSON bytes, and rejects one with no config.
pub fn parse_manifest(bytes: &[u8]) -> Result<ImageManifest, ManifestError> {
    let manifest: ImageManifest =
        serde_json::from_slice(bytes).map_err(|e| ManifestError::Parse {
            kind: "manifest",
            reason: e.to_string(),
        })?;
    // The schema requires config, but reject an empty descriptor too.
    if manifest.config().digest().to_string().is_empty() {
        return Err(ManifestError::MissingConfig);
    }
    Ok(manifest)
}

/// Finds the index entry for an OS and architecture, such as `linux` and `amd64`.
pub fn select_platform<'a>(
    index: &'a ImageIndex,
    os: &Os,
    arch: &Arch,
) -> Result<&'a Descriptor, ManifestError> {
    index
        .manifests()
        .iter()
        .find(|d| {
            d.platform()
                .as_ref()
                .is_some_and(|p| p.os() == os && p.architecture() == arch)
        })
        .ok_or_else(|| ManifestError::NoPlatform {
            os: os.to_string(),
            arch: arch.to_string(),
        })
}

/// Classifies a manifest. Every manifest that reaches this point is a Linux image.
pub fn artifact_kind(_manifest: &ImageManifest) -> ArtifactKind {
    ArtifactKind::LinuxImage
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &[u8] = include_bytes!("../tests/fixtures/index.json");
    const MANIFEST: &[u8] = include_bytes!("../tests/fixtures/manifest.json");

    #[test]
    fn parses_the_index_and_selects_each_platform() {
        let index = parse_index(INDEX).unwrap();
        let amd = select_platform(&index, &Os::Linux, &Arch::Amd64).unwrap();
        assert!(amd.digest().to_string().starts_with("sha256:1111"));
        let arm = select_platform(&index, &Os::Linux, &Arch::ARM64).unwrap();
        assert!(arm.digest().to_string().starts_with("sha256:2222"));
    }

    #[test]
    fn missing_platform_is_an_error() {
        let index = parse_index(INDEX).unwrap();
        let err = select_platform(&index, &Os::Linux, &Arch::RISCV64).unwrap_err();
        assert!(matches!(err, ManifestError::NoPlatform { .. }), "{err:?}");
    }

    #[test]
    fn parses_the_manifest_and_classifies_it_as_a_linux_image() {
        let manifest = parse_manifest(MANIFEST).unwrap();
        assert_eq!(manifest.layers().len(), 1);
        assert_eq!(artifact_kind(&manifest), ArtifactKind::LinuxImage);
    }

    #[test]
    fn manifest_without_config_is_rejected() {
        let bad = br#"{ "schemaVersion": 2, "layers": [] }"#;
        let err = parse_manifest(bad).unwrap_err();
        assert!(
            matches!(
                err,
                ManifestError::Parse {
                    kind: "manifest",
                    ..
                }
            ),
            "{err:?}"
        );
    }

    #[test]
    fn invalid_json_is_a_parse_error() {
        assert!(matches!(
            parse_index(b"{ nope").unwrap_err(),
            ManifestError::Parse { kind: "index", .. }
        ));
    }
}
