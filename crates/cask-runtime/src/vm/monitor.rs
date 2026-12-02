//! The VM monitor (V1.5-5): the process that owns one container's VM.
//!
//! The monitor creates the VM with libkrun, and it holds the VM's handle for the VM's life. It
//! accepts the guest init's vsock connection, sends the guest configuration, and tracks the
//! container's state from the init's reports (`ready`, `exit N`). It serves a control socket, so
//! the backend can read state, start the entrypoint, signal it, or stop the VM. The monitor runs
//! detached from the backend, so a backend crash does not stop the VM.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use super::backend::{CONTROL_SOCKET, GUEST_CONFIG, ROOTFS, VSOCK_SOCKET};
use super::ffi::Vm;
use super::protocol::{Reply, Request, encode_reply, parse_request};
use crate::preflight;
use crate::state::{self, Record, Status};

/// The guest's vsock port. The init connects here, and libkrun maps it to the vsock socket.
const GUEST_PORT: u32 = 1024;
/// The guest's init, at this path inside the rootfs.
const GUEST_INIT: &str = "/usr/local/bin/cask-guest-init";
const GUEST_VCPUS: u8 = 1;
const GUEST_RAM_MIB: u32 = 512;
const STOP_WAIT: Duration = Duration::from_secs(2);

/// What the monitor needs to start, from its command line.
#[derive(Debug)]
pub struct Args {
    /// The container directory.
    pub dir: PathBuf,
    /// The container ID.
    pub id: String,
    /// The bundle the container was created from.
    pub bundle: PathBuf,
}

/// The state the monitor shares between its threads.
struct Shared {
    root: PathBuf,
    record: Record,
    /// The guest's connection, for sending `start`, `kill` and `kill 9`.
    guest: Option<UnixStream>,
}

impl Shared {
    fn persist(&self) {
        if let Err(e) = state::write(&self.root, &self.record) {
            eprintln!("cask-vmm: cannot write the state: {e}");
        }
    }

    fn set_status(&mut self, status: Status) {
        self.record.status = status;
        self.persist();
    }
}

/// Runs the monitor for one container until its VM stops.
pub fn run(args: Args) -> Result<(), String> {
    // This binary must carry the Hypervisor entitlement, or the VM cannot start.
    preflight::check_host().map_err(|e| e.to_string())?;

    let dir = fs::canonicalize(&args.dir).map_err(|e| format!("{}: {e}", args.dir.display()))?;
    let root = dir
        .parent()
        .ok_or("the container directory has no parent")?
        .to_owned();
    let guest_config = fs::read(dir.join(GUEST_CONFIG))
        .map_err(|e| format!("read the guest configuration: {e}"))?;

    let control_path = dir.join(CONTROL_SOCKET);
    let vsock_path = dir.join(VSOCK_SOCKET);
    for path in [&control_path, &vsock_path] {
        let _ = fs::remove_file(path);
    }
    let control = UnixListener::bind(&control_path)
        .map_err(|e| format!("bind {}: {e}", control_path.display()))?;
    let vsock = UnixListener::bind(&vsock_path)
        .map_err(|e| format!("bind {}: {e}", vsock_path.display()))?;

    let shared = Arc::new(Mutex::new(Shared {
        root,
        record: Record {
            id: args.id.clone(),
            bundle: args.bundle.clone(),
            status: Status::Creating,
            shim_pid: Some(std::process::id() as i32),
            container_pid: None,
            exit_code: None,
            exit_signal: None,
        },
        guest: None,
    }));
    lock(&shared).persist();

    let vm = Vm::create()?;
    vm.configure(
        GUEST_VCPUS,
        GUEST_RAM_MIB,
        &dir.join(ROOTFS),
        GUEST_PORT,
        &vsock_path,
    )?;
    vm.exec(GUEST_INIT, &[GUEST_INIT], &[PATH])?;

    {
        let shared = Arc::clone(&shared);
        thread::spawn(move || serve_guest(vsock, shared, guest_config));
    }
    {
        let shared = Arc::clone(&shared);
        let control_path = control_path.clone();
        thread::spawn(move || serve_control(control, shared, control_path));
    }

    // Blocks while the VM runs. It returns only if libkrun fails.
    let code = vm.start_enter();
    {
        let mut state = lock(&shared);
        if state.record.status != Status::Stopped {
            state.set_status(Status::Stopped);
        }
    }
    let _ = fs::remove_file(&control_path);
    let _ = fs::remove_file(&vsock_path);
    if code < 0 {
        return Err(format!("the VM failed to run: {code}"));
    }
    Ok(())
}

