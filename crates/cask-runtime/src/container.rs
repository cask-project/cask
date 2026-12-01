//! OCI runtime verbs for one container (whitepaper section 4.1): `create`, `start`,
//! `state`, `kill` and `delete`.
//!
//! The container's parent process is the shim (`cask-shim`), and this module
//! spawns it. Linux only. The syscalls use `nix`, so this module has no `unsafe`.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill};
use nix::unistd::{Pid, mkfifo};

use crate::bundle::{Bundle, BundleError};
use crate::rootfs::{BindMount, Protections};
use crate::state::{self, Record, Status};

/// File name of the shim binary, looked up next to the runtime binary.
pub const SHIM_BINARY: &str = "cask-shim";
/// How long `create` waits for the shim to finish setup.
const CREATE_TIMEOUT: Duration = Duration::from_secs(20);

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

/// The Linux OCI runtime. Containers are stored under `root`.
#[derive(Clone, Debug)]
pub struct Runtime {
    root: PathBuf,
    shim: PathBuf,
}

impl Runtime {
    /// Creates a runtime that stores state under `root`. The shim is `$CASK_SHIM`,
    /// or `cask-shim` next to the current executable.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, ContainerError> {
        let shim = match std::env::var_os("CASK_SHIM") {
            Some(p) => PathBuf::from(p),
            None => {
                let exe = std::env::current_exe().map_err(|source| ContainerError::Io {
                    op: "locate",
                    path: PathBuf::from("current_exe"),
                    source,
                })?;
                exe.parent().unwrap_or(Path::new(".")).join(SHIM_BINARY)
            }
        };
        Ok(Self {
            root: root.into(),
            shim,
        })
    }

    /// A runtime that stores state under `root` and starts the shim at `shim`.
    pub fn with_shim(root: impl Into<PathBuf>, shim: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            shim: shim.into(),
        }
    }

    /// The state root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn read(&self, id: &str) -> Result<Record, ContainerError> {
        state::read(&self.root, id).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => ContainerError::NotFound(id.to_owned()),
            _ => ContainerError::Io {
                op: "read state for",
                path: state::container_dir(&self.root, id),
                source: e,
            },
        })
    }

    fn write(&self, record: &Record) -> Result<(), ContainerError> {
        state::write(&self.root, record).map_err(|source| ContainerError::Io {
            op: "write state for",
            path: state::container_dir(&self.root, &record.id),
            source,
        })
    }

    fn require(&self, id: &str, expected: Status) -> Result<Record, ContainerError> {
        let record = self.read(id)?;
        if record.status != expected {
            return Err(ContainerError::WrongStatus {
                id: id.to_owned(),
                status: record.status.as_str(),
                expected: expected.as_str(),
            });
        }
        Ok(record)
    }
}

