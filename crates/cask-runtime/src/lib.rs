//! cask-runtime: creates and supervises a single container from an OCI runtime bundle
//! (whitepaper section 4.1). Syscall wrappers that need `unsafe` will live under `sys`.

#[cfg(unix)]
pub mod backend;
pub mod bundle;
pub mod cgroups;
pub mod namespaces;
pub mod preflight;
pub mod rootfs;
pub mod seccomp_default;
pub mod state;
#[cfg(unix)]
pub mod vm;

pub use bundle::{Bundle, BundleError};
pub use cgroups::{Cgroup, CgroupError, CgroupLimits};
pub use namespaces::{NamespaceError, NamespaceKind};
pub use rootfs::{BindMount, RootfsError, pivot_into_rootfs};
pub use state::{Record, Status};

#[cfg(target_os = "linux")]
pub mod container;
#[cfg(target_os = "linux")]
pub mod process;
