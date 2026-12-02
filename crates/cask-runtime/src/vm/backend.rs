//! The macOS VM backend (V1.5-6): the OCI runtime verbs, with each container in its own VM.
//!
//! Each container has a directory `<root>/<id>/`. It holds the rootfs (a copy-on-write clone of
//! the bundle's), the guest configuration, the monitor's control socket and its log. The VM
//! monitor, `cask-vmm` (V1.5-5), owns the VM. This backend starts the monitor and talks to it over
//! the control socket. A restarted backend reads state from the same monitor.
//!
//! The module compiles on every platform. Creating a container needs macOS, to clone the rootfs.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::Signal;

use super::config::{init_records, vm_size};
use super::protocol::{Reply, Request, encode_request, parse_reply};
use crate::backend::{ContainerError, RuntimeBackend};
use crate::state::{self, Record, Status};

/// The VM monitor's binary name. The backend looks for it next to the current executable.
pub const MONITOR_BINARY: &str = "cask-vmm";
/// The monitor's control socket, in the container directory.
pub const CONTROL_SOCKET: &str = "control.sock";
/// The socket the guest connects to over vsock, in the container directory.
pub const VSOCK_SOCKET: &str = "vsock.sock";
/// The guest configuration the monitor sends to the init, in the container directory.
pub const GUEST_CONFIG: &str = "guest.cfg";
/// The monitor's stdout and stderr, in the container directory.
pub const MONITOR_LOG: &str = "monitor.log";
/// The container's rootfs, in the container directory.
pub const ROOTFS: &str = "rootfs";
/// The VM's size (vCPUs and memory), in the container directory. The monitor reads it at boot.
pub const VM_SIZE: &str = "vm.json";
/// The guest kernel library. libkrun looks for it in the monitor's working directory, so the
/// backend links it there.
pub const LIBKRUNFW: &str = "libkrunfw.5.dylib";

const CREATE_TIMEOUT: Duration = Duration::from_secs(20);
const DELETE_TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(50);
/// The longest socket path macOS accepts: `sun_path` is 104 bytes, one of them the NUL byte.
const MAX_SOCKET_PATH: usize = 103;

/// Refuses a container directory whose socket paths are too long to bind. The monitor would fail
/// to bind them, and the reason would otherwise show only in its log.
fn check_socket_paths(dir: &Path) -> Result<(), ContainerError> {
    for name in [CONTROL_SOCKET, VSOCK_SOCKET] {
        let path = dir.join(name);
        let len = path.as_os_str().len();
        if len > MAX_SOCKET_PATH {
            return Err(ContainerError::Vm(format!(
                "the socket path {} is {len} bytes; macOS allows {MAX_SOCKET_PATH}. Use a shorter state root",
                path.display()
            )));
        }
    }
    Ok(())
}

/// The VM backend. Containers are stored under `root`.
#[derive(Clone, Debug)]
pub struct MacosVm {
    root: PathBuf,
    monitor: PathBuf,
}

impl MacosVm {
    /// A VM backend that stores state under `root`. The monitor is `$CASK_VMM`, or `cask-vmm`
    /// next to the current executable.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, ContainerError> {
        let monitor = match std::env::var_os("CASK_VMM") {
            Some(path) => PathBuf::from(path),
            None => sibling(MONITOR_BINARY)?,
        };
        Ok(Self::with_monitor(root, monitor))
    }

    /// A VM backend that stores state under `root` and starts the monitor at `monitor`.
    pub fn with_monitor(root: impl Into<PathBuf>, monitor: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            monitor: monitor.into(),
        }
    }

    /// The state root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn dir(&self, id: &str) -> PathBuf {
        state::container_dir(&self.root, id)
    }

    /// The container's directory, or `NotFound` if it does not exist.
    fn existing_dir(&self, id: &str) -> Result<PathBuf, ContainerError> {
        let dir = self.dir(id);
        if dir.is_dir() {
            Ok(dir)
        } else {
            Err(ContainerError::NotFound(id.to_owned()))
        }
    }

    /// Sends one request to the monitor and reads its reply.
    fn request(&self, id: &str, request: Request) -> Result<Reply, ContainerError> {
        let socket = self.dir(id).join(CONTROL_SOCKET);
        let mut stream = UnixStream::connect(&socket).map_err(|source| ContainerError::Io {
            op: "connect",
            path: socket.clone(),
            source,
        })?;
        stream
            .write_all(encode_request(request).as_bytes())
            .map_err(|source| ContainerError::Io {
                op: "send request to",
                path: socket.clone(),
                source,
            })?;
        let mut line = String::new();
        BufReader::new(&stream)
            .read_line(&mut line)
            .map_err(|source| ContainerError::Io {
                op: "read reply from",
                path: socket.clone(),
                source,
            })?;
        parse_reply(line.trim_end()).map_err(ContainerError::Vm)
    }

    /// The state of a container, from its monitor if the monitor is reachable.
    fn read_state(&self, id: &str) -> Result<Record, ContainerError> {
        self.existing_dir(id)?;
        match self.request(id, Request::State) {
            Ok(Reply::State(json)) => {
                serde_json::from_str(&json).map_err(|e| ContainerError::Vm(e.to_string()))
            }
            Ok(Reply::Error(message)) => Err(ContainerError::Vm(message)),
            Ok(Reply::Ok) => Err(ContainerError::Vm("the monitor sent ok to state".into())),
            // No monitor to ask: the record on disk is the last state it wrote.
            Err(_) => state::read(&self.root, id).map_err(|source| ContainerError::Io {
                op: "read state of",
                path: self.dir(id),
                source,
            }),
        }
    }

    /// Sends a request that must succeed.
    fn expect_ok(&self, id: &str, request: Request) -> Result<(), ContainerError> {
        self.existing_dir(id)?;
        match self.request(id, request)? {
            Reply::Ok => Ok(()),
            Reply::Error(message) => Err(ContainerError::Vm(message)),
            Reply::State(_) => Err(ContainerError::Vm(
                "the monitor sent state to a request".into(),
            )),
        }
    }
}

