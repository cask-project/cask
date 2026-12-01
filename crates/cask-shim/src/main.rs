#![forbid(unsafe_code)]
//! cask-shim: the container's host-side parent (whitepaper section 4.2).
//!
//! `cask-shim run --root DIR --id ID` is the shim. It unshares the container's
//! namespaces, starts the container process as its child, and writes its stdio to
//! log files. It marks the container created, then waits for the process and
//! records the exit status.
//!
//! `cask-shim entry --root DIR --id ID` is the container process. It is PID 1 in the
//! new PID namespace. It sets up the root filesystem, waits for `start`, applies the
//! process settings, and execs the entrypoint.
//!
//! Linux only. Exit codes: 0 when the container exits 0 or the shim finishes,
//! 1 on error.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use cask_runtime::Bundle;
    use cask_runtime::container::{bind_mounts, open_log, protections_from_spec};
    use cask_runtime::namespaces::NamespaceKind::{Ipc, Mount, Network, Pid, User, Uts};
    use cask_runtime::namespaces::{map_rootless_ids, unshare_namespaces};
    use cask_runtime::process::prepare_and_exec;
    use cask_runtime::rootfs::pivot_into_rootfs;
    use cask_runtime::state::{self, Status};
    use nix::unistd::{getgid, getpid, getuid, sethostname};
    use std::fs::OpenOptions;
    use std::io::Read;
    use std::os::unix::process::ExitStatusExt;
    use std::path::PathBuf;
    use std::process::{Command, ExitCode, Stdio};

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut root: Option<PathBuf> = None;
    let mut id: Option<String> = None;
    let mut verb: Option<String> = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "run" | "entry" => verb = Some(a),
            "--root" => root = it.next().map(PathBuf::from),
            "--id" => id = it.next(),
            other => {
                eprintln!("cask-shim: unknown argument {other:?}");
                return ExitCode::from(2);
            }
        }
    }
    let (Some(verb), Some(root), Some(id)) = (verb, root, id) else {
        eprintln!("usage: cask-shim (run|entry) --root DIR --id ID");
        return ExitCode::from(2);
    };

    let result: Result<ExitCode, Box<dyn std::error::Error>> = (|| match verb.as_str() {
        "run" => {
            let record = state::read(&root, &id)?;
            // Validate before any namespace is created.
            Bundle::load(&record.bundle)?;

            // Capture the host IDs before unsharing: they read as overflow IDs afterwards.
            let (uid, gid) = (getuid().as_raw(), getgid().as_raw());
            // No mount namespace here. unshare(CLONE_NEWNS) would move the shim into it,
            // and the container's pivot_root would then detach the shim's own root.
            // The container process unshares its mount namespace itself.
            unshare_namespaces(&[User, Pid, Uts, Ipc, Network])?;
            map_rootless_ids(uid, gid)?;

            let stdout = open_log(&root, &id, "stdout")?;
            let stderr = open_log(&root, &id, "stderr")?;
            let exe = std::env::current_exe()?;
            // The child is PID 1 in the new PID namespace, and it inherits the mount and user namespaces.
            let mut child = Command::new(exe)
                .arg("entry")
                .arg("--root")
                .arg(&root)
                .arg("--id")
                .arg(&id)
                .stdin(Stdio::null())
                .stdout(stdout)
                .stderr(stderr)
                .spawn()?;

            let mut record = state::read(&root, &id)?;
            record.shim_pid = Some(getpid().as_raw());
            record.container_pid = Some(child.id() as i32);
            record.status = Status::Created;
            state::write(&root, &record)?;

            let status = child.wait()?;
            let mut record = state::read(&root, &id)?;
            record.status = Status::Stopped;
            record.exit_code = status.code();
            record.exit_signal = status.signal();
            state::write(&root, &record)?;
            Ok(ExitCode::SUCCESS)
        }
        "entry" => {
            let record = state::read(&root, &id)?;
            let bundle = Bundle::load(&record.bundle)?;
            // Open the FIFO read-write before the pivot. The open does not block, and
            // the descriptor stays valid after the root changes.
            let mut go = OpenOptions::new()
                .read(true)
                .write(true)
                .open(state::fifo_path(&root, &id))?;

            // The container gets its own mount namespace, so the pivot does not reach the shim.
            unshare_namespaces(&[Mount])?;
            pivot_into_rootfs(
                &bundle.rootfs(),
                &bind_mounts(&bundle),
                &protections_from_spec(&bundle),
            )?;
            if let Some(name) = bundle.spec().hostname().as_ref() {
                sethostname(name)?;
            }

            // Blocks until `start` writes.
            let mut byte = [0u8; 1];
            go.read_exact(&mut byte)?;
            let process = bundle
                .spec()
                .process()
                .as_ref()
                .ok_or("bundle has no process")?;
            let err = prepare_and_exec(process);
            eprintln!("cask-shim: {err}");
            Ok(ExitCode::FAILURE)
        }
        _ => Ok(ExitCode::from(2)),
    })();

    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("cask-shim: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("cask-shim: the shim requires Linux");
    std::process::ExitCode::FAILURE
}
