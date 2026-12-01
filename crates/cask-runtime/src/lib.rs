//! cask-runtime: creates and supervises a single container from an OCI runtime bundle
//! (whitepaper section 4.1). Syscall wrappers that need `unsafe` will live under `sys`.

pub mod bundle;
pub mod namespaces;
pub mod rootfs;

pub use bundle::{Bundle, BundleError};
pub use namespaces::{NamespaceError, NamespaceKind};
pub use rootfs::{BindMount, RootfsError, pivot_into_rootfs};