const PATH: &str = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

fn lock(shared: &Arc<Mutex<Shared>>) -> MutexGuard<'_, Shared> {
    shared
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Accepts the guest's vsock connection, sends the guest configuration, and follows the init's
/// reports until it hangs up.
fn serve_guest(listener: UnixListener, shared: Arc<Mutex<Shared>>, guest_config: Vec<u8>) {
    let (conn, _) = match listener.accept() {
        Ok(accepted) => accepted,
        Err(e) => {
            eprintln!("cask-vmm: accept the guest: {e}");
            return;
        }
    };
    let writer = match conn.try_clone() {
        Ok(writer) => writer,
        Err(e) => {
            eprintln!("cask-vmm: duplicate the guest connection: {e}");
            return;
        }
    };
    lock(&shared).guest = Some(writer);
    let mut reader = BufReader::new(conn);
    if let Err(e) = reader.get_mut().write_all(&guest_config) {
        eprintln!("cask-vmm: send the guest configuration: {e}");
        return;
    }
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let mut state = lock(&shared);
        if line == "ready" {
            if state.record.status == Status::Creating {
                state.set_status(Status::Created);
            }
        } else if let Some(code) = line.strip_prefix("exit ") {
            state.record.exit_code = code.parse().ok();
            state.set_status(Status::Stopped);
        } else {
            eprintln!("guest: {line}");
        }
    }
    let mut state = lock(&shared);
    state.guest = None;
    if state.record.status != Status::Stopped {
        state.set_status(Status::Stopped);
    }
}

/// Serves control requests, one per connection.
fn serve_control(listener: UnixListener, shared: Arc<Mutex<Shared>>, control_path: PathBuf) {
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        handle_control(stream, &shared, &control_path);
    }
}

fn handle_control(stream: UnixStream, shared: &Arc<Mutex<Shared>>, control_path: &Path) {
    let mut line = String::new();
    let mut reader = match stream.try_clone() {
        Ok(clone) => BufReader::new(clone),
        Err(_) => return,
    };
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let (reply, delete) = match parse_request(line.trim_end()) {
        Ok(request) => (respond(request, shared), request == Request::Delete),
        Err(message) => (Reply::Error(message), false),
    };
    let mut stream = stream;
    let _ = stream.write_all(encode_reply(&reply).as_bytes());
    if delete {
        // Stop the VM and exit. The VM dies with this process.
        let deadline = Instant::now() + STOP_WAIT;
        while Instant::now() < deadline && lock(shared).record.status != Status::Stopped {
            thread::sleep(Duration::from_millis(20));
        }
        let _ = fs::remove_file(control_path);
        std::process::exit(0);
    }
}

/// Answers one request.
fn respond(request: Request, shared: &Arc<Mutex<Shared>>) -> Reply {
    let mut state = lock(shared);
    match request {
        Request::State => match serde_json::to_string(&state.record) {
            Ok(json) => Reply::State(json),
            Err(e) => Reply::Error(e.to_string()),
        },
        Request::Start => {
            if state.record.status != Status::Created {
                return Reply::Error("the container is not created".into());
            }
            if send_to_guest(&mut state, b"start\n") {
                state.set_status(Status::Running);
                Reply::Ok
            } else {
                Reply::Error("the guest is not connected".into())
            }
        }
        Request::Kill(signal) => {
            if state.record.status != Status::Running {
                return Reply::Error("the container is not running".into());
            }
            if send_to_guest(&mut state, format!("kill {signal}\n").as_bytes()) {
                Reply::Ok
            } else {
                Reply::Error("the guest is not connected".into())
            }
        }
        Request::Delete => {
            if state.record.status == Status::Running {
                send_to_guest(&mut state, b"kill 9\n");
            }
            Reply::Ok
        }
    }
}

fn send_to_guest(state: &mut Shared, bytes: &[u8]) -> bool {
    state
        .guest
        .as_mut()
        .is_some_and(|guest| guest.write_all(bytes).is_ok())
}
