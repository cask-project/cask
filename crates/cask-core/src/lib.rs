#![forbid(unsafe_code)]
//! cask-core: shared types used by every cask crate (whitepaper section 7).
//!
//! This crate depends on no other workspace crate.

mod digest;
mod error;
mod id;
pub mod kernel;
mod state;

pub use digest::{DigestError, Sha256Digest};
pub use error::{CaskError, ErrorKind};
pub use id::{ContainerId, IdError, ImageId, NetworkId, RequestId, VolumeId};
pub use state::ContainerState;