impl RuntimeBackend for MacosVm {
    fn create(&self, id: &str, bundle: &Path) -> Result<Record, ContainerError> {
        let dir = self.dir(id);
        if dir.exists() {
            return Err(ContainerError::Vm(format!("container {id} already exists")));
        }
        check_socket_paths(&dir)?;
        let result: Result<Record, ContainerError> = (|| {
            let bundle = fs::canonicalize(bundle).map_err(|source| ContainerError::Io {
                op: "resolve",
                path: bundle.to_owned(),
                source,
            })?;
            let config_path = bundle.join("config.json");
            let config_text =
                fs::read_to_string(&config_path).map_err(|source| ContainerError::Io {
                    op: "read",
                    path: config_path.clone(),
                    source,
                })?;
            let oci: serde_json::Value = serde_json::from_str(&config_text)
                .map_err(|e| ContainerError::Vm(e.to_string()))?;
            let guest_config = init_records(&oci).map_err(|e| ContainerError::Vm(e.to_string()))?;
            let size = vm_size(&oci).map_err(|e| ContainerError::Vm(e.to_string()))?;
            let size_json =
                serde_json::to_string(&size).map_err(|e| ContainerError::Vm(e.to_string()))?;

            fs::create_dir_all(&dir).map_err(|source| ContainerError::Io {
                op: "create",
                path: dir.clone(),
                source,
            })?;
            clone_rootfs(&bundle.join(ROOTFS), &dir.join(ROOTFS))?;
            fs::write(dir.join(GUEST_CONFIG), guest_config).map_err(|source| {
                ContainerError::Io {
                    op: "write",
                    path: dir.join(GUEST_CONFIG),
                    source,
                }
            })?;
            fs::write(dir.join(VM_SIZE), size_json).map_err(|source| ContainerError::Io {
                op: "write",
                path: dir.join(VM_SIZE),
                source,
            })?;
            // The monitor runs in this directory, where libkrun looks for libkrunfw.
            let libkrunfw = self
                .monitor
                .parent()
                .unwrap_or(Path::new("."))
                .join(LIBKRUNFW);
            if libkrunfw.exists() {
                let _ = symlink(&libkrunfw, dir.join(LIBKRUNFW));
            }

            let record = Record {
                id: id.to_owned(),
                bundle: bundle.clone(),
                status: Status::Creating,
                shim_pid: None,
                container_pid: None,
                exit_code: None,
                exit_signal: None,
            };
            state::write(&self.root, &record).map_err(|source| ContainerError::Io {
                op: "write state of",
                path: dir.clone(),
                source,
            })?;

            let log_path = dir.join(MONITOR_LOG);
            let log = File::create(&log_path).map_err(|source| ContainerError::Io {
                op: "create",
                path: log_path.clone(),
                source,
            })?;
            let log_copy = log.try_clone().map_err(|source| ContainerError::Io {
                op: "duplicate",
                path: log_path.clone(),
                source,
            })?;
            let mut monitor: Child = Command::new(&self.monitor)
                .arg("--dir")
                .arg(&dir)
                .arg("--id")
                .arg(id)
                .arg("--bundle")
                .arg(&bundle)
                .current_dir(&dir)
                .stdin(Stdio::null())
                .stdout(log)
                .stderr(log_copy)
                // Its own process group, so a signal to the backend's group does not reach the VM.
                .process_group(0)
                .spawn()
                .map_err(|source| ContainerError::Io {
                    op: "start",
                    path: self.monitor.clone(),
                    source,
                })?;

            let deadline = Instant::now() + CREATE_TIMEOUT;
            loop {
                if let Ok(Some(status)) = monitor.try_wait() {
                    return Err(ContainerError::Vm(format!(
                        "the VM monitor exited during create ({status}); see {}",
                        log_path.display()
                    )));
                }
                if let Ok(Reply::State(json)) = self.request(id, Request::State) {
                    if let Ok(record) = serde_json::from_str::<Record>(&json) {
                        if record.status == Status::Created {
                            return Ok(record);
                        }
                    }
                }
                if Instant::now() >= deadline {
                    let _ = monitor.kill();
                    let _ = monitor.wait();
                    return Err(ContainerError::CreateTimeout(id.to_owned()));
                }
                thread::sleep(POLL);
            }
        })();
        if result.is_err() {
            // A failed create leaves nothing behind: no directory and no stale record.
            let _ = fs::remove_dir_all(&dir);
        }
        result
    }

