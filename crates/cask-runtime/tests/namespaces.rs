//! Namespace integration test (V1-2). It runs without the libtest harness, because
//! unsharing a user namespace requires a single-threaded process.
//!
//! Checks:
//! - a child started after unsharing PID, UTS and IPC namespaces runs as PID 1 and
//!   sees its own hostname;
//! - the namespace links differ from the host's;
//! - with rootless ID maps, uid 0 inside maps to the host uid.

#[cfg(target_os = "linux")]
fn main() {
    use cask_runtime::NamespaceKind::{Ipc, Pid, User, Uts};
    use cask_runtime::namespaces::{map_rootless_ids, unshare_namespaces};
    use nix::unistd::{getgid, getuid, sethostname};
    use std::fs;
    use std::process::Command;

    fn link(proc_name: &str) -> String {
        fs::read_link(format!("/proc/self/ns/{proc_name}"))
            .expect("read namespace link")
            .to_string_lossy()
            .into_owned()
    }

    let host_uid = getuid().as_raw();
    let host_gid = getgid().as_raw();
    let host_pid_ns = link("pid");
    let host_uts_ns = link("uts");
    let host_ipc_ns = link("ipc");

    unshare_namespaces(&[User, Pid, Uts, Ipc]).expect("unshare namespaces");
    map_rootless_ids(host_uid, host_gid).expect("map ids");

    assert_eq!(getuid().as_raw(), 0, "uid 0 inside the user namespace");
    assert_eq!(getgid().as_raw(), 0, "gid 0 inside the user namespace");

    assert_ne!(
        link("uts"),
        host_uts_ns,
        "uts namespace must differ from the host"
    );
    assert_ne!(
        link("ipc"),
        host_ipc_ns,
        "ipc namespace must differ from the host"
    );

    sethostname("cask-test").expect("set hostname inside the uts namespace");

    // Children created after unshare(PID) are placed in the new PID namespace.
    let out = Command::new("sh")
        .arg("-c")
        .arg("echo $$; cat /proc/sys/kernel/hostname; readlink /proc/self/ns/pid")
        .output()
        .expect("spawn child");
    assert!(out.status.success(), "child failed: {:?}", out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.first().copied(),
        Some("1"),
        "child should be PID 1, output: {stdout}"
    );
    assert_eq!(
        lines.get(1).copied(),
        Some("cask-test"),
        "child hostname, output: {stdout}"
    );
    assert_ne!(
        lines.get(2).copied(),
        Some(host_pid_ns.as_str()),
        "pid namespace must differ"
    );

    println!("namespaces: ok");
}

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("namespaces: skipped (Linux only)");
}