impl RuntimeBackend for Runtime {
    fn create(&self, id: &str, bundle: &Path) -> Result<Record, ContainerError> {
        let bundle_dir = fs::canonicalize(bundle).map_err(|source| ContainerError::Io {
            op: "resolve",
            path: bundle.to_path_buf(),
            source,
        })?;
        // Validate the bundle before anything is created.
        Bundle::load(&bundle_dir)?;

        let dir = state::container_dir(&self.root, id);
        if dir.exists() {
            return Err(ContainerError::Exists(id.to_owned()));
        }
        fs::create_dir_all(&dir).map_err(|source| ContainerError::Io {
            op: "create",
            path: dir.clone(),
            source,
        })?;
        let fifo = state::fifo_path(&self.root, id);
        mkfifo(
            &fifo,
            nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
        )
        .map_err(|source| ContainerError::Sys {
            op: "mkfifo",
            source,
        })?;

        let record = Record {
            id: id.to_owned(),
            bundle: bundle_dir,
            status: Status::Creating,
            shim_pid: None,
            container_pid: None,
            exit_code: None,
            exit_signal: None,
        };
        self.write(&record)?;

        if !self.shim.is_file() {
            return Err(ContainerError::ShimNotFound(self.shim.clone()));
        }
        // The shim is detached. It outlives this command and keeps the container's parent alive.
        Command::new(&self.shim)
            .arg("run")
            .arg("--root")
            .arg(&self.root)
            .arg("--id")
            .arg(id)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            // The shim's own errors go to shim.log, so a failed setup is visible.
            .stderr(
                open_log(&self.root, id, "shim").map_err(|source| ContainerError::Io {
                    op: "open",
                    path: state::log_path(&self.root, id, "shim"),
                    source,
                })?,
            )
            .spawn()
            .map_err(|source| ContainerError::Io {
                op: "spawn shim",
                path: self.shim.clone(),
                source,
            })?;

        let deadline = Instant::now() + CREATE_TIMEOUT;
        loop {
            let current = self.read(id)?;
            match current.status {
                Status::Created => return Ok(current),
                Status::Stopped => {
                    return Err(ContainerError::WrongStatus {
                        id: id.to_owned(),
                        status: "stopped",
                        expected: "created",
                    });
                }
                _ => {}
            }
            if Instant::now() > deadline {
                return Err(ContainerError::CreateTimeout(id.to_owned()));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn start(&self, id: &str) -> Result<(), ContainerError> {
        let mut record = self.require(id, Status::Created)?;
        // Mark running before releasing the process, so `state` is accurate once start returns.
        record.status = Status::Running;
        self.write(&record)?;
        let fifo = state::fifo_path(&self.root, id);
        // Blocks until the container process has opened the FIFO.
        let mut f = OpenOptions::new()
            .write(true)
            .open(&fifo)
            .map_err(|source| ContainerError::Io {
                op: "open",
                path: fifo.clone(),
                source,
            })?;
        f.write_all(b"s").map_err(|source| ContainerError::Io {
            op: "write",
            path: fifo.clone(),
            source,
        })?;
        Ok(())
    }

    fn state(&self, id: &str) -> Result<Record, ContainerError> {
        self.read(id)
    }

    fn kill(&self, id: &str, signal: Signal) -> Result<(), ContainerError> {
        let record = self.read(id)?;
        match record.status {
            Status::Created | Status::Running => {}
            other => {
                return Err(ContainerError::WrongStatus {
                    id: id.to_owned(),
                    status: other.as_str(),
                    expected: "created or running",
                });
            }
        }
        let pid = record
            .container_pid
            .ok_or_else(|| ContainerError::WrongStatus {
                id: id.to_owned(),
                status: record.status.as_str(),
                expected: "a container process",
            })?;
        kill(Pid::from_raw(pid), signal)
            .map_err(|source| ContainerError::Sys { op: "kill", source })
    }

    fn delete(&self, id: &str) -> Result<(), ContainerError> {
        let record = self.read(id)?;
        match record.status {
            Status::Stopped => {}
            Status::Created => {
                // Stop the waiting container process and its shim, so neither outlives the container.
                if let Some(pid) = record.container_pid {
                    let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
                }
                if let Some(pid) = record.shim_pid {
                    let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
                }
            }
            other => {
                return Err(ContainerError::WrongStatus {
                    id: id.to_owned(),
                    status: other.as_str(),
                    expected: "stopped or created",
                });
            }
        }
        let dir = state::container_dir(&self.root, id);
        fs::remove_dir_all(&dir).map_err(|source| ContainerError::Io {
            op: "remove",
            path: dir,
            source,
        })
    }
}

/// Converts the bundle's bind mounts to [`BindMount`]s. Mounts that are not `bind`
/// (proc, tmpfs and similar) are set up by the rootfs code, not here.
pub fn bind_mounts(bundle: &Bundle) -> Vec<BindMount> {
    let mounts = bundle.spec().mounts().as_ref().cloned().unwrap_or_default();
    mounts
        .iter()
        .filter(|m| m.typ().as_deref() == Some("bind"))
        .filter_map(|m| {
            Some(BindMount {
                source: m.source().clone()?,
                destination: m.destination().clone(),
                read_only: m
                    .options()
                    .as_ref()
                    .is_some_and(|opts| opts.iter().any(|o| o == "ro")),
            })
        })
        .collect()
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

/// Opens the container's log for writing, creating it if needed.
pub fn open_log(root: &Path, id: &str, stream: &str) -> std::io::Result<File> {
    File::create(state::log_path(root, id, stream))
}

/// Reads the masked and read-only paths from the bundle's `linux` section.
pub fn protections_from_spec(bundle: &Bundle) -> Protections {
    let linux = bundle.spec().linux().as_ref();
    let to_paths = |list: Option<&Vec<String>>| -> Vec<PathBuf> {
        list.map(|v| v.iter().map(PathBuf::from).collect())
            .unwrap_or_default()
    };
    Protections {
        masked: to_paths(linux.and_then(|l| l.masked_paths().as_ref())),
        readonly: to_paths(linux.and_then(|l| l.readonly_paths().as_ref())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protections_are_read_from_the_linux_section() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("rootfs")).unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{
                "ociVersion": "1.0.2",
                "process": { "user": {"uid":0,"gid":0}, "args": ["sh"], "cwd": "/" },
                "root": { "path": "rootfs" },
                "linux": {
                    "maskedPaths": ["/proc/kcore", "/etc/secret"],
                    "readonlyPaths": ["/etc/ro"]
                }
            }"#,
        )
        .unwrap();
        let bundle = Bundle::load(dir.path()).unwrap();
        let p = protections_from_spec(&bundle);
        assert_eq!(
            p.masked,
            vec![PathBuf::from("/proc/kcore"), PathBuf::from("/etc/secret")]
        );
        assert_eq!(p.readonly, vec![PathBuf::from("/etc/ro")]);
    }
}
