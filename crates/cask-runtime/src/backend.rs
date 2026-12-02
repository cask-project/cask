//! The runtime interface shared by every OCI runtime backend (whitepaper section 4.1).
//!
//! The Linux backend ([`crate::container::Runtime`]) and the macOS VM backend
//! ([`crate::vm::backend::MacosVm`]) both implement [`RuntimeBackend`], and both report
//! [`ContainerError`]. This module compiles on every platform.

use std::path::{Path, PathBuf};

use nix::sys::signal::Signal;

use crate::bundle::BundleError;
use crate::state::Record;

/// Errors from the runtime verbs.
#[derive(Debug, thiserror::Error)]
pub enum ContainerError {
    /// The bundle is not valid.
    #[error(transparent)]
    Bundle(#[from] BundleError),
    /// A container with this ID already exists.
    #[error("container {0} already exists")]
    Exists(String),
    /// No container with this ID exists.
    #[error("container {0} does not exist")]
    NotFound(String),
    /// The container is in the wrong status for this verb.
    #[error("container {id} is {status}; this operation needs it to be {expected}")]
    WrongStatus {
        /// The container ID.
        id: String,
        /// Its current status.
        status: &'static str,
        /// The status the operation needs.
        expected: &'static str,
    },
    /// A file, FIFO or process operation failed.
    #[error("{op} {path}: {source}")]
    Io {
        /// The operation that failed.
        op: &'static str,
        /// The path involved.
        path: PathBuf,
        /// The underlying OS error.
        #[source]
        source: std::io::Error,
    },
    /// The shim binary was not found next to the runtime binary.
    #[error("shim binary {0} not found; build cask-shim or set CASK_SHIM")]
    ShimNotFound(PathBuf),
    /// The shim did not finish setup in time.
    #[error("container {0} did not reach the created state in time")]
    CreateTimeout(String),
    /// A VM backend failure, with the reason.
    #[error("{0}")]
    Vm(String),
    /// A signal name or number is not recognized.
    #[error("unknown signal {0:?}")]
    UnknownSignal(String),
    /// A signal or syscall failed.
    #[error("{op}: {source}")]
    Sys {
        /// The operation that failed.
        op: &'static str,
        /// The underlying error.
        #[source]
        source: nix::Error,
    },
}

/// The operations of an OCI runtime backend.
///
/// The Linux OCI backend, [`Runtime`], is the only implementation for now. The
/// macOS VM backend (Version 1.5) will implement this trait too.
pub trait RuntimeBackend {
    /// Sets up a container from a bundle, and leaves it created.
    fn create(&self, id: &str, bundle: &Path) -> Result<Record, ContainerError>;
    /// Starts a created container.
    fn start(&self, id: &str) -> Result<(), ContainerError>;
    /// Reads a container's state.
    fn state(&self, id: &str) -> Result<Record, ContainerError>;
    /// Sends a signal to the container process.
    fn kill(&self, id: &str, signal: Signal) -> Result<(), ContainerError>;
    /// Removes a stopped or created container.
    fn delete(&self, id: &str) -> Result<(), ContainerError>;
}

/// Parses a signal name (`SIGKILL`, `KILL`) or number (`9`).
pub fn parse_signal(text: &str) -> Result<Signal, ContainerError> {
    if let Ok(n) = text.parse::<i32>() {
        return Signal::try_from(n).map_err(|_| ContainerError::UnknownSignal(text.to_owned()));
    }
    let upper = text.to_ascii_uppercase();
    let name = if upper.starts_with("SIG") {
        upper
    } else {
        format!("SIG{upper}")
    };
    name.parse::<Signal>()
        .map_err(|_| ContainerError::UnknownSignal(text.to_owned()))
}
