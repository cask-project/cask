//! On-disk state of one container (whitepaper section 4.1, OCI runtime state).
//!
//! Each container has a directory `<root>/<id>/` holding `state.json`, the start
//! FIFO, and the container's stdout and stderr logs. Writes go to a temp file and
//! are renamed into place, so a reader never sees a partial record.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Name of the state file inside a container directory.
pub const STATE_FILE: &str = "state.json";
/// Name of the FIFO that `start` writes to.
pub const START_FIFO: &str = "start.fifo";

/// OCI container status values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// The shim is setting the container up.
    Creating,
    /// Set up and waiting for `start`.
    Created,
    /// The container process is running.
    Running,
    /// The container process has exited.
    Stopped,
}

impl Status {
    /// The lowercase name used in `state` output.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Creating => "creating",
            Status::Created => "created",
            Status::Running => "running",
            Status::Stopped => "stopped",
        }
    }
}

/// The record stored for each container.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    /// Container ID.
    pub id: String,
    /// Absolute path of the bundle.
    pub bundle: PathBuf,
    /// Current status.
    pub status: Status,
    /// PID of the shim, as seen from the host.
    #[serde(default)]
    pub shim_pid: Option<i32>,
    /// PID of the container's process, as seen from the host.
    #[serde(default)]
    pub container_pid: Option<i32>,
    /// Exit code, once stopped and not killed by a signal.
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// Signal that ended the process, once stopped.
    #[serde(default)]
    pub exit_signal: Option<i32>,
}

/// The directory for one container.
pub fn container_dir(root: &Path, id: &str) -> PathBuf {
    root.join(id)
}

/// Path of the FIFO for one container.
pub fn fifo_path(root: &Path, id: &str) -> PathBuf {
    container_dir(root, id).join(START_FIFO)
}

/// Path of the stdout or stderr log for one container.
pub fn log_path(root: &Path, id: &str, stream: &str) -> PathBuf {
    container_dir(root, id).join(format!("{stream}.log"))
}

/// Reads the record for `id`.
pub fn read(root: &Path, id: &str) -> io::Result<Record> {
    let text = fs::read_to_string(container_dir(root, id).join(STATE_FILE))?;
    serde_json::from_str(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Writes the record for `record.id`, atomically.
pub fn write(root: &Path, record: &Record) -> io::Result<()> {
    let dir = container_dir(root, &record.id);
    let tmp = dir.join(format!("{STATE_FILE}.tmp"));
    let text = serde_json::to_string_pretty(record)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, text)?;
    fs::rename(&tmp, dir.join(STATE_FILE))
}