    fn start(&self, id: &str) -> Result<(), ContainerError> {
        self.expect_ok(id, Request::Start)
    }

    fn state(&self, id: &str) -> Result<Record, ContainerError> {
        self.read_state(id)
    }

    fn kill(&self, id: &str, signal: Signal) -> Result<(), ContainerError> {
        self.expect_ok(id, Request::Kill(signal as i32))
    }

    fn delete(&self, id: &str) -> Result<(), ContainerError> {
        let dir = self.existing_dir(id)?;
        let socket = dir.join(CONTROL_SOCKET);
        if self.request(id, Request::Delete).is_ok() {
            // The monitor removes its socket as it exits. Wait for that before removing the
            // directory, so the monitor is not still writing into it.
            let deadline = Instant::now() + DELETE_TIMEOUT;
            while socket.exists() && Instant::now() < deadline {
                thread::sleep(POLL);
            }
        }
        fs::remove_dir_all(&dir).map_err(|source| ContainerError::Io {
            op: "remove",
            path: dir,
            source,
        })
    }
}

/// `name` next to the current executable.
fn sibling(name: &str) -> Result<PathBuf, ContainerError> {
    let exe = std::env::current_exe().map_err(|source| ContainerError::Io {
        op: "locate",
        path: PathBuf::from("current_exe"),
        source,
    })?;
    Ok(exe.parent().unwrap_or(Path::new(".")).join(name))
}

/// Copies a bundle's rootfs into the container directory, as a copy-on-write clone (APFS
/// `clonefile`). Writes in the container then never reach the bundle.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn clone_rootfs(source: &Path, target: &Path) -> Result<(), ContainerError> {
    use std::ffi::{CString, c_char, c_int};
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn clonefile(source: *const c_char, target: *const c_char, flags: u32) -> c_int;
    }
    let to_c = |path: &Path| {
        CString::new(path.as_os_str().as_bytes()).map_err(|_| ContainerError::Io {
            op: "clone",
            path: path.to_owned(),
            source: std::io::Error::other("path holds a NUL byte"),
        })
    };
    let (from, to) = (to_c(source)?, to_c(target)?);
    if unsafe { clonefile(from.as_ptr(), to.as_ptr(), 0) } < 0 {
        return Err(ContainerError::Io {
            op: "clone",
            path: source.to_owned(),
            source: std::io::Error::last_os_error(),
        });
    }
    Ok(())
}

/// The VM backend needs macOS for the rootfs clone.
#[cfg(not(target_os = "macos"))]
fn clone_rootfs(_source: &Path, _target: &Path) -> Result<(), ContainerError> {
    Err(ContainerError::Vm(
        "the VM backend needs macOS to clone the rootfs".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_container_is_not_found() {
        let root = tempfile::tempdir().unwrap();
        let vm = MacosVm::with_monitor(root.path(), "/nonexistent/cask-vmm");
        assert!(matches!(vm.state("nope"), Err(ContainerError::NotFound(_))));
        assert!(matches!(vm.start("nope"), Err(ContainerError::NotFound(_))));
        assert!(matches!(
            vm.delete("nope"),
            Err(ContainerError::NotFound(_))
        ));
    }

    #[test]
    fn create_refuses_a_bundle_without_a_config() {
        let root = tempfile::tempdir().unwrap();
        let bundle = tempfile::tempdir().unwrap();
        let vm = MacosVm::with_monitor(root.path(), "/nonexistent/cask-vmm");
        assert!(vm.create("c1", bundle.path()).is_err());
        assert!(!root.path().join("c1").exists());
    }

    #[test]
    fn a_stored_record_is_read_when_no_monitor_answers() {
        let root = tempfile::tempdir().unwrap();
        let record = Record {
            id: "c2".into(),
            bundle: PathBuf::from("/bundle"),
            status: Status::Stopped,
            shim_pid: None,
            container_pid: None,
            exit_code: Some(3),
            exit_signal: None,
        };
        fs::create_dir(root.path().join("c2")).unwrap();
        state::write(root.path(), &record).unwrap();
        let vm = MacosVm::with_monitor(root.path(), "/nonexistent/cask-vmm");
        assert_eq!(vm.state("c2").unwrap(), record);
    }

    #[test]
    fn a_socket_path_over_the_macos_limit_is_refused() {
        assert!(check_socket_paths(Path::new("/short/c1")).is_ok());
        let long = format!("/{}", "x".repeat(MAX_SOCKET_PATH));
        assert!(matches!(
            check_socket_paths(Path::new(&long)),
            Err(ContainerError::Vm(_))
        ));
    }
}
