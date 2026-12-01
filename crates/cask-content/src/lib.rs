#![forbid(unsafe_code)]
//! cask-content: images, the content-addressed blob store, and the registry client
//! (whitepaper section 4.4).

pub mod blob;

pub use blob::{BlobError, BlobStore};
