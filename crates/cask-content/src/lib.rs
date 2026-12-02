#![forbid(unsafe_code)]
//! cask-content: images, the content-addressed blob store, and the registry client
//! (whitepaper section 4.4).

pub mod blob;
pub mod layers;
pub mod manifest;
pub mod refs;
pub mod registry;

pub use blob::{BlobError, BlobStore};
pub use layers::{Compression, LayerError, LayerRecord};
pub use manifest::{ArtifactKind, ManifestError};
pub use refs::{RefError, RefStore, Reference};
pub use registry::{Credentials, RegistryClient, RegistryError};
