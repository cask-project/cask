//! cask-runtime: creates and supervises a single container from an OCI runtime bundle
//! (whitepaper section 4.1). Syscall wrappers that need `unsafe` will live under `sys`.

pub mod bundle;

pub use bundle::{Bundle, BundleError};
