//! The VM monitor (V1.5-5): the process that owns one container's VM.
//!
//! The monitor creates the VM with libkrun, and it holds the VM's handle for the VM's life. It
//! accepts the guest init's vsock connection, sends the guest configuration, and tracks the
//! container's state from the init's reports (`ready`, `exit N`). It serves a control socket, so
//! the backend can read state, start the entrypoint, signal it, or stop the VM. The monitor runs
//! detached from the backend, so a backend crash does not stop the VM.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use super::backend::{CONTROL_SOCKET, GUEST_CONFIG, ROOTFS, VM_SIZE, VSOCK_SOCKET};
use super::config::{DEFAULT_SIZE, VmSize};
use super::ffi::Vm;
use super::protocol::{Reply, Request, encode_reply, parse_request};
use crate::preflight;
use crate::state::{self, Record, Status};

/// The guest's vsock port. The init connects here, and libkrun maps it to the vsock socket.
const GUEST_PORT: u32 = 1024;
/// The guest's init, at this path inside the rootfs.
const GUEST_INIT: &str = "/usr/local/bin/cask-guest-init";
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
    // The size is fixed at boot. A container created before limits existed has no file, and it
    // gets the default size.
    let size: VmSize = match fs::read(dir.join(VM_SIZE)) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|e| format!("read the VM size: {e}"))?
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => DEFAULT_SIZE,
        Err(e) => return Err(format!("read the VM size: {e}")),
    };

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
        size.vcpus,
        size.ram_mib,
        &dir.join(ROOTFS),
        GUEST_PORT,
        &vsock_path,
    )?;
    vm.exec(GUEST_INIT, &[GUEST_INIT], &[PATH])?;

    let logs = Logs::open(&dir).map_err(|e| format!("open the container's logs: {e}"))?;
    {
        let shared = Arc::clone(&shared);
        thread::spawn(move || serve_guest(vsock, shared, guest_config, logs));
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

/// The container's stdout and stderr log files, in the container directory. They have the same
/// names and raw format as on Linux, where the shim writes them.
struct Logs {
    stdout: File,
    stderr: File,
}

impl Logs {
    fn open(dir: &Path) -> io::Result<Self> {
        let open = |name: &str| {
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join(name))
        };
        Ok(Logs {
            stdout: open("stdout.log")?,
            stderr: open("stderr.log")?,
        })
    }
}

/// One report from the guest init. See the init's header for the protocol.
#[derive(Debug, PartialEq, Eq)]
enum Report {
    /// The init finished setting up the process.
    Ready,
    /// The entrypoint exited with this status.
    Exit(i32),
    /// The entrypoint was killed by this signal.
    Signal(i32),
    /// A chunk of the entrypoint's output.
    Output { stderr: bool, bytes: Vec<u8> },
    /// Anything else, such as an error from the init.
    Other(String),
    /// The guest hung up.
    Hangup,
}

/// The most output the init sends in one frame.
const MAX_FRAME: usize = 4096;

/// Reads one report: a line, and for output, the bytes that follow it.
fn read_report<R: BufRead>(reader: &mut R) -> io::Result<Report> {
    let mut line = Vec::new();
    if reader.read_until(b'\n', &mut line)? == 0 {
        return Ok(Report::Hangup);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    let text = String::from_utf8_lossy(&line).into_owned();
    if text == "ready" {
        return Ok(Report::Ready);
    }
    if let Some(code) = text.strip_prefix("exit ") {
        return Ok(code
            .parse()
            .map(Report::Exit)
            .unwrap_or(Report::Other(text)));
    }
    if let Some(signal) = text.strip_prefix("signal ") {
        return Ok(signal
            .parse()
            .map(Report::Signal)
            .unwrap_or(Report::Other(text)));
    }
    for (tag, stderr) in [("out ", false), ("err ", true)] {
        if let Some(len) = text.strip_prefix(tag) {
            let len: usize = match len.parse() {
                Ok(len) if len <= MAX_FRAME => len,
                _ => return Ok(Report::Other(text)),
            };
            let mut bytes = vec![0; len];
            reader.read_exact(&mut bytes)?;
            return Ok(Report::Output { stderr, bytes });
        }
    }
    Ok(Report::Other(text))
}

/// Accepts the guest's vsock connection, sends the guest configuration, and follows the init's
/// reports until it hangs up. Output goes to the container's log files.
fn serve_guest(
    listener: UnixListener,
    shared: Arc<Mutex<Shared>>,
    guest_config: Vec<u8>,
    mut logs: Logs,
) {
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
    loop {
        let report = match read_report(&mut reader) {
            Ok(Report::Hangup) => break,
            Ok(report) => report,
            Err(e) => {
                eprintln!("cask-vmm: read the guest's report: {e}");
                break;
            }
        };
        let mut state = lock(&shared);
        match report {
            Report::Ready => {
                if state.record.status == Status::Creating {
                    state.set_status(Status::Created);
                }
            }
            Report::Exit(code) => {
                state.record.exit_code = Some(code);
                state.set_status(Status::Stopped);
            }
            Report::Signal(signal) => {
                state.record.exit_code = None;
                state.record.exit_signal = Some(signal);
                state.set_status(Status::Stopped);
            }
            Report::Output { stderr, bytes } => {
                drop(state);
                let file = if stderr {
                    &mut logs.stderr
                } else {
                    &mut logs.stdout
                };
                if let Err(e) = file.write_all(&bytes) {
                    eprintln!("cask-vmm: write the container's output: {e}");
                }
            }
            Report::Other(text) => eprintln!("guest: {text}"),
            Report::Hangup => {}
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

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn report(text: &[u8]) -> io::Result<Report> {
        read_report(&mut Cursor::new(text))
    }

    #[test]
    fn lines_are_reports() {
        assert_eq!(report(b"ready\n").unwrap(), Report::Ready);
        assert_eq!(report(b"exit 3\n").unwrap(), Report::Exit(3));
        assert_eq!(report(b"signal 9\n").unwrap(), Report::Signal(9));
        assert_eq!(
            report(b"error mount 16\n").unwrap(),
            Report::Other("error mount 16".into())
        );
        assert_eq!(report(b"").unwrap(), Report::Hangup);
    }

    #[test]
    fn output_frames_carry_their_bytes_even_with_newlines() {
        let mut bytes = b"out 5\n".to_vec();
        bytes.extend_from_slice(b"a\nb\r\n");
        bytes.extend_from_slice(b"err 2\nxy");
        let mut cursor = Cursor::new(bytes);
        assert_eq!(
            read_report(&mut cursor).unwrap(),
            Report::Output {
                stderr: false,
                bytes: b"a\nb\r\n".to_vec()
            }
        );
        assert_eq!(
            read_report(&mut cursor).unwrap(),
            Report::Output {
                stderr: true,
                bytes: b"xy".to_vec()
            }
        );
    }

    #[test]
    fn malformed_frames_are_not_trusted() {
        // A length over the frame limit is reported as text, and no bytes are read for it.
        assert!(matches!(report(b"out 999999\n"), Ok(Report::Other(_))));
        assert!(matches!(report(b"out x\n"), Ok(Report::Other(_))));
        assert!(matches!(report(b"exit x\n"), Ok(Report::Other(_))));
        // A frame cut short is an error, not a partial chunk.
        assert!(report(b"out 4\nab").is_err());
    }
}
